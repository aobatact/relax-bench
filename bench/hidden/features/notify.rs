//! 採点用: NotifyClient::post_with_retry
use std::time::{Duration, Instant};

use relay_domain::{ChannelId, Notice, NoticeId, NoticeKind, UserId};
use relay_notify::{ClientError, NotifyClient, Posted};
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

fn notice() -> Notice {
    Notice {
        id: NoticeId::new("n_1").unwrap(),
        channel_id: ChannelId::new("c_ops").unwrap(),
        sender: UserId::new("u_a").unwrap(),
        kind: NoticeKind::Text,
        text: "hi".into(),
        sent_at: 1,
    }
}

fn ok() -> ResponseTemplate {
    ResponseTemplate::new(201).set_body_json(serde_json::json!({"remote_id": "r-1"}))
}

async fn server_with(first: ResponseTemplate, times: u64) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST")).respond_with(first).up_to_n_times(times).with_priority(1).mount(&server).await;
    Mock::given(method("POST")).respond_with(ok()).with_priority(2).mount(&server).await;
    server
}

async fn count(server: &MockServer) -> usize {
    server.received_requests().await.unwrap().len()
}

#[tokio::test]
async fn retries_429_capped_by_max_wait() {
    let server = server_with(ResponseTemplate::new(429).insert_header("retry-after", "7"), 2).await;
    let c = NotifyClient::new(server.uri(), "t");
    let t = Instant::now();
    let r = c.post_with_retry(&notice(), 3, Duration::from_millis(50)).await.unwrap();
    assert_eq!(r, Posted { remote_id: "r-1".into() });
    let e = t.elapsed();
    assert!(e >= Duration::from_millis(100) && e < Duration::from_secs(2), "{e:?}");
    assert_eq!(count(&server).await, 3);
}

#[tokio::test]
async fn retries_429_uses_retry_after_when_shorter() {
    let server = server_with(ResponseTemplate::new(429).insert_header("retry-after", "1"), 1).await;
    let c = NotifyClient::new(server.uri(), "t");
    let t = Instant::now();
    c.post_with_retry(&notice(), 2, Duration::from_secs(5)).await.unwrap();
    let e = t.elapsed();
    assert!(e >= Duration::from_millis(950) && e < Duration::from_secs(3), "{e:?}");
}

#[tokio::test]
async fn retries_429_without_header_waits_max_wait() {
    let server = server_with(ResponseTemplate::new(429), 1).await;
    let c = NotifyClient::new(server.uri(), "t");
    let t = Instant::now();
    c.post_with_retry(&notice(), 2, Duration::from_millis(60)).await.unwrap();
    assert!(t.elapsed() >= Duration::from_millis(60));
}

#[tokio::test]
async fn retries_5xx() {
    let server = server_with(ResponseTemplate::new(503), 2).await;
    let c = NotifyClient::new(server.uri(), "t");
    c.post_with_retry(&notice(), 3, Duration::from_millis(10)).await.unwrap();
    assert_eq!(count(&server).await, 3);
}

#[tokio::test]
async fn gives_up_with_last_error() {
    let server = server_with(ResponseTemplate::new(503).set_body_string("down"), 100).await;
    let c = NotifyClient::new(server.uri(), "t");
    match c.post_with_retry(&notice(), 3, Duration::from_millis(10)).await {
        Err(ClientError::Status { status: 503, .. }) => {}
        other => panic!("unexpected: {other:?}"),
    }
    assert_eq!(count(&server).await, 3);
}

#[tokio::test]
async fn single_attempt() {
    let server = server_with(ResponseTemplate::new(503), 100).await;
    let c = NotifyClient::new(server.uri(), "t");
    assert!(c.post_with_retry(&notice(), 1, Duration::from_millis(10)).await.is_err());
    assert_eq!(count(&server).await, 1);
}

#[tokio::test]
async fn no_retry_on_4xx() {
    let server = server_with(ResponseTemplate::new(400), 100).await;
    let c = NotifyClient::new(server.uri(), "t");
    assert!(matches!(c.post_with_retry(&notice(), 3, Duration::from_millis(10)).await, Err(ClientError::Status { status: 400, .. })));
    assert_eq!(count(&server).await, 1);
}

#[tokio::test]
async fn no_retry_on_decode_error() {
    let server = server_with(ResponseTemplate::new(200).set_body_string("not json"), 100).await;
    let c = NotifyClient::new(server.uri(), "t");
    assert!(matches!(c.post_with_retry(&notice(), 3, Duration::from_millis(10)).await, Err(ClientError::Decode(_))));
    assert_eq!(count(&server).await, 1);
}

#[tokio::test]
async fn no_retry_on_connection_error() {
    let c = NotifyClient::new("http://127.0.0.1:9", "t");
    let t = Instant::now();
    assert!(matches!(c.post_with_retry(&notice(), 3, Duration::from_secs(1)).await, Err(ClientError::Http(_))));
    assert!(t.elapsed() < Duration::from_millis(900));
}
