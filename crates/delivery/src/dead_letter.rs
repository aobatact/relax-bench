//! デッドレターになった配信の後始末。
//!
//! 監査イベントを残し、設定されていればデッドレターキューにも積む。運用者はキューを見て原因を調べ、
//! API から配信をやり直す（`delivery.redriven`）。どちらも失敗しても配信の状態は戻さない。

use std::str::FromStr;

use aws_sdk_sqs::Client;
use relay_dynamo::AuditRepo;
use relay_model::{Actor, AuditAction, AuditEvent, AuditTarget, Delivery};
use serde::{Deserialize, Serialize};

use crate::error::DeliveryError;
use crate::ids;

/// 監査イベントの操作の名前。
pub const DEAD_LETTER_ACTION: &str = "delivery.dead_lettered";
/// 監査イベントの主体に入れるコンポーネント名。
pub const COMPONENT: &str = "delivery-worker";

/// デッドレターキューに積むメッセージの本文。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeadLetterRecord {
    pub delivery: Delivery,
    pub reason: String,
    pub at: u64,
}

/// デッドレターキュー。
#[derive(Debug, Clone)]
pub struct DeadLetterQueue {
    client: Client,
    url: String,
}

impl DeadLetterQueue {
    pub fn new(client: Client, url: impl Into<String>) -> Self {
        Self {
            client,
            url: url.into(),
        }
    }

    async fn push(&self, record: &DeadLetterRecord) -> Result<(), DeliveryError> {
        let body = serde_json::to_string(record).expect("dead letter record serializes");
        self.client
            .send_message()
            .queue_url(&self.url)
            .message_body(body)
            .send()
            .await
            .map_err(|e| {
                DeliveryError::Queue(aws_sdk_sqs::error::DisplayErrorContext(e).to_string())
            })?;
        Ok(())
    }
}

/// デッドレターになった配信の後始末をする。
#[derive(Debug, Clone, Default)]
pub struct DeadLetters {
    audit: Option<AuditRepo>,
    queue: Option<DeadLetterQueue>,
}

impl DeadLetters {
    /// 何もしない後始末。
    pub fn none() -> Self {
        Self::default()
    }

    pub fn with_audit(mut self, repo: AuditRepo) -> Self {
        self.audit = Some(repo);
        self
    }

    pub fn with_queue(mut self, queue: DeadLetterQueue) -> Self {
        self.queue = Some(queue);
        self
    }

    /// 後始末をする。失敗はログに残して続ける（配信の状態はすでに保存してある）。
    pub async fn handle(&self, delivery: &Delivery, now: u64) {
        let reason = delivery.last_error.clone().unwrap_or_default();
        if let Some(repo) = &self.audit {
            match audit_event(delivery, now) {
                Some(event) => {
                    if let Err(e) = repo.record(&event).await {
                        tracing::error!(id = %delivery.id, error = %e, "failed to audit dead letter");
                    }
                }
                None => tracing::warn!(
                    id = %delivery.id,
                    action = DEAD_LETTER_ACTION,
                    "audit action is not defined; dead letter is not audited"
                ),
            }
        }
        if let Some(queue) = &self.queue {
            let record = DeadLetterRecord {
                delivery: delivery.clone(),
                reason,
                at: now,
            };
            if let Err(e) = queue.push(&record).await {
                tracing::error!(id = %delivery.id, error = %e, "failed to push dead letter");
            }
        }
    }
}

/// デッドレターの監査イベント。操作 [`DEAD_LETTER_ACTION`] がモデルにまだなければ `None`。
pub fn audit_event(delivery: &Delivery, now: u64) -> Option<AuditEvent> {
    let action = AuditAction::from_str(DEAD_LETTER_ACTION).ok()?;
    let event = AuditEvent::new(
        ids::dead_letter_event_id(&delivery.id, delivery.attempts.len()),
        delivery.tenant_id.clone(),
        Actor::system(COMPONENT),
        action,
        AuditTarget::Delivery(delivery.id.clone()),
        now,
    )
    .ok()?;
    let diff = serde_json::json!({
        "status": { "after": delivery.status },
        "last_error": { "after": delivery.last_error },
        "attempts": { "after": delivery.attempts.len() },
    });
    Some(AuditEvent { diff, ..event })
}

#[cfg(test)]
mod tests {
    use relay_test_util::FIXED_NOW;
    use relay_test_util::fixture::{chat_subscription, delivery, fail_attempts, notice};
    use relay_test_util::sqs::{client, send_queue_missing, send_recorder};

    use super::*;

    fn dead() -> Delivery {
        let mut d = delivery(&chat_subscription(), &notice());
        fail_attempts(&mut d, 6);
        assert!(d.status.is_terminal());
        d
    }

    #[tokio::test]
    async fn pushes_record_to_queue() {
        let (rule, sent) = send_recorder();
        let dl = DeadLetters::none()
            .with_queue(DeadLetterQueue::new(client(&[&rule]), "https://sqs/dlq"));
        let d = dead();
        dl.handle(&d, FIXED_NOW).await;
        let m = sent.only();
        assert_eq!(m.queue_url, "https://sqs/dlq");
        let record: DeadLetterRecord = serde_json::from_str(&m.body).unwrap();
        assert_eq!(record.delivery, d);
        assert_eq!(record.reason, "http status 503");
    }

    #[tokio::test]
    async fn queue_failure_is_not_fatal() {
        let rule = send_queue_missing();
        let dl = DeadLetters::none()
            .with_queue(DeadLetterQueue::new(client(&[&rule]), "https://sqs/dlq"));
        dl.handle(&dead(), FIXED_NOW).await;
        assert_eq!(rule.num_calls(), 1);
    }
}
