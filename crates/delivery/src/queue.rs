//! メールとチャットの送り手。
//!
//! メールの送信とチャットへの投稿は、それぞれ別のコンポーネントが SQS のキューから取り出して行う。
//! ここではテンプレートで作った件名と本文を [`ForwardMessage`] にしてキューに積むまでを 1 回の試行とする。
//! 受け手が積んだ元を確かめられるよう、本文の署名をメッセージ属性につける。

use aws_sdk_sqs::Client;
use aws_sdk_sqs::types::MessageAttributeValue;
use relay_model::{AttemptOutcome, DeliveryId, Destination, NoticeId, TenantId};
use serde::{Deserialize, Serialize};

use crate::notice::BoxFuture;
use crate::transport::{Outgoing, Transport, misrouted};

/// 本文の署名を入れるメッセージ属性。
pub const SIGNATURE_ATTRIBUTE: &str = "signature";

/// キューに積むメッセージの本文。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForwardMessage {
    pub delivery_id: DeliveryId,
    pub tenant_id: TenantId,
    pub notice_id: NoticeId,
    pub attempt: u32,
    /// メールかチャットの配信先。Webhook の秘密を含むことはない。
    pub destination: Destination,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
    pub body: String,
}

/// 1 つのキューに積む送り手。メール用とチャット用で別々に作る。
#[derive(Debug, Clone)]
pub struct QueueSender {
    client: Client,
    queue_url: String,
    signing_key: Vec<u8>,
}

impl QueueSender {
    pub fn new(client: Client, queue_url: impl Into<String>, signing_key: Vec<u8>) -> Self {
        Self {
            client,
            queue_url: queue_url.into(),
            signing_key,
        }
    }

    fn is_fifo(&self) -> bool {
        self.queue_url.ends_with(".fifo")
    }

    async fn enqueue(&self, out: Outgoing<'_>) -> AttemptOutcome {
        if matches!(out.destination, Destination::Webhook { .. }) {
            return misrouted("queue", out.destination);
        }
        let d = out.delivery;
        let message = ForwardMessage {
            delivery_id: d.id.clone(),
            tenant_id: d.tenant_id.clone(),
            notice_id: d.notice_id.clone(),
            attempt: out.attempt,
            destination: out.destination.clone(),
            subject: out.message.subject.clone(),
            body: out.message.body.clone(),
        };
        let body = serde_json::to_string(&message).expect("forward message serializes");
        let signature = relay_crypto::sign(&self.signing_key, body.as_bytes());
        let attribute = MessageAttributeValue::builder()
            .data_type("String")
            .string_value(signature)
            .build()
            .expect("data type is set");
        let mut req = self
            .client
            .send_message()
            .queue_url(&self.queue_url)
            .message_body(body)
            .message_attributes(SIGNATURE_ATTRIBUTE, attribute);
        if self.is_fifo() {
            // 同じ購読への配信の順序を保ち、同じ試行を二度積まない。
            req = req
                .message_group_id(d.subscription_id.as_str())
                .message_deduplication_id(format!("{}-{}", d.id, out.attempt));
        }
        match req.send().await {
            Ok(_) => AttemptOutcome::Success { status: 200 },
            Err(e) => {
                let message = aws_sdk_sqs::error::DisplayErrorContext(&e).to_string();
                tracing::warn!(queue = %self.queue_url, error = %message, "failed to enqueue");
                AttemptOutcome::NetworkError { message }
            }
        }
    }
}

impl Transport for QueueSender {
    fn send<'a>(&'a self, out: Outgoing<'a>) -> BoxFuture<'a, AttemptOutcome> {
        Box::pin(self.enqueue(out))
    }
}

#[cfg(test)]
mod tests {
    use relay_model::{Delivery, Subscription};
    use relay_template::RenderedMessage;
    use relay_test_util::FIXED_NOW;
    use relay_test_util::fixture::{chat_subscription, delivery, email_subscription, notice};
    use relay_test_util::sqs::{client, send_recorder, send_throttled};

    use super::*;

    /// `sub` への配信の `attempt` 回目を `url` のキューに積む。
    async fn send(
        rule: &aws_smithy_mocks::Rule,
        url: &str,
        sub: &Subscription,
        attempt: u32,
    ) -> (Delivery, AttemptOutcome) {
        let sender = QueueSender::new(client(&[rule]), url, b"forward-key".to_vec());
        let d = delivery(sub, &notice());
        let msg = RenderedMessage {
            subject: Some("[ops] hello".into()),
            body: "<p>hello</p>".into(),
        };
        let out = Outgoing {
            delivery: &d,
            attempt,
            destination: &sub.destination,
            message: &msg,
            now: FIXED_NOW,
        };
        let outcome = sender.send(out).await;
        (d, outcome)
    }

    #[tokio::test]
    async fn enqueues_signed_message_to_fifo_queue() {
        let (rule, sent) = send_recorder();
        let sub = email_subscription();
        let (d, outcome) = send(&rule, "https://sqs/email.fifo", &sub, 1).await;
        assert_eq!(outcome, AttemptOutcome::Success { status: 200 });

        let m = sent.only();
        assert_eq!(m.queue_url, "https://sqs/email.fifo");
        assert_eq!(m.group_id.as_deref(), Some(sub.id.as_str()));
        assert_eq!(m.dedup_id, Some(format!("{}-1", d.id)));
        let body: ForwardMessage = serde_json::from_str(&m.body).unwrap();
        assert_eq!(body.delivery_id, d.id);
        assert_eq!(body.destination, sub.destination);
        assert_eq!(body.subject.as_deref(), Some("[ops] hello"));
        assert_eq!(body.body, "<p>hello</p>");
    }

    #[tokio::test]
    async fn standard_queue_has_no_group() {
        let (rule, sent) = send_recorder();
        let (_, outcome) = send(&rule, "https://sqs/chat", &chat_subscription(), 3).await;
        assert!(outcome.is_success());
        let m = sent.only();
        assert_eq!((m.group_id, m.dedup_id), (None, None));
    }

    #[tokio::test]
    async fn throttling_is_retryable() {
        let rule = send_throttled();
        let (_, outcome) = send(&rule, "https://sqs/chat", &chat_subscription(), 1).await;
        assert!(matches!(outcome, AttemptOutcome::NetworkError { .. }));
        assert!(outcome.is_retryable());
    }
}
