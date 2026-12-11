//! `relay-dynamo` のリポジトリにない、管理用の API だけが使う読み書き。
//!
//! 購読の更新（楽観的ロックつきの置き換え）と、上限の判定に使う API キーの数え上げ。
//! キーの形とアイテムの変換は `relay-dynamo` のもの（`keys`、[`ToItem`]）をそのまま使う。

use aws_sdk_dynamodb::Client;
use aws_sdk_dynamodb::error::{DisplayErrorContext, ProvideErrorMetadata, SdkError};
use aws_sdk_dynamodb::operation::put_item::PutItemError;
use aws_sdk_dynamodb::types::{AttributeValue, ReturnValuesOnConditionCheckFailure, Select};
use relay_dynamo::keys;
use relay_dynamo::{RepoError, ToItem};
use relay_model::{Subscription, TenantId};

const THROTTLING_CODES: [&str; 3] = [
    "ProvisionedThroughputExceededException",
    "ThrottlingException",
    "RequestLimitExceeded",
];

fn sdk_error<E, R>(err: SdkError<E, R>) -> RepoError
where
    E: ProvideErrorMetadata + std::error::Error + Send + Sync + 'static,
    R: std::fmt::Debug,
{
    let unavailable = matches!(err, SdkError::TimeoutError(_) | SdkError::DispatchFailure(_))
        || err.code().is_some_and(|c| THROTTLING_CODES.contains(&c));
    let message = DisplayErrorContext(&err).to_string();
    if unavailable {
        RepoError::Unavailable(message)
    } else {
        RepoError::Sdk(message)
    }
}

#[derive(Debug, Clone)]
pub struct AdminStore {
    client: Client,
    table: String,
}

impl AdminStore {
    pub fn new(client: Client, table: impl Into<String>) -> Self {
        Self {
            client,
            table: table.into(),
        }
    }

    /// 購読を `after` に置き換える。読んだときから `updated_at` が変わっていれば `Conflict`、
    /// 消えていれば `NotFound`。
    pub async fn replace_subscription(
        &self,
        before: &Subscription,
        after: &Subscription,
    ) -> Result<(), RepoError> {
        debug_assert_eq!(before.id, after.id);
        let result = self
            .client
            .put_item()
            .table_name(&self.table)
            .set_item(Some(after.to_item()))
            .condition_expression("attribute_exists(pk) AND #updated_at = :expected")
            .expression_attribute_names("#updated_at", "updated_at")
            .expression_attribute_values(
                ":expected",
                AttributeValue::N(before.updated_at.to_string()),
            )
            .return_values_on_condition_check_failure(ReturnValuesOnConditionCheckFailure::AllOld)
            .send()
            .await;
        match result {
            Ok(_) => Ok(()),
            Err(err) => match err.as_service_error() {
                Some(PutItemError::ConditionalCheckFailedException(e)) => Err(match e.item() {
                    None => RepoError::not_found("subscription", &before.id),
                    Some(_) => RepoError::conflict(
                        "subscription",
                        &before.id,
                        "the subscription was changed after it was read",
                    ),
                }),
                _ => Err(sdk_error(err)),
            },
        }
    }

    /// 失効していない API キーの数。期限切れのものも数える（上限は発行した数で決める）。
    pub async fn count_active_api_keys(&self, tenant: &TenantId) -> Result<u64, RepoError> {
        let mut total = 0u64;
        let mut start = None;
        loop {
            let out = self
                .client
                .query()
                .table_name(&self.table)
                .key_condition_expression("#pk = :pk AND begins_with(#sk, :prefix)")
                .filter_expression("attribute_not_exists(revoked_at)")
                .expression_attribute_names("#pk", keys::PK)
                .expression_attribute_names("#sk", keys::SK)
                .expression_attribute_values(":pk", AttributeValue::S(keys::tenant_partition(tenant)))
                .expression_attribute_values(":prefix", AttributeValue::S(keys::API_KEY_PREFIX.into()))
                .select(Select::Count)
                .set_exclusive_start_key(start)
                .send()
                .await
                .map_err(sdk_error)?;
            total += out.count() as u64;
            match out.last_evaluated_key() {
                Some(key) => start = Some(key.clone()),
                None => return Ok(total),
            }
        }
    }
}
