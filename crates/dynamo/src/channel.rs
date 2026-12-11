//! チャンネルのリポジトリ。
//!
//! 名前の重複は、チャンネルとは別の「名前の予約」のアイテムを条件つきで書いて防ぐ。
//! 作成と更新は、チャンネル、名前の予約、監査イベントを 1 つのトランザクションで書く。

use aws_sdk_dynamodb::types::AttributeValue;
use relay_model::{AuditEvent, Channel, ChannelId, ChannelName, Page, PageRequest, TenantId};

use crate::attr::{AttributeError, FromItem, Item, ItemBuilder, ItemReader, ToItem};
use crate::audit::put_event;
use crate::error::{Cancellation, RepoError};
use crate::keys::{self, Key};
use crate::table::{Condition, PageQuery, SortCondition, Table};

const NAME_ENTITY: &str = "channel name";

impl ToItem for Channel {
    fn to_item(&self) -> Item {
        ItemBuilder::new(&Key::channel(&self.tenant_id, &self.id))
            .s("id", self.id.as_str())
            .s("tenant_id", self.tenant_id.as_str())
            .s("name", self.name.as_str())
            .opt_s("description", self.description.as_deref())
            .s("kind", self.kind.as_ref())
            .s("created_by", self.created_by.as_str())
            .n("created_at", self.created_at)
            .n("updated_at", self.updated_at)
            .opt_n("archived_at", self.archived_at)
            .json("settings", &self.settings)
            .build()
    }
}

impl FromItem for Channel {
    const ENTITY: &'static str = "channel";

    fn from_item(item: &Item) -> Result<Self, AttributeError> {
        let r = ItemReader::new(item);
        Ok(Self {
            id: r.parse("id")?,
            tenant_id: r.parse("tenant_id")?,
            name: ChannelName::new(r.string("name")?)
                .map_err(|e| AttributeError::invalid("name", e.message))?,
            description: r.opt_string("description")?.map(str::to_string),
            kind: r.parse("kind")?,
            created_by: r.parse("created_by")?,
            created_at: r.number("created_at")?,
            updated_at: r.number("updated_at")?,
            archived_at: r.opt_number("archived_at")?,
            settings: r.opt_json("settings")?.unwrap_or_default(),
        })
    }
}

/// 名前の予約のアイテム。
fn name_item(channel: &Channel) -> Item {
    ItemBuilder::new(&Key::channel_name(&channel.tenant_id, &channel.name))
        .s("channel_id", channel.id.as_str())
        .build()
}

#[derive(Debug, Clone)]
pub struct ChannelRepo {
    table: Table,
}

impl ChannelRepo {
    pub fn new(table: Table) -> Self {
        Self { table }
    }

    /// チャンネルを作り、作ったことを監査イベントに残す。同じ名前があれば `AlreadyExists`。
    pub async fn create(&self, channel: &Channel, audit: &AuditEvent) -> Result<(), RepoError> {
        let items = vec![
            self.table.put(channel.to_item(), Condition::not_exists()),
            self.table.put(name_item(channel), Condition::not_exists()),
            put_event(&self.table, audit),
        ];
        self.table
            .transact(items, |reasons| match failed_index(&reasons) {
                Some(1) => RepoError::already_exists(NAME_ENTITY, &channel.name),
                Some(2) => RepoError::already_exists(AuditEvent::ENTITY, &audit.id),
                _ => RepoError::already_exists(Channel::ENTITY, &channel.id),
            })
            .await?;
        tracing::info!(tenant = %channel.tenant_id, channel = %channel.id, name = %channel.name, "created channel");
        Ok(())
    }

    pub async fn get(&self, tenant: &TenantId, id: &ChannelId) -> Result<Channel, RepoError> {
        self.table.fetch(&Key::channel(tenant, id), id).await
    }

    /// テナントのチャンネルを ID の順に。
    pub async fn list(
        &self,
        tenant: &TenantId,
        page: &PageRequest,
    ) -> Result<Page<Channel>, RepoError> {
        let q = PageQuery::table(
            keys::tenant_partition(tenant),
            SortCondition::BeginsWith(keys::CHANNEL_PREFIX.into()),
        );
        self.table.query_page(&q, page).await
    }

    /// `before`（読んだときの値）を `after` に置き換え、監査イベントを残す。
    ///
    /// 読んでからほかの更新があれば `Conflict`。名前が変わるときは、古い名前の予約を消して
    /// 新しい名前を予約する。新しい名前が使われていれば `AlreadyExists`。
    pub async fn update(
        &self,
        before: &Channel,
        after: &Channel,
        audit: &AuditEvent,
    ) -> Result<(), RepoError> {
        debug_assert_eq!(before.id, after.id);
        let mut items = vec![
            self.table.put(
                after.to_item(),
                Condition::unchanged_since(before.updated_at),
            ),
            put_event(&self.table, audit),
        ];
        let renamed = before.name != after.name;
        if renamed {
            items.push(self.table.put(name_item(after), Condition::not_exists()));
            items.push(
                self.table.delete(
                    &Key::channel_name(&before.tenant_id, &before.name),
                    Condition::new("#channel_id = :id")
                        .name("#channel_id", "channel_id")
                        .value(":id", AttributeValue::S(before.id.to_string())),
                ),
            );
        }
        self.table
            .transact(items, |reasons| match failed_index(&reasons) {
                Some(0) if matches!(reasons[0], Some(None)) => {
                    RepoError::not_found(Channel::ENTITY, &before.id)
                }
                Some(1) => RepoError::already_exists(AuditEvent::ENTITY, &audit.id),
                Some(2) => RepoError::already_exists(NAME_ENTITY, &after.name),
                _ => RepoError::conflict(
                    Channel::ENTITY,
                    &before.id,
                    "the channel was changed after it was read",
                ),
            })
            .await?;
        tracing::info!(channel = %after.id, renamed, "updated channel");
        Ok(())
    }
}

/// 条件が偽だった最初の書き込みの位置。
fn failed_index(reasons: &Cancellation) -> Option<usize> {
    reasons.iter().position(Option::is_some)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ErrorKind;
    use crate::audit::tests::event;
    use crate::table::testing::*;
    use aws_sdk_dynamodb::Client;
    use aws_sdk_dynamodb::operation::transact_write_items::{
        TransactWriteItemsError, TransactWriteItemsOutput,
    };
    use aws_sdk_dynamodb::types::CancellationReason;
    use aws_sdk_dynamodb::types::error::TransactionCanceledException;
    use aws_smithy_mocks::{mock, mock_client};
    use relay_model::{ChannelKind, ChannelSettings, NewChannel, UserId};

    fn channel(name: &str) -> Channel {
        Channel::new(
            ChannelId::new("c_ops").unwrap(),
            TenantId::new("t_acme").unwrap(),
            NewChannel {
                name: ChannelName::new(name).unwrap(),
                description: Some("運用の通知".into()),
                kind: ChannelKind::Public,
                settings: ChannelSettings::default(),
            },
            UserId::new("u_alice").unwrap(),
            1_000,
        )
    }

    fn canceled_at(index: usize, len: usize, old: Option<Item>) -> TransactWriteItemsError {
        let reasons = (0..len).map(|i| match i == index {
            true => CancellationReason::builder().code("ConditionalCheckFailed"),
            false => CancellationReason::builder().code("None"),
        });
        let reasons = reasons.map(|r| r.set_item(old.clone()).build()).collect();
        TransactWriteItemsError::TransactionCanceledException(
            TransactionCanceledException::builder()
                .set_cancellation_reasons(Some(reasons))
                .build(),
        )
    }

    #[test]
    fn item_roundtrip() {
        let mut c = channel("ops");
        c.archived_at = Some(2_000);
        let item = c.to_item();
        assert_eq!(s(&item, "sk"), Some("CHANNEL#c_ops"));
        assert_eq!(s(&item, "kind"), Some("public"));
        assert_eq!(Channel::from_item(&item).unwrap(), c);
    }

    #[tokio::test]
    async fn create_writes_channel_name_and_audit_in_one_transaction() {
        let rule = mock!(Client::transact_write_items)
            .match_requests(|r| {
                let items = r.transact_items();
                let puts: Vec<_> = items.iter().filter_map(|i| i.put()).collect();
                puts.len() == 3
                    && puts.iter().all(|p| {
                        p.condition_expression() == Some("attribute_not_exists(pk)")
                            && p.table_name() == TABLE
                    })
                    && s(puts[0].item(), "sk") == Some("CHANNEL#c_ops")
                    && s(puts[1].item(), "sk") == Some("CHANNELNAME#ops")
                    && s(puts[1].item(), "channel_id") == Some("c_ops")
                    && s(puts[2].item(), "pk") == Some("AUDIT#t_acme")
            })
            .then_output(|| TransactWriteItemsOutput::builder().build());
        let repo = ChannelRepo::new(table(mock_client!(aws_sdk_dynamodb, [&rule])));
        repo.create(&channel("ops"), &event(1)).await.unwrap();
        assert_eq!(rule.num_calls(), 1);
    }

    #[tokio::test]
    async fn create_with_taken_name_is_already_exists() {
        let rule = mock!(Client::transact_write_items).then_error(|| canceled_at(1, 3, None));
        let repo = ChannelRepo::new(table(mock_client!(aws_sdk_dynamodb, [&rule])));
        let err = repo.create(&channel("ops"), &event(1)).await.unwrap_err();
        assert_eq!(err.to_string(), "channel name ops already exists");
    }

    #[tokio::test]
    async fn update_with_rename_moves_reservation() {
        let rule = mock!(Client::transact_write_items)
            .match_requests(|r| {
                let items = r.transact_items();
                let channel = items[0].put().unwrap();
                let delete = items[3].delete().unwrap();
                items.len() == 4
                    && channel.condition_expression()
                        == Some("attribute_exists(pk) AND #updated_at = :expected_updated_at")
                    && channel.expression_attribute_values().unwrap()[":expected_updated_at"]
                        == attr_n(1_000)
                    && s(channel.item(), "name") == Some("ops-alerts")
                    && s(items[2].put().unwrap().item(), "sk") == Some("CHANNELNAME#ops-alerts")
                    && delete.key().get("sk") == Some(&attr_s("CHANNELNAME#ops"))
                    && delete.condition_expression() == Some("#channel_id = :id")
            })
            .then_output(|| TransactWriteItemsOutput::builder().build());
        let repo = ChannelRepo::new(table(mock_client!(aws_sdk_dynamodb, [&rule])));
        let before = channel("ops");
        let mut after = before.clone();
        after.name = ChannelName::new("ops-alerts").unwrap();
        after.updated_at = 2_000;
        repo.update(&before, &after, &event(2)).await.unwrap();
        assert_eq!(rule.num_calls(), 1);
    }

    #[tokio::test]
    async fn update_failure_is_conflict_or_not_found() {
        let stale = mock!(Client::transact_write_items)
            .then_error(|| canceled_at(0, 2, Some(channel("ops").to_item())));
        let deleted = mock!(Client::transact_write_items).then_error(|| canceled_at(0, 2, None));
        let repo = ChannelRepo::new(table(mock_client!(aws_sdk_dynamodb, [&stale, &deleted])));
        let c = channel("ops");
        let err = repo.update(&c, &c, &event(2)).await.unwrap_err();
        assert_eq!(err.kind(), ErrorKind::Conflict);
        let err = repo.update(&c, &c, &event(2)).await.unwrap_err();
        assert_eq!(err.to_string(), "channel c_ops was not found");
    }
}
