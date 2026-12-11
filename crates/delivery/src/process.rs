//! 1 件の配信を進める。
//!
//! 読む → 送信中にして保存する → 送る → 結果を記録して次の状態（完了 / 再試行待ち / デッドレター）で保存する。
//! 保存はどれも楽観的ロックなので、ほかのワーカーが同じ配信を先に進めていれば
//! [`ProcessOutcome::Contended`] になり、このワーカーは手を引く。

use std::sync::Arc;

use relay_dynamo::{DeliveryRepo, RepoError, SubscriptionRepo, Versioned};
use relay_model::{
    AttemptOutcome, Delivery, DeliveryId, DeliveryStatus, RetryPolicy, Subscription,
};
use relay_telemetry::{DeliveryFailed, DeliverySucceeded, FailureReason, delivery_span, emit};
use relay_template::{ChannelInfo, RenderedMessage, TemplateRegistry};
use tracing::Instrument;

use crate::dead_letter::DeadLetters;
use crate::error::DeliveryError;
use crate::notice::NoticeSource;
use crate::transport::{Outgoing, Transports, target_for};

/// 1 件の配信を進めた結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProcessOutcome {
    /// 1 回試して、この状態になった。
    Attempted(DeliveryStatus),
    /// 送れる見込みがないので、試さずにデッドレターにした。
    Abandoned { reason: String },
    /// すでに完了かデッドレター。
    AlreadyFinished(DeliveryStatus),
    /// まだ送る時刻ではない。
    NotDue { next_attempt_at: Option<u64> },
    /// ほかのワーカーが処理中か、先に進めた。
    Contended,
}

impl ProcessOutcome {
    /// ログやメトリクスに使う短い名前。
    pub fn label(&self) -> &'static str {
        match self {
            Self::Attempted(DeliveryStatus::Succeeded) => "succeeded",
            Self::Attempted(DeliveryStatus::RetryWaiting) => "retry_waiting",
            Self::Attempted(_) | Self::Abandoned { .. } => "dead_letter",
            Self::AlreadyFinished(_) => "already_finished",
            Self::NotDue { .. } => "not_due",
            Self::Contended => "contended",
        }
    }
}

/// 送る前にそろえるもの。
struct Prepared {
    subscription: Subscription,
    message: RenderedMessage,
}

/// 送る前の準備の結果。
enum Preparation {
    Ready(Box<Prepared>),
    /// 送れる見込みがない。理由をつけてデッドレターにする。
    Hopeless(String),
}

/// 配信を進めるのに使うもの一式。
pub struct Processor {
    deliveries: DeliveryRepo,
    subscriptions: SubscriptionRepo,
    notices: Arc<dyn NoticeSource>,
    templates: Arc<TemplateRegistry>,
    transports: Transports,
    dead_letters: DeadLetters,
    policy: RetryPolicy,
    clock: fn() -> u64,
}

impl Processor {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        deliveries: DeliveryRepo,
        subscriptions: SubscriptionRepo,
        notices: Arc<dyn NoticeSource>,
        templates: Arc<TemplateRegistry>,
        transports: Transports,
        dead_letters: DeadLetters,
        policy: RetryPolicy,
        clock: fn() -> u64,
    ) -> Self {
        Self {
            deliveries,
            subscriptions,
            notices,
            templates,
            transports,
            dead_letters,
            policy,
            clock,
        }
    }

    pub fn deliveries(&self) -> &DeliveryRepo {
        &self.deliveries
    }

    pub fn clock(&self) -> fn() -> u64 {
        self.clock
    }

    /// 配信 `id` を 1 段進める。`source` は処理のきっかけ（SQS のメッセージ ID など）で、ログに残す。
    pub async fn process(
        &self,
        id: &DeliveryId,
        source: &str,
    ) -> Result<ProcessOutcome, DeliveryError> {
        let read = match self.deliveries.get(id).await {
            Ok(read) => read,
            Err(RepoError::NotFound { .. }) => {
                // 展開の保存より先にメッセージが届くことはないので、消された配信。
                tracing::warn!(%id, source, "delivery does not exist");
                return Ok(ProcessOutcome::AlreadyFinished(DeliveryStatus::DeadLetter));
            }
            Err(e) => return Err(e.into()),
        };
        let d = &read.value;
        let attempt = d.attempts.len() as u32 + 1;
        let span = delivery_span(
            source,
            d.notice_id.as_str(),
            d.subscription_id.as_str(),
            attempt,
        );
        self.advance(read).instrument(span).await
    }

    async fn advance(&self, read: Versioned<Delivery>) -> Result<ProcessOutcome, DeliveryError> {
        let now = (self.clock)();
        let status = read.value.status;
        if status.is_terminal() {
            return Ok(ProcessOutcome::AlreadyFinished(status));
        }
        if status == DeliveryStatus::Sending {
            return Ok(ProcessOutcome::Contended);
        }
        if !read.value.is_due(now) {
            return Ok(ProcessOutcome::NotDue {
                next_attempt_at: read.value.next_attempt_at,
            });
        }
        let prepared = match self.prepare(&read.value).await? {
            Preparation::Ready(p) => p,
            Preparation::Hopeless(reason) => return self.abandon(&read, reason, now).await,
        };

        let mut sending = read.value.clone();
        let attempt = sending.begin_attempt(now)?;
        let sending_read = match self.save(&read, &sending).await? {
            Some(saved) => saved,
            None => return Ok(ProcessOutcome::Contended),
        };

        let out = Outgoing {
            delivery: &sending,
            attempt,
            destination: &prepared.subscription.destination,
            message: &prepared.message,
            now,
        };
        let outcome = self
            .transports
            .get(sending.destination_kind)
            .send(out)
            .await;
        let finished_at = (self.clock)();
        let duration = finished_at.saturating_sub(now);

        let mut done = sending.clone();
        let next =
            done.finish_attempt(now, duration, outcome.clone(), &self.policy, finished_at)?;
        if self.save(&sending_read, &done).await?.is_none() {
            return Ok(ProcessOutcome::Contended);
        }
        report(
            &done,
            &prepared.subscription,
            attempt,
            &outcome,
            finished_at,
        );
        if next == DeliveryStatus::DeadLetter {
            self.dead_letters.handle(&done, finished_at).await;
        }
        Ok(ProcessOutcome::Attempted(next))
    }

    /// 購読と通知を読み、本文を作る。購読や通知が消えていれば、送れる見込みはない。
    async fn prepare(&self, d: &Delivery) -> Result<Preparation, DeliveryError> {
        let subscription = match self
            .subscriptions
            .get(&d.tenant_id, &d.channel_id, &d.subscription_id)
            .await
        {
            Ok(s) => s,
            Err(RepoError::NotFound { .. }) => {
                return Ok(Preparation::Hopeless("subscription was deleted".into()));
            }
            Err(e) => return Err(e.into()),
        };
        if subscription.destination.kind() != d.destination_kind {
            return Ok(Preparation::Hopeless(format!(
                "destination changed from {} to {}",
                d.destination_kind,
                subscription.destination.kind()
            )));
        }
        let Some(notice) = self
            .notices
            .find(&d.channel_id, &d.notice_id, d.created_at)
            .await?
        else {
            return Ok(Preparation::Hopeless("notice is no longer stored".into()));
        };
        let channel = ChannelInfo::new(d.channel_id.clone(), target_for(d.destination_kind));
        let message = match self.templates.render_notice(&notice, &channel) {
            Ok(m) => m,
            Err(e) => return Ok(Preparation::Hopeless(format!("template failed: {e}"))),
        };
        Ok(Preparation::Ready(Box::new(Prepared {
            subscription,
            message,
        })))
    }

    async fn abandon(
        &self,
        read: &Versioned<Delivery>,
        reason: String,
        now: u64,
    ) -> Result<ProcessOutcome, DeliveryError> {
        let mut d = read.value.clone();
        d.abandon(&reason, now)?;
        if self.save(read, &d).await?.is_none() {
            return Ok(ProcessOutcome::Contended);
        }
        emit(&DeliveryFailed {
            notice_id: d.notice_id.as_str(),
            subscriber: d.subscription_id.as_str(),
            attempt: d.attempts.len() as u32,
            reason: FailureReason::Rejected {
                detail: reason.clone(),
            },
            retry_in_ms: None,
        });
        self.dead_letters.handle(&d, now).await;
        Ok(ProcessOutcome::Abandoned { reason })
    }

    /// 楽観的ロックで保存する。ほかのワーカーに先を越されていれば `None`。
    async fn save(
        &self,
        read: &Versioned<Delivery>,
        updated: &Delivery,
    ) -> Result<Option<Versioned<Delivery>>, DeliveryError> {
        match self.deliveries.save(read, updated).await {
            Ok(saved) => Ok(Some(saved)),
            Err(e @ RepoError::Conflict { .. }) => {
                tracing::info!(id = %updated.id, reason = %e, "delivery is handled by another worker");
                Ok(None)
            }
            Err(e) => Err(e.into()),
        }
    }
}

/// 試行の結果を業務イベントとして出す。
fn report(d: &Delivery, sub: &Subscription, attempt: u32, outcome: &AttemptOutcome, now: u64) {
    let subscriber = sub.subscriber.as_str();
    match outcome {
        AttemptOutcome::Success { status } => emit(&DeliverySucceeded {
            notice_id: d.notice_id.as_str(),
            subscriber,
            attempt,
            status: *status,
            elapsed_ms: now.saturating_sub(d.created_at),
        }),
        failed => emit(&DeliveryFailed {
            notice_id: d.notice_id.as_str(),
            subscriber,
            attempt,
            reason: failure_reason(failed),
            retry_in_ms: d.next_attempt_at.map(|at| at.saturating_sub(now)),
        }),
    }
}

/// 試行の結果を、テレメトリの失敗の理由にする。
pub fn failure_reason(outcome: &AttemptOutcome) -> FailureReason {
    match outcome {
        AttemptOutcome::Timeout => FailureReason::Timeout,
        AttemptOutcome::NetworkError { .. } => FailureReason::Connect,
        AttemptOutcome::Success { status } | AttemptOutcome::HttpError { status, .. } => {
            FailureReason::Status { code: *status }
        }
    }
}
