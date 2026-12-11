//! SQS のイベントを受けて配信を進めるハンドラ。
//!
//! メッセージは 1 件ずつ処理し、失敗したものだけを `batchItemFailures` で返して SQS に戻す。
//! 読めない本文も失敗として返す。受信の回数が上限を超えれば、キューの設定でデッドレターキューへ移る。

use std::sync::Arc;

use relay_delivery::{DeliveryError, FanOut, ProcessOutcome, Processor, SweepOutcome, Sweeper};
use relay_model::DeliveryId;

use crate::event::{SqsBatchResponse, SqsEvent, SqsRecord};
use crate::message::{WorkQueue, WorkerMessage};

/// メッセージ 1 件の処理の失敗。
#[derive(Debug)]
pub enum MessageError {
    /// 本文を読めない。何度やり直しても読めない。
    Malformed(serde_json::Error),
    Delivery(DeliveryError),
}

impl std::fmt::Display for MessageError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Malformed(e) => write!(f, "malformed message body: {e}"),
            Self::Delivery(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for MessageError {}

impl From<DeliveryError> for MessageError {
    fn from(e: DeliveryError) -> Self {
        Self::Delivery(e)
    }
}

/// メッセージ 1 件を処理した結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Handled {
    /// 展開して、今すぐ送る配信の実行を積んだ。
    Expanded {
        queued: usize,
        deferred: usize,
    },
    Processed(ProcessOutcome),
}

pub struct Worker {
    fan_out: FanOut,
    processor: Arc<Processor>,
    work_queue: WorkQueue,
    sweeper: Option<Sweeper>,
}

impl Worker {
    pub fn new(fan_out: FanOut, processor: Arc<Processor>, work_queue: WorkQueue) -> Self {
        Self {
            fan_out,
            processor,
            work_queue,
            sweeper: None,
        }
    }

    /// バッチの後に、期限の来た配信の掃除もする。ロックを取れたワーカーだけが動く。
    pub fn with_sweeper(mut self, sweeper: Sweeper) -> Self {
        self.sweeper = Some(sweeper);
        self
    }

    /// SQS のイベント 1 回分を処理する。
    pub async fn handle(&self, event: SqsEvent) -> SqsBatchResponse {
        let mut response = SqsBatchResponse::default();
        for record in &event.records {
            match self.handle_record(record).await {
                Ok(handled) => {
                    tracing::debug!(message_id = %record.message_id, ?handled, "handled message");
                }
                Err(e) => {
                    let malformed = matches!(e, MessageError::Malformed(_));
                    tracing::warn!(
                        message_id = %record.message_id,
                        receive_count = record.receive_count(),
                        malformed,
                        error = %e,
                        "message failed"
                    );
                    response.fail(&record.message_id);
                }
            }
        }
        if let Some(sweeper) = &self.sweeper {
            self.sweep(sweeper).await;
        }
        response
    }

    pub async fn handle_record(&self, record: &SqsRecord) -> Result<Handled, MessageError> {
        let message: WorkerMessage =
            serde_json::from_str(&record.body).map_err(MessageError::Malformed)?;
        match message {
            WorkerMessage::ExpandNotice { tenant_id, notice } => {
                let report = self.fan_out.expand(&tenant_id, &notice).await?;
                self.enqueue(&report.ready).await?;
                Ok(Handled::Expanded {
                    queued: report.ready.len(),
                    deferred: report.deferred.len(),
                })
            }
            WorkerMessage::RunDelivery { delivery_id } => {
                let outcome = self
                    .processor
                    .process(&delivery_id, &record.message_id)
                    .await?;
                Ok(Handled::Processed(outcome))
            }
        }
    }

    async fn enqueue(&self, ids: &[DeliveryId]) -> Result<(), DeliveryError> {
        for id in ids {
            let message = WorkerMessage::RunDelivery {
                delivery_id: id.clone(),
            };
            self.work_queue.push(&message).await?;
        }
        Ok(())
    }

    /// 掃除の失敗はバッチの結果に関係しないので、ログに残すだけにする。
    async fn sweep(&self, sweeper: &Sweeper) {
        match sweeper.run("worker").await {
            Ok(SweepOutcome::Ran(report)) if !report.errors.is_empty() => {
                tracing::warn!(errors = report.errors.len(), "some due deliveries failed");
            }
            Ok(_) => {}
            Err(e) => tracing::warn!(error = %e, "sweep failed"),
        }
    }
}
