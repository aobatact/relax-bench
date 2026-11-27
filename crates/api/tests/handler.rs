//! ハンドラを、DynamoDB と SQS をモックしたクライアントで通して試す。

use aws_sdk_dynamodb::operation::put_item::PutItemOutput;
use aws_sdk_dynamodb::operation::query::QueryOutput;
use aws_sdk_dynamodb::types::AttributeValue;
use aws_smithy_mocks::{Rule, RuleMode, mock, mock_client};
use relay_api::{AppState, SIGNATURE_HEADER, handle};
use relay_aws::ForwardQueue;
use relay_domain::{ChannelId, Notice, NoticeId, NoticeKind, UserId};
use relay_store::{NoticeStore, to_item};
use lambda_http::http::{Request as HttpRequest, StatusCode};
use lambda_http::{Body, Request};
use serde_json::{Value, json};

const SECRET: &[u8] = b"test-secret";

fn clock() -> u64 {
    1_700_000_000_000
}

fn state(ddb: &[&Rule], sqs: &[&Rule]) -> AppState {
    let ddb = mock_client!(aws_sdk_dynamodb, RuleMode::MatchAny, ddb);
    let sqs = mock_client!(aws_sdk_sqs, RuleMode::MatchAny, sqs);
    AppState::new(
        NoticeStore::new(ddb, "notices"),
        ForwardQueue::new(sqs, "https://sqs/q.fifo"),
        SECRET.to_vec(),
        clock,
    )
}

fn put_ok() -> Rule {
    mock!(aws_sdk_dynamodb::Client::put_item).then_output(|| PutItemOutput::builder().build())
}

fn sqs_ok() -> Rule {
    mock!(aws_sdk_sqs::Client::send_message).then_output(|| {
        aws_sdk_sqs::operation::send_message::SendMessageOutput::builder()
            .message_id("q-1")
            .build()
    })
}

fn signed_post(body: Value) -> Request {
    let body = body.to_string();
    HttpRequest::builder()
        .method("POST")
        .uri("/notices")
        .header(SIGNATURE_HEADER, relay_crypto::sign(SECRET, body.as_bytes()))
        .body(Body::Text(body))
        .unwrap()
}

fn get(uri: &str) -> Request {
    HttpRequest::builder()
        .method("GET")
        .uri(uri)
        .body(Body::Empty)
        .unwrap()
}

fn body_json(resp: &lambda_http::Response<Body>) -> Value {
    match resp.body() {
        Body::Text(s) => serde_json::from_str(s).unwrap(),
        other => panic!("unexpected body: {other:?}"),
    }
}

fn text_notice(kind: &str, text: &str) -> Value {
    json!({
        "channel_id": "c_ops",
        "sender": "u_alice",
        "kind": kind,
        "text": text,
    })
}

#[tokio::test]
async fn health() {
    let s = state(&[], &[]);
    let resp = handle(&s, get("/health")).await;
    assert_eq!(resp.status(), StatusCode::OK);
}

#[tokio::test]
async fn unknown_route_is_404() {
    let s = state(&[], &[]);
    let resp = handle(&s, get("/nope")).await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn post_text_is_stored_and_forwarded() {
    let put = put_ok();
    let send = sqs_ok();
    let s = state(&[&put], &[&send]);
    let resp = handle(&s, signed_post(text_notice("text", " hi "))).await;
    assert_eq!(resp.status(), StatusCode::ACCEPTED);
    let body = body_json(&resp);
    assert_eq!(body["forwarded"], true);
    assert!(body["id"].as_str().unwrap().starts_with("n_"));
    assert_eq!(put.num_calls(), 1);
    assert_eq!(send.num_calls(), 1);
}

#[tokio::test]
async fn post_system_is_stored_but_not_forwarded() {
    let put = put_ok();
    let send = sqs_ok();
    let s = state(&[&put], &[&send]);
    let resp = handle(&s, signed_post(text_notice("system", "joined"))).await;
    assert_eq!(resp.status(), StatusCode::ACCEPTED);
    assert_eq!(body_json(&resp)["forwarded"], false);
    assert_eq!(put.num_calls(), 1);
    assert_eq!(send.num_calls(), 0);
}

#[tokio::test]
async fn post_ids_are_unique() {
    let put = put_ok();
    let send = sqs_ok();
    let s = state(&[&put], &[&send]);
    let a = body_json(&handle(&s, signed_post(text_notice("text", "a"))).await);
    let b = body_json(&handle(&s, signed_post(text_notice("text", "b"))).await);
    assert_ne!(a["id"], b["id"]);
}

#[tokio::test]
async fn post_without_signature_is_401() {
    let s = state(&[], &[]);
    let req = HttpRequest::builder()
        .method("POST")
        .uri("/notices")
        .body(Body::Text(text_notice("text", "hi").to_string()))
        .unwrap();
    let resp = handle(&s, req).await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(body_json(&resp)["error"], "missing_signature");
}

#[tokio::test]
async fn post_with_bad_signature_is_401() {
    let s = state(&[], &[]);
    let mut req = signed_post(text_notice("text", "hi"));
    req.headers_mut()
        .insert(SIGNATURE_HEADER, relay_crypto::sign(b"wrong", b"x").parse().unwrap());
    let resp = handle(&s, req).await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(body_json(&resp)["error"], "bad_signature");
}

#[tokio::test]
async fn post_bad_json_is_400() {
    let s = state(&[], &[]);
    let body = "{not json";
    let req = HttpRequest::builder()
        .method("POST")
        .uri("/notices")
        .header(SIGNATURE_HEADER, relay_crypto::sign(SECRET, body.as_bytes()))
        .body(Body::Text(body.into()))
        .unwrap();
    assert_eq!(handle(&s, req).await.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn post_invalid_notice_is_422() {
    let s = state(&[], &[]);
    let resp = handle(&s, signed_post(text_notice("video", "hi"))).await;
    assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert!(body_json(&resp)["detail"].as_str().unwrap().contains("video"));
}

#[tokio::test]
async fn post_store_failure_is_502() {
    let put = mock!(aws_sdk_dynamodb::Client::put_item).then_error(|| {
        aws_sdk_dynamodb::operation::put_item::PutItemError::ConditionalCheckFailedException(
            aws_sdk_dynamodb::types::error::ConditionalCheckFailedException::builder()
                .message("exists")
                .build(),
        )
    });
    let send = sqs_ok();
    let s = state(&[&put], &[&send]);
    let resp = handle(&s, signed_post(text_notice("text", "hi"))).await;
    assert_eq!(resp.status(), StatusCode::BAD_GATEWAY);
    assert_eq!(send.num_calls(), 0);
}

fn stored(n: u64) -> Notice {
    Notice {
        id: NoticeId::new(format!("n_{n}")).unwrap(),
        channel_id: ChannelId::new("c_ops").unwrap(),
        sender: UserId::new("u_bob").unwrap(),
        kind: NoticeKind::Text,
        text: format!("msg {n}"),
        sent_at: 100 + n,
    }
}

#[tokio::test]
async fn list_returns_notices_and_cursor() {
    let query = mock!(aws_sdk_dynamodb::Client::query)
        .match_requests(|r| r.limit() == Some(2))
        .then_output(|| {
            QueryOutput::builder()
                .items(to_item(&stored(2)))
                .items(to_item(&stored(1)))
                .last_evaluated_key("pk", AttributeValue::S("chan#c_ops".into()))
                .build()
        });
    let s = state(&[&query], &[]);
    let resp = handle(&s, get("/channels/c_ops/notices?limit=2")).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = body_json(&resp);
    assert_eq!(body["notices"].as_array().unwrap().len(), 2);
    assert_eq!(body["notices"][0]["text"], "msg 2");
    let cursor = body["next_cursor"].as_str().unwrap();
    assert_eq!(
        relay_domain::Cursor::decode(cursor).unwrap().notice_id.as_str(),
        "n_1"
    );
}

#[tokio::test]
async fn list_bad_channel_id_is_400() {
    let s = state(&[], &[]);
    let resp = handle(&s, get("/channels/ops/notices")).await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    assert_eq!(body_json(&resp)["error"], "bad_channel_id");
}

#[tokio::test]
async fn list_bad_query_is_400() {
    let s = state(&[], &[]);
    let resp = handle(&s, get("/channels/c_ops/notices?limit=1000")).await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    assert_eq!(body_json(&resp)["error"], "bad_query");
}
