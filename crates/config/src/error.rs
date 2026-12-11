//! 設定の不足や不正な値を、まとめて報告するためのエラー型。

use std::fmt;

/// 値をどこから読んだか。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    /// 環境変数
    Env,
    /// パラメータストア
    Parameter,
}

impl fmt::Display for Origin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Env => "env",
            Self::Parameter => "parameter",
        })
    }
}

/// 1 つの設定項目についての問題。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Issue {
    /// 必須の項目がどこにもない。
    Missing { key: String },
    /// 値をパースできない。
    Invalid {
        key: String,
        origin: Origin,
        value: String,
        expected: &'static str,
    },
    /// パースはできたが、許される範囲の外。
    OutOfRange { key: String, reason: String },
    /// 複数の項目の組み合わせが矛盾している。
    Conflict { keys: Vec<String>, reason: String },
}

impl Issue {
    /// 問題のある項目のキー（組み合わせの矛盾なら最初のキー）。
    pub fn key(&self) -> &str {
        match self {
            Self::Missing { key } | Self::Invalid { key, .. } | Self::OutOfRange { key, .. } => key,
            Self::Conflict { keys, .. } => keys.first().map(String::as_str).unwrap_or(""),
        }
    }
}

impl fmt::Display for Issue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing { key } => write!(f, "{key} is required"),
            Self::Invalid {
                key,
                origin,
                value,
                expected,
            } => write!(f, "{key} ({origin}) must be {expected}: {value:?}"),
            Self::OutOfRange { key, reason } => write!(f, "{key} is out of range: {reason}"),
            Self::Conflict { keys, reason } => write!(f, "{}: {reason}", keys.join(", ")),
        }
    }
}

/// 設定の読み込みで見つかった問題の一覧。1 つ以上の問題を持つ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigError {
    issues: Vec<Issue>,
}

impl ConfigError {
    /// 問題の一覧から作る。空なら `None`。
    pub fn from_issues(issues: Vec<Issue>) -> Option<Self> {
        if issues.is_empty() {
            None
        } else {
            Some(Self { issues })
        }
    }

    pub fn issues(&self) -> &[Issue] {
        &self.issues
    }

    /// 不足している必須項目のキー。
    pub fn missing_keys(&self) -> Vec<&str> {
        self.issues
            .iter()
            .filter(|i| matches!(i, Issue::Missing { .. }))
            .map(Issue::key)
            .collect()
    }
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid configuration ({} issue(s))", self.issues.len())?;
        for issue in &self.issues {
            write!(f, "\n  - {issue}")?;
        }
        Ok(())
    }
}

impl std::error::Error for ConfigError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 問題がなければエラーにならない() {
        assert!(ConfigError::from_issues(vec![]).is_none());
    }

    #[test]
    fn 表示にすべての問題が並ぶ() {
        let err = ConfigError::from_issues(vec![
            Issue::Missing {
                key: "TABLE_NAME".into(),
            },
            Issue::Invalid {
                key: "RETRY_MAX_ATTEMPTS".into(),
                origin: Origin::Parameter,
                value: "many".into(),
                expected: "an unsigned integer",
            },
        ])
        .unwrap();
        let text = err.to_string();
        assert!(text.starts_with("invalid configuration (2 issue(s))"));
        assert!(text.contains("TABLE_NAME is required"));
        assert!(
            text.contains("RETRY_MAX_ATTEMPTS (parameter) must be an unsigned integer: \"many\"")
        );
        assert_eq!(err.missing_keys(), vec!["TABLE_NAME"]);
    }

    #[test]
    fn 矛盾のキーは最初のものを返す() {
        let issue = Issue::Conflict {
            keys: vec!["A".into(), "B".into()],
            reason: "A must be <= B".into(),
        };
        assert_eq!(issue.key(), "A");
        assert_eq!(issue.to_string(), "A, B: A must be <= B");
    }
}
