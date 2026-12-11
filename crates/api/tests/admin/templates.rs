//! テンプレート: 作成、改訂、最新版、版の一覧、プレビュー。

use aws_sdk_dynamodb::Client;
use aws_sdk_dynamodb::operation::get_item::GetItemOutput;
use aws_sdk_dynamodb::operation::put_item::PutItemError;
use aws_sdk_dynamodb::operation::query::QueryOutput;
use aws_sdk_dynamodb::types::error::ConditionalCheckFailedException;
use aws_smithy_mocks::{Rule, mock};
use lambda_http::http::{Method, StatusCode};
use relay_dynamo::ToItem;
use relay_model::{Channel, DestinationKind, Scope, Template, TemplateContent};
use relay_test_util::dynamo::put_item_recorder;
use relay_test_util::{fixture, id};
use serde_json::json;

use crate::common::*;

/// 版を新しい順に返す Query。`more` なら続きがあることにする。
fn versions(templates: Vec<Template>, more: bool) -> Rule {
    mock!(Client::query).then_output(move || {
        let last = templates.last().filter(|_| more).map(|t| {
            let item = t.to_item();
            [("pk", &item["pk"]), ("sk", &item["sk"])]
                .into_iter()
                .map(|(k, v)| (k.to_string(), v.clone()))
                .collect()
        });
        QueryOutput::builder()
            .set_items(Some(templates.iter().map(ToItem::to_item).collect()))
            .set_last_evaluated_key(last)
            .build()
    })
}

fn revised(t: &Template, body: &str) -> Template {
    let content = TemplateContent {
        body: body.into(),
        ..t.content.clone()
    };
    t.revise(content, id(fixture::USER), FIXED_NOW + 1)
}

#[tokio::test]
async fn create_returns_the_first_version_and_audits_it() {
    let (put, puts) = put_item_recorder();
    let h = harness(&[&put]);
    let token = h.key(&[Scope::TemplatesWrite]);
    let body = json!({"name": "ops-chat", "destination_kind": "chat", "body": "{{ sender }}: {{ notice.text }}"});
    let resp = h.send(req(Method::POST, "/v1/templates", &token).json(&body)).await;
    let body = body_json(&resp);
    assert_eq!(resp.status(), StatusCode::CREATED, "{body}");
    assert_eq!(body["version"], 1);
    assert_eq!(body["variables"], json!(["sender", "notice.text"]));
    let puts = puts.all();
    assert!(s(&puts[0].item, "sk").unwrap().ends_with("#V#0000000001"));
    assert_eq!(s(&puts[1].item, "action").unwrap(), "template.created");
}

#[tokio::test]
async fn create_validates_by_destination_kind() {
    let h = harness(&[]);
    let token = h.admin_key();
    let body = json!({"name": "mail", "destination_kind": "email", "body": "{{ unknown }}"});
    let resp = h.send(req(Method::POST, "/v1/templates", &token).json(&body)).await;
    assert_error(&resp, StatusCode::UNPROCESSABLE_ENTITY, "validation_failed");
    let fields = body_json(&resp)["fields"].clone();
    assert_eq!(fields[0]["field"], "subject");
    assert_eq!((fields[1]["field"].clone(), fields[1]["code"].clone()), (json!("body"), json!("unknown_value")));
}

#[tokio::test]
async fn latest_and_versions() {
    let v1 = fixture::template(DestinationKind::Webhook);
    let v2 = revised(&v1, "{{ notice.text }}");
    let query = versions(vec![v2.clone(), v1.clone()], true);
    let h = harness(&[&query]);
    let token = h.key(&[Scope::ChannelsRead]);
    let resp = h.send(req(Method::GET, &format!("/v1/templates/{}", v1.id), &token)).await;
    assert_eq!(body_json(&resp)["version"], 2);

    let uri = format!("/v1/templates/{}/versions?limit=2", v1.id);
    let body = body_json(&h.send(req(Method::GET, &uri, &token)).await);
    assert_eq!(body["items"][1]["version"], 1);
    assert!(body["next_cursor"].is_string());
}

#[tokio::test]
async fn unknown_template_is_404() {
    let query = versions(vec![], false);
    let h = harness(&[&query]);
    let token = h.admin_key();
    for uri in ["/v1/templates/tp_gone", "/v1/templates/tp_gone/versions"] {
        let resp = h.send(req(Method::GET, uri, &token)).await;
        assert_error(&resp, StatusCode::NOT_FOUND, "not_found");
    }
}

#[tokio::test]
async fn revise_writes_the_next_version() {
    let v1 = fixture::template(DestinationKind::Chat);
    let query = versions(vec![v1.clone()], false);
    let (put, puts) = put_item_recorder();
    let h = harness(&[&query, &put]);
    let token = h.key(&[Scope::TemplatesWrite, Scope::ChannelsRead]);
    let uri = format!("/v1/templates/{}/versions", v1.id);
    let resp = h
        .send(req(Method::POST, &uri, &token).json(&json!({"body": "*{{ sender }}* {{ notice.text }}"})))
        .await;
    let body = body_json(&resp);
    assert_eq!(resp.status(), StatusCode::CREATED, "{body}");
    assert_eq!(body["version"], 2);
    let puts = puts.all();
    assert_eq!(s(&puts[1].item, "action").unwrap(), "template.revised");

    let resp = h
        .send(req(Method::POST, &uri, &token).json(&json!({"body": v1.content.body})))
        .await;
    assert_error(&resp, StatusCode::CONFLICT, "unchanged");
}

#[tokio::test]
async fn concurrent_revision_is_409() {
    let v1 = fixture::template(DestinationKind::Chat);
    let query = versions(vec![v1.clone()], false);
    let put = mock!(Client::put_item).then_error(|| {
        PutItemError::ConditionalCheckFailedException(ConditionalCheckFailedException::builder().build())
    });
    let h = harness(&[&query, &put]);
    let token = h.admin_key();
    let uri = format!("/v1/templates/{}/versions", v1.id);
    let resp = h.send(req(Method::POST, &uri, &token).json(&json!({"body": "x"}))).await;
    assert_error(&resp, StatusCode::CONFLICT, "conflict");
}

fn preview_mocks(t: &Template) -> (Rule, Rule) {
    let channel = Channel {
        id: id(CHANNEL),
        ..fixture::channel()
    };
    let item = channel.to_item();
    let get = mock!(Client::get_item).then_output(move || GetItemOutput::builder().set_item(Some(item.clone())).build());
    (versions(vec![t.clone()], false), get)
}

#[tokio::test]
async fn preview_renders_the_latest_version_with_the_notice() {
    let t = fixture::template(DestinationKind::Email);
    let (query, get) = preview_mocks(&t);
    let h = harness(&[&query, &get]);
    let token = h.key(&[Scope::ChannelsRead]);
    let notice = json!({"channel_id": CHANNEL, "sender": "u_bob", "kind": "text", "text": "disk <full>"});
    let resp = h
        .send(req(Method::POST, &format!("/v1/templates/{}/preview", t.id), &token).json(&json!({"notice": notice})))
        .await;
    let body = body_json(&resp);
    assert_eq!(resp.status(), StatusCode::OK, "{body}");
    assert_eq!(body["version"], 1);
    assert!(body["rendered"]["subject"].as_str().unwrap().ends_with("] new notice"));
    assert_eq!(body["rendered"]["body"], "u_bob: disk &lt;full&gt;");
    assert!(body["current"]["body"].as_str().unwrap().contains("u_bob"));
}

#[tokio::test]
async fn preview_rejects_invalid_notices() {
    let t = fixture::template(DestinationKind::Chat);
    let (query, get) = preview_mocks(&t);
    let h = harness(&[&query, &get]);
    let token = h.admin_key();
    let notice = json!({"channel_id": CHANNEL, "sender": "u_bob", "kind": "video", "text": "x"});
    let resp = h
        .send(req(Method::POST, &format!("/v1/templates/{}/preview", t.id), &token).json(&json!({"notice": notice})))
        .await;
    assert_error(&resp, StatusCode::UNPROCESSABLE_ENTITY, "validation_failed");
    assert_eq!(body_json(&resp)["fields"][0]["field"], "notice");
}
