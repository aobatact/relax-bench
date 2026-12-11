//! 冪等性のキー。クライアントが同じキーで送り直した要求を二重に実行しないようにする。
//!
//! 最初の要求がキーを「実行中」で押さえ、終わったら応答を残す。同じキーの要求は、実行中なら
//! 待たせ、終わっていれば残した応答を返す。アイテムは期限が来たら DynamoDB の TTL で消える。

use aws_sdk_dynamodb::types::AttributeValue;
use relay_model::TenantId;
use serde::{Deserialize, Serialize};

use crate::attr::{ItemBuilder, ItemReader, from_json};
use crate::error::RepoError;
use crate::keys::Key;
use crate::table::{Condition, Table};

const ENTITY: &str = "idempotency key";

/// 残しておく応答。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredResponse {
    pub status: u16,
    pub body: String,
}

/// キーを押さえようとした結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Claim {
    /// 押さえた。要求を実行してよい。
    Acquired,
    /// ほかの要求が実行中。
    InProgress,
    /// 実行済み。残した応答を返す。
    Completed(StoredResponse),
}

#[derive(Debug, Clone)]
pub struct IdempotencyStore {
    table: Table,
    ttl_ms: u64,
}

impl IdempotencyStore {
    pub fn new(table: Table, ttl_ms: u64) -> Self {
        Self { table, ttl_ms }
    }

    /// キーを押さえる。`fingerprint` は要求の中身のハッシュで、同じキーで中身の違う要求は
    /// `Conflict` にする。キーの形式（長さや文字）は呼び出し側で検証しておく。
    pub async fn begin(
        &self,
        tenant: &TenantId,
        key: &str,
        fingerprint: &str,
        now: u64,
    ) -> Result<Claim, RepoError> {
        let expires_at = now + self.ttl_ms;
        let item = ItemBuilder::new(&Key::idempotency(tenant, key))
            .s("state", "in_progress")
            .s("fingerprint", fingerprint)
            .n("expires_at", expires_at)
            // TTL の属性は秒。
            .n("ttl", expires_at.div_ceil(1000))
            .build();
        let condition = Condition::new("attribute_not_exists(pk) OR #expires_at <= :now")
            .name("#expires_at", "expires_at")
            .value(":now", AttributeValue::N(now.to_string()));
        let mut existing = None;
        let result = self
            .table
            .put_if(item, condition, |old| {
                existing = old;
                RepoError::conflict(ENTITY, key, "already claimed")
            })
            .await;
        match result {
            Ok(()) => return Ok(Claim::Acquired),
            Err(RepoError::Conflict { .. }) => {}
            Err(e) => return Err(e),
        }
        // 条件が偽だったのに前のアイテムがないのは、その間に消えたとき。実行中として扱う。
        let Some(old) = existing else {
            return Ok(Claim::InProgress);
        };
        let r = ItemReader::new(&old);
        let stored = r
            .string("fingerprint")
            .map_err(RepoError::corrupt(ENTITY))?;
        if stored != fingerprint {
            let reason = "the key was used for a different request";
            return Err(RepoError::conflict(ENTITY, key, reason));
        }
        let response = r.opt_json("response").map_err(RepoError::corrupt(ENTITY))?;
        Ok(response.map_or(Claim::InProgress, Claim::Completed))
    }

    /// 実行が終わったので応答を残す。
    pub async fn complete(
        &self,
        tenant: &TenantId,
        key: &str,
        response: &StoredResponse,
    ) -> Result<(), RepoError> {
        let response = serde_json::to_value(response).expect("response serializes");
        self.table
            .update_if(
                &Key::idempotency(tenant, key),
                "SET #state = :completed, #response = :response",
                in_progress()
                    .name("#response", "response")
                    .value(":completed", AttributeValue::S("completed".into()))
                    .value(":response", from_json(&response)),
                |_| RepoError::conflict(ENTITY, key, "the key is not in progress"),
            )
            .await
            .map(drop)
    }

    /// 実行に失敗したのでキーを手放し、送り直しを受け付けられるようにする。
    pub async fn release(&self, tenant: &TenantId, key: &str) -> Result<(), RepoError> {
        self.table
            .delete_if(&Key::idempotency(tenant, key), in_progress(), |_| {
                RepoError::conflict(ENTITY, key, "the key is not in progress")
            })
            .await
    }
}

fn in_progress() -> Condition {
    Condition::new("#state = :in_progress")
        .name("#state", "state")
        .value(":in_progress", AttributeValue::S("in_progress".into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::attr::Item;
    use crate::table::testing::*;
    use aws_sdk_dynamodb::Client;
    use aws_sdk_dynamodb::operation::put_item::{PutItemError, PutItemOutput};
    use aws_sdk_dynamodb::operation::update_item::UpdateItemOutput;
    use aws_smithy_mocks::{mock, mock_client};

    fn tenant() -> TenantId {
        TenantId::new("t_acme").unwrap()
    }

    fn existing(fingerprint: &str, response: Option<StoredResponse>) -> PutItemError {
        let mut item: Item = Key::idempotency(&tenant(), "req-1").to_item();
        item.insert("fingerprint".into(), attr_s(fingerprint));
        if let Some(r) = response {
            item.insert(
                "response".into(),
                from_json(&serde_json::to_value(r).unwrap()),
            );
        }
        PutItemError::ConditionalCheckFailedException(ccf(Some(item)))
    }

    async fn begin(rule: &aws_smithy_mocks::Rule, fingerprint: &str) -> Result<Claim, RepoError> {
        let store = IdempotencyStore::new(table(mock_client!(aws_sdk_dynamodb, [rule])), 60_000);
        store.begin(&tenant(), "req-1", fingerprint, 1_000).await
    }

    #[tokio::test]
    async fn begin_claims_new_key_with_ttl() {
        let rule = mock!(Client::put_item)
            .match_requests(|r| {
                let item = r.item().unwrap();
                s(item, "pk") == Some("IDEMPOTENCY#t_acme#req-1")
                    && s(item, "state") == Some("in_progress")
                    && item["expires_at"] == attr_n(61_000)
                    && item["ttl"] == attr_n(61)
                    && r.expression_attribute_values().unwrap()[":now"] == attr_n(1_000)
            })
            .then_output(|| PutItemOutput::builder().build());
        assert_eq!(begin(&rule, "h1").await.unwrap(), Claim::Acquired);
    }

    #[tokio::test]
    async fn begin_returns_stored_response_or_in_progress() {
        let response = StoredResponse {
            status: 201,
            body: "{}".into(),
        };
        let done =
            mock!(Client::put_item).then_error(move || existing("h1", Some(response.clone())));
        assert!(
            matches!(begin(&done, "h1").await.unwrap(), Claim::Completed(r) if r.status == 201)
        );
        let running = mock!(Client::put_item).then_error(|| existing("h1", None));
        assert_eq!(begin(&running, "h1").await.unwrap(), Claim::InProgress);
        // 同じキーで中身の違う要求。
        let other = mock!(Client::put_item).then_error(|| existing("h1", None));
        let err = begin(&other, "h2").await.unwrap_err();
        assert!(
            err.to_string()
                .ends_with("the key was used for a different request")
        );
    }

    #[tokio::test]
    async fn complete_stores_response_if_in_progress() {
        let rule = mock!(Client::update_item)
            .match_requests(|r| {
                let values = r.expression_attribute_values().unwrap();
                r.condition_expression() == Some("#state = :in_progress")
                    && values[":response"].as_m().unwrap()["status"] == attr_n(201)
            })
            .then_output(|| UpdateItemOutput::builder().build());
        let store = IdempotencyStore::new(table(mock_client!(aws_sdk_dynamodb, [&rule])), 60_000);
        let response = StoredResponse {
            status: 201,
            body: "{}".into(),
        };
        store.complete(&tenant(), "req-1", &response).await.unwrap();
        assert_eq!(rule.num_calls(), 1);
    }
}
