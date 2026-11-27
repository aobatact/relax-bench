//! ローカルサーバーを立てて、HTTP 越しにハンドラを呼ぶ。

use std::sync::Arc;

use aws_sdk_dynamodb::operation::put_item::PutItemOutput;
use aws_smithy_mocks::{RuleMode, mock, mock_client};
use relay_api::{AppState, SIGNATURE_HEADER};
use serde_json::{Value, json};

const SECRET: &[u8] = b"local-test";

async fn start() -> String {
    let put = mock!(aws_sdk_dynamodb::Client::put_item).then_output(|| PutItemOutput::builder().build());
    let send = mock!(aws_sdk_sqs::Client::send_message).then_output(|| {
        aws_sdk_sqs::operation::send_message::SendMessageOutput::builder().build()
    });
    let ddb = mock_client!(aws_sdk_dynamodb, RuleMode::MatchAny, [&put]);
    let sqs = mock_client!(aws_sdk_sqs, RuleMode::MatchAny, [&send]);
    let state = AppState::new(
        relay_store::NoticeStore::new(ddb, "notices"),
        relay_aws::ForwardQueue::new(sqs, "q"),
        SECRET.to_vec(),
        || 1_000,
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(relay_local::serve(listener, Arc::new(state)));
    format!("http://{addr}")
}

#[tokio::test]
async fn health_over_http() {
    let base = start().await;
    let resp = reqwest::get(format!("{base}/health")).await.unwrap();
    assert_eq!(resp.status(), 200);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["ok"], true);
}

#[tokio::test]
async fn post_over_http() {
    let base = start().await;
    let body = json!({
        "channel_id": "c_local",
        "sender": "u_dev",
        "kind": "text",
        "text": "from local",
    })
    .to_string();
    let resp = reqwest::Client::new()
        .post(format!("{base}/notices"))
        .header(SIGNATURE_HEADER, relay_crypto::sign(SECRET, body.as_bytes()))
        .body(body)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 202);
    let v: Value = resp.json().await.unwrap();
    assert_eq!(v["forwarded"], true);
}

#[tokio::test]
async fn not_found_over_http() {
    let base = start().await;
    let resp = reqwest::get(format!("{base}/missing")).await.unwrap();
    assert_eq!(resp.status(), 404);
}
