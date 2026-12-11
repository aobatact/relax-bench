//! 通知を受け付ける API の Lambda 関数の設定。

use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::common::{FeatureFlags, LogConfig, RateLimit, SecretRef};
use crate::error::ConfigError;
use crate::source::{Key, Reader, STAGE, Sources};
use crate::value::{Seconds, Stage, Url};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiConfig {
    pub stage: Stage,
    pub table_name: String,
    pub queue_url: Url,
    /// 受け付けるリクエストの署名を検証するシークレットの参照
    pub signing_secret: SecretRef,
    pub rate_limit: RateLimit,
    /// ハンドラ全体のタイムアウト
    pub request_timeout: Seconds,
    /// 署名の時刻のずれとして許す幅
    pub signature_tolerance: Seconds,
    pub max_body_bytes: usize,
    pub log: LogConfig,
    pub features: FeatureFlags,
}

impl ApiConfig {
    pub const TABLE_NAME: Key = Key::both("TABLE_NAME", "dynamodb/table");
    pub const QUEUE_URL: Key = Key::both("QUEUE_URL", "sqs/forward_queue_url");
    pub const SIGNING_SECRET: Key = Key::both("SECRET_PARAMETER", "api/signing_secret_parameter");
    pub const REQUEST_TIMEOUT: Key = Key::both("REQUEST_TIMEOUT", "api/request_timeout");
    pub const SIGNATURE_TOLERANCE: Key =
        Key::both("SIGNATURE_TOLERANCE", "api/signature_tolerance");
    pub const MAX_BODY_BYTES: Key = Key::both("MAX_BODY_BYTES", "api/max_body_bytes");

    pub const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
    pub const DEFAULT_SIGNATURE_TOLERANCE: Duration = Duration::from_secs(300);
    pub const DEFAULT_MAX_BODY_BYTES: usize = 64 * 1024;
    /// API Gateway 経由の Lambda が受け取れるペイロードの上限
    const MAX_PAYLOAD_BYTES: usize = 6 * 1024 * 1024;

    pub fn load(sources: &Sources) -> Result<Self, ConfigError> {
        let mut r = Reader::new(sources);
        let stage = r.or_default(&STAGE, Stage::Dev);
        let table_name = r.required(&Self::TABLE_NAME);
        let queue_url: Option<Url> = r.required(&Self::QUEUE_URL);
        let signing_secret = r.required(&Self::SIGNING_SECRET);
        let rate_limit = RateLimit::read(&mut r);
        let request_timeout = r.or_default(
            &Self::REQUEST_TIMEOUT,
            Seconds(Self::DEFAULT_REQUEST_TIMEOUT),
        );
        let signature_tolerance = r.or_default(
            &Self::SIGNATURE_TOLERANCE,
            Seconds(Self::DEFAULT_SIGNATURE_TOLERANCE),
        );
        let max_body_bytes = r.or_default(&Self::MAX_BODY_BYTES, Self::DEFAULT_MAX_BODY_BYTES);
        let log = LogConfig::read(&mut r);
        let features = FeatureFlags::read(&mut r);

        r.ensure(
            (1..=29).contains(&request_timeout.0.as_secs()),
            &Self::REQUEST_TIMEOUT,
            "must be between 1s and 29s (the API Gateway limit)",
        );
        r.ensure(
            (1024..=Self::MAX_PAYLOAD_BYTES).contains(&max_body_bytes),
            &Self::MAX_BODY_BYTES,
            format!("must be between 1024 and {}", Self::MAX_PAYLOAD_BYTES),
        );
        if let Some(url) = &queue_url {
            r.ensure(
                stage != Stage::Prod || url.is_https(),
                &Self::QUEUE_URL,
                "must use https in prod",
            );
        }

        r.finish(|| {
            Some(Self {
                stage,
                table_name: table_name?,
                queue_url: queue_url?,
                signing_secret: signing_secret?,
                rate_limit,
                request_timeout,
                signature_tolerance,
                max_body_bytes,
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::common::Feature;
    use crate::error::Issue;
    use crate::value::LogLevel;

    const REQUIRED: [(&str, &str); 3] = [
        ("TABLE_NAME", "notices"),
        ("QUEUE_URL", "https://sqs.example.test/1/forward.fifo"),
        ("SECRET_PARAMETER", "/relay/dev/signing"),
    ];

    fn load(env: &[(&str, &str)], params: &[(&str, &str)]) -> Result<ApiConfig, ConfigError> {
        let env = REQUIRED.iter().chain(env).copied();
        ApiConfig::load(&Sources::new(env, params.iter().copied()))
    }

    #[test]
    fn 必須の項目だけで既定値が入る() {
        let c = load(&[], &[]).unwrap();
        assert_eq!(c.stage, Stage::Dev);
        assert_eq!(c.table_name, "notices");
        assert_eq!(c.signing_secret.name(), "/relay/dev/signing");
        assert_eq!(c.rate_limit, RateLimit::DEFAULT);
        assert_eq!(c.request_timeout.0, Duration::from_secs(10));
        assert_eq!(c.max_body_bytes, 64 * 1024);
        assert_eq!(c.log.level, LogLevel::Info);
        assert!(c.features.is_enabled(Feature::StrictSignature));
    }

    #[test]
    fn パラメータストアの値を段階のパスから読む() {
        let c = load(
            &[("RELAY_STAGE", "prod")],
            &[
                ("/relay/prod/rate_limit/limit", "120"),
                ("/relay/prod/rate_limit/window", "30s"),
                ("/relay/prod/api/max_body_bytes", "1_048_576"),
                ("/relay/dev/log/level", "trace"),
            ],
        )
        .unwrap();
        assert_eq!(c.stage, Stage::Prod);
        assert_eq!(c.rate_limit.limit, 120);
        assert_eq!(c.rate_limit.window_ms(), 30_000);
        assert_eq!(c.max_body_bytes, 1_048_576);
        // ほかの段階の値は読まない
        assert_eq!(c.log.level, LogLevel::Info);
    }

    #[test]
    fn 必須の項目がなければすべて報告する() {
        let err = ApiConfig::load(&Sources::new(
            [("REQUEST_TIMEOUT", "never")],
            Vec::<(String, String)>::new(),
        ))
        .unwrap_err();
        assert_eq!(
            err.missing_keys(),
            vec!["TABLE_NAME", "QUEUE_URL", "SECRET_PARAMETER"]
        );
        assert!(
            err.issues()
                .iter()
                .any(|i| matches!(i, Issue::Invalid { key, .. } if key == "REQUEST_TIMEOUT"))
        );
    }

    #[test]
    fn 範囲の外の値を報告する() {
        let err = load(&[("REQUEST_TIMEOUT", "1m"), ("MAX_BODY_BYTES", "10")], &[]).unwrap_err();
        let keys: Vec<_> = err.issues().iter().map(Issue::key).collect();
        assert_eq!(keys, vec!["REQUEST_TIMEOUT", "MAX_BODY_BYTES"]);
    }

    #[test]
    fn 本番では_https_のキューだけを許す() {
        let err = load(
            &[
                ("RELAY_STAGE", "prod"),
                ("QUEUE_URL", "http://localhost:4566/q"),
            ],
            &[],
        )
        .unwrap_err();
        assert_eq!(err.issues()[0].key(), "QUEUE_URL");
        assert!(load(&[("QUEUE_URL", "http://localhost:4566/q")], &[]).is_ok());
    }

    #[test]
    fn json_に直列化できる() {
        let c = load(&[], &[]).unwrap();
        let v = serde_json::to_value(&c).unwrap();
        assert_eq!(v["stage"], "dev");
        assert_eq!(v["request_timeout"], 10_000);
        assert_eq!(v["log"]["level"], "info");
        let back: ApiConfig = serde_json::from_value(v).unwrap();
        assert_eq!(back, c);
    }
}
