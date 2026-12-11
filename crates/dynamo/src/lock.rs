//! 条件つき書き込みと期限による、簡単な分散ロック。
//!
//! 定期実行の処理（期限切れの配信の掃除など）を、複数のインスタンスのうち 1 つだけで動かすのに使う。
//! 持ち主が落ちてもロックが残り続けないよう、期限を過ぎたロックはほかの持ち主が取れる。
//! 期限の判定は各インスタンスの時計に頼るので、期限は処理の時間より十分に長くする。

use aws_sdk_dynamodb::types::AttributeValue;

use crate::attr::{ItemBuilder, ItemReader};
use crate::error::RepoError;
use crate::keys::Key;
use crate::table::{Condition, Table};

const ENTITY: &str = "lock";

/// 取ったロック。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lease {
    pub name: String,
    pub owner: String,
    pub expires_at: u64,
}

#[derive(Debug, Clone)]
pub struct LockManager {
    table: Table,
    owner: String,
}

impl LockManager {
    /// `owner` はこのインスタンスを表す一意な名前。
    pub fn new(table: Table, owner: impl Into<String>) -> Self {
        Self {
            table,
            owner: owner.into(),
        }
    }

    /// ロックを取る。自分が持っているロックなら期限を延ばす。ほかが持っていれば `Conflict`。
    pub async fn acquire(&self, name: &str, ttl_ms: u64, now: u64) -> Result<Lease, RepoError> {
        let lease = Lease {
            name: name.to_string(),
            owner: self.owner.clone(),
            expires_at: now + ttl_ms,
        };
        let item = ItemBuilder::new(&Key::lock(name))
            .s("owner", &lease.owner)
            .n("expires_at", lease.expires_at)
            .n("ttl", lease.expires_at.div_ceil(1000))
            .build();
        let condition =
            Condition::new("attribute_not_exists(pk) OR #expires_at <= :now OR #owner = :owner")
                .name("#expires_at", "expires_at")
                .name("#owner", "owner")
                .value(":now", AttributeValue::N(now.to_string()))
                .value(":owner", AttributeValue::S(self.owner.clone()));
        self.table
            .put_if(item, condition, |old| {
                let held = old.as_ref().map(ItemReader::new).map(|r| {
                    let owner = r.string("owner").unwrap_or("?");
                    let until = r.number::<u64>("expires_at").unwrap_or_default();
                    format!("held by {owner} until {until}")
                });
                RepoError::conflict(ENTITY, name, held.unwrap_or_else(|| "held".into()))
            })
            .await?;
        tracing::debug!(lock = name, owner = %self.owner, expires_at = lease.expires_at, "acquired lock");
        Ok(lease)
    }

    /// ロックを手放す。期限が切れてほかに取られていれば `Conflict`（そのロックの下でした処理は
    /// ほかと重なったかもしれない）。
    pub async fn release(&self, lease: &Lease) -> Result<(), RepoError> {
        self.table
            .delete_if(
                &Key::lock(&lease.name),
                Condition::new("#owner = :owner")
                    .name("#owner", "owner")
                    .value(":owner", AttributeValue::S(lease.owner.clone())),
                |_| RepoError::conflict(ENTITY, &lease.name, "the lease was lost"),
            )
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::table::testing::*;
    use aws_sdk_dynamodb::Client;
    use aws_sdk_dynamodb::operation::delete_item::DeleteItemOutput;
    use aws_sdk_dynamodb::operation::put_item::{PutItemError, PutItemOutput};
    use aws_smithy_mocks::{mock, mock_client};

    #[tokio::test]
    async fn acquire_and_release() {
        let put = mock!(Client::put_item)
            .match_requests(|r| {
                let values = r.expression_attribute_values().unwrap();
                s(r.item().unwrap(), "pk") == Some("LOCK#sweeper")
                    && r.item().unwrap()["expires_at"] == attr_n(31_000)
                    && values[":now"] == attr_n(1_000)
                    && values[":owner"] == attr_s("worker-a")
            })
            .then_output(|| PutItemOutput::builder().build());
        let delete = mock!(Client::delete_item)
            .match_requests(|r| r.condition_expression() == Some("#owner = :owner"))
            .then_output(|| DeleteItemOutput::builder().build());
        let locks = LockManager::new(
            table(mock_client!(aws_sdk_dynamodb, [&put, &delete])),
            "worker-a",
        );
        let lease = locks.acquire("sweeper", 30_000, 1_000).await.unwrap();
        assert_eq!(lease.expires_at, 31_000);
        locks.release(&lease).await.unwrap();
    }

    #[tokio::test]
    async fn held_lock_names_holder() {
        let rule = mock!(Client::put_item).then_error(|| {
            let mut item = Key::lock("sweeper").to_item();
            item.insert("owner".into(), attr_s("worker-b"));
            item.insert("expires_at".into(), attr_n(9_000));
            PutItemError::ConditionalCheckFailedException(ccf(Some(item)))
        });
        let locks = LockManager::new(table(mock_client!(aws_sdk_dynamodb, [&rule])), "worker-a");
        let err = locks.acquire("sweeper", 30_000, 1_000).await.unwrap_err();
        assert_eq!(
            err.to_string(),
            "lock sweeper was not written: held by worker-b until 9000"
        );
    }
}
