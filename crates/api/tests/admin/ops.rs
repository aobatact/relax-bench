//! 配信（取得、再送）、監査ログ、API キー（発行、失効）。

use aws_sdk_dynamodb::Client;
use aws_sdk_dynamodb::operation::get_item::GetItemOutput;
use aws_sdk_dynamodb::operation::query::QueryOutput;
use aws_sdk_dynamodb::operation::update_item::UpdateItemError;
use aws_sdk_dynamodb::types::error::ConditionalCheckFailedException;
use aws_sdk_dynamodb::types::{AttributeValue, Select};
use aws_smithy_mocks::{Rule, mock};
use lambda_http::http::{Method, StatusCode};
use relay_auth::{KeyHasher, ParsedKey};
use relay_dynamo::ToItem;
use relay_model::{
    Actor, ApiKey, AuditAction, AuditEvent, AuditTarget, Delivery, KeyHash, Plan, Scope,
};
use relay_test_util::dynamo::{put_item_recorder, update_item_ok};
use relay_test_util::fixture::{self, TEST_KEY_PEPPER};
use relay_test_util::id;
use serde_json::json;

use crate::common::*;

fn get_item(item: relay_test_util::dynamo::Item) -> Rule {
    mock!(Client::get_item).then_output(move || GetItemOutput::builder().set_item(Some(item.clone())).build())
}

fn delivery_item(d: &Delivery, version: u64) -> relay_test_util::dynamo::Item {
    let mut item = d.to_item();
    item.insert("ver".into(), AttributeValue::N(version.to_string()));
    item
}

fn dead_letter() -> Delivery {
    let mut d = fixture::delivery(&fixture::email_subscription(), &fixture::notice());
    fixture::fail_attempts(&mut d, 6);
    d
}

#[tokio::test]
async fn delivery_is_returned_with_its_version() {
    let d = dead_letter();
    let get = get_item(delivery_item(&d, 7));
    let h = harness(&[&get]);
    let token = h.key(&[Scope::DeliveriesRead]);
    let resp = h.send(req(Method::GET, &format!("/v1/deliveries/{}", d.id), &token)).await;
    let body = body_json(&resp);
    assert_eq!(resp.status(), StatusCode::OK, "{body}");
    assert_eq!((body["status"].clone(), body["version"].clone()), (json!("dead_letter"), json!(7)));
    assert_eq!(body["attempts"].as_array().unwrap().len(), 6);
}

#[tokio::test]
async fn delivery_of_another_tenant_is_404() {
    let mut d = dead_letter();
    d.tenant_id = id("t_other");
    let get = get_item(delivery_item(&d, 1));
    let h = harness(&[&get]);
    let token = h.admin_key();
    let resp = h.send(req(Method::GET, &format!("/v1/deliveries/{}", d.id), &token)).await;
    assert_error(&resp, StatusCode::NOT_FOUND, "not_found");
    assert!(!body_json(&resp).to_string().contains("t_other"));
}

#[tokio::test]
async fn redrive_moves_dead_letter_back_to_pending() {
    let d = dead_letter();
    let get = get_item(delivery_item(&d, 7));
    let (put, puts) = put_item_recorder();
    let h = harness(&[&get, &put]);
    let token = h.key(&[Scope::DeliveriesRead, Scope::NoticesWrite]);
    let uri = format!("/v1/deliveries/{}/redrive", d.id);
    let resp = h.send(req(Method::POST, &uri, &token)).await;
    let body = body_json(&resp);
    assert_eq!(resp.status(), StatusCode::ACCEPTED, "{body}");
    assert_eq!((body["status"].clone(), body["version"].clone()), (json!("pending"), json!(8)));
    assert_eq!(body["next_attempt_at"], FIXED_NOW);
    let puts = puts.all();
    assert_eq!(puts[0].condition.as_deref(), Some("#ver = :ver AND #status = :status"));
    assert_eq!(s(&puts[1].item, "action").unwrap(), "delivery.redriven");

    // 再送には通知の書き込みのスコープも要る。
    let token = h.key(&[Scope::DeliveriesRead]);
    let resp = h.send(req(Method::POST, &uri, &token)).await;
    assert_error(&resp, StatusCode::FORBIDDEN, "forbidden");
}

#[tokio::test]
async fn redrive_of_pending_delivery_is_409() {
    let d = fixture::delivery(&fixture::email_subscription(), &fixture::notice());
    let get = get_item(delivery_item(&d, 1));
    let (put, _) = put_item_recorder();
    let h = harness(&[&get, &put]);
    let token = h.admin_key();
    let resp = h.send(req(Method::POST, &format!("/v1/deliveries/{}/redrive", d.id), &token)).await;
    assert_error(&resp, StatusCode::CONFLICT, "invalid_transition");
    assert_eq!(put.num_calls(), 0);
}

fn audit_event(n: u64) -> AuditEvent {
    let target = AuditTarget::Channel(id(CHANNEL));
    let actor = Actor::from(id::<relay_model::ApiKeyId>("k_admin"));
    AuditEvent::new(id(&format!("a_{n}")), id(TENANT), actor, AuditAction::ChannelUpdated, target, FIXED_NOW + n)
        .unwrap()
}

#[tokio::test]
async fn audit_log_by_tenant_and_by_target() {
    let events = [audit_event(2), audit_event(1)];
    let by_target = mock!(Client::query)
        .match_requests(|r| r.index_name() == Some("gsi1"))
        .then_output(|| QueryOutput::builder().items(audit_event(3).to_item()).build());
    let by_tenant = mock!(Client::query).then_output(move || {
        QueryOutput::builder()
            .set_items(Some(events.iter().map(ToItem::to_item).collect()))
            .build()
    });
    let h = harness(&[&by_target, &by_tenant]);
    let token = h.key(&[Scope::AuditRead]);
    let body = body_json(&h.send(req(Method::GET, "/v1/audit-events", &token)).await);
    assert_eq!(body["items"][0]["id"], "a_2");
    assert_eq!(body["items"][0]["action"], "channel.updated");

    let resp = h.send(req(Method::GET, "/v1/audit-events/channel/c_ops", &token)).await;
    assert_eq!(body_json(&resp)["items"][0]["id"], "a_3");
    assert_eq!(by_target.num_calls(), 1);

    let resp = h.send(req(Method::GET, "/v1/audit-events/notice/n_1", &token)).await;
    assert_error(&resp, StatusCode::UNPROCESSABLE_ENTITY, "validation_failed");
    assert_eq!(body_json(&resp)["fields"][0]["field"], "target_type");

    let token = h.key(&[Scope::ChannelsRead]);
    let resp = h.send(req(Method::GET, "/v1/audit-events", &token)).await;
    assert_error(&resp, StatusCode::FORBIDDEN, "forbidden");
}

fn key_count(n: i32) -> Rule {
    mock!(Client::query)
        .match_requests(|r| r.select() == Some(&Select::Count))
        .then_output(move || QueryOutput::builder().count(n).build())
}

#[tokio::test]
async fn issued_key_is_returned_once_and_only_its_hash_is_stored() {
    let count = key_count(1);
    let (put, puts) = put_item_recorder();
    let h = harness(&[&count, &put]);
    let token = h.admin_key();
    let body = json!({"name": "deploy bot", "scopes": ["notices:write", "channels:read"]});
    let resp = h.send(req(Method::POST, "/v1/api-keys", &token).json(&body)).await;
    let body = body_json(&resp);
    assert_eq!(resp.status(), StatusCode::CREATED, "{body}");
    let raw = body["key"].as_str().unwrap();
    let parsed = ParsedKey::parse(raw).unwrap();
    assert_eq!(body["api_key"]["display_prefix"], parsed.display_prefix());
    assert_eq!(body["api_key"]["status"], "active");
    assert!(body["api_key"].get("key_hash").is_none());

    let puts = puts.all();
    let stored = KeyHash::new(s(&puts[0].item, "key_hash").unwrap()).unwrap();
    assert!(KeyHasher::new(TEST_KEY_PEPPER).verify(&parsed, &stored));
    assert_eq!(s(&puts[1].item, "action").unwrap(), "api_key.created");
    assert!(puts.iter().all(|p| !format!("{:?}", p.item).contains(raw)));
}

#[tokio::test]
async fn issuing_checks_input_quota_and_scope() {
    let count = key_count(2);
    let (put, _) = put_item_recorder();
    let h = harness_with_plan(Plan::Free, &[&count, &put]);
    let token = h.admin_key();
    let body = json!({"name": "bot", "scopes": ["channels:read"]});
    let resp = h.send(req(Method::POST, "/v1/api-keys", &token).json(&body)).await;
    assert_error(&resp, StatusCode::FORBIDDEN, "quota_exceeded");

    let bad = json!({"name": " ", "scopes": ["root", "admin", "admin"], "expires_at": FIXED_NOW});
    let resp = h.send(req(Method::POST, "/v1/api-keys", &token).json(&bad)).await;
    let fields: Vec<_> = body_json(&resp)["fields"].as_array().unwrap().iter().map(|f| f["field"].clone()).collect();
    assert_eq!(fields, [json!("name"), json!("scopes[0]"), json!("scopes[2]"), json!("expires_at")]);

    let resp = h
        .send(req(Method::POST, "/v1/api-keys", &token).header("idempotency-key", "k1").json(&body))
        .await;
    assert_error(&resp, StatusCode::BAD_REQUEST, "idempotency_not_supported");

    let token = h.key(&[Scope::ChannelsWrite, Scope::SubscriptionsWrite]);
    let resp = h.send(req(Method::POST, "/v1/api-keys", &token).json(&body)).await;
    assert_error(&resp, StatusCode::FORBIDDEN, "forbidden");
    assert_eq!(put.num_calls(), 0);
}

#[tokio::test]
async fn revoke_once() {
    let (key, _) = fixture::api_key(&[Scope::ChannelsRead]);
    let get = get_item(key.to_item());
    let revoked = ApiKey {
        revoked_at: Some(FIXED_NOW),
        ..key.clone()
    };
    let update = update_item_ok(Some(revoked.to_item()));
    let (put, puts) = put_item_recorder();
    let h = harness(&[&get, &update, &put]);
    let token = h.admin_key();
    let uri = format!("/v1/api-keys/{}/revoke", key.id);
    let resp = h.send(req(Method::POST, &uri, &token)).await;
    let body = body_json(&resp);
    assert_eq!(resp.status(), StatusCode::OK, "{body}");
    assert_eq!((body["status"].clone(), body["revoked_at"].clone()), (json!("revoked"), json!(FIXED_NOW)));
    assert_eq!(s(&puts.all()[0].item, "action").unwrap(), "api_key.revoked");

    let item = revoked.to_item();
    let already = mock!(Client::update_item).then_error(move || {
        UpdateItemError::ConditionalCheckFailedException(
            ConditionalCheckFailedException::builder().set_item(Some(item.clone())).build(),
        )
    });
    let h = harness(&[&get, &already]);
    let token = h.admin_key();
    let resp = h.send(req(Method::POST, &uri, &token)).await;
    assert_error(&resp, StatusCode::CONFLICT, "conflict");
}
