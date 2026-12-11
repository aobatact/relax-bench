//! 設定から、ハンドラが使うもの一式を組み立てる。

use std::sync::Arc;

use relay_aws::AwsClients;
use relay_config::{Feature, WorkerConfig};
use relay_delivery::{
    DeadLetterQueue, DeadLetters, FanOut, Processor, QueueSender, StoreNotices, SweepOptions,
    Sweeper, Transports, WebhookSender,
};
use relay_dynamo::{AuditRepo, DeliveryRepo, LockManager, SubscriptionRepo, Table};
use relay_model::RetryPolicy;
use relay_store::NoticeStore;
use relay_template::TemplateRegistry;

use crate::handler::Worker;
use crate::message::WorkQueue;

/// [`WorkerConfig`] にない、このワーカーだけが使う環境変数。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerEnv {
    /// ワーカー自身のキュー（配信の実行を積む）
    pub work_queue_url: String,
    pub email_queue_url: String,
    pub chat_queue_url: String,
    /// 通知を保存しているテーブル
    pub notice_table: String,
    /// 分散ロックの持ち主の名前（Lambda のログストリーム名など）
    pub instance: String,
}

impl WorkerEnv {
    pub const WORK_QUEUE_URL: &str = "WORK_QUEUE_URL";
    pub const EMAIL_QUEUE_URL: &str = "EMAIL_QUEUE_URL";
    pub const CHAT_QUEUE_URL: &str = "CHAT_QUEUE_URL";
    pub const NOTICE_TABLE: &str = "NOTICE_TABLE_NAME";
    pub const INSTANCE: &str = "AWS_LAMBDA_LOG_STREAM_NAME";

    /// `lookup` で環境変数を読む。足りないものの名前をまとめて返す。
    pub fn read(lookup: impl Fn(&str) -> Option<String>) -> Result<Self, Vec<&'static str>> {
        let mut missing = Vec::new();
        let mut get = |name: &'static str| {
            let v = lookup(name).filter(|v| !v.trim().is_empty());
            if v.is_none() {
                missing.push(name);
            }
            v.unwrap_or_default()
        };
        let env = Self {
            work_queue_url: get(Self::WORK_QUEUE_URL),
            email_queue_url: get(Self::EMAIL_QUEUE_URL),
            chat_queue_url: get(Self::CHAT_QUEUE_URL),
            notice_table: get(Self::NOTICE_TABLE),
            instance: lookup(Self::INSTANCE).unwrap_or_else(|| "local".into()),
        };
        if missing.is_empty() {
            Ok(env)
        } else {
            Err(missing)
        }
    }
}

/// 組み立ての失敗。
#[derive(Debug)]
pub struct BuildError(pub String);

impl std::fmt::Display for BuildError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "failed to build the worker: {}", self.0)
    }
}

impl std::error::Error for BuildError {}

/// 設定の再試行の方針（秒の単位）を、配信のモデルの方針（ミリ秒）にする。
pub fn retry_policy(config: &relay_config::RetryPolicy) -> RetryPolicy {
    RetryPolicy {
        max_attempts: config.max_attempts,
        base_delay_ms: config.base_delay.0.as_millis() as u64,
        max_delay_ms: config.max_delay.0.as_millis() as u64,
    }
}

/// ハンドラを組み立てる。`signing_key` はメールとチャットのキューに積むメッセージの署名に使う。
pub fn build(
    config: &WorkerConfig,
    env: &WorkerEnv,
    aws: &AwsClients,
    signing_key: Vec<u8>,
    clock: fn() -> u64,
) -> Result<Worker, BuildError> {
    let table = Table::new(aws.dynamodb.clone(), &config.table_name);
    let deliveries = DeliveryRepo::new(table.clone());
    let subscriptions = SubscriptionRepo::new(table.clone());

    let webhook = WebhookSender::new(
        config.http_timeout.0,
        config.connect_timeout.0,
        &config.user_agent,
    )
    .map_err(|e| BuildError(format!("http client: {e}")))?;
    let queue = |url: &str| QueueSender::new(aws.sqs.clone(), url, signing_key.clone());
    let transports = Transports::new(
        Arc::new(webhook),
        Arc::new(queue(&env.email_queue_url)),
        Arc::new(queue(&env.chat_queue_url)),
    );

    let mut dead_letters = DeadLetters::none().with_audit(AuditRepo::new(table.clone()));
    if let (true, Some(url)) = (
        config.features.is_enabled(Feature::DeadLetter),
        &config.dead_letter_queue_url,
    ) {
        dead_letters = dead_letters.with_queue(DeadLetterQueue::new(aws.sqs.clone(), url.as_str()));
    }

    let notices = StoreNotices::new(NoticeStore::new(aws.dynamodb.clone(), &env.notice_table));
    let processor = Arc::new(Processor::new(
        deliveries.clone(),
        subscriptions.clone(),
        Arc::new(notices),
        Arc::new(TemplateRegistry::default()),
        transports,
        dead_letters,
        retry_policy(&config.retry),
        clock,
    ));
    let sweeper = Sweeper::new(
        Arc::clone(&processor),
        LockManager::new(table, &env.instance),
        SweepOptions {
            concurrency: config.concurrency,
            ..Default::default()
        },
    );
    let fan_out = FanOut::new(subscriptions, deliveries, clock);
    let work_queue = WorkQueue::new(aws.sqs.clone(), &env.work_queue_url);
    Ok(Worker::new(fan_out, processor, work_queue).with_sweeper(sweeper))
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    #[test]
    fn reads_env_and_reports_missing() {
        let vars: HashMap<&str, &str> = [
            (WorkerEnv::WORK_QUEUE_URL, "https://sqs/work"),
            (WorkerEnv::EMAIL_QUEUE_URL, "https://sqs/email.fifo"),
            (WorkerEnv::NOTICE_TABLE, "notices"),
            (WorkerEnv::CHAT_QUEUE_URL, " "),
        ]
        .into();
        let err = WorkerEnv::read(|k| vars.get(k).map(|v| v.to_string())).unwrap_err();
        assert_eq!(err, [WorkerEnv::CHAT_QUEUE_URL]);

        let mut vars = vars;
        vars.insert(WorkerEnv::CHAT_QUEUE_URL, "https://sqs/chat");
        let env = WorkerEnv::read(|k| vars.get(k).map(|v| v.to_string())).unwrap();
        assert_eq!(env.chat_queue_url, "https://sqs/chat");
        assert_eq!(env.instance, "local");
    }
}
