//! API と配信ワーカーで共通の設定の部品。

use std::fmt;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::error::Issue;
use crate::source::{Key, Reader};
use crate::value::{ConfigValue, LogLevel, Seconds};

/// パラメータストアにある秘密の値の名前。値そのものではないので、ログに出してよい。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SecretRef(String);

impl SecretRef {
    pub fn name(&self) -> &str {
        &self.0
    }
}

impl ConfigValue for SecretRef {
    const EXPECTED: &'static str = "a parameter name starting with '/'";

    fn parse_value(raw: &str) -> Option<Self> {
        let raw = raw.trim();
        (raw.len() > 1 && raw.starts_with('/') && !raw.contains(char::is_whitespace))
            .then(|| Self(raw.to_string()))
    }
}

impl fmt::Display for SecretRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// 失敗した処理を再試行する方針。間隔は指数的に伸ばし、上限で頭打ちにする。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetryPolicy {
    /// 最初の試行を含めた回数
    pub max_attempts: u32,
    pub base_delay: Seconds,
    pub max_delay: Seconds,
}

impl RetryPolicy {
    pub const DEFAULT: Self = Self {
        max_attempts: 5,
        base_delay: Seconds(Duration::from_secs(2)),
        max_delay: Seconds(Duration::from_secs(300)),
    };

    pub const MAX_ATTEMPTS: Key = Key::both("RETRY_MAX_ATTEMPTS", "retry/max_attempts");
    pub const BASE_DELAY: Key = Key::both("RETRY_BASE_DELAY", "retry/base_delay");
    pub const MAX_DELAY: Key = Key::both("RETRY_MAX_DELAY", "retry/max_delay");

    pub fn read(r: &mut Reader<'_>) -> Self {
        let d = Self::DEFAULT;
        let policy = Self {
            max_attempts: r.or_default(&Self::MAX_ATTEMPTS, d.max_attempts),
            base_delay: r.or_default(&Self::BASE_DELAY, d.base_delay),
            max_delay: r.or_default(&Self::MAX_DELAY, d.max_delay),
        };
        r.ensure(
            (1..=20).contains(&policy.max_attempts),
            &Self::MAX_ATTEMPTS,
            format!("must be between 1 and 20, got {}", policy.max_attempts),
        );
        r.ensure(
            !policy.base_delay.0.is_zero(),
            &Self::BASE_DELAY,
            "must be greater than zero",
        );
        r.ensure_consistent(
            policy.base_delay <= policy.max_delay,
            &[&Self::BASE_DELAY, &Self::MAX_DELAY],
            "base delay must not exceed max delay",
        );
        policy
    }

    /// `attempt` 回目（1 始まり）の失敗のあと、次を試すまでの待ち時間。
    /// これ以上試さないなら `None`。
    pub fn delay_after(&self, attempt: u32) -> Option<Duration> {
        if attempt == 0 || attempt >= self.max_attempts {
            return None;
        }
        let factor = 2u32.saturating_pow(attempt - 1);
        let delay = self.base_delay.0.saturating_mul(factor);
        Some(delay.min(self.max_delay.0))
    }
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// 送信者ごとのレート制限。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RateLimit {
    pub limit: u32,
    pub window: Seconds,
    /// 無効にすると制限しない（負荷試験用）。
    pub enabled: bool,
}

impl RateLimit {
    pub const DEFAULT: Self = Self {
        limit: 30,
        window: Seconds(Duration::from_secs(60)),
        enabled: true,
    };

    pub const LIMIT: Key = Key::both("RATE_LIMIT", "rate_limit/limit");
    pub const WINDOW: Key = Key::both("RATE_LIMIT_WINDOW", "rate_limit/window");
    pub const ENABLED: Key = Key::both("RATE_LIMIT_ENABLED", "rate_limit/enabled");

    pub fn read(r: &mut Reader<'_>) -> Self {
        let d = Self::DEFAULT;
        let rate = Self {
            limit: r.or_default(&Self::LIMIT, d.limit),
            window: r.or_default(&Self::WINDOW, d.window),
            enabled: r.or_default(&Self::ENABLED, d.enabled),
        };
        r.ensure(rate.limit > 0, &Self::LIMIT, "must be greater than zero");
        r.ensure(
            rate.window.0 >= Duration::from_secs(1) && rate.window.0 <= Duration::from_secs(3600),
            &Self::WINDOW,
            "must be between 1s and 1h",
        );
        rate
    }

    pub fn window_ms(&self) -> u64 {
        self.window.0.as_millis() as u64
    }
}

impl Default for RateLimit {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// ログの設定。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogConfig {
    pub level: LogLevel,
    /// `tracing-subscriber` の `EnvFilter` の書き方での上書き（例: `relay_api=debug,info`）
    pub filter: Option<String>,
    pub json: bool,
}

impl LogConfig {
    pub const LEVEL: Key = Key::both("LOG_LEVEL", "log/level");
    pub const FILTER: Key = Key::env("RUST_LOG");
    pub const JSON: Key = Key::env("LOG_JSON");

    pub fn read(r: &mut Reader<'_>) -> Self {
        Self {
            level: r.or_default(&Self::LEVEL, LogLevel::Info),
            filter: r.optional(&Self::FILTER),
            json: r.or_default(&Self::JSON, true),
        }
    }

    /// `EnvFilter` に渡す指定。上書きがなければレベルをそのまま使う。
    pub fn directive(&self) -> String {
        self.filter
            .clone()
            .unwrap_or_else(|| self.level.as_str().to_string())
    }
}

/// 段階的に有効にする機能。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Feature {
    /// 通知の本文をテンプレートで組み立てる
    TemplateRendering,
    /// 同じ購読者への配信をまとめて送る
    BatchDelivery,
    /// 署名の検証で時刻のずれを厳しく見る
    StrictSignature,
    /// 失敗した配信をデッドレターキューへ送る
    DeadLetter,
}

impl Feature {
    pub const ALL: [Self; 4] = [
        Self::TemplateRendering,
        Self::BatchDelivery,
        Self::StrictSignature,
        Self::DeadLetter,
    ];

    pub fn name(&self) -> &'static str {
        match self {
            Self::TemplateRendering => "template_rendering",
            Self::BatchDelivery => "batch_delivery",
            Self::StrictSignature => "strict_signature",
            Self::DeadLetter => "dead_letter",
        }
    }

    fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|f| f.name() == name)
    }

    fn enabled_by_default(&self) -> bool {
        matches!(self, Self::StrictSignature | Self::DeadLetter)
    }
}

/// 機能フラグの集合。`FEATURE_FLAGS=batch_delivery,-strict_signature` のように、
/// 既定からの差分を書く（`-` を付けると無効にする）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeatureFlags {
    enabled: Vec<Feature>,
}

impl FeatureFlags {
    pub const KEY: Key = Key::both("FEATURE_FLAGS", "features");

    pub fn defaults() -> Self {
        Self {
            enabled: Feature::ALL
                .into_iter()
                .filter(Feature::enabled_by_default)
                .collect(),
        }
    }

    pub fn is_enabled(&self, feature: Feature) -> bool {
        self.enabled.contains(&feature)
    }

    pub fn set(&mut self, feature: Feature, on: bool) {
        self.enabled.retain(|f| *f != feature);
        if on {
            self.enabled.push(feature);
        }
    }

    pub fn read(r: &mut Reader<'_>) -> Self {
        let mut flags = Self::defaults();
        let Some((origin, raw)) = r.raw(&Self::KEY) else {
            return flags;
        };
        let unknown = flags.apply(raw);
        if !unknown.is_empty() {
            r.push(Issue::Invalid {
                key: Self::KEY.env.to_string(),
                origin,
                value: unknown.join(","),
                expected: "a comma separated list of known features",
            });
        }
        flags
    }

    /// 差分の指定を適用し、知らない名前を返す。
    fn apply(&mut self, raw: &str) -> Vec<String> {
        let mut unknown = Vec::new();
        for item in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            let (on, name) = match item.strip_prefix('-') {
                Some(name) => (false, name),
                None => (true, item.strip_prefix('+').unwrap_or(item)),
            };
            match Feature::from_name(&name.to_ascii_lowercase()) {
                Some(f) => self.set(f, on),
                None => unknown.push(item.to_string()),
            }
        }
        unknown
    }
}

impl Default for FeatureFlags {
    fn default() -> Self {
        Self::defaults()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::Sources;

    fn read<T>(env: &[(&str, &str)], f: impl FnOnce(&mut Reader<'_>) -> T) -> (T, usize) {
        let s = Sources::new(env.iter().copied(), Vec::<(String, String)>::new());
        let mut r = Reader::new(&s);
        let value = f(&mut r);
        let issues = r.finish(|| Some(())).err().map_or(0, |e| e.issues().len());
        (value, issues)
    }

    #[test]
    fn 再試行の間隔は倍々に伸びて上限で止まる() {
        let p = RetryPolicy {
            max_attempts: 6,
            base_delay: Seconds(Duration::from_secs(1)),
            max_delay: Seconds(Duration::from_secs(5)),
        };
        let delays: Vec<_> = (1..=6).map(|a| p.delay_after(a)).collect();
        assert_eq!(
            delays,
            vec![
                Some(Duration::from_secs(1)),
                Some(Duration::from_secs(2)),
                Some(Duration::from_secs(4)),
                Some(Duration::from_secs(5)),
                Some(Duration::from_secs(5)),
                None,
            ]
        );
        assert_eq!(p.delay_after(0), None);
    }

    #[test]
    fn 再試行の間隔は大きな回数でもあふれない() {
        let p = RetryPolicy {
            max_attempts: u32::MAX,
            ..RetryPolicy::DEFAULT
        };
        assert_eq!(p.delay_after(100), Some(p.max_delay.0));
    }

    #[test]
    fn 再試行の方針の矛盾を報告する() {
        let (_, issues) = read(
            &[
                ("RETRY_MAX_ATTEMPTS", "0"),
                ("RETRY_BASE_DELAY", "10m"),
                ("RETRY_MAX_DELAY", "1m"),
            ],
            RetryPolicy::read,
        );
        assert_eq!(issues, 2);
    }

    #[test]
    fn レート制限の既定値と範囲() {
        let (rate, issues) = read(&[], RateLimit::read);
        assert_eq!(rate, RateLimit::DEFAULT);
        assert_eq!(rate.window_ms(), 60_000);
        assert_eq!(issues, 0);

        let (_, issues) = read(
            &[("RATE_LIMIT", "0"), ("RATE_LIMIT_WINDOW", "2h")],
            RateLimit::read,
        );
        assert_eq!(issues, 2);
    }

    #[test]
    fn ログのフィルタはレベルより優先される() {
        let (log, _) = read(&[("LOG_LEVEL", "debug")], LogConfig::read);
        assert_eq!(log.directive(), "debug");
        assert!(log.json);
        let (log, _) = read(
            &[
                ("LOG_LEVEL", "debug"),
                ("RUST_LOG", "relay_api=trace,warn"),
                ("LOG_JSON", "false"),
            ],
            LogConfig::read,
        );
        assert_eq!(log.directive(), "relay_api=trace,warn");
        assert!(!log.json);
    }

    #[test]
    fn 機能フラグは既定からの差分で書く() {
        let (flags, issues) = read(
            &[(
                "FEATURE_FLAGS",
                "batch_delivery, -strict_signature,+Template_Rendering",
            )],
            FeatureFlags::read,
        );
        assert_eq!(issues, 0);
        assert!(flags.is_enabled(Feature::BatchDelivery));
        assert!(flags.is_enabled(Feature::TemplateRendering));
        assert!(flags.is_enabled(Feature::DeadLetter));
        assert!(!flags.is_enabled(Feature::StrictSignature));
    }

    #[test]
    fn 知らない機能フラグは問題になる() {
        let (flags, issues) = read(
            &[("FEATURE_FLAGS", "dark_mode,batch_delivery")],
            FeatureFlags::read,
        );
        assert_eq!(issues, 1);
        assert!(flags.is_enabled(Feature::BatchDelivery));
    }

    #[test]
    fn シークレットの参照はパラメータ名の形をとる() {
        assert_eq!(
            SecretRef::parse_value("/relay/prod/signing")
                .unwrap()
                .name(),
            "/relay/prod/signing"
        );
        assert!(SecretRef::parse_value("signing").is_none());
        assert!(SecretRef::parse_value("/").is_none());
    }
}
