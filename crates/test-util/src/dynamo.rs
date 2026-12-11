//! DynamoDB のモック。`aws-smithy-mocks` のルールと、それを使うクライアントを作る。
//!
//! ルールは条件をつけずに作るので、リクエストを確かめたいときは `mock!` で
//! `match_requests` をつけて自分で作るか、[`put_item_recorder`] で受けたアイテムを取り出す。

use std::collections::HashMap;

use aws_sdk_dynamodb::Client;
use aws_sdk_dynamodb::operation::get_item::{GetItemError, GetItemOutput};
use aws_sdk_dynamodb::operation::put_item::{PutItemError, PutItemOutput};
use aws_sdk_dynamodb::operation::query::{QueryError, QueryOutput};
use aws_sdk_dynamodb::operation::update_item::{UpdateItemError, UpdateItemOutput};
use aws_sdk_dynamodb::types::AttributeValue;
use aws_sdk_dynamodb::types::error::{
    ConditionalCheckFailedException, ProvisionedThroughputExceededException,
};
use aws_smithy_mocks::{Rule, RuleMode, mock, mock_client};

use crate::recorded::Recorded;

pub type Item = HashMap<String, AttributeValue>;

/// ルールを順に関係なく当てはめるクライアント。
pub fn client(rules: &[&Rule]) -> Client {
    mock_client!(aws_sdk_dynamodb, RuleMode::MatchAny, rules)
}

/// 属性を並べてアイテムを作る。
pub fn item<const N: usize>(attrs: [(&str, AttributeValue); N]) -> Item {
    attrs.into_iter().map(|(k, v)| (k.to_string(), v)).collect()
}

/// 文字列の属性。
pub fn str_attr(v: &str) -> AttributeValue {
    AttributeValue::S(v.into())
}

/// 数値の属性。
pub fn num_attr(v: impl ToString) -> AttributeValue {
    AttributeValue::N(v.to_string())
}

/// どの操作のルールか。エラーのルールを作るときに選ぶ。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    GetItem,
    PutItem,
    Query,
    UpdateItem,
}

fn conditional_failed() -> ConditionalCheckFailedException {
    ConditionalCheckFailedException::builder()
        .message("The conditional request failed")
        .build()
}

fn throughput_exceeded() -> ProvisionedThroughputExceededException {
    ProvisionedThroughputExceededException::builder()
        .message("Rate of requests exceeds the allowed throughput")
        .meta(
            aws_sdk_dynamodb::error::ErrorMetadata::builder()
                .code("ProvisionedThroughputExceededException")
                .message("Rate of requests exceeds the allowed throughput")
                .build(),
        )
        .build()
}

/// GetItem でアイテムを返す。`None` なら見つからない。
pub fn get_item(item: Option<Item>) -> Rule {
    mock!(Client::get_item)
        .then_output(move || GetItemOutput::builder().set_item(item.clone()).build())
}

/// PutItem が成功する。
pub fn put_item_ok() -> Rule {
    mock!(Client::put_item).then_output(|| PutItemOutput::builder().build())
}

/// Query で 1 ページ分を返す。`last_key` があれば続きのページがあることになる。
pub fn query_page(items: Vec<Item>, last_key: Option<Item>) -> Rule {
    mock!(Client::query).then_output(move || {
        QueryOutput::builder()
            .set_items(Some(items.clone()))
            .count(items.len() as i32)
            .set_last_evaluated_key(last_key.clone())
            .build()
    })
}

/// UpdateItem が成功し、`attributes`（`ReturnValues` で頼んだ値）を返す。
pub fn update_item_ok(attributes: Option<Item>) -> Rule {
    mock!(Client::update_item).then_output(move || {
        UpdateItemOutput::builder()
            .set_attributes(attributes.clone())
            .build()
    })
}

/// 条件つき書き込みの失敗（`ConditionalCheckFailedException`）。
///
/// # Panics
///
/// 条件つき書き込みのない `GetItem` と `Query` では panic する。
pub fn conditional_check_failed(op: Op) -> Rule {
    match op {
        Op::PutItem => mock!(Client::put_item)
            .then_error(|| PutItemError::ConditionalCheckFailedException(conditional_failed())),
        Op::UpdateItem => mock!(Client::update_item)
            .then_error(|| UpdateItemError::ConditionalCheckFailedException(conditional_failed())),
        Op::GetItem | Op::Query => panic!("{op:?} has no conditional writes"),
    }
}

/// スロットリング（`ProvisionedThroughputExceededException`）。
pub fn throttled(op: Op) -> Rule {
    match op {
        Op::GetItem => mock!(Client::get_item).then_error(|| {
            GetItemError::ProvisionedThroughputExceededException(throughput_exceeded())
        }),
        Op::PutItem => mock!(Client::put_item).then_error(|| {
            PutItemError::ProvisionedThroughputExceededException(throughput_exceeded())
        }),
        Op::Query => mock!(Client::query).then_error(|| {
            QueryError::ProvisionedThroughputExceededException(throughput_exceeded())
        }),
        Op::UpdateItem => mock!(Client::update_item).then_error(|| {
            UpdateItemError::ProvisionedThroughputExceededException(throughput_exceeded())
        }),
    }
}

/// PutItem で受けたリクエストのうち、テストで確かめることが多いもの。
#[derive(Debug, Clone, PartialEq)]
pub struct PutRequest {
    pub table: String,
    pub item: Item,
    pub condition: Option<String>,
}

/// 成功する PutItem と、受けたリクエストの記録。
pub fn put_item_recorder() -> (Rule, Recorded<PutRequest>) {
    let recorded = Recorded::default();
    let sink = recorded.clone();
    let rule = mock!(Client::put_item).then_compute_output(move |req| {
        sink.push(PutRequest {
            table: req.table_name().unwrap_or_default().to_string(),
            item: req.item().cloned().unwrap_or_default(),
            condition: req.condition_expression().map(str::to_string),
        });
        PutItemOutput::builder().build()
    });
    (rule, recorded)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn success_rules() {
        let found = item([("pk", str_attr("t#1")), ("version", num_attr(3))]);
        let (hit, miss) = (get_item(Some(found.clone())), get_item(None));
        let c = client(&[&hit]);
        let out = c.get_item().table_name("t").send().await.unwrap();
        assert_eq!(out.item(), Some(&found));
        let c = client(&[&miss]);
        let out = c.get_item().table_name("t").send().await.unwrap();
        assert!(out.item().is_none());

        let last = item([("sk", str_attr("2"))]);
        let query = query_page(vec![found.clone(), found], Some(last.clone()));
        let c = client(&[&query]);
        let out = c.query().table_name("t").send().await.unwrap();
        assert_eq!((out.items().len(), out.count()), (2, 2));
        assert_eq!(out.last_evaluated_key(), Some(&last));

        let attrs = item([("count", num_attr(4))]);
        let update = update_item_ok(Some(attrs.clone()));
        let c = client(&[&update]);
        let out = c.update_item().table_name("t").send().await.unwrap();
        assert_eq!(out.attributes(), Some(&attrs));
    }
    #[tokio::test]
    async fn conditional_failures_are_modeled_errors() {
        let put = conditional_check_failed(Op::PutItem);
        let update = conditional_check_failed(Op::UpdateItem);
        let c = client(&[&put, &update]);
        let err = c.put_item().table_name("t").send().await.unwrap_err();
        assert!(
            err.into_service_error()
                .is_conditional_check_failed_exception()
        );
        let err = c.update_item().table_name("t").send().await.unwrap_err();
        assert!(
            err.into_service_error()
                .is_conditional_check_failed_exception()
        );
    }

    #[tokio::test]
    async fn throttled_rules_for_each_operation() {
        let rules = [Op::GetItem, Op::PutItem, Op::Query, Op::UpdateItem].map(throttled);
        let c = client(&rules.iter().collect::<Vec<_>>());
        assert!(c.get_item().table_name("t").send().await.is_err());
        assert!(c.query().table_name("t").send().await.is_err());
        assert!(c.update_item().table_name("t").send().await.is_err());
        let err = c.put_item().table_name("t").send().await.unwrap_err();
        assert!(
            err.into_service_error()
                .is_provisioned_throughput_exceeded_exception()
        );
    }

    #[tokio::test]
    async fn recorder_keeps_put_requests() {
        let (rule, recorded) = put_item_recorder();
        let attrs = item([("id", str_attr("n_1")), ("sent_at", num_attr(5))]);
        let req = client(&[&rule])
            .put_item()
            .table_name("notices")
            .set_item(Some(attrs))
            .condition_expression("attribute_not_exists(pk)");
        req.send().await.unwrap();
        let put = recorded.only();
        assert_eq!(put.table, "notices");
        assert_eq!(put.item["sent_at"], num_attr(5));
        assert_eq!(put.condition.as_deref(), Some("attribute_not_exists(pk)"));
    }
}
