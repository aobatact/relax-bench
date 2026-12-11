//! 購読のリポジトリ。チャンネルごとのパーティションに置き、購読者ごとの一覧は gsi1 で引く。

use relay_model::{ChannelId, Page, PageRequest, Subscription, SubscriptionId, TenantId, UserId};

use crate::attr::{AttributeError, FromItem, Item, ItemBuilder, ItemReader, ToItem};
use crate::error::RepoError;
use crate::keys::{self, Index, Key};
use crate::table::{Condition, PageQuery, SortCondition, Table};

impl ToItem for Subscription {
    fn to_item(&self) -> Item {
        ItemBuilder::new(&Key::subscription(
            &self.tenant_id,
            &self.channel_id,
            &self.id,
        ))
        .index(
            Index::GSI1,
            keys::subscriber_partition(&self.tenant_id, &self.subscriber),
            format!("{}{}", keys::SUBSCRIPTION_PREFIX, self.id),
        )
        .s("id", self.id.as_str())
        .s("tenant_id", self.tenant_id.as_str())
        .s("channel_id", self.channel_id.as_str())
        .s("subscriber", self.subscriber.as_str())
        .json("destination", &self.destination)
        .json("filter", &self.filter)
        .opt_n("paused_at", self.paused_at)
        .n("created_at", self.created_at)
        .n("updated_at", self.updated_at)
        .build()
    }
}

impl FromItem for Subscription {
    const ENTITY: &'static str = "subscription";

    fn from_item(item: &Item) -> Result<Self, AttributeError> {
        let r = ItemReader::new(item);
        Ok(Self {
            id: r.parse("id")?,
            tenant_id: r.parse("tenant_id")?,
            channel_id: r.parse("channel_id")?,
            subscriber: r.parse("subscriber")?,
            destination: r.json("destination")?,
            filter: r.opt_json("filter")?.unwrap_or_default(),
            paused_at: r.opt_number("paused_at")?,
            created_at: r.number("created_at")?,
            updated_at: r.number("updated_at")?,
        })
    }
}

#[derive(Debug, Clone)]
pub struct SubscriptionRepo {
    table: Table,
}

impl SubscriptionRepo {
    pub fn new(table: Table) -> Self {
        Self { table }
    }

    pub async fn create(&self, sub: &Subscription) -> Result<(), RepoError> {
        self.table
            .put_if(sub.to_item(), Condition::not_exists(), |_| {
                RepoError::already_exists(Subscription::ENTITY, &sub.id)
            })
            .await
    }

    pub async fn get(
        &self,
        tenant: &TenantId,
        channel: &ChannelId,
        id: &SubscriptionId,
    ) -> Result<Subscription, RepoError> {
        self.table
            .fetch(&Key::subscription(tenant, channel, id), id)
            .await
    }

    pub async fn delete(
        &self,
        tenant: &TenantId,
        channel: &ChannelId,
        id: &SubscriptionId,
    ) -> Result<(), RepoError> {
        self.table
            .delete_if(
                &Key::subscription(tenant, channel, id),
                Condition::new("attribute_exists(pk)"),
                |_| RepoError::not_found(Subscription::ENTITY, id),
            )
            .await
    }

    /// チャンネルの購読。通知が届いたときに配信先を決めるのに使う。
    pub async fn list_by_channel(
        &self,
        tenant: &TenantId,
        channel: &ChannelId,
        page: &PageRequest,
    ) -> Result<Page<Subscription>, RepoError> {
        let q = PageQuery::table(
            keys::channel_partition(tenant, channel),
            SortCondition::BeginsWith(keys::SUBSCRIPTION_PREFIX.into()),
        );
        self.table.query_page(&q, page).await
    }

    /// 購読者の購読（チャンネルをまたぐ）。
    pub async fn list_by_subscriber(
        &self,
        tenant: &TenantId,
        subscriber: &UserId,
        page: &PageRequest,
    ) -> Result<Page<Subscription>, RepoError> {
        let q = PageQuery::index(
            Index::GSI1,
            keys::subscriber_partition(tenant, subscriber),
            SortCondition::Any,
        );
        self.table.query_page(&q, page).await
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::table::testing::*;
    use aws_sdk_dynamodb::Client;
    use aws_sdk_dynamodb::operation::delete_item::DeleteItemError;
    use aws_smithy_mocks::{mock, mock_client};
    use relay_model::{Destination, NewSubscription, SubscriptionFilter, WebhookUrl};

    pub(crate) fn subscription() -> Subscription {
        Subscription::new(
            SubscriptionId::new("s_1").unwrap(),
            TenantId::new("t_acme").unwrap(),
            NewSubscription {
                channel_id: ChannelId::new("c_ops").unwrap(),
                subscriber: UserId::new("u_bob").unwrap(),
                destination: Destination::Webhook {
                    url: WebhookUrl::new("https://hooks.example.com/relay").unwrap(),
                    secret: relay_model::SigningSecret::new("x".repeat(32)).unwrap(),
                },
                filter: SubscriptionFilter {
                    keywords: vec!["deploy".into()],
                    ..SubscriptionFilter::default()
                },
            },
            1_000,
        )
    }

    #[test]
    fn item_roundtrip_and_keys() {
        let sub = subscription();
        let item = sub.to_item();
        assert_eq!(s(&item, "pk"), Some("TENANT#t_acme#CHANNEL#c_ops"));
        assert_eq!(s(&item, "gsi1pk"), Some("SUBSCRIBER#t_acme#u_bob"));
        let dest = item["destination"].as_m().unwrap();
        assert_eq!(dest["type"], attr_s("webhook"));
        assert_eq!(Subscription::from_item(&item).unwrap(), sub);
    }

    #[tokio::test]
    async fn list_by_subscriber_queries_index() {
        let rule = mock!(Client::query)
            .match_requests(|r| {
                r.index_name() == Some("gsi1")
                    && r.expression_attribute_values().unwrap()[":pk"]
                        == attr_s("SUBSCRIBER#t_acme#u_bob")
            })
            .then_output(|| query_output([subscription().to_item()]));
        let repo = SubscriptionRepo::new(table(mock_client!(aws_sdk_dynamodb, [&rule])));
        let sub = subscription();
        let req = PageRequest::default();
        let page = repo.list_by_subscriber(&sub.tenant_id, &sub.subscriber, &req);
        assert_eq!(page.await.unwrap().items, [sub]);
    }

    #[tokio::test]
    async fn delete_missing_is_not_found() {
        let rule = mock!(Client::delete_item)
            .match_requests(|r| {
                r.condition_expression() == Some("attribute_exists(pk)")
                    && r.key().unwrap()["sk"] == attr_s("SUB#s_1")
            })
            .then_error(|| DeleteItemError::ConditionalCheckFailedException(ccf(None)));
        let repo = SubscriptionRepo::new(table(mock_client!(aws_sdk_dynamodb, [&rule])));
        let sub = subscription();
        let err = repo.delete(&sub.tenant_id, &sub.channel_id, &sub.id).await;
        assert_eq!(
            err.unwrap_err().to_string(),
            "subscription s_1 was not found"
        );
    }
}
