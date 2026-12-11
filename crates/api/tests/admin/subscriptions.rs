//! 購読: 作成、一覧、取得、更新、削除。署名用シークレットを応答と監査ログに出さないこと。

use aws_sdk_dynamodb::Client;
use aws_sdk_dynamodb::operation::delete_item::DeleteItemOutput;
use aws_sdk_dynamodb::operation::get_item::GetItemOutput;
use aws_sdk_dynamodb::operation::put_item::PutItemError;
use aws_sdk_dynamodb::operation::query::QueryOutput;
use aws_sdk_dynamodb::types::error::ConditionalCheckFailedException;
use aws_smithy_mocks::{Rule, mock};
use crate::common::*;
use lambda_http::http::{Method, StatusCode};
use relay_dynamo::ToItem;
use relay_model::{Channel, Scope, Subscription};
use relay_test_util::dynamo::put_item_recorder;
use relay_test_util::fixture::{self, TEST_SIGNING_SECRET};
use relay_test_util::id;
use serde_json::json;

fn ops_channel() -> Channel {
    Channel {
        id: id(CHANNEL),
        ..fixture::channel()
    }
}

/// GetItem を、ソートキーの接頭辞ごとに答える。
fn get_by_prefix(prefix: &'static str, item: Option<relay_test_util::dynamo::Item>) -> Rule {
    mock!(Client::get_item)
        .match_requests(move |r| {
            r.key()
                .and_then(|k| k.get("sk"))
                .is_some_and(|v| v.as_s().unwrap().starts_with(prefix))
        })
        .then_output(move || GetItemOutput::builder().set_item(item.clone()).build())
}

fn subs_query(subs: Vec<Subscription>, more: bool) -> Rule {
    mock!(Client::query).then_output(move || {
        let last = subs.last().filter(|_| more).map(|s| {
            let item = s.to_item();
            [("pk", &item["pk"]), ("sk", &item["sk"])]
                .into_iter()
                .map(|(k, v)| (k.to_string(), v.clone()))
                .collect()
        });
        QueryOutput::builder()
            .set_items(Some(subs.iter().map(ToItem::to_item).collect()))
            .set_last_evaluated_key(last)
            .build()
    })
}

fn webhook_body() -> serde_json::Value {
    json!({
        "subscriber": "u_bob",
        "destination": {"type": "webhook", "url": "https://hooks.example.com/relay", "secret": TEST_SIGNING_SECRET},
        "filter": {"kinds": ["text"], "keywords": ["Deploy"]},
    })
}

const SUBS: &str = "/v1/channels/c_ops/subscriptions";

#[tokio::test]
async fn create_hides_the_secret_but_stores_it() {
    let channel = get_by_prefix("CHANNEL#", Some(ops_channel().to_item()));
    let count = subs_query(vec![], false);
    let (put, puts) = put_item_recorder();
    let h = harness(&[&channel, &count, &put]);
    let token = h.key(&[Scope::SubscriptionsWrite]);
    let resp = h.send(req(Method::POST, SUBS, &token).json(&webhook_body())).await;
    let body = body_json(&resp);
    assert_eq!(resp.status(), StatusCode::CREATED, "{body}");
    assert_eq!(body["channel_id"], CHANNEL);
    assert_eq!(body["destination"], json!({"type": "webhook", "url": "https://hooks.example.com/relay", "secret_configured": true}));
    assert_eq!(body["filter"]["keywords"], json!(["deploy"]));
    assert!(!body.to_string().contains(TEST_SIGNING_SECRET));

    let puts = puts.all();
    assert_eq!(puts.len(), 2);
    // 配信には要るので、シークレットは購読のアイテムには保存する。
    assert!(format!("{:?}", puts[0].item["destination"]).contains(TEST_SIGNING_SECRET));
    assert_eq!(s(&puts[1].item, "action").unwrap(), "subscription.created");
    assert!(!format!("{:?}", puts[1].item).contains(TEST_SIGNING_SECRET));
}

#[tokio::test]
async fn create_validates_fields_and_channel() {
    let channel = get_by_prefix("CHANNEL#", Some(ops_channel().to_item()));
    let h = harness(&[&channel]);
    let token = h.admin_key();
    let body = json!({
        "channel_id": "c_other",
        "subscriber": "bob",
        "destination": {"type": "webhook", "url": "http://hooks.example.com", "secret": "short"},
    });
    let resp = h.send(req(Method::POST, SUBS, &token).json(&body)).await;
    assert_error(&resp, StatusCode::UNPROCESSABLE_ENTITY, "validation_failed");
    assert_eq!(body_json(&resp)["fields"][0]["field"], "channel_id");

    let mut body = webhook_body();
    body["subscriber"] = json!("bob");
    body["destination"]["url"] = json!("http://hooks.example.com");
    let resp = h.send(req(Method::POST, SUBS, &token).json(&body)).await;
    let fields: Vec<_> = body_json(&resp)["fields"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["field"].clone())
        .collect();
    assert_eq!(fields, [json!("subscriber"), json!("destination.url")]);
}

#[tokio::test]
async fn create_on_archived_or_full_channel_is_409() {
    let mut archived = ops_channel();
    archived.archived_at = Some(FIXED_NOW);
    let channel = get_by_prefix("CHANNEL#", Some(archived.to_item()));
    let h = harness(&[&channel]);
    let token = h.admin_key();
    let resp = h.send(req(Method::POST, SUBS, &token).json(&webhook_body())).await;
    assert_error(&resp, StatusCode::CONFLICT, "channel_archived");

    let mut full = ops_channel();
    full.settings.max_subscriptions = 1;
    let channel = get_by_prefix("CHANNEL#", Some(full.to_item()));
    let count = subs_query(vec![fixture::chat_subscription()], false);
    let h = harness(&[&channel, &count]);
    let token = h.admin_key();
    let resp = h.send(req(Method::POST, SUBS, &token).json(&webhook_body())).await;
    assert_error(&resp, StatusCode::CONFLICT, "channel_subscription_limit");
}

#[tokio::test]
async fn list_pages_without_secrets() {
    let channel = get_by_prefix("CHANNEL#", Some(ops_channel().to_item()));
    let subs = vec![
        fixture::webhook_subscription("https://hooks.example.com/a"),
        fixture::email_subscription(),
    ];
    let query = subs_query(subs.clone(), true);
    let h = harness(&[&channel, &query]);
    let token = h.key(&[Scope::SubscriptionsRead]);
    let resp = h.send(req(Method::GET, &format!("{SUBS}?limit=2"), &token)).await;
    let body = body_json(&resp);
    assert_eq!(resp.status(), StatusCode::OK, "{body}");
    assert_eq!(body["items"][0]["id"], subs[0].id.as_str());
    assert_eq!(body["items"][1]["destination"]["address"], "alice@example.com");
    assert!(body["next_cursor"].is_string());
    assert!(!body.to_string().contains(TEST_SIGNING_SECRET));
}

#[tokio::test]
async fn missing_channel_or_subscription_is_404() {
    let channel = get_by_prefix("CHANNEL#", None);
    let sub = get_by_prefix("SUB#", None);
    let h = harness(&[&channel, &sub]);
    let token = h.admin_key();
    let resp = h.send(req(Method::GET, SUBS, &token)).await;
    assert_error(&resp, StatusCode::NOT_FOUND, "not_found");
    let resp = h.send(req(Method::GET, &format!("{SUBS}/s_gone"), &token)).await;
    assert_error(&resp, StatusCode::NOT_FOUND, "not_found");
}

#[tokio::test]
async fn pausing_is_audited_as_paused() {
    let sub = fixture::webhook_subscription("https://hooks.example.com/a");
    let get = get_by_prefix("SUB#", Some(sub.to_item()));
    let (put, puts) = put_item_recorder();
    let h = harness(&[&get, &put]);
    let token = h.key(&[Scope::SubscriptionsWrite]);
    let uri = format!("{SUBS}/{}", sub.id);
    let resp = h.send(req(Method::PATCH, &uri, &token).json(&json!({"paused": true}))).await;
    let body = body_json(&resp);
    assert_eq!(resp.status(), StatusCode::OK, "{body}");
    assert_eq!((body["paused"].clone(), body["paused_at"].clone()), (json!(true), json!(FIXED_NOW)));

    let puts = puts.all();
    assert_eq!(
        puts[0].condition.as_deref(),
        Some("attribute_exists(pk) AND #updated_at = :expected")
    );
    assert_eq!(s(&puts[1].item, "action").unwrap(), "subscription.paused");
}

#[tokio::test]
async fn update_after_concurrent_change_is_409() {
    let sub = fixture::chat_subscription();
    let get = get_by_prefix("SUB#", Some(sub.to_item()));
    let current = sub.to_item();
    let put = mock!(Client::put_item).then_error(move || {
        PutItemError::ConditionalCheckFailedException(
            ConditionalCheckFailedException::builder()
                .set_item(Some(current.clone()))
                .build(),
        )
    });
    let h = harness(&[&get, &put]);
    let token = h.admin_key();
    let body = json!({"filter": {"keywords": ["incident"]}});
    let resp = h
        .send(req(Method::PATCH, &format!("{SUBS}/{}", sub.id), &token).json(&body))
        .await;
    assert_error(&resp, StatusCode::CONFLICT, "conflict");
}

#[tokio::test]
async fn delete_returns_204_and_is_audited() {
    let sub = fixture::email_subscription();
    let get = get_by_prefix("SUB#", Some(sub.to_item()));
    let delete = mock!(Client::delete_item).then_output(|| DeleteItemOutput::builder().build());
    let (put, puts) = put_item_recorder();
    let h = harness(&[&get, &delete, &put]);
    let token = h.key(&[Scope::SubscriptionsWrite]);
    let uri = format!("{SUBS}/{}", sub.id);
    let resp = h.send(req(Method::DELETE, &uri, &token)).await;
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);
    assert_eq!(delete.num_calls(), 1);
    assert_eq!(s(&puts.all()[0].item, "action").unwrap(), "subscription.deleted");

    let token = h.key(&[Scope::SubscriptionsRead]);
    let resp = h.send(req(Method::DELETE, &uri, &token)).await;
    assert_error(&resp, StatusCode::FORBIDDEN, "forbidden");
    assert_eq!(delete.num_calls(), 1);
}
