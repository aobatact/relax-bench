//! 配信のリポジトリ。
//!
//! 配信はワーカーが並行して更新するので、アイテムに版の番号（`ver`）を持たせ、読んだときの版と
//! 状態を条件にして書く（楽観的ロック）。送る時刻を待っている配信は gsi2 に時刻順に並ぶ。

use aws_sdk_dynamodb::types::AttributeValue;
use relay_model::{Delivery, DeliveryId, DeliveryStatus, Page, PageRequest};

use crate::attr::{AttributeError, FromItem, Item, ItemBuilder, ItemReader, ToItem};
use crate::error::RepoError;
use crate::keys::{self, Index, Key};
use crate::table::{Condition, PageQuery, SortCondition, Table};

const VERSION: &str = "ver";

/// 版の番号つきの値。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Versioned<T> {
    pub value: T,
    pub version: u64,
}

impl ToItem for Delivery {
    fn to_item(&self) -> Item {
        let mut b = ItemBuilder::new(&Key::delivery(&self.id))
            .s("id", self.id.as_str())
            .s("tenant_id", self.tenant_id.as_str())
            .s("subscription_id", self.subscription_id.as_str())
            .s("notice_id", self.notice_id.as_str())
            .s("channel_id", self.channel_id.as_str())
            .s("destination_kind", self.destination_kind.as_ref())
            .s("status", self.status.as_ref())
            .json("attempts", &self.attempts)
            .n("round_attempts", self.round_attempts)
            .opt_n("next_attempt_at", self.next_attempt_at)
            .opt_s("last_error", self.last_error.as_deref())
            .n("created_at", self.created_at)
            .n("updated_at", self.updated_at);
        // 送る必要のある状態のときだけ、gsi2 に載せる。
        if let (true, Some(at)) = (self.status.is_sendable(), self.next_attempt_at) {
            b = b.index(
                Index::GSI2,
                keys::due_partition(self.status),
                keys::time_sort(at, self.id.as_str()),
            );
        }
        b.build()
    }
}

impl FromItem for Delivery {
    const ENTITY: &'static str = "delivery";

    fn from_item(item: &Item) -> Result<Self, AttributeError> {
        let r = ItemReader::new(item);
        Ok(Self {
            id: r.parse("id")?,
            tenant_id: r.parse("tenant_id")?,
            subscription_id: r.parse("subscription_id")?,
            notice_id: r.parse("notice_id")?,
            channel_id: r.parse("channel_id")?,
            destination_kind: r.parse("destination_kind")?,
            status: r.parse("status")?,
            attempts: r.opt_json("attempts")?.unwrap_or_default(),
            round_attempts: r.number("round_attempts")?,
            next_attempt_at: r.opt_number("next_attempt_at")?,
            last_error: r.opt_string("last_error")?.map(str::to_string),
            created_at: r.number("created_at")?,
            updated_at: r.number("updated_at")?,
        })
    }
}

impl FromItem for Versioned<Delivery> {
    const ENTITY: &'static str = Delivery::ENTITY;

    fn from_item(item: &Item) -> Result<Self, AttributeError> {
        Ok(Self {
            value: Delivery::from_item(item)?,
            version: ItemReader::new(item).number(VERSION)?,
        })
    }
}

fn versioned_item(delivery: &Delivery, version: u64) -> Item {
    let mut item = delivery.to_item();
    item.insert(VERSION.into(), AttributeValue::N(version.to_string()));
    item
}

#[derive(Debug, Clone)]
pub struct DeliveryRepo {
    table: Table,
}

impl DeliveryRepo {
    pub fn new(table: Table) -> Self {
        Self { table }
    }

    pub async fn insert(&self, delivery: &Delivery) -> Result<Versioned<Delivery>, RepoError> {
        self.table
            .put_if(versioned_item(delivery, 1), Condition::not_exists(), |_| {
                RepoError::already_exists(Delivery::ENTITY, &delivery.id)
            })
            .await?;
        Ok(Versioned {
            value: delivery.clone(),
            version: 1,
        })
    }

    pub async fn get(&self, id: &DeliveryId) -> Result<Versioned<Delivery>, RepoError> {
        self.table.fetch(&Key::delivery(id), id).await
    }

    /// `read`（読んだときの値）から変えた `updated` を書き、版を 1 つ進める。
    ///
    /// 読んだときから版か状態が変わっていれば `Conflict`。ほかのワーカーが先に処理したということなので、
    /// 呼び出し側は読み直すか、処理をやめる。
    pub async fn save(
        &self,
        read: &Versioned<Delivery>,
        updated: &Delivery,
    ) -> Result<Versioned<Delivery>, RepoError> {
        let version = read.version + 1;
        let expected_status = read.value.status;
        let condition = Condition::new("#ver = :ver AND #status = :status")
            .name("#ver", VERSION)
            .name("#status", "status")
            .value(":ver", AttributeValue::N(read.version.to_string()))
            .value(":status", AttributeValue::S(expected_status.to_string()));
        self.table
            .put_if(versioned_item(updated, version), condition, |old| {
                let Some(old) = old else {
                    return RepoError::not_found(Delivery::ENTITY, &updated.id);
                };
                let r = ItemReader::new(&old);
                let (found, status) = (r.number::<u64>(VERSION), r.string("status"));
                let reason = format!(
                    "expected version {} ({expected_status}) but found version {} ({})",
                    read.version,
                    found.unwrap_or_default(),
                    status.unwrap_or("?"),
                );
                RepoError::conflict(Delivery::ENTITY, &updated.id, reason)
            })
            .await?;
        tracing::debug!(id = %updated.id, from = %expected_status, to = %updated.status, version, "saved delivery");
        Ok(Versioned {
            value: updated.clone(),
            version,
        })
    }

    /// `status` の配信のうち、`now` までに送る時刻が来たものを時刻の古い順に。
    /// ワーカーが再試行待ち（`retry_waiting`）や送信待ち（`pending`）を拾うのに使う。
    pub async fn list_due(
        &self,
        status: DeliveryStatus,
        now: u64,
        page: &PageRequest,
    ) -> Result<Page<Versioned<Delivery>>, RepoError> {
        // `~` は ID に使う文字より後ろなので、`now` の時刻のものまで含む。
        let q = PageQuery::index(
            Index::GSI2,
            keys::due_partition(status),
            SortCondition::AtMost(keys::time_sort(now, "~")),
        );
        self.table.query_page(&q, page).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::subscription::tests::subscription;
    use crate::table::testing::*;
    use aws_sdk_dynamodb::Client;
    use aws_sdk_dynamodb::operation::put_item::{PutItemError, PutItemOutput};
    use aws_smithy_mocks::{mock, mock_client};
    use relay_domain::{ChannelId, Notice, NoticeId, NoticeKind, UserId};
    use relay_model::{AttemptOutcome, RetryPolicy};

    fn delivery() -> Delivery {
        let notice = Notice {
            id: NoticeId::new("n_1").unwrap(),
            channel_id: ChannelId::new("c_ops").unwrap(),
            sender: UserId::new("u_alice").unwrap(),
            kind: NoticeKind::Text,
            text: "deploy finished".into(),
            sent_at: 900,
        };
        let id = DeliveryId::new("d_1").unwrap();
        Delivery::for_notice(id, &subscription(), &notice, None, 1_000)
    }

    /// 1 回目の試行が失敗して再試行待ちになった配信。
    fn retry_waiting() -> Delivery {
        let mut d = delivery();
        d.begin_attempt(1_000).unwrap();
        let policy = RetryPolicy::default();
        d.finish_attempt(1_000, 30, AttemptOutcome::Timeout, &policy, 1_100)
            .unwrap();
        d
    }

    fn versioned(d: Delivery, version: u64) -> Versioned<Delivery> {
        Versioned { value: d, version }
    }

    #[test]
    fn sendable_deliveries_are_on_due_index() {
        assert_eq!(s(&delivery().to_item(), "gsi2pk"), Some("DUE#pending"));
        let d = retry_waiting();
        assert_eq!(d.status, DeliveryStatus::RetryWaiting);
        let item = versioned_item(&d, 3);
        assert_eq!(s(&item, "gsi2pk"), Some("DUE#retry_waiting"));
        let v = Versioned::<Delivery>::from_item(&item).unwrap();
        assert_eq!(v, versioned(d, 3));
    }

    #[tokio::test]
    async fn save_is_conditioned_on_version_and_status() {
        let rule = mock!(Client::put_item)
            .match_requests(|r| {
                let values = r.expression_attribute_values().unwrap();
                r.condition_expression() == Some("#ver = :ver AND #status = :status")
                    && values[":ver"] == attr_n(1)
                    && values[":status"] == attr_s("pending")
                    && r.item().unwrap()["ver"] == attr_n(2)
                    && s(r.item().unwrap(), "status") == Some("sending")
            })
            .then_output(|| PutItemOutput::builder().build());
        let repo = DeliveryRepo::new(table(mock_client!(aws_sdk_dynamodb, [&rule])));
        let read = versioned(delivery(), 1);
        let mut d = read.value.clone();
        d.begin_attempt(1_000).unwrap();
        let saved = repo.save(&read, &d).await.unwrap();
        assert_eq!(saved.version, 2);
    }

    #[tokio::test]
    async fn save_after_other_worker_is_conflict() {
        let rule = mock!(Client::put_item).then_error(|| {
            PutItemError::ConditionalCheckFailedException(ccf(Some(versioned_item(
                &retry_waiting(),
                3,
            ))))
        });
        let repo = DeliveryRepo::new(table(mock_client!(aws_sdk_dynamodb, [&rule])));
        let read = versioned(delivery(), 1);
        let err = repo.save(&read, &read.value).await.unwrap_err();
        assert_eq!(
            err.to_string(),
            "delivery d_1 was not written: \
             expected version 1 (pending) but found version 3 (retry_waiting)"
        );
    }

    #[tokio::test]
    async fn list_due_reads_up_to_now_oldest_first() {
        let rule = mock!(Client::query)
            .match_requests(|r| {
                let values = r.expression_attribute_values().unwrap();
                r.index_name() == Some("gsi2")
                    && r.key_condition_expression() == Some("#pk = :pk AND #sk <= :sk")
                    && values[":pk"] == attr_s("DUE#retry_waiting")
                    && values[":sk"] == attr_s("00000000000000005000#~")
                    && r.scan_index_forward() == Some(true)
            })
            .then_output(|| query_output([versioned_item(&retry_waiting(), 3)]));
        let repo = DeliveryRepo::new(table(mock_client!(aws_sdk_dynamodb, [&rule])));
        let page = repo
            .list_due(DeliveryStatus::RetryWaiting, 5_000, &PageRequest::first(25))
            .await
            .unwrap();
        assert_eq!(page.items, [versioned(retry_waiting(), 3)]);
    }
}
