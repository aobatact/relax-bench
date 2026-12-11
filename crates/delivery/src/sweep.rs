//! 送る時刻の来た配信をまとめて拾って進める。
//!
//! 再試行待ちの配信と、静かな時間帯の後に回した配信は、SQS のメッセージでは起こされない。
//! 定期的にこの処理を動かし、期限の来たものを拾う。複数のワーカーが同時に拾うと楽観的ロックの競合が
//! 増えるだけなので、分散ロックを取った 1 つのワーカーだけが動く。

use std::collections::BTreeMap;
use std::sync::Arc;

use relay_dynamo::{LockManager, RepoError};
use relay_model::{DeliveryId, DeliveryStatus, PageRequest};
use tokio::task::JoinSet;

use crate::error::DeliveryError;
use crate::process::Processor;

/// ロックの名前。
pub const SWEEP_LOCK: &str = "delivery-sweep";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SweepOptions {
    /// ロックの期限。1 回の掃除にかかる時間より十分に長くする。
    pub lock_ttl_ms: u64,
    /// 1 回の掃除で拾う配信の上限。残りは次の回に回す。
    pub max_deliveries: usize,
    /// 同時に進める配信の数。
    pub concurrency: usize,
}

impl Default for SweepOptions {
    fn default() -> Self {
        Self {
            lock_ttl_ms: 5 * 60 * 1000,
            max_deliveries: 500,
            concurrency: 8,
        }
    }
}

/// 掃除の結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SweepOutcome {
    /// ほかのワーカーがロックを持っていた。
    Locked {
        reason: String,
    },
    Ran(SweepReport),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SweepReport {
    /// 拾った配信の数。
    pub picked: usize,
    /// 結果の名前（[`ProcessOutcome::label`]）ごとの件数。
    pub outcomes: BTreeMap<&'static str, usize>,
    /// 処理に失敗した配信。次の回にまた拾う。
    pub errors: Vec<(DeliveryId, String)>,
}

impl SweepReport {
    pub fn count(&self, label: &str) -> usize {
        self.outcomes.get(label).copied().unwrap_or(0)
    }
}

pub struct Sweeper {
    processor: Arc<Processor>,
    locks: LockManager,
    options: SweepOptions,
}

impl Sweeper {
    pub fn new(processor: Arc<Processor>, locks: LockManager, options: SweepOptions) -> Self {
        Self {
            processor,
            locks,
            options,
        }
    }

    /// ロックを取り、期限の来た配信を進める。ロックが取れなければ何もしない。
    pub async fn run(&self, source: &str) -> Result<SweepOutcome, DeliveryError> {
        let now = (self.processor.clock())();
        let lease = match self
            .locks
            .acquire(SWEEP_LOCK, self.options.lock_ttl_ms, now)
            .await
        {
            Ok(lease) => lease,
            Err(RepoError::Conflict { reason, .. }) => {
                tracing::debug!(%reason, "sweep is running elsewhere");
                return Ok(SweepOutcome::Locked { reason });
            }
            Err(e) => return Err(e.into()),
        };
        let result = self.sweep(now, source).await;
        if let Err(e) = self.locks.release(&lease).await {
            // 期限が切れていた。結果はそのまま使う（配信の保存は楽観的ロックで守られている）。
            tracing::warn!(error = %e, "failed to release sweep lock");
        }
        let report = result?;
        tracing::info!(picked = report.picked, errors = report.errors.len(), outcomes = ?report.outcomes, "swept due deliveries");
        Ok(SweepOutcome::Ran(report))
    }

    async fn sweep(&self, now: u64, source: &str) -> Result<SweepReport, DeliveryError> {
        let due = self.collect_due(now).await?;
        let mut report = SweepReport {
            picked: due.len(),
            ..Default::default()
        };
        let mut tasks = JoinSet::new();
        let mut pending = due.into_iter();
        loop {
            while tasks.len() < self.options.concurrency.max(1) {
                let Some(id) = pending.next() else { break };
                let processor = Arc::clone(&self.processor);
                let source = source.to_string();
                tasks.spawn(async move {
                    let result = processor.process(&id, &source).await;
                    (id, result)
                });
            }
            let Some(joined) = tasks.join_next().await else {
                break;
            };
            let (id, result) = joined.expect("delivery task does not panic");
            match result {
                Ok(outcome) => *report.outcomes.entry(outcome.label()).or_default() += 1,
                Err(e) => {
                    tracing::warn!(%id, error = %e, "failed to process due delivery");
                    report.errors.push((id, e.to_string()));
                }
            }
        }
        report.errors.sort();
        Ok(report)
    }

    /// 再試行待ちと送信待ちのうち、期限の来たものの ID を上限まで集める。
    async fn collect_due(&self, now: u64) -> Result<Vec<DeliveryId>, DeliveryError> {
        let max = self.options.max_deliveries;
        let mut ids = Vec::new();
        for status in [DeliveryStatus::RetryWaiting, DeliveryStatus::Pending] {
            let mut page = PageRequest::first(PageRequest::MAX_LIMIT);
            while ids.len() < max {
                let due = self
                    .processor
                    .deliveries()
                    .list_due(status, now, &page)
                    .await?;
                ids.extend(
                    due.items
                        .into_iter()
                        .map(|v| v.value.id)
                        .take(max - ids.len()),
                );
                match due.next_cursor {
                    Some(cursor) => page = page.next(cursor),
                    None => break,
                }
            }
        }
        Ok(ids)
    }
}
