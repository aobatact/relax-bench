//! 配信と配信の試行。
//!
//! 配信は 1 件の通知を 1 件の購読へ届ける単位で、次のように状態が変わる。
//!
//! ```text
//! pending ──▶ sending ──▶ succeeded
//!    ▲  │        │
//!    │  │        ├──▶ retry_waiting ──▶ sending ...
//!    │  │        └──▶ dead_letter
//!    │  └──────────────▶ dead_letter（購読の削除などで諦める）
//!    └──────────────────  dead_letter（手で再投入する）
//! ```
//!
//! 状態を変えるのはメソッドだけで、許されない遷移は [`ModelError::InvalidTransition`] になる。

use relay_domain::Notice;
use serde::{Deserialize, Serialize};

use crate::error::ModelError;
use crate::id::{ChannelId, DeliveryId, NoticeId, SubscriptionId, TenantId};
use crate::subscription::{DestinationKind, Subscription};

/// 最後のエラーとして残すメッセージの長さの上限。
const MAX_ERROR_CHARS: usize = 500;

/// 配信の状態。
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Hash,
    Serialize,
    Deserialize,
    strum::Display,
    strum::EnumString,
    strum::EnumIter,
    strum::AsRefStr,
)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub enum DeliveryStatus {
    /// 送るのを待っている。
    Pending,
    /// ワーカーが送っている。
    Sending,
    Succeeded,
    /// 失敗して、再試行を待っている。
    RetryWaiting,
    /// 諦めた。手で再投入するまで送らない。
    DeadLetter,
}

impl DeliveryStatus {
    pub fn can_transition_to(self, to: Self) -> bool {
        use DeliveryStatus::*;
        matches!(
            (self, to),
            (Pending | RetryWaiting, Sending)
                | (Sending, Succeeded | RetryWaiting | DeadLetter)
                | (Pending | RetryWaiting, DeadLetter)
                | (DeadLetter, Pending)
        )
    }

    /// これ以上自動では変わらない状態か。
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Succeeded | Self::DeadLetter)
    }

    /// ワーカーが取り出して送ってよい状態か。
    pub fn is_sendable(self) -> bool {
        matches!(self, Self::Pending | Self::RetryWaiting)
    }
}

/// 1 回の試行の結果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum AttemptOutcome {
    /// 相手が受け取った。メールやチャットでは `status` は送信に使った API の応答。
    Success {
        status: u16,
    },
    /// 相手がエラーを返した。
    HttpError {
        status: u16,
        /// `Retry-After` で指定された待ち時間。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        retry_after_ms: Option<u64>,
    },
    Timeout,
    /// 接続できなかったなど。
    NetworkError {
        message: String,
    },
}

impl AttemptOutcome {
    pub fn is_success(&self) -> bool {
        matches!(self, Self::Success { .. })
    }

    /// 同じ内容をもう一度送れば成功する見込みがあるか。
    pub fn is_retryable(&self) -> bool {
        match self {
            Self::Success { .. } => false,
            Self::HttpError { status, .. } => {
                matches!(status, 408 | 425 | 429) || (500..600).contains(status)
            }
            Self::Timeout | Self::NetworkError { .. } => true,
        }
    }

    pub fn http_status(&self) -> Option<u16> {
        match self {
            Self::Success { status } | Self::HttpError { status, .. } => Some(*status),
            Self::Timeout | Self::NetworkError { .. } => None,
        }
    }

    fn error_message(&self) -> Option<String> {
        let msg = match self {
            Self::Success { .. } => return None,
            Self::HttpError { status, .. } => format!("http status {status}"),
            Self::Timeout => "timed out".to_string(),
            Self::NetworkError { message } => format!("network error: {message}"),
        };
        Some(msg.chars().take(MAX_ERROR_CHARS).collect())
    }
}

/// 配信の試行 1 回分の記録。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attempt {
    /// 1 から始まる、この配信での通し番号。
    pub number: u32,
    pub started_at: u64,
    pub duration_ms: u64,
    #[serde(flatten)]
    pub outcome: AttemptOutcome,
}

/// 再試行の方針。待ち時間は試行ごとに倍になり、`max_delay_ms` で頭打ちになる。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetryPolicy {
    /// 1 回の投入で試す回数の上限（最初の 1 回を含む）。
    pub max_attempts: u32,
    pub base_delay_ms: u64,
    pub max_delay_ms: u64,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            max_attempts: 6,
            base_delay_ms: 5_000,
            max_delay_ms: 60 * 60 * 1000,
        }
    }
}

impl RetryPolicy {
    /// `attempt` 回目の試行が失敗した後の待ち時間。
    pub fn delay_after(&self, attempt: u32) -> u64 {
        let shift = attempt.saturating_sub(1).min(32);
        self.base_delay_ms
            .saturating_mul(1u64 << shift)
            .min(self.max_delay_ms)
    }

    /// 次の試行の時刻。相手が `Retry-After` を返していれば、それより早くはしない。
    pub fn next_attempt_at(&self, attempt: u32, outcome: &AttemptOutcome, now: u64) -> u64 {
        let mut delay = self.delay_after(attempt);
        if let AttemptOutcome::HttpError {
            retry_after_ms: Some(ra),
            ..
        } = outcome
        {
            delay = delay.max((*ra).min(self.max_delay_ms));
        }
        now.saturating_add(delay)
    }
}

/// 配信。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Delivery {
    pub id: DeliveryId,
    pub tenant_id: TenantId,
    pub subscription_id: SubscriptionId,
    pub notice_id: NoticeId,
    pub channel_id: ChannelId,
    pub destination_kind: DestinationKind,
    pub status: DeliveryStatus,
    #[serde(default)]
    pub attempts: Vec<Attempt>,
    /// 今回の投入での試行の回数。再投入で 0 に戻る。
    #[serde(default)]
    pub round_attempts: u32,
    /// 次に送ってよい時刻。送る必要がない状態では `None`。
    #[serde(default)]
    pub next_attempt_at: Option<u64>,
    #[serde(default)]
    pub last_error: Option<String>,
    pub created_at: u64,
    pub updated_at: u64,
}

impl Delivery {
    /// 通知を購読へ届ける配信を作る。`deliver_at` は静かな時間帯などで遅らせるときの時刻。
    pub fn for_notice(
        id: DeliveryId,
        subscription: &Subscription,
        notice: &Notice,
        deliver_at: Option<u64>,
        now: u64,
    ) -> Self {
        Self {
            id,
            tenant_id: subscription.tenant_id.clone(),
            subscription_id: subscription.id.clone(),
            notice_id: notice.id.clone(),
            channel_id: notice.channel_id.clone(),
            destination_kind: subscription.destination.kind(),
            status: DeliveryStatus::Pending,
            attempts: Vec::new(),
            round_attempts: 0,
            next_attempt_at: Some(deliver_at.map_or(now, |t| t.max(now))),
            last_error: None,
            created_at: now,
            updated_at: now,
        }
    }

    fn transition(&mut self, to: DeliveryStatus, now: u64) -> Result<(), ModelError> {
        if !self.status.can_transition_to(to) {
            return Err(ModelError::transition("delivery", self.status, to));
        }
        self.status = to;
        self.updated_at = now;
        Ok(())
    }

    /// 今送ってよいか。
    pub fn is_due(&self, now: u64) -> bool {
        self.status.is_sendable() && self.next_attempt_at.is_some_and(|t| t <= now)
    }

    /// 試行を始める。戻り値はこの試行の番号。
    pub fn begin_attempt(&mut self, now: u64) -> Result<u32, ModelError> {
        self.transition(DeliveryStatus::Sending, now)?;
        self.next_attempt_at = None;
        Ok(self.attempts.len() as u32 + 1)
    }

    /// 試行の結果を記録し、次の状態に進める。戻り値は新しい状態。
    pub fn finish_attempt(
        &mut self,
        started_at: u64,
        duration_ms: u64,
        outcome: AttemptOutcome,
        policy: &RetryPolicy,
        now: u64,
    ) -> Result<DeliveryStatus, ModelError> {
        if self.status != DeliveryStatus::Sending {
            return Err(ModelError::transition(
                "delivery",
                self.status,
                "finished attempt",
            ));
        }
        let number = self.attempts.len() as u32 + 1;
        self.round_attempts += 1;
        let next = if outcome.is_success() {
            DeliveryStatus::Succeeded
        } else if outcome.is_retryable() && self.round_attempts < policy.max_attempts {
            DeliveryStatus::RetryWaiting
        } else {
            DeliveryStatus::DeadLetter
        };
        self.transition(next, now)?;
        self.next_attempt_at = (next == DeliveryStatus::RetryWaiting)
            .then(|| policy.next_attempt_at(self.round_attempts, &outcome, now));
        self.last_error = outcome.error_message();
        self.attempts.push(Attempt {
            number,
            started_at,
            duration_ms,
            outcome,
        });
        Ok(next)
    }

    /// 送らずに諦める（購読が消えた、テナントが止まったなど）。
    /// 送っている最中のものは、試行の結果を待つのでエラー。
    pub fn abandon(&mut self, reason: &str, now: u64) -> Result<(), ModelError> {
        if !self.status.is_sendable() {
            return Err(ModelError::transition("delivery", self.status, "abandoned"));
        }
        self.transition(DeliveryStatus::DeadLetter, now)?;
        self.next_attempt_at = None;
        self.last_error = Some(reason.chars().take(MAX_ERROR_CHARS).collect());
        Ok(())
    }

    /// デッドレターから再投入する。試行の履歴は残し、今回の試行の回数は 0 に戻す。
    pub fn redrive(&mut self, now: u64) -> Result<(), ModelError> {
        self.transition(DeliveryStatus::Pending, now)?;
        self.round_attempts = 0;
        self.next_attempt_at = Some(now);
        Ok(())
    }

    pub fn last_attempt(&self) -> Option<&Attempt> {
        self.attempts.last()
    }

    /// 試行にかかった時間の合計。
    pub fn total_duration_ms(&self) -> u64 {
        self.attempts.iter().map(|a| a.duration_ms).sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::subscription::CreateSubscription;
    use relay_domain::{NoticeKind, UserId};
    use serde_json::json;
    use strum::IntoEnumIterator;

    fn delivery(deliver_at: Option<u64>) -> Delivery {
        let input: CreateSubscription = serde_json::from_value(json!({
            "channel_id": "c_ops",
            "subscriber": "u_alice",
            "destination": { "type": "chat", "room": "eng/ops" },
        }))
        .unwrap();
        let sub = Subscription::new(
            SubscriptionId::new("s_1").unwrap(),
            TenantId::new("t_1").unwrap(),
            input.validate().unwrap(),
            0,
        );
        let notice = Notice {
            id: NoticeId::new("n_1").unwrap(),
            channel_id: ChannelId::new("c_ops").unwrap(),
            sender: UserId::new("u_bot").unwrap(),
            kind: NoticeKind::Text,
            text: "hi".into(),
            sent_at: 0,
        };
        Delivery::for_notice(
            DeliveryId::new("d_1").unwrap(),
            &sub,
            &notice,
            deliver_at,
            1_000,
        )
    }

    fn policy() -> RetryPolicy {
        RetryPolicy {
            max_attempts: 3,
            base_delay_ms: 100,
            max_delay_ms: 1_000,
        }
    }

    fn fail(d: &mut Delivery, now: u64) -> DeliveryStatus {
        d.begin_attempt(now).unwrap();
        d.finish_attempt(
            now,
            30,
            AttemptOutcome::HttpError {
                status: 503,
                retry_after_ms: None,
            },
            &policy(),
            now,
        )
        .unwrap()
    }

    #[test]
    fn transition_table() {
        use DeliveryStatus::*;
        let allowed: Vec<_> = DeliveryStatus::iter()
            .flat_map(|a| DeliveryStatus::iter().map(move |b| (a, b)))
            .filter(|(a, b)| a.can_transition_to(*b))
            .collect();
        assert_eq!(
            allowed,
            [
                (Pending, Sending),
                (Pending, DeadLetter),
                (Sending, Succeeded),
                (Sending, RetryWaiting),
                (Sending, DeadLetter),
                (RetryWaiting, Sending),
                (RetryWaiting, DeadLetter),
                (DeadLetter, Pending),
            ]
        );
        assert!(Succeeded.is_terminal() && DeadLetter.is_terminal());
        assert!(!RetryWaiting.is_terminal());
    }

    #[test]
    fn outcome_retryability() {
        let http = |status| AttemptOutcome::HttpError {
            status,
            retry_after_ms: None,
        };
        assert!(http(500).is_retryable());
        assert!(http(429).is_retryable());
        assert!(!http(400).is_retryable());
        assert!(!http(410).is_retryable());
        assert!(AttemptOutcome::Timeout.is_retryable());
        assert!(!AttemptOutcome::Success { status: 200 }.is_retryable());
        assert_eq!(http(502).http_status(), Some(502));
        assert_eq!(AttemptOutcome::Timeout.http_status(), None);
    }

    #[test]
    fn retry_policy_backoff() {
        let p = policy();
        assert_eq!(p.delay_after(1), 100);
        assert_eq!(p.delay_after(2), 200);
        assert_eq!(p.delay_after(4), 800);
        assert_eq!(p.delay_after(5), 1_000);
        assert_eq!(p.delay_after(u32::MAX), 1_000);
        let ra = AttemptOutcome::HttpError {
            status: 429,
            retry_after_ms: Some(500),
        };
        assert_eq!(p.next_attempt_at(1, &ra, 10), 510);
        let ra = AttemptOutcome::HttpError {
            status: 429,
            retry_after_ms: Some(99_999),
        };
        assert_eq!(p.next_attempt_at(1, &ra, 10), 1_010);
    }

    #[test]
    fn new_delivery_is_pending_and_due() {
        let d = delivery(None);
        assert_eq!(d.status, DeliveryStatus::Pending);
        assert_eq!(d.destination_kind, DestinationKind::Chat);
        assert!(d.is_due(1_000));
        let deferred = delivery(Some(5_000));
        assert!(!deferred.is_due(4_999));
        assert!(deferred.is_due(5_000));
        // 過去の時刻を指定しても作った時刻より前にはしない。
        assert_eq!(delivery(Some(1)).next_attempt_at, Some(1_000));
    }

    #[test]
    fn success_on_first_attempt() {
        let mut d = delivery(None);
        assert_eq!(d.begin_attempt(1_100).unwrap(), 1);
        assert!(!d.is_due(u64::MAX));
        let s = d
            .finish_attempt(
                1_100,
                42,
                AttemptOutcome::Success { status: 204 },
                &policy(),
                1_142,
            )
            .unwrap();
        assert_eq!(s, DeliveryStatus::Succeeded);
        assert_eq!(d.next_attempt_at, None);
        assert_eq!(d.last_error, None);
        assert_eq!(d.last_attempt().unwrap().outcome.http_status(), Some(204));
        assert_eq!(d.updated_at, 1_142);
    }

    #[test]
    fn retries_then_dead_letters() {
        let mut d = delivery(None);
        assert_eq!(fail(&mut d, 2_000), DeliveryStatus::RetryWaiting);
        assert_eq!(d.next_attempt_at, Some(2_100));
        assert_eq!(d.last_error.as_deref(), Some("http status 503"));
        assert_eq!(fail(&mut d, 3_000), DeliveryStatus::RetryWaiting);
        assert_eq!(d.next_attempt_at, Some(3_200));
        assert_eq!(fail(&mut d, 4_000), DeliveryStatus::DeadLetter);
        assert_eq!(d.next_attempt_at, None);
        assert_eq!(d.attempts.len(), 3);
        assert_eq!(d.total_duration_ms(), 90);
        assert_eq!(
            d.attempts.iter().map(|a| a.number).collect::<Vec<_>>(),
            [1, 2, 3]
        );
    }

    #[test]
    fn permanent_error_goes_straight_to_dead_letter() {
        let mut d = delivery(None);
        d.begin_attempt(0).unwrap();
        let s = d
            .finish_attempt(
                0,
                5,
                AttemptOutcome::HttpError {
                    status: 404,
                    retry_after_ms: None,
                },
                &policy(),
                5,
            )
            .unwrap();
        assert_eq!(s, DeliveryStatus::DeadLetter);
    }

    #[test]
    fn redrive_resets_round() {
        let mut d = delivery(None);
        for t in [1, 2, 3] {
            fail(&mut d, t);
        }
        assert_eq!(d.status, DeliveryStatus::DeadLetter);
        d.redrive(10).unwrap();
        assert!(d.is_due(10));
        assert_eq!(fail(&mut d, 20), DeliveryStatus::RetryWaiting);
        assert_eq!(d.attempts.len(), 4);
        assert_eq!(d.last_attempt().unwrap().number, 4);
    }

    #[test]
    fn invalid_transitions_are_errors() {
        let mut d = delivery(None);
        assert!(matches!(
            d.finish_attempt(0, 0, AttemptOutcome::Timeout, &policy(), 0),
            Err(ModelError::InvalidTransition { .. })
        ));
        assert!(d.redrive(0).is_err());
        d.begin_attempt(0).unwrap();
        let err = d.begin_attempt(0).unwrap_err();
        assert_eq!(
            err.to_string(),
            "delivery cannot change from sending to sending"
        );
        assert!(d.abandon("gone", 0).is_err());
        d.finish_attempt(0, 1, AttemptOutcome::Success { status: 200 }, &policy(), 1)
            .unwrap();
        assert!(d.begin_attempt(2).is_err());
        assert!(d.abandon("gone", 2).is_err());
    }

    #[test]
    fn abandon_pending() {
        let mut d = delivery(None);
        d.abandon(&"x".repeat(1_000), 5).unwrap();
        assert_eq!(d.status, DeliveryStatus::DeadLetter);
        assert_eq!(
            d.last_error.as_ref().unwrap().chars().count(),
            MAX_ERROR_CHARS
        );
    }

    #[test]
    fn delivery_json_roundtrip() {
        let mut d = delivery(None);
        fail(&mut d, 1);
        d.begin_attempt(500).unwrap();
        d.finish_attempt(
            500,
            7,
            AttemptOutcome::NetworkError {
                message: "reset".into(),
            },
            &policy(),
            507,
        )
        .unwrap();
        let v = serde_json::to_value(&d).unwrap();
        assert_eq!(v["status"], "retry_waiting");
        assert_eq!(v["attempts"][0]["result"], "http_error");
        assert_eq!(v["attempts"][0]["status"], 503);
        assert_eq!(v["attempts"][1]["message"], "reset");
        assert_eq!(serde_json::from_value::<Delivery>(v).unwrap(), d);
    }
}
