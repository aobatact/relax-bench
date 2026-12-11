//! SQS のモック。転送キューや配信キューに積むところのテストで使う。

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use aws_sdk_sqs::Client;
use aws_sdk_sqs::operation::send_message::{SendMessageError, SendMessageOutput};
use aws_sdk_sqs::types::error::{QueueDoesNotExist, RequestThrottled};
use aws_smithy_mocks::{Rule, RuleMode, mock, mock_client};

use crate::recorded::Recorded;

/// テストで使うキューの URL。
pub const TEST_QUEUE_URL: &str = "https://sqs/q.fifo";

/// ルールを順に関係なく当てはめるクライアント。
pub fn client(rules: &[&Rule]) -> Client {
    mock_client!(aws_sdk_sqs, RuleMode::MatchAny, rules)
}

/// SendMessage が成功し、`message_id` を返す。
pub fn send_ok(message_id: &str) -> Rule {
    let id = message_id.to_string();
    mock!(Client::send_message)
        .then_output(move || SendMessageOutput::builder().message_id(id.clone()).build())
}

/// SendMessage が失敗する（キューがない）。設定の誤りを想定したテストに使う。
pub fn send_queue_missing() -> Rule {
    mock!(Client::send_message).then_error(|| {
        let e = QueueDoesNotExist::builder()
            .message("queue does not exist")
            .build();
        SendMessageError::QueueDoesNotExist(e)
    })
}

/// SendMessage がスロットリングで失敗する。
pub fn send_throttled() -> Rule {
    mock!(Client::send_message)
        .then_error(|| SendMessageError::RequestThrottled(RequestThrottled::builder().build()))
}

/// 積まれたメッセージ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SentMessage {
    pub queue_url: String,
    pub body: String,
    pub group_id: Option<String>,
    pub dedup_id: Option<String>,
}

/// 成功する SendMessage と、積まれたメッセージの記録。メッセージ ID は `msg-1`、`msg-2` … と振る。
pub fn send_recorder() -> (Rule, Recorded<SentMessage>) {
    let recorded = Recorded::default();
    let sink = recorded.clone();
    let seq = Arc::new(AtomicUsize::new(0));
    let rule = mock!(Client::send_message).then_compute_output(move |req| {
        sink.push(SentMessage {
            queue_url: req.queue_url().unwrap_or_default().to_string(),
            body: req.message_body().unwrap_or_default().to_string(),
            group_id: req.message_group_id().map(str::to_string),
            dedup_id: req.message_deduplication_id().map(str::to_string),
        });
        let n = seq.fetch_add(1, Ordering::Relaxed) + 1;
        SendMessageOutput::builder()
            .message_id(format!("msg-{n}"))
            .build()
    });
    (rule, recorded)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn send_ok_and_failures() {
        let ok = send_ok("q-1");
        let out = client(&[&ok]).send_message().send().await.unwrap();
        assert_eq!(out.message_id(), Some("q-1"));

        let missing = send_queue_missing();
        let err = client(&[&missing]).send_message().send().await.unwrap_err();
        assert!(err.into_service_error().is_queue_does_not_exist());
        let throttled = send_throttled();
        let err = client(&[&throttled])
            .send_message()
            .send()
            .await
            .unwrap_err();
        assert!(err.into_service_error().is_request_throttled());
    }

    #[tokio::test]
    async fn recorder_keeps_messages_in_order() {
        let (rule, sent) = send_recorder();
        let c = client(&[&rule]);
        for i in 0..2 {
            let req = c
                .send_message()
                .queue_url(TEST_QUEUE_URL)
                .message_body(format!(r#"{{"n":{i}}}"#))
                .message_group_id("c_ops")
                .message_deduplication_id(format!("n_{i}"));
            let out = req.send().await.unwrap();
            assert_eq!(out.message_id(), Some(format!("msg-{}", i + 1).as_str()));
        }
        let all = sent.all();
        assert_eq!(all[0].group_id.as_deref(), Some("c_ops"));
        assert_eq!(all[1].dedup_id.as_deref(), Some("n_1"));
        assert_eq!(all[1].body, r#"{"n":1}"#);
        assert_eq!(all[0].queue_url, TEST_QUEUE_URL);
    }
}
