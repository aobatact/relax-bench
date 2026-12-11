//! 設定の値の型と、文字列からのパース。

use std::fmt;
use std::str::FromStr;
use std::time::Duration;

use serde::{Deserialize, Serialize};

/// 文字列の設定値から作れる型。
pub trait ConfigValue: Sized {
    /// エラーの表示に使う、期待する値の説明。
    const EXPECTED: &'static str;

    fn parse_value(raw: &str) -> Option<Self>;
}

impl ConfigValue for String {
    const EXPECTED: &'static str = "a non-empty string";

    fn parse_value(raw: &str) -> Option<Self> {
        let raw = raw.trim();
        (!raw.is_empty()).then(|| raw.to_string())
    }
}

impl ConfigValue for bool {
    const EXPECTED: &'static str = "a boolean (true/false, 1/0, yes/no, on/off)";

    fn parse_value(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "true" | "1" | "yes" | "on" => Some(true),
            "false" | "0" | "no" | "off" => Some(false),
            _ => None,
        }
    }
}

macro_rules! unsigned_value {
    ($($t:ty),*) => {
        $(
            impl ConfigValue for $t {
                const EXPECTED: &'static str = "an unsigned integer";

                fn parse_value(raw: &str) -> Option<Self> {
                    // 桁区切りの `_` は読みやすさのために許す。
                    let digits: String = raw.trim().chars().filter(|c| *c != '_').collect();
                    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
                        return None;
                    }
                    digits.parse().ok()
                }
            }
        )*
    };
}

unsigned_value!(u32, u64, usize);

/// 秒で書く時間。`30`、`30s`、`5m`、`1h`、`250ms` を受け付ける。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Seconds(#[serde(with = "duration_ms")] pub Duration);

impl ConfigValue for Seconds {
    const EXPECTED: &'static str = "a duration (e.g. 30, 30s, 250ms, 5m, 1h)";

    fn parse_value(raw: &str) -> Option<Self> {
        let raw = raw.trim();
        let split = raw.find(|c: char| !c.is_ascii_digit()).unwrap_or(raw.len());
        let (number, unit) = raw.split_at(split);
        let n = u64::parse_value(number)?;
        let duration = match unit {
            "" | "s" => Duration::from_secs(n),
            "ms" => Duration::from_millis(n),
            "m" => Duration::from_secs(n.checked_mul(60)?),
            "h" => Duration::from_secs(n.checked_mul(3600)?),
            _ => return None,
        };
        Some(Self(duration))
    }
}

/// `Duration` をミリ秒の整数として直列化する。
mod duration_ms {
    use std::time::Duration;

    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(d: &Duration, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_u64(d.as_millis() as u64)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Duration, D::Error> {
        u64::deserialize(d).map(Duration::from_millis)
    }
}

/// HTTP(S) の URL。パースは最小限で、スキームとホストがあることだけを確かめる。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Url(String);

impl Url {
    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn is_https(&self) -> bool {
        self.0.starts_with("https://")
    }

    /// スキームを除いた、最初の `/` までの部分（ポートを含む）。
    pub fn host(&self) -> &str {
        let rest = self.0.split_once("://").map(|(_, r)| r).unwrap_or("");
        rest.split(['/', '?', '#']).next().unwrap_or("")
    }
}

impl ConfigValue for Url {
    const EXPECTED: &'static str = "an http(s) URL";

    fn parse_value(raw: &str) -> Option<Self> {
        let raw = raw.trim();
        let (scheme, rest) = raw.split_once("://")?;
        if !matches!(scheme, "http" | "https") || raw.chars().any(char::is_whitespace) {
            return None;
        }
        let host = rest.split(['/', '?', '#']).next()?;
        if host.is_empty() || host.starts_with(':') {
            return None;
        }
        Some(Self(raw.to_string()))
    }
}

impl fmt::Display for Url {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// ログのレベル。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LogLevel {
    Trace,
    Debug,
    Info,
    Warn,
    Error,
}

impl LogLevel {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Trace => "trace",
            Self::Debug => "debug",
            Self::Info => "info",
            Self::Warn => "warn",
            Self::Error => "error",
        }
    }
}

impl FromStr for LogLevel {
    type Err = ();

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "trace" => Ok(Self::Trace),
            "debug" => Ok(Self::Debug),
            "info" => Ok(Self::Info),
            "warn" | "warning" => Ok(Self::Warn),
            "error" => Ok(Self::Error),
            _ => Err(()),
        }
    }
}

impl ConfigValue for LogLevel {
    const EXPECTED: &'static str = "one of trace, debug, info, warn, error";

    fn parse_value(raw: &str) -> Option<Self> {
        raw.parse().ok()
    }
}

impl fmt::Display for LogLevel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// 実行環境の段階。パラメータストアのパスにも使う。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Stage {
    Dev,
    Staging,
    Prod,
}

impl Stage {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Dev => "dev",
            Self::Staging => "staging",
            Self::Prod => "prod",
        }
    }
}

impl ConfigValue for Stage {
    const EXPECTED: &'static str = "one of dev, staging, prod";

    fn parse_value(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "dev" | "local" => Some(Self::Dev),
            "staging" | "stg" => Some(Self::Staging),
            "prod" | "production" => Some(Self::Prod),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 真偽値は複数の書き方を受け付ける() {
        for raw in ["true", "TRUE", "1", "yes", " on "] {
            assert_eq!(bool::parse_value(raw), Some(true), "{raw}");
        }
        for raw in ["false", "0", "No", "off"] {
            assert_eq!(bool::parse_value(raw), Some(false), "{raw}");
        }
        assert_eq!(bool::parse_value("maybe"), None);
    }

    #[test]
    fn 整数は符号と小数を拒む() {
        assert_eq!(u32::parse_value("42"), Some(42));
        assert_eq!(u64::parse_value("1_000_000"), Some(1_000_000));
        assert_eq!(u32::parse_value("-1"), None);
        assert_eq!(u32::parse_value("+1"), None);
        assert_eq!(u32::parse_value("1.5"), None);
        assert_eq!(u32::parse_value(""), None);
        assert_eq!(u32::parse_value("99999999999"), None);
    }

    #[test]
    fn 時間は単位つきで書ける() {
        let secs = |raw| Seconds::parse_value(raw).map(|s| s.0);
        assert_eq!(secs("30"), Some(Duration::from_secs(30)));
        assert_eq!(secs("30s"), Some(Duration::from_secs(30)));
        assert_eq!(secs("250ms"), Some(Duration::from_millis(250)));
        assert_eq!(secs("5m"), Some(Duration::from_secs(300)));
        assert_eq!(secs("2h"), Some(Duration::from_secs(7200)));
        assert_eq!(secs("5d"), None);
        assert_eq!(secs("s"), None);
        assert_eq!(secs("1.5s"), None);
    }

    #[test]
    fn 時間はミリ秒で直列化する() {
        let s = Seconds(Duration::from_millis(1500));
        assert_eq!(serde_json::to_string(&s).unwrap(), "1500");
        let back: Seconds = serde_json::from_str("1500").unwrap();
        assert_eq!(back, s);
    }

    #[test]
    fn url_はスキームとホストを確かめる() {
        let u = Url::parse_value("https://sqs.example.test/123/queue.fifo").unwrap();
        assert!(u.is_https());
        assert_eq!(u.host(), "sqs.example.test");
        let local = Url::parse_value("http://localhost:4566?x=1").unwrap();
        assert!(!local.is_https());
        assert_eq!(local.host(), "localhost:4566");
        assert!(Url::parse_value("ftp://host/x").is_none());
        assert!(Url::parse_value("https://").is_none());
        assert!(Url::parse_value("https://:443/").is_none());
        assert!(Url::parse_value("https://a b/").is_none());
        assert!(Url::parse_value("queue").is_none());
    }

    #[test]
    fn ログのレベルと段階の別名() {
        assert_eq!(LogLevel::parse_value("WARNING"), Some(LogLevel::Warn));
        assert_eq!(LogLevel::parse_value("verbose"), None);
        assert!(LogLevel::Debug < LogLevel::Info);
        assert_eq!(Stage::parse_value("production"), Some(Stage::Prod));
        assert_eq!(Stage::parse_value("stg"), Some(Stage::Staging));
        assert_eq!(Stage::parse_value("qa"), None);
    }

    #[test]
    fn 空の文字列は値として扱わない() {
        assert_eq!(String::parse_value("  "), None);
        assert_eq!(String::parse_value(" notices "), Some("notices".into()));
    }
}
