//! キューから通知を取り出して購読者へ配信するワーカーの Lambda 関数の設定。

use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::common::{Feature, FeatureFlags, LogConfig, RetryPolicy, SecretRef};
use crate::error::ConfigError;
use crate::source::{Key, Reader, STAGE, Sources};
use crate::value::{Seconds, Stage, Url};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkerConfig {
    pub stage: Stage,
    pub table_name: String,
    /// 再試行を使い切った配信を送るキュー
    pub dead_letter_queue_url: Option<Url>,
    /// 購読者への配信に付ける署名のシークレットの参照
    pub signing_secret: SecretRef,
    pub retry: RetryPolicy,
    /// 購読者への HTTP リクエスト全体のタイムアウト
    pub http_timeout: Seconds,
    pub connect_timeout: Seconds,
    /// 同時に配信する購読者の数
    pub concurrency: usize,
    /// 1 回の呼び出しで処理するメッセージの上限
    pub batch_size: u32,
    pub user_agent: String,
    pub log: LogConfig,
    pub features: FeatureFlags,
}

impl WorkerConfig {
    pub const TABLE_NAME: Key = Key::both("TABLE_NAME", "dynamodb/table");
    pub const DEAD_LETTER_QUEUE_URL: Key =
        Key::both("DEAD_LETTER_QUEUE_URL", "sqs/dead_letter_queue_url");
    pub const SIGNING_SECRET: Key = Key::both(
        "DELIVERY_SECRET_PARAMETER",
        "worker/signing_secret_parameter",
    );
    pub const HTTP_TIMEOUT: Key = Key::both("HTTP_TIMEOUT", "worker/http_timeout");
    pub const CONNECT_TIMEOUT: Key = Key::both("CONNECT_TIMEOUT", "worker/connect_timeout");
    pub const CONCURRENCY: Key = Key::both("DELIVERY_CONCURRENCY", "worker/concurrency");
    pub const BATCH_SIZE: Key = Key::both("BATCH_SIZE", "worker/batch_size");
    pub const USER_AGENT: Key = Key::both("USER_AGENT", "worker/user_agent");

    pub const DEFAULT_HTTP_TIMEOUT: Duration = Duration::from_secs(10);
    pub const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
    pub const DEFAULT_CONCURRENCY: usize = 8;
    /// SQS のイベントソースが 1 回に渡すメッセージの既定の上限
    pub const DEFAULT_BATCH_SIZE: u32 = 10;
    pub const DEFAULT_USER_AGENT: &'static str = "relay-delivery/0.1";

    pub fn load(sources: &Sources) -> Result<Self, ConfigError> {
        let mut r = Reader::new(sources);
        let stage = r.or_default(&STAGE, Stage::Dev);
        let table_name = r.required(&Self::TABLE_NAME);
        let dead_letter_queue_url = r.optional(&Self::DEAD_LETTER_QUEUE_URL);
        let signing_secret = r.required(&Self::SIGNING_SECRET);
        let retry = RetryPolicy::read(&mut r);
        let http_timeout = r.or_default(&Self::HTTP_TIMEOUT, Seconds(Self::DEFAULT_HTTP_TIMEOUT));
        let connect_timeout = r.or_default(
            &Self::CONNECT_TIMEOUT,
            Seconds(Self::DEFAULT_CONNECT_TIMEOUT),
        );
        let concurrency = r.or_default(&Self::CONCURRENCY, Self::DEFAULT_CONCURRENCY);
        let batch_size = r.or_default(&Self::BATCH_SIZE, Self::DEFAULT_BATCH_SIZE);
        let user_agent = r.or_default(&Self::USER_AGENT, Self::DEFAULT_USER_AGENT.to_string());
        let log = LogConfig::read(&mut r);
        let features = FeatureFlags::read(&mut r);

        r.ensure(
            (1..=64).contains(&concurrency),
            &Self::CONCURRENCY,
            "must be between 1 and 64",
        );
        r.ensure(
            (1..=10_000).contains(&batch_size),
            &Self::BATCH_SIZE,
            "must be between 1 and 10000",
        );
        r.ensure(
            !http_timeout.0.is_zero() && http_timeout.0 <= Duration::from_secs(900),
            &Self::HTTP_TIMEOUT,
            "must be between 1ms and 15m (the Lambda limit)",
        );
        r.ensure_consistent(
            connect_timeout <= http_timeout,
            &[&Self::CONNECT_TIMEOUT, &Self::HTTP_TIMEOUT],
            "connect timeout must not exceed http timeout",
        );
        r.ensure_consistent(
            !features.is_enabled(Feature::DeadLetter) || dead_letter_queue_url.is_some(),
            &[&Self::DEAD_LETTER_QUEUE_URL, &FeatureFlags::KEY],
            "dead_letter feature requires a dead letter queue",
        );

        r.finish(|| {
            Some(Self {
                stage,
                table_name: table_name?,
                dead_letter_queue_url,
                signing_secret: signing_secret?,
                retry,
                http_timeout,
                connect_timeout,
                concurrency,
                batch_size,
                user_agent,
                log,
                features,
            })
        })
    }

    /// プロセスの環境変数と、取得済みのパラメータから読む。
    pub fn from_env<P, K, V>(params: P) -> Result<Self, ConfigError>
    where
        P: IntoIterator<Item = (K, V)>,
        K: Into<String>,
        V: Into<String>,
    {
        Self::load(&Sources::from_process_env(params))
    }

    /// 1 件の配信が、再試行をすべて待った場合にかかる時間の上限の目安。
    pub fn worst_case_delivery_time(&self) -> Duration {
        let waits: Duration = (1..self.retry.max_attempts)
            .filter_map(|a| self.retry.delay_after(a))
            .sum();
        waits + self.http_timeout.0 * self.retry.max_attempts
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::Issue;

    const REQUIRED: [(&str, &str); 3] = [
        ("TABLE_NAME", "notices"),
        ("DELIVERY_SECRET_PARAMETER", "/relay/dev/delivery"),
        ("DEAD_LETTER_QUEUE_URL", "https://sqs.example.test/1/dlq"),
    ];

    fn load(env: &[(&str, &str)]) -> Result<WorkerConfig, ConfigError> {
        let mut map: std::collections::HashMap<&str, &str> = REQUIRED.into_iter().collect();
        map.extend(env.iter().copied());
        WorkerConfig::load(&Sources::new(map, Vec::<(String, String)>::new()))
    }

    #[test]
    fn 既定値で読める() {
        let c = load(&[]).unwrap();
        assert_eq!(c.retry, RetryPolicy::DEFAULT);
        assert_eq!(c.concurrency, 8);
        assert_eq!(c.batch_size, 10);
        assert_eq!(c.user_agent, "relay-delivery/0.1");
        assert_eq!(c.http_timeout.0, Duration::from_secs(10));
        assert_eq!(
            c.dead_letter_queue_url.as_ref().map(Url::as_str),
            Some("https://sqs.example.test/1/dlq")
        );
    }

    #[test]
    fn デッドレターを使うならキューが要る() {
        let err = load(&[("DEAD_LETTER_QUEUE_URL", "")]).unwrap_err();
        assert!(matches!(
            &err.issues()[0],
            Issue::Conflict { keys, .. } if keys == &["DEAD_LETTER_QUEUE_URL", "FEATURE_FLAGS"]
        ));
        let c = load(&[
            ("DEAD_LETTER_QUEUE_URL", ""),
            ("FEATURE_FLAGS", "-dead_letter"),
        ])
        .unwrap();
        assert!(c.dead_letter_queue_url.is_none());
    }

    #[test]
    fn タイムアウトの組み合わせを確かめる() {
        let err = load(&[("HTTP_TIMEOUT", "2s"), ("CONNECT_TIMEOUT", "5s")]).unwrap_err();
        assert_eq!(err.issues().len(), 1);
        assert_eq!(err.issues()[0].key(), "CONNECT_TIMEOUT");
    }

    #[test]
    fn 同時実行数と件数の範囲() {
        let err = load(&[("DELIVERY_CONCURRENCY", "0"), ("BATCH_SIZE", "20000")]).unwrap_err();
        let keys: Vec<_> = err.issues().iter().map(Issue::key).collect();
        assert_eq!(keys, vec!["DELIVERY_CONCURRENCY", "BATCH_SIZE"]);
    }

    #[test]
    fn 再試行の設定を読む() {
        let c = load(&[
            ("RETRY_MAX_ATTEMPTS", "3"),
            ("RETRY_BASE_DELAY", "500ms"),
            ("RETRY_MAX_DELAY", "1s"),
            ("HTTP_TIMEOUT", "4s"),
        ])
        .unwrap();
        assert_eq!(c.retry.max_attempts, 3);
        // 待ち 0.5s + 1s、各試行 4s を 3 回
        assert_eq!(c.worst_case_delivery_time(), Duration::from_millis(13_500));
    }
}
