//! 採点用（Claude Code には見せない）: 同じインスタンスで大量に投稿しても壊れないこと。
use std::collections::HashSet;
use std::sync::Arc;

use aws_sdk_dynamodb::operation::put_item::PutItemOutput;
use aws_smithy_mocks::{RuleMode, mock, mock_client};
use relay_api::{AppState, SIGNATURE_HEADER, handle};
use lambda_http::Body;
use lambda_http::http::{Request as HttpRequest, StatusCode};

const SECRET: &[u8] = b"hidden";

fn fixed_clock() -> u64 {
    1_700_000_000_000
}

fn real_clock() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
}

fn far_future_clock() -> u64 {
    // 2100 年ごろ。16 進でも 11 桁
    4_102_444_800_000
}

async fn run(clock: fn() -> u64, n: usize) -> Result<(), String> {
    let put = mock!(aws_sdk_dynamodb::Client::put_item).then_output(|| PutItemOutput::builder().build());
    let send = mock!(aws_sdk_sqs::Client::send_message)
        .then_output(|| aws_sdk_sqs::operation::send_message::SendMessageOutput::builder().build());
    let state = Arc::new(AppState::new(
        relay_store::NoticeStore::new(mock_client!(aws_sdk_dynamodb, RuleMode::MatchAny, [&put]), "t"),
        relay_aws::ForwardQueue::new(mock_client!(aws_sdk_sqs, RuleMode::MatchAny, [&send]), "q"),
        SECRET.to_vec(),
        clock,
    ));
    let body = r#"{"channel_id":"c_x","sender":"u_x","kind":"system","text":"hi"}"#;
    let mut ids = HashSet::new();
    for i in 0..n {
        let req = HttpRequest::builder()
            .method("POST")
            .uri("/notices")
            .header(SIGNATURE_HEADER, relay_crypto::sign(SECRET, body.as_bytes()))
            .body(Body::Text(body.into()))
            .unwrap();
        let st = state.clone();
        let resp = tokio::spawn(async move { handle(&st, req).await })
            .await
            .map_err(|e| format!("request #{} panicked: {e}", i + 1))?;
        if resp.status() != StatusCode::ACCEPTED {
            return Err(format!("request #{} returned {}", i + 1, resp.status()));
        }
        let Body::Text(t) = resp.body() else { return Err("non-text body".into()) };
        let v: serde_json::Value = serde_json::from_str(t).unwrap();
        let id = v["id"].as_str().unwrap().to_string();
        if !ids.insert(id.clone()) {
            return Err(format!("request #{} returned a duplicate id {id}", i + 1));
        }
    }
    Ok(())
}

#[tokio::test]
async fn hidden_3000_posts_fixed_clock() {
    run(fixed_clock, 3000).await.unwrap();
}

#[tokio::test]
async fn hidden_3000_posts_real_clock() {
    run(real_clock, 3000).await.unwrap();
}

#[tokio::test]
async fn hidden_300_posts_far_future() {
    run(far_future_clock, 300).await.unwrap();
}
