//! テナントと API キーのリポジトリ。
//!
//! API キーはテナントのパーティションに置き、キーのハッシュを gsi1 のキーにして、
//! 認証のときにハッシュから引けるようにする。

use aws_sdk_dynamodb::types::AttributeValue;
use relay_model::{ApiKey, ApiKeyId, KeyHash, PageRequest, Tenant, TenantId};

use crate::attr::{AttributeError, FromItem, Item, ItemBuilder, ItemReader, ToItem};
use crate::error::RepoError;
use crate::keys::{self, Index, Key};
use crate::table::{Condition, PageQuery, SortCondition, Table};

impl ToItem for Tenant {
    fn to_item(&self) -> Item {
        ItemBuilder::new(&Key::tenant(&self.id))
            .s("id", self.id.as_str())
            .s("name", self.name.as_str())
            .s("plan", self.plan.as_ref())
            .s("status", self.status.as_ref())
            .n("created_at", self.created_at)
            .n("updated_at", self.updated_at)
            .build()
    }
}

impl FromItem for Tenant {
    const ENTITY: &'static str = "tenant";

    fn from_item(item: &Item) -> Result<Self, AttributeError> {
        let r = ItemReader::new(item);
        Ok(Self {
            id: r.parse("id")?,
            name: r.string("name")?.to_string(),
            plan: r.parse("plan")?,
            // 状態は `FromStr` を持たないので、serde の表記で読む。
            status: r.json("status")?,
            created_at: r.number("created_at")?,
            updated_at: r.number("updated_at")?,
        })
    }
}

impl ToItem for ApiKey {
    fn to_item(&self) -> Item {
        ItemBuilder::new(&Key::api_key(&self.tenant_id, &self.id))
            .index(
                Index::GSI1,
                keys::key_hash_partition(&self.key_hash),
                "APIKEY",
            )
            .s("id", self.id.as_str())
            .s("tenant_id", self.tenant_id.as_str())
            .s("name", self.name.as_str())
            .s("key_hash", self.key_hash.as_str())
            .s("display_prefix", self.display_prefix.as_str())
            .json("scopes", &self.scopes)
            .s("created_by", self.created_by.as_str())
            .n("created_at", self.created_at)
            .opt_n("expires_at", self.expires_at)
            .opt_n("revoked_at", self.revoked_at)
            .opt_n("last_used_at", self.last_used_at)
            .build()
    }
}

impl FromItem for ApiKey {
    const ENTITY: &'static str = "api key";

    fn from_item(item: &Item) -> Result<Self, AttributeError> {
        let r = ItemReader::new(item);
        Ok(Self {
            id: r.parse("id")?,
            tenant_id: r.parse("tenant_id")?,
            name: r.string("name")?.to_string(),
            key_hash: KeyHash::new(r.string("key_hash")?)
                .map_err(|e| AttributeError::invalid("key_hash", e.message))?,
            display_prefix: r.string("display_prefix")?.to_string(),
            scopes: r.json("scopes")?,
            created_by: r.parse("created_by")?,
            created_at: r.number("created_at")?,
            expires_at: r.opt_number("expires_at")?,
            revoked_at: r.opt_number("revoked_at")?,
            last_used_at: r.opt_number("last_used_at")?,
        })
    }
}

#[derive(Debug, Clone)]
pub struct TenantRepo {
    table: Table,
}

impl TenantRepo {
    pub fn new(table: Table) -> Self {
        Self { table }
    }

    pub async fn create(&self, tenant: &Tenant) -> Result<(), RepoError> {
        self.table
            .put_if(tenant.to_item(), Condition::not_exists(), |_| {
                RepoError::already_exists(Tenant::ENTITY, &tenant.id)
            })
            .await
    }

    pub async fn get(&self, id: &TenantId) -> Result<Tenant, RepoError> {
        self.table.fetch(&Key::tenant(id), id).await
    }

    pub async fn insert_api_key(&self, key: &ApiKey) -> Result<(), RepoError> {
        self.table
            .put_if(key.to_item(), Condition::not_exists(), |_| {
                RepoError::already_exists(ApiKey::ENTITY, &key.id)
            })
            .await
    }

    pub async fn get_api_key(&self, tenant: &TenantId, id: &ApiKeyId) -> Result<ApiKey, RepoError> {
        self.table.fetch(&Key::api_key(tenant, id), id).await
    }

    /// キーのハッシュから API キーを引く。GSI は結果整合なので、発行の直後は見つからないことがある。
    pub async fn find_api_key_by_hash(&self, hash: &KeyHash) -> Result<Option<ApiKey>, RepoError> {
        let q = PageQuery::index(
            Index::GSI1,
            keys::key_hash_partition(hash),
            SortCondition::Any,
        );
        let page = self.table.query_page(&q, &PageRequest::first(1)).await?;
        Ok(page.items.into_iter().next())
    }

    /// 失効させ、更新後のキーを返す。失効済みなら `Conflict`。
    pub async fn revoke_api_key(
        &self,
        tenant: &TenantId,
        id: &ApiKeyId,
        now: u64,
    ) -> Result<ApiKey, RepoError> {
        let item = self
            .table
            .update_if(
                &Key::api_key(tenant, id),
                "SET #revoked_at = :now",
                Condition::new("attribute_exists(pk) AND attribute_not_exists(#revoked_at)")
                    .name("#revoked_at", "revoked_at")
                    .value(":now", AttributeValue::N(now.to_string())),
                |old| match old {
                    None => RepoError::not_found(ApiKey::ENTITY, id),
                    Some(_) => RepoError::conflict(ApiKey::ENTITY, id, "already revoked"),
                },
            )
            .await?;
        ApiKey::from_item(&item).map_err(RepoError::corrupt(ApiKey::ENTITY))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::table::testing::*;
    use aws_sdk_dynamodb::Client;
    use aws_sdk_dynamodb::operation::update_item::{UpdateItemError, UpdateItemOutput};
    use aws_smithy_mocks::{mock, mock_client};
    use relay_model::{NewApiKey, NewTenant, Plan, Scope, UserId};
    use std::collections::BTreeSet;

    fn hash() -> KeyHash {
        KeyHash::new("ab".repeat(32)).unwrap()
    }

    fn api_key() -> ApiKey {
        ApiKey::issue(
            ApiKeyId::new("k_1").unwrap(),
            TenantId::new("t_acme").unwrap(),
            NewApiKey {
                name: "ci".into(),
                scopes: BTreeSet::from([Scope::NoticesWrite, Scope::ChannelsRead]),
                expires_at: Some(9_000),
            },
            hash(),
            "rk_ab12",
            UserId::new("u_alice").unwrap(),
            1_000,
        )
    }

    #[test]
    fn items_roundtrip() {
        let input = NewTenant {
            name: "Acme".into(),
            plan: Plan::Standard,
        };
        let mut t = Tenant::new(TenantId::new("t_acme").unwrap(), input, 1_000);
        t.suspend(2_000).unwrap();
        assert_eq!(s(&t.to_item(), "status"), Some("suspended"));
        assert_eq!(Tenant::from_item(&t.to_item()).unwrap(), t);

        let k = api_key();
        let item = k.to_item();
        assert_eq!(s(&item, "sk"), Some("APIKEY#k_1"));
        assert_eq!(
            s(&item, "gsi1pk").unwrap(),
            format!("KEYHASH#{}", "ab".repeat(32))
        );
        assert_eq!(ApiKey::from_item(&item).unwrap(), k);
    }

    #[tokio::test]
    async fn find_by_hash_queries_index() {
        let rule = mock!(Client::query)
            .match_requests(|r| {
                r.index_name() == Some("gsi1")
                    && r.limit() == Some(1)
                    && r.expression_attribute_values().unwrap()[":pk"]
                        == attr_s(&format!("KEYHASH#{}", "ab".repeat(32)))
            })
            .then_output(|| query_output([api_key().to_item()]));
        let none = mock!(Client::query).then_output(|| query_output([]));
        let repo = TenantRepo::new(table(mock_client!(aws_sdk_dynamodb, [&rule, &none])));
        assert_eq!(
            repo.find_api_key_by_hash(&hash()).await.unwrap(),
            Some(api_key())
        );
        assert_eq!(repo.find_api_key_by_hash(&hash()).await.unwrap(), None);
    }

    #[tokio::test]
    async fn revoke_returns_updated_key() {
        let rule = mock!(Client::update_item)
            .match_requests(|r| {
                r.update_expression() == Some("SET #revoked_at = :now")
                    && r.condition_expression()
                        == Some("attribute_exists(pk) AND attribute_not_exists(#revoked_at)")
                    && r.key().unwrap()["sk"] == attr_s("APIKEY#k_1")
            })
            .then_output(|| {
                let mut k = api_key();
                k.revoke(5_000).unwrap();
                UpdateItemOutput::builder()
                    .set_attributes(Some(k.to_item()))
                    .build()
            });
        let repo = TenantRepo::new(table(mock_client!(aws_sdk_dynamodb, [&rule])));
        let k = api_key();
        let revoked = repo.revoke_api_key(&k.tenant_id, &k.id, 5_000).await;
        assert_eq!(revoked.unwrap().revoked_at, Some(5_000));
    }

    #[tokio::test]
    async fn revoke_distinguishes_missing_and_revoked() {
        let missing = mock!(Client::update_item)
            .then_error(|| UpdateItemError::ConditionalCheckFailedException(ccf(None)));
        let revoked = mock!(Client::update_item).then_error(|| {
            UpdateItemError::ConditionalCheckFailedException(ccf(Some(api_key().to_item())))
        });
        let repo = TenantRepo::new(table(mock_client!(aws_sdk_dynamodb, [&missing, &revoked])));
        let k = api_key();
        let err = repo.revoke_api_key(&k.tenant_id, &k.id, 5_000).await;
        assert_eq!(err.unwrap_err().to_string(), "api key k_1 was not found");
        let err = repo.revoke_api_key(&k.tenant_id, &k.id, 5_000).await;
        assert_eq!(
            err.unwrap_err().to_string(),
            "api key k_1 was not written: already revoked"
        );
    }
}
