//! ログの初期化。Lambda では JSON、ローカルでは読みやすいテキストで出す。

use std::fmt;

use tracing::Subscriber;
use tracing_subscriber::EnvFilter;
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::layer::SubscriberExt;

use crate::json::JsonLayer;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogFormat {
    Json,
    Text,
}

/// ログの出し方。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TelemetryConfig {
    pub service: String,
    /// `EnvFilter` の書き方（例: `info`、`relay_api=debug,warn`）
    pub directive: String,
    pub format: LogFormat,
    pub timestamp: bool,
    /// テキストのときに色を付けるか
    pub ansi: bool,
    /// JSON のすべての行に付けるフィールド
    pub static_fields: Vec<(String, String)>,
}

/// Lambda の実行環境の変数と、ログでのフィールド名。
const LAMBDA_FIELDS: [(&str, &str); 3] = [
    ("AWS_LAMBDA_FUNCTION_NAME", "function"),
    ("AWS_LAMBDA_FUNCTION_VERSION", "function_version"),
    ("AWS_REGION", "region"),
];

impl TelemetryConfig {
    /// Lambda 用。関数名などはプロセスの環境変数から取る。
    pub fn lambda(service: impl Into<String>, directive: impl Into<String>) -> Self {
        Self::lambda_with_env(service, directive, std::env::vars())
    }

    /// Lambda 用。関数名などを、渡した環境変数の一覧から取る。
    pub fn lambda_with_env<I, K, V>(
        service: impl Into<String>,
        directive: impl Into<String>,
        env: I,
    ) -> Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: AsRef<str>,
        V: Into<String>,
    {
        let mut static_fields = Vec::new();
        for (k, v) in env {
            if let Some((_, field)) = LAMBDA_FIELDS.iter().find(|(name, _)| *name == k.as_ref()) {
                static_fields.push((field.to_string(), v.into()));
            }
        }
        static_fields.sort();
        Self {
            service: service.into(),
            directive: directive.into(),
            format: LogFormat::Json,
            timestamp: true,
            ansi: false,
            static_fields,
        }
    }

    /// ローカルでの実行用。
    pub fn local(service: impl Into<String>, directive: impl Into<String>) -> Self {
        Self {
            service: service.into(),
            directive: directive.into(),
            format: LogFormat::Text,
            timestamp: true,
            ansi: true,
            static_fields: Vec::new(),
        }
    }

    pub fn filter(&self) -> Result<EnvFilter, InitError> {
        EnvFilter::try_new(&self.directive)
            .map_err(|e| InitError::Filter(format!("{:?}: {e}", self.directive)))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InitError {
    /// フィルタの指定が読めない
    Filter(String),
    /// すでにグローバルの subscriber がある
    AlreadyInitialized,
}

impl fmt::Display for InitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Filter(e) => write!(f, "invalid log filter {e}"),
            Self::AlreadyInitialized => f.write_str("a global subscriber is already set"),
        }
    }
}

impl std::error::Error for InitError {}

/// 設定に従った subscriber を作る。出力先を渡せるので、テストではログを取り出せる。
pub fn build_subscriber<W>(
    config: &TelemetryConfig,
    make_writer: W,
) -> Result<Box<dyn Subscriber + Send + Sync>, InitError>
where
    W: for<'w> MakeWriter<'w> + Send + Sync + 'static,
{
    let filter = config.filter()?;
    let registry = tracing_subscriber::registry().with(filter);
    Ok(match config.format {
        LogFormat::Json => {
            let mut layer = JsonLayer::new(make_writer)
                .with_timestamp(config.timestamp)
                .with_static_field("service", config.service.as_str());
            for (k, v) in &config.static_fields {
                layer = layer.with_static_field(k.as_str(), v.as_str());
            }
            Box::new(registry.with(layer))
        }
        LogFormat::Text => {
            let layer = tracing_subscriber::fmt::layer()
                .with_writer(make_writer)
                .with_ansi(config.ansi)
                .with_target(true);
            if config.timestamp {
                Box::new(registry.with(layer))
            } else {
                Box::new(registry.with(layer.without_time()))
            }
        }
    })
}

/// 標準出力へのログを、プロセス全体の既定として設定する。
pub fn init(config: &TelemetryConfig) -> Result<(), InitError> {
    let subscriber = build_subscriber(config, std::io::stdout)?;
    tracing::subscriber::set_global_default(subscriber).map_err(|_| InitError::AlreadyInitialized)
}

/// Lambda 用の初期化。
pub fn init_lambda(service: &str, directive: &str) -> Result<(), InitError> {
    init(&TelemetryConfig::lambda(service, directive))
}

/// ローカル用の初期化。
pub fn init_local(service: &str, directive: &str) -> Result<(), InitError> {
    init(&TelemetryConfig::local(service, directive))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::CapturedLogs;

    fn lambda_config(directive: &str) -> TelemetryConfig {
        let env = [
            ("AWS_LAMBDA_FUNCTION_NAME", "relay-api-prod"),
            ("AWS_LAMBDA_FUNCTION_VERSION", "$LATEST"),
            ("AWS_REGION", "ap-northeast-1"),
            ("HOME", "/root"),
        ];
        TelemetryConfig::lambda_with_env("relay-api", directive, env)
    }

    fn run(config: &TelemetryConfig, f: impl FnOnce()) -> CapturedLogs {
        let logs = CapturedLogs::default();
        let subscriber = build_subscriber(config, logs.clone()).unwrap();
        tracing::subscriber::with_default(subscriber, f);
        logs
    }

    #[test]
    fn lambda_では関数の情報を_json_の各行に付ける() {
        let logs = run(&lambda_config("info"), || {
            tracing::info!(n = 1_u64, "hello")
        });
        let line = &logs.lines()[0];
        assert_eq!(line["service"], "relay-api");
        assert_eq!(line["function"], "relay-api-prod");
        assert_eq!(line["function_version"], "$LATEST");
        assert_eq!(line["region"], "ap-northeast-1");
        assert_eq!(line["message"], "hello");
        assert!(line["timestamp"].is_string());
        assert!(line.get("HOME").is_none());
    }

    #[test]
    fn フィルタより低いレベルは出さない() {
        let logs = run(&lambda_config("warn"), || {
            tracing::info!("hidden");
            tracing::warn!("shown");
        });
        let lines = logs.lines();
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0]["message"], "shown");
    }

    #[test]
    fn ターゲットごとのフィルタ() {
        let logs = run(&lambda_config("warn,relay_telemetry=debug"), || {
            tracing::debug!("mine");
            tracing::debug!(target: "other_crate", "theirs");
        });
        let lines = logs.lines();
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0]["message"], "mine");
    }

    #[test]
    fn ローカルではテキストで出す() {
        let config = TelemetryConfig {
            ansi: false,
            timestamp: false,
            ..TelemetryConfig::local("relay-local", "info")
        };
        let logs = run(&config, || tracing::info!(notice_id = "n_01", "stored"));
        let text = logs.text();
        assert!(text.contains("INFO"), "{text}");
        assert!(text.contains("stored"), "{text}");
        assert!(text.contains("notice_id=\"n_01\""), "{text}");
        assert!(serde_json::from_str::<serde_json::Value>(text.trim()).is_err());
    }

    #[test]
    fn 読めないフィルタはエラー() {
        let config = lambda_config("relay_api=loud");
        let err = build_subscriber(&config, CapturedLogs::default())
            .err()
            .unwrap();
        assert!(matches!(err, InitError::Filter(_)));
        assert!(err.to_string().contains("relay_api=loud"));
    }
}
