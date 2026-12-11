//! チャンネル: 一覧、作成、取得、更新、アーカイブと、作成の冪等性。

use aws_sdk_dynamodb::Client;
use aws_sdk_dynamodb::operation::get_item::GetItemOutput;
use aws_sdk_dynamodb::operation::query::QueryOutput;
use aws_sdk_dynamodb::operation::transact_write_items::{
    TransactWriteItemsError, TransactWriteItemsOutput,
};
use aws_sdk_dynamodb::types::error::TransactionCanceledException;
use aws_sdk_dynamodb::types::CancellationReason;
use aws_smithy_mocks::{Rule, mock};
use crate::common::*;
use lambda_http::http::{Method, StatusCode};
use relay_dynamo::ToItem;
use relay_model::{Channel, Plan, Scope};
use relay_test_util::fixture;
use serde_json::json;

fn channels_page(channels: &[Channel], last: Option<&Channel>) -> QueryOutput {
    let last = last.map(|c| {
        let item = c.to_item();
        [("pk", item["pk"].clone()), ("sk", item["sk"].clone())]
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect()
    });
    QueryOutput::builder()
        .set_items(Some(channels.iter().map(ToItem::to_item).collect()))
        .set_last_evaluated_key(last)
        .build()
}

/// 数え上げ（件数の上限で読む）に、`channels` を返す。
fn count_query(channels: Vec<Channel>) -> Rule {
    mock!(Client::query)
        .match_requests(|r| r.limit() == Some(200))
        .then_output(move || channels_page(&channels, None))
}

fn get_channel(channel: Option<&Channel>) -> Rule {
    let item = channel.map(ToItem::to_item);
    mock!(Client::get_item).then_output(move || GetItemOutput::builder().set_item(item.clone()).build())
}

fn canceled_at(index: usize) -> TransactWriteItemsError {
    let reasons = (0..3)
        .map(|i| {
            let code = if i == index { "ConditionalCheckFailed" } else { "None" };
            CancellationReason::builder().code(code).build()
        })
        .collect();
    TransactWriteItemsError::TransactionCanceledException(
        TransactionCanceledException::builder()
            .set_cancellation_reasons(Some(reasons))
            .build(),
    )
}

fn create_body(name: &str) -> serde_json::Value {
    json!({"name": name, "description": "運用の通知", "settings": {"retention_days": 7}})
}

#[tokio::test]
async fn list_pages_through_channels() {
    let (a, b, c) = (fixture::channel(), fixture::channel(), fixture::channel());
    let (first, last) = (vec![a.clone(), b.clone()], b.clone());
    let page1 = mock!(Client::query)
        .match_requests(|r| r.limit() == Some(2) && r.exclusive_start_key().is_none())
        .then_output(move || channels_page(&first, Some(&last)));
    let second = vec![c.clone()];
    let page2 = mock!(Client::query)
        .match_requests(|r| {
            r.exclusive_start_key()
                .and_then(|k| k.get("sk"))
                .is_some_and(|v| v.as_s().unwrap().starts_with("CHANNEL#"))
        })
        .then_output(move || channels_page(&second, None));
    let h = harness(&[&page1, &page2]);
    let token = h.key(&[Scope::ChannelsRead]);

    let resp = h.send(req(Method::GET, "/v1/channels?limit=2", &token)).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = body_json(&resp);
    assert_eq!(body["items"][0]["id"], a.id.as_str());
    assert_eq!(body["items"].as_array().unwrap().len(), 2);
    let cursor = body["next_cursor"].as_str().unwrap();

    let uri = format!("/v1/channels?limit=2&cursor={cursor}");
    let body = body_json(&h.send(req(Method::GET, &uri, &token)).await);
    assert_eq!(body["items"][0]["id"], c.id.as_str());
    assert!(body["next_cursor"].is_null());
}

#[tokio::test]
async fn list_rejects_bad_paging() {
    let h = harness(&[]);
    let token = h.admin_key();
    let resp = h.send(req(Method::GET, "/v1/channels?limit=1000", &token)).await;
    assert_error(&resp, StatusCode::BAD_REQUEST, "bad_query");
    assert_eq!(body_json(&resp)["fields"][0]["field"], "limit");
    let resp = h.send(req(Method::GET, "/v1/channels?cursor=!!", &token)).await;
    assert_error(&resp, StatusCode::BAD_REQUEST, "bad_query");
    let resp = h.send(req(Method::GET, "/v1/channels?sort=name", &token)).await;
    assert_error(&resp, StatusCode::BAD_REQUEST, "bad_query");
}

#[tokio::test]
async fn create_writes_channel_name_and_audit_together() {
    let count = count_query(vec![]);
    let write = mock!(Client::transact_write_items)
        .match_requests(|r| {
            let puts = transact_puts(r);
            puts.len() == 3
                && s(&puts[0], "name").as_deref() == Some("deploys")
                && s(&puts[1], "sk").as_deref() == Some("CHANNELNAME#deploys")
                && s(&puts[2], "pk").as_deref() == Some("AUDIT#t_main")
                && s(&puts[2], "action").as_deref() == Some("channel.created")
        })
        .then_output(|| TransactWriteItemsOutput::builder().build());
    let h = harness(&[&count, &write]);
    let token = h.key(&[Scope::ChannelsWrite]);
    let resp = h
        .send(req(Method::POST, "/v1/channels", &token).json(&create_body("deploys")))
        .await;
    let body = body_json(&resp);
    assert_eq!(resp.status(), StatusCode::CREATED, "{body}");
    assert_eq!(body["name"], "deploys");
    assert_eq!(body["tenant_id"], TENANT);
    assert_eq!(body["settings"]["retention_days"], 7);
    assert!(body["id"].as_str().unwrap().starts_with("c_"));
    assert!(body["created_by"].as_str().unwrap().starts_with("u_test-"));
    assert_eq!(write.num_calls(), 1);
}

#[tokio::test]
async fn create_validation_errors_list_each_field() {
    let h = harness(&[]);
    let token = h.admin_key();
    let body = json!({"name": "Bad Name", "kind": "system", "settings": {"retention_days": 0}});
    let resp = h.send(req(Method::POST, "/v1/channels", &token).json(&body)).await;
    assert_error(&resp, StatusCode::UNPROCESSABLE_ENTITY, "validation_failed");
    let fields: Vec<_> = body_json(&resp)["fields"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["field"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(fields, ["name", "kind", "settings.retention_days"]);

    let resp = h.send(req(Method::POST, "/v1/channels", &token).text("{")).await;
    assert_error(&resp, StatusCode::BAD_REQUEST, "bad_json");
}

#[tokio::test]
async fn create_with_taken_name_is_409() {
    let count = count_query(vec![]);
    let write = mock!(Client::transact_write_items).then_error(|| canceled_at(1));
    let h = harness(&[&count, &write]);
    let token = h.admin_key();
    let resp = h
        .send(req(Method::POST, "/v1/channels", &token).json(&create_body("ops")))
        .await;
    assert_error(&resp, StatusCode::CONFLICT, "already_exists");
    assert!(body_json(&resp)["detail"].as_str().unwrap().contains("channel name ops"));
}

#[tokio::test]
async fn create_beyond_plan_quota_is_403() {
    let mut archived = fixture::channel();
    archived.archived_at = Some(FIXED_NOW);
    let mut existing: Vec<_> = (0..5).map(|_| fixture::channel()).collect();
    let count = count_query(existing.clone());
    let write = transact_ok();
    let h = harness_with_plan(Plan::Free, &[&count, &write]);
    let token = h.admin_key();
    let resp = h
        .send(req(Method::POST, "/v1/channels", &token).json(&create_body("six")))
        .await;
    assert_error(&resp, StatusCode::FORBIDDEN, "quota_exceeded");
    assert_eq!(write.num_calls(), 0);

    // アーカイブしたチャンネルは数えない。
    existing[0] = archived;
    let count = count_query(existing);
    let h = harness_with_plan(Plan::Free, &[&count, &write]);
    let token = h.admin_key();
    let resp = h
        .send(req(Method::POST, "/v1/channels", &token).json(&create_body("six")))
        .await;
    assert_eq!(resp.status(), StatusCode::CREATED);
}

#[tokio::test]
async fn idempotent_create_replays_the_first_response() {
    let fake = IdempotencyFake::default();
    let [put, update, delete] = fake.rules();
    let count = count_query(vec![]);
    let write = transact_ok();
    let h = harness(&[&put, &update, &delete, &count, &write]);
    let token = h.admin_key();
    let request = || {
        req(Method::POST, "/v1/channels", &token)
            .header("idempotency-key", "create-deploys-1")
            .json(&create_body("deploys"))
    };
    let first = h.send(request()).await;
    assert_eq!(first.status(), StatusCode::CREATED);
    let stored = fake.stored().unwrap();
    assert_eq!(s(&stored, "pk").unwrap(), "IDEMPOTENCY#t_main#create-deploys-1");
    assert_eq!(s(&stored, "state").unwrap(), "completed");

    let second = h.send(request()).await;
    assert_eq!(second.status(), StatusCode::CREATED);
    assert_eq!(second.headers()["idempotent-replayed"], "true");
    assert_eq!(body_json(&second), body_json(&first));
    assert_eq!(write.num_calls(), 1);

    let different = req(Method::POST, "/v1/channels", &token)
        .header("idempotency-key", "create-deploys-1")
        .json(&create_body("other"));
    let resp = h.send(different).await;
    assert_error(&resp, StatusCode::UNPROCESSABLE_ENTITY, "idempotency_key_reused");
    assert_eq!(write.num_calls(), 1);
}

#[tokio::test]
async fn failed_create_releases_the_idempotency_key() {
    let fake = IdempotencyFake::default();
    let [put, update, delete] = fake.rules();
    let count = count_query(vec![]);
    let taken = mock!(Client::transact_write_items)
        .match_requests(|r| s(&transact_puts(r)[0], "name").as_deref() == Some("ops"))
        .then_error(|| canceled_at(1));
    let write = transact_ok();
    let h = harness(&[&put, &update, &delete, &count, &taken, &write]);
    let token = h.admin_key();
    let send = |name: &str| {
        h.send(
            req(Method::POST, "/v1/channels", &token)
                .header("idempotency-key", "k-1")
                .json(&create_body(name)),
        )
    };
    assert_eq!(send("ops").await.status(), StatusCode::CONFLICT);
    assert!(fake.stored().is_none());
    assert_eq!(delete.num_calls(), 1);
    // 直した要求は、同じキーで受け付ける。
    assert_eq!(send("ops-2").await.status(), StatusCode::CREATED);
}

#[tokio::test]
async fn malformed_idempotency_key_is_400() {
    let h = harness(&[]);
    let token = h.admin_key();
    let resp = h
        .send(
            req(Method::POST, "/v1/channels", &token)
                .header("idempotency-key", "a b")
                .json(&create_body("x")),
        )
        .await;
    assert_error(&resp, StatusCode::BAD_REQUEST, "bad_idempotency_key");
}

#[tokio::test]
async fn get_returns_the_channel_or_404() {
    let c = fixture::channel();
    let found = get_channel(Some(&c));
    let h = harness(&[&found]);
    let token = h.key(&[Scope::ChannelsRead]);
    let resp = h.send(req(Method::GET, &format!("/v1/channels/{}", c.id), &token)).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(body_json(&resp)["name"], c.name.as_str());

    let missing = get_channel(None);
    let h = harness(&[&missing]);
    let token = h.admin_key();
    let resp = h.send(req(Method::GET, "/v1/channels/c_gone", &token)).await;
    assert_error(&resp, StatusCode::NOT_FOUND, "not_found");
    // ID の形でないものは、読まずに 404。
    let resp = h.send(req(Method::GET, "/v1/channels/ops", &token)).await;
    assert_error(&resp, StatusCode::NOT_FOUND, "not_found");
    assert_eq!(missing.num_calls(), 1);
}

#[tokio::test]
async fn update_records_the_diff() {
    let c = fixture::channel();
    let found = get_channel(Some(&c));
    let write = mock!(Client::transact_write_items)
        .match_requests(|r| {
            let puts = transact_puts(r);
            let diff = puts[1].get("diff").and_then(|d| d.as_m().ok());
            puts.len() == 2
                && s(&puts[0], "description").as_deref() == Some("夜間の通知")
                && s(&puts[1], "action").as_deref() == Some("channel.updated")
                && diff.is_some_and(|d| d.contains_key("description"))
        })
        .then_output(|| TransactWriteItemsOutput::builder().build());
    let h = harness(&[&found, &write]);
    let token = h.key(&[Scope::ChannelsWrite]);
    let uri = format!("/v1/channels/{}", c.id);
    let resp = h
        .send(req(Method::PATCH, &uri, &token).json(&json!({"description": "夜間の通知"})))
        .await;
    assert_eq!(resp.status(), StatusCode::OK, "{}", body_json(&resp));
    assert_eq!(body_json(&resp)["updated_at"], FIXED_NOW);
    assert_eq!(write.num_calls(), 1);

    // 変わらなければ書かない。
    let resp = h
        .send(req(Method::PATCH, &uri, &token).json(&json!({"name": c.name.as_str()})))
        .await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(write.num_calls(), 1);

    let resp = h.send(req(Method::PATCH, &uri, &token).json(&json!({}))).await;
    assert_error(&resp, StatusCode::UNPROCESSABLE_ENTITY, "validation_failed");
}

#[tokio::test]
async fn update_after_concurrent_change_is_409() {
    let c = fixture::channel();
    let found = get_channel(Some(&c));
    let stale_item = c.to_item();
    let write = mock!(Client::transact_write_items).then_error(move || {
        let reasons = vec![
            CancellationReason::builder()
                .code("ConditionalCheckFailed")
                .set_item(Some(stale_item.clone()))
                .build(),
            CancellationReason::builder().code("None").build(),
        ];
        TransactWriteItemsError::TransactionCanceledException(
            TransactionCanceledException::builder()
                .set_cancellation_reasons(Some(reasons))
                .build(),
        )
    });
    let h = harness(&[&found, &write]);
    let token = h.admin_key();
    let resp = h
        .send(
            req(Method::PATCH, &format!("/v1/channels/{}", c.id), &token)
                .json(&json!({"description": "x"})),
        )
        .await;
    assert_error(&resp, StatusCode::CONFLICT, "conflict");
}

#[tokio::test]
async fn archive_once() {
    let c = fixture::channel();
    let found = get_channel(Some(&c));
    let write = transact_ok();
    let h = harness(&[&found, &write]);
    let token = h.key(&[Scope::ChannelsWrite]);
    let uri = format!("/v1/channels/{}/archive", c.id);
    let resp = h.send(req(Method::POST, &uri, &token)).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(body_json(&resp)["archived_at"], FIXED_NOW);

    let mut archived = c.clone();
    archived.archive(FIXED_NOW - 1).unwrap();
    let found = get_channel(Some(&archived));
    let h = harness(&[&found, &write]);
    let token = h.admin_key();
    let resp = h.send(req(Method::POST, &uri, &token)).await;
    assert_error(&resp, StatusCode::CONFLICT, "invalid_transition");
    let resp = h.send(req(Method::PATCH, &format!("/v1/channels/{}", c.id), &token).json(&json!({"description": "x"}))).await;
    assert_error(&resp, StatusCode::CONFLICT, "not_allowed");
    assert_eq!(write.num_calls(), 1);
}

#[tokio::test]
async fn read_only_key_cannot_archive() {
    let c = fixture::channel();
    let found = get_channel(Some(&c));
    let write = transact_ok();
    let h = harness(&[&found, &write]);
    let token = h.key(&[Scope::ChannelsRead]);
    let resp = h
        .send(req(Method::POST, &format!("/v1/channels/{}/archive", c.id), &token))
        .await;
    assert_error(&resp, StatusCode::FORBIDDEN, "forbidden");
    assert_eq!(write.num_calls(), 0);
}
