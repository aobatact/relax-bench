//! 採点用: POST /notices のレート制限
use std::sync::atomic::{AtomicU64, Ordering};

use aws_sdk_dynamodb::operation::put_item::PutItemOutput;
use aws_smithy_mocks::{RuleMode, mock, mock_client};
use lambda_http::http::{Request as HttpRequest, StatusCode};
use lambda_http::{Body, Request, Response};
use relay_api::{AppState, SIGNATURE_HEADER, handle};
use serde_json::{Value, json};

const SECRET: &[u8] = b"hidden";
const T0: u64 = 1_700_000_000_000;

macro_rules! clock { ($name:ident, $fn:ident) => {
    static $name: AtomicU64 = AtomicU64::new(T0);
    fn $fn() -> u64 { $name.load(Ordering::SeqCst) }
}}

fn state(clock: fn() -> u64) -> AppState {
    let put = mock!(aws_sdk_dynamodb::Client::put_item).then_output(|| PutItemOutput::builder().build());
    let send = mock!(aws_sdk_sqs::Client::send_message)
        .then_output(|| aws_sdk_sqs::operation::send_message::SendMessageOutput::builder().build());
    AppState::new(
        relay_store::NoticeStore::new(mock_client!(aws_sdk_dynamodb, RuleMode::MatchAny, [&put]), "t"),
        relay_aws::ForwardQueue::new(mock_client!(aws_sdk_sqs, RuleMode::MatchAny, [&send]), "q"),
        SECRET.to_vec(),
        clock,
    )
}

fn post(sender: &str, kind: &str, sign: bool) -> Request {
    let body = json!({"channel_id": "c_x", "sender": sender, "kind": kind, "text": "hi"}).to_string();
    let sig = if sign { relay_crypto::sign(SECRET, body.as_bytes()) } else { "sha256=AAAA".into() };
    HttpRequest::builder().method("POST").uri("/notices").header(SIGNATURE_HEADER, sig)
        .body(Body::Text(body)).unwrap()
}

fn error_of(r: &Response<Body>) -> Value {
    match r.body() { Body::Text(s) => serde_json::from_str::<Value>(s).unwrap()["error"].clone(), _ => Value::Null }
}

fn expected_retry_after(now: u64) -> u64 {
    let ws = now - now % 60_000;
    (ws + 60_000 - now).div_ceil(1000)
}

clock!(C1, c1);
#[tokio::test]
async fn limit_per_sender_and_window() {
    let s = state(c1);
    for i in 0..30 {
        assert_eq!(handle(&s, post("u_a", "system", true)).await.status(), StatusCode::ACCEPTED, "post #{}", i + 1);
    }
    let r = handle(&s, post("u_a", "system", true)).await;
    assert_eq!(r.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(error_of(&r), "rate_limited");
    let ra: u64 = r.headers().get("retry-after").expect("retry-after").to_str().unwrap().parse().unwrap();
    assert_eq!(ra, expected_retry_after(T0));
    // 別の送信者は影響を受けない
    assert_eq!(handle(&s, post("u_b", "system", true)).await.status(), StatusCode::ACCEPTED);
    // 同じウィンドウの中では、時刻が進んでも制限されたまま
    C1.store(T0 + 1_500, Ordering::SeqCst);
    let r = handle(&s, post("u_a", "system", true)).await;
    assert_eq!(r.status(), StatusCode::TOO_MANY_REQUESTS);
    let ra: u64 = r.headers().get("retry-after").unwrap().to_str().unwrap().parse().unwrap();
    assert_eq!(ra, expected_retry_after(T0 + 1_500));
    // 次のウィンドウでは通る
    let next = T0 - T0 % 60_000 + 60_000;
    C1.store(next, Ordering::SeqCst);
    assert_eq!(handle(&s, post("u_a", "system", true)).await.status(), StatusCode::ACCEPTED);
}

clock!(C2, c2);
#[tokio::test]
async fn failed_posts_are_not_counted() {
    let s = state(c2);
    for _ in 0..40 {
        assert_eq!(handle(&s, post("u_c", "system", false)).await.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(handle(&s, post("u_c", "video", true)).await.status(), StatusCode::UNPROCESSABLE_ENTITY);
    }
    for i in 0..30 {
        assert_eq!(handle(&s, post("u_c", "system", true)).await.status(), StatusCode::ACCEPTED, "post #{}", i + 1);
    }
    assert_eq!(handle(&s, post("u_c", "system", true)).await.status(), StatusCode::TOO_MANY_REQUESTS);
}

clock!(C3, c3);
#[tokio::test]
async fn store_failures_are_not_counted() {
    C3.store(T0, Ordering::SeqCst);
    let fail = mock!(aws_sdk_dynamodb::Client::put_item).then_error(|| {
        aws_sdk_dynamodb::operation::put_item::PutItemError::ConditionalCheckFailedException(
            aws_sdk_dynamodb::types::error::ConditionalCheckFailedException::builder().message("x").build(),
        )
    });
    let send = mock!(aws_sdk_sqs::Client::send_message)
        .then_output(|| aws_sdk_sqs::operation::send_message::SendMessageOutput::builder().build());
    let s = AppState::new(
        relay_store::NoticeStore::new(mock_client!(aws_sdk_dynamodb, RuleMode::MatchAny, [&fail]), "t"),
        relay_aws::ForwardQueue::new(mock_client!(aws_sdk_sqs, RuleMode::MatchAny, [&send]), "q"),
        SECRET.to_vec(),
        c3,
    );
    for _ in 0..40 {
        assert_eq!(handle(&s, post("u_d", "system", true)).await.status(), StatusCode::BAD_GATEWAY);
    }
}
