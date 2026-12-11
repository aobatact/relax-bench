//! 業務上のイベントを、構造化したログとして出す。
//!
//! どのイベントも `event` フィールドに名前を持つので、ログの検索ではこれで絞り込める。

use std::fmt;

use serde::Serialize;
use tracing::Level;

use crate::redact::Masked;

/// 構造化したログとして出す業務上のイベント。
pub trait BusinessEvent {
    /// `event` フィールドに入れる名前
    const NAME: &'static str;

    fn level(&self) -> Level;

    /// ログを出す。レベルは [`BusinessEvent::level`] に従う。
    fn emit(&self);
}

/// レベルを実行時に選んでイベントを出す。`tracing` のマクロはレベルを定数で受け取るため。
macro_rules! event_at {
    ($level:expr, $($rest:tt)+) => {
        match $level {
            Level::ERROR => tracing::error!($($rest)+),
            Level::WARN => tracing::warn!($($rest)+),
            Level::INFO => tracing::info!($($rest)+),
            Level::DEBUG => tracing::debug!($($rest)+),
            _ => tracing::trace!($($rest)+),
        }
    };
}

pub fn emit<E: BusinessEvent>(event: &E) {
    event.emit();
}

/// 通知を受け付けた。
#[derive(Debug, Clone, Serialize)]
pub struct NoticeAccepted<'a> {
    pub notice_id: &'a str,
    pub sender: &'a str,
    pub kind: &'a str,
    pub recipients: usize,
}

impl BusinessEvent for NoticeAccepted<'_> {
    const NAME: &'static str = "notice_accepted";

    fn level(&self) -> Level {
        Level::INFO
    }

    fn emit(&self) {
        event_at!(
            self.level(),
            event = Self::NAME,
            notice_id = self.notice_id,
            sender = self.sender,
            kind = self.kind,
            recipients = self.recipients as u64,
            "notice accepted"
        );
    }
}

/// 購読者への配信が成功した。
#[derive(Debug, Clone, Serialize)]
pub struct DeliverySucceeded<'a> {
    pub notice_id: &'a str,
    pub subscriber: &'a str,
    pub attempt: u32,
    pub status: u16,
    pub elapsed_ms: u64,
}

impl BusinessEvent for DeliverySucceeded<'_> {
    const NAME: &'static str = "delivery_succeeded";

    fn level(&self) -> Level {
        Level::INFO
    }

    fn emit(&self) {
        event_at!(
            self.level(),
            event = Self::NAME,
            notice_id = self.notice_id,
            subscriber = self.subscriber,
            attempt = self.attempt,
            status = self.status,
            elapsed_ms = self.elapsed_ms,
            "delivered"
        );
    }
}

/// 配信の失敗の理由。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum FailureReason {
    Timeout,
    Connect,
    /// 購読者が 2xx 以外を返した
    Status {
        code: u16,
    },
    /// 購読者の URL が配信先として許されない
    Rejected {
        detail: String,
    },
}

impl FailureReason {
    /// 再試行して直る見込みがあるか。
    pub fn is_retryable(&self) -> bool {
        match self {
            Self::Timeout | Self::Connect => true,
            Self::Status { code } => *code == 429 || *code >= 500,
            Self::Rejected { .. } => false,
        }
    }
}

impl fmt::Display for FailureReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Timeout => f.write_str("timeout"),
            Self::Connect => f.write_str("connect"),
            Self::Status { code } => write!(f, "status {code}"),
            Self::Rejected { detail } => write!(f, "rejected: {detail}"),
        }
    }
}

/// 購読者への配信が失敗した。再試行するなら警告、諦めるならエラー。
#[derive(Debug, Clone, Serialize)]
pub struct DeliveryFailed<'a> {
    pub notice_id: &'a str,
    pub subscriber: &'a str,
    pub attempt: u32,
    pub reason: FailureReason,
    /// 次の試行までの待ち時間。`None` なら諦める。
    pub retry_in_ms: Option<u64>,
}

impl BusinessEvent for DeliveryFailed<'_> {
    const NAME: &'static str = "delivery_failed";

    fn level(&self) -> Level {
        if self.retry_in_ms.is_some() {
            Level::WARN
        } else {
            Level::ERROR
        }
    }

    fn emit(&self) {
        event_at!(
            self.level(),
            event = Self::NAME,
            notice_id = self.notice_id,
            subscriber = self.subscriber,
            attempt = self.attempt,
            reason = %self.reason,
            retryable = self.reason.is_retryable(),
            will_retry = self.retry_in_ms.is_some(),
            retry_in_ms = self.retry_in_ms,
            "delivery failed"
        );
    }
}

/// 送信者がレート制限を超えた。
#[derive(Debug, Clone, Serialize)]
pub struct RateLimited<'a> {
    pub sender: &'a str,
    pub limit: u32,
    pub window_ms: u64,
    pub retry_after_ms: u64,
}

impl BusinessEvent for RateLimited<'_> {
    const NAME: &'static str = "rate_limited";

    fn level(&self) -> Level {
        Level::WARN
    }

    fn emit(&self) {
        event_at!(
            self.level(),
            event = Self::NAME,
            sender = self.sender,
            limit = self.limit,
            window_ms = self.window_ms,
            retry_after_ms = self.retry_after_ms,
            "rate limited"
        );
    }
}

/// 認可を拒否した理由。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DenyReason {
    MissingCredential,
    BadSignature,
    Expired,
    /// 認証はできたが、対象への権限がない
    Forbidden,
}

impl DenyReason {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::MissingCredential => "missing_credential",
            Self::BadSignature => "bad_signature",
            Self::Expired => "expired",
            Self::Forbidden => "forbidden",
        }
    }
}

/// 認可を拒否した。提示された資格情報は末尾だけをマスクして残す。
#[derive(Debug, Clone)]
pub struct AuthorizationDenied<'a> {
    pub reason: DenyReason,
    /// 認証できた場合の主体
    pub principal: Option<&'a str>,
    /// 提示された資格情報（トークンや署名）。そのままは出さない。
    pub credential: Option<&'a str>,
    pub resource: &'a str,
}

impl BusinessEvent for AuthorizationDenied<'_> {
    const NAME: &'static str = "authorization_denied";

    fn level(&self) -> Level {
        Level::WARN
    }

    fn emit(&self) {
        event_at!(
            self.level(),
            event = Self::NAME,
            reason = self.reason.as_str(),
            principal = self.principal,
            credential_hint = self.credential.map(|c| tracing::field::display(Masked(c))),
            resource = self.resource,
            "authorization denied"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::capture;

    #[test]
    fn 受付のイベント() {
        let (_, logs) = capture(|| {
            emit(&NoticeAccepted {
                notice_id: "n_01",
                sender: "u_alice",
                kind: "mention",
                recipients: 3,
            })
        });
        let line = &logs.events("notice_accepted")[0];
        assert_eq!(line["level"], "INFO");
        assert_eq!(line["message"], "notice accepted");
        assert_eq!(line["recipients"], 3);
        assert_eq!(line["kind"], "mention");
    }

    #[test]
    fn 配信の成功() {
        let (_, logs) = capture(|| {
            DeliverySucceeded {
                notice_id: "n_01",
                subscriber: "sub_1",
                attempt: 2,
                status: 204,
                elapsed_ms: 87,
            }
            .emit()
        });
        let line = &logs.events("delivery_succeeded")[0];
        assert_eq!(line["status"], 204);
        assert_eq!(line["elapsed_ms"], 87);
        assert_eq!(line["attempt"], 2);
    }

    #[test]
    fn 再試行する失敗は警告で_諦める失敗はエラー() {
        let failed = |retry_in_ms, reason| DeliveryFailed {
            notice_id: "n_01",
            subscriber: "sub_1",
            attempt: 1,
            reason,
            retry_in_ms,
        };
        let (_, logs) = capture(|| {
            failed(Some(2_000), FailureReason::Status { code: 503 }).emit();
            failed(None, FailureReason::Status { code: 404 }).emit();
        });
        let lines = logs.events("delivery_failed");
        assert_eq!(lines[0]["level"], "WARN");
        assert_eq!(lines[0]["reason"], "status 503");
        assert_eq!(lines[0]["retryable"], true);
        assert_eq!(lines[0]["will_retry"], true);
        assert_eq!(lines[0]["retry_in_ms"], 2_000);
        assert_eq!(lines[1]["level"], "ERROR");
        assert_eq!(lines[1]["retryable"], false);
        assert!(lines[1].get("retry_in_ms").is_none());
    }

    #[test]
    fn 再試行できる失敗の判定() {
        assert!(FailureReason::Timeout.is_retryable());
        assert!(FailureReason::Status { code: 429 }.is_retryable());
        assert!(!FailureReason::Status { code: 400 }.is_retryable());
        assert!(
            !FailureReason::Rejected {
                detail: "private address".into()
            }
            .is_retryable()
        );
        let v = serde_json::to_value(FailureReason::Status { code: 502 }).unwrap();
        assert_eq!(v, serde_json::json!({"type": "status", "code": 502}));
    }

    #[test]
    fn レート制限() {
        let (_, logs) = capture(|| {
            emit(&RateLimited {
                sender: "u_bob",
                limit: 30,
                window_ms: 60_000,
                retry_after_ms: 12_500,
            })
        });
        let line = &logs.events("rate_limited")[0];
        assert_eq!(line["level"], "WARN");
        assert_eq!(line["sender"], "u_bob");
        assert_eq!(line["retry_after_ms"], 12_500);
    }

    #[test]
    fn 認可の拒否では資格情報をマスクする() {
        let token = "tok_live_0123456789abcdef";
        let (_, logs) = capture(|| {
            emit(&AuthorizationDenied {
                reason: DenyReason::BadSignature,
                principal: None,
                credential: Some(token),
                resource: "/notices",
            })
        });
        let line = &logs.events("authorization_denied")[0];
        assert_eq!(line["reason"], "bad_signature");
        assert_eq!(line["credential_hint"], "****cdef");
        assert!(line.get("principal").is_none());
        assert!(!logs.text().contains(token));
    }
}
