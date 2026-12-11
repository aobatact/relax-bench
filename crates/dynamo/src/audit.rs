//! 監査イベントのリポジトリ。イベントは書いたら変えない。

use aws_sdk_dynamodb::types::TransactWriteItem;
use relay_model::{AuditEvent, AuditTarget, Page, PageRequest, TenantId};

use crate::attr::{AttributeError, FromItem, Item, ItemBuilder, ItemReader, ToItem};
use crate::error::RepoError;
use crate::keys::{self, Index, Key};
use crate::table::{Condition, PageQuery, SortCondition, Table};

impl ToItem for AuditEvent {
    fn to_item(&self) -> Item {
        ItemBuilder::new(&Key::audit_event(&self.tenant_id, self.at, &self.id))
            .index(
                Index::GSI1,
                keys::audit_target_partition(&self.tenant_id, &self.target),
                keys::time_sort(self.at, self.id.as_str()),
            )
            .s("id", self.id.as_str())
            .s("tenant_id", self.tenant_id.as_str())
            .json("actor", &self.actor)
            .s("action", self.action.as_ref())
            .json("target", &self.target)
            .n("at", self.at)
            .json("diff", &self.diff)
            .opt_s("request_id", self.request_id.as_deref())
            .build()
    }
}

impl FromItem for AuditEvent {
    const ENTITY: &'static str = "audit event";

    fn from_item(item: &Item) -> Result<Self, AttributeError> {
        let r = ItemReader::new(item);
        Ok(Self {
            id: r.parse("id")?,
            tenant_id: r.parse("tenant_id")?,
            actor: r.json("actor")?,
            action: r.parse("action")?,
            target: r.json("target")?,
            at: r.number("at")?,
            diff: r.opt_json("diff")?.unwrap_or_default(),
            request_id: r.opt_string("request_id")?.map(str::to_string),
        })
    }
}

/// 監査イベントの書き込みを、ほかの書き込みと同じトランザクションに入れるための Put。
pub(crate) fn put_event(table: &Table, event: &AuditEvent) -> TransactWriteItem {
    table.put(event.to_item(), Condition::not_exists())
}

#[derive(Debug, Clone)]
pub struct AuditRepo {
    table: Table,
}

impl AuditRepo {
    pub fn new(table: Table) -> Self {
        Self { table }
    }

    /// イベントを 1 件書く。同じ ID と時刻のものがあればエラー。
    pub async fn record(&self, event: &AuditEvent) -> Result<(), RepoError> {
        self.table
            .put_if(event.to_item(), Condition::not_exists(), |_| {
                RepoError::already_exists(AuditEvent::ENTITY, &event.id)
            })
            .await?;
        tracing::debug!(id = %event.id, action = %event.action, "recorded audit event");
        Ok(())
    }

    /// テナントのイベントを新しい順に。
    pub async fn list_by_tenant(
        &self,
        tenant: &TenantId,
        page: &PageRequest,
    ) -> Result<Page<AuditEvent>, RepoError> {
        let q = PageQuery::table(keys::audit_partition(tenant), SortCondition::Any).newest_first();
        self.table.query_page(&q, page).await
    }

    /// 1 つの対象のイベントを新しい順に。
    pub async fn list_by_target(
        &self,
        tenant: &TenantId,
        target: &AuditTarget,
        page: &PageRequest,
    ) -> Result<Page<AuditEvent>, RepoError> {
        let q = PageQuery::index(
            Index::GSI1,
            keys::audit_target_partition(tenant, target),
            SortCondition::Any,
        )
        .newest_first();
        self.table.query_page(&q, page).await
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::table::testing::*;
    use aws_sdk_dynamodb::Client;
    use aws_smithy_mocks::{mock, mock_client};
    use relay_model::{Actor, AuditAction, AuditEventId, ChannelId, UserId};
    use serde_json::json;

    pub(crate) fn event(n: u64) -> AuditEvent {
        AuditEvent::new(
            AuditEventId::new(format!("a_{n}")).unwrap(),
            TenantId::new("t_acme").unwrap(),
            Actor::from(UserId::new("u_alice").unwrap()),
            AuditAction::ChannelCreated,
            AuditTarget::Channel(ChannelId::new("c_ops").unwrap()),
            1_000 + n,
        )
        .unwrap()
        .with_created(&json!({ "name": "ops" }))
        .with_request_id("req-1")
    }

    #[test]
    fn item_roundtrip_and_keys() {
        let e = event(1);
        let item = e.to_item();
        assert_eq!(s(&item, "pk"), Some("AUDIT#t_acme"));
        assert_eq!(s(&item, "sk"), Some("00000000000000001001#a_1"));
        assert_eq!(s(&item, "gsi1pk"), Some("AUDITTARGET#t_acme#channel#c_ops"));
        assert_eq!(s(&item, "action"), Some("channel.created"));
        assert_eq!(AuditEvent::from_item(&item).unwrap(), e);
    }

    #[tokio::test]
    async fn list_by_target_queries_index_newest_first() {
        let rule = mock!(Client::query)
            .match_requests(|r| {
                r.index_name() == Some("gsi1")
                    && r.scan_index_forward() == Some(false)
                    && r.expression_attribute_values().unwrap()[":pk"]
                        == attr_s("AUDITTARGET#t_acme#channel#c_ops")
            })
            .then_output(|| query_output([event(2).to_item(), event(1).to_item()]));
        let repo = AuditRepo::new(table(mock_client!(aws_sdk_dynamodb, [&rule])));
        let e = event(1);
        let req = PageRequest::default();
        let page = repo.list_by_target(&e.tenant_id, &e.target, &req).await;
        assert_eq!(page.unwrap().items, [event(2), event(1)]);
    }
}
