//! 環境変数とパラメータストアの値を並べ、項目ごとに読み出す。

use std::collections::HashMap;

use crate::error::{ConfigError, Issue, Origin};
use crate::value::{ConfigValue, Stage};

/// 設定の 1 項目。環境変数の名前と、パラメータストアでの相対パスを持つ。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Key {
    pub env: &'static str,
    /// パラメータストアでのパス（プレフィックスからの相対）。`None` なら環境変数だけから読む。
    pub param: Option<&'static str>,
}

impl Key {
    pub const fn env(env: &'static str) -> Self {
        Self { env, param: None }
    }

    pub const fn both(env: &'static str, param: &'static str) -> Self {
        Self {
            env,
            param: Some(param),
        }
    }
}

/// 段階を決める環境変数。
pub const STAGE: Key = Key::env("RELAY_STAGE");
/// パラメータストアのプレフィックスを上書きする環境変数。既定は `/relay/{stage}`。
pub const PARAM_PREFIX: Key = Key::env("RELAY_PARAM_PREFIX");

/// 設定の読み込み元。環境変数とパラメータストアの値を、どちらもキーと値の一覧で持つ。
///
/// 同じ項目が両方にあるときは環境変数を優先する。
#[derive(Debug, Clone, Default)]
pub struct Sources {
    env: HashMap<String, String>,
    params: HashMap<String, String>,
}

impl Sources {
    pub fn new<E, P, K1, V1, K2, V2>(env: E, params: P) -> Self
    where
        E: IntoIterator<Item = (K1, V1)>,
        P: IntoIterator<Item = (K2, V2)>,
        K1: Into<String>,
        V1: Into<String>,
        K2: Into<String>,
        V2: Into<String>,
    {
        Self {
            env: env.into_iter().map(|(k, v)| (k.into(), v.into())).collect(),
            params: params
                .into_iter()
                .map(|(k, v)| (k.into(), v.into()))
                .collect(),
        }
    }

    /// プロセスの環境変数と、取得済みのパラメータから作る。
    pub fn from_process_env<P, K, V>(params: P) -> Self
    where
        P: IntoIterator<Item = (K, V)>,
        K: Into<String>,
        V: Into<String>,
    {
        Self::new(std::env::vars(), params)
    }

    pub fn env_var(&self, name: &str) -> Option<&str> {
        self.env
            .get(name)
            .map(String::as_str)
            .filter(|v| !v.trim().is_empty())
    }

    pub fn parameter(&self, path: &str) -> Option<&str> {
        self.params.get(path).map(String::as_str)
    }

    /// パラメータストアのプレフィックス。末尾の `/` は含まない。
    ///
    /// 段階の値が不正なときは `dev` として扱う（不正なこと自体は [`Reader`] が報告する）。
    pub fn param_prefix(&self) -> String {
        if let Some(prefix) = self.env_var(PARAM_PREFIX.env) {
            return prefix.trim_end_matches('/').to_string();
        }
        let stage = self
            .env_var(STAGE.env)
            .and_then(Stage::parse_value)
            .unwrap_or(Stage::Dev);
        format!("/relay/{}", stage.as_str())
    }
}

/// 項目を順に読み、問題を貯めておく。最後に [`Reader::finish`] でまとめて報告する。
#[derive(Debug)]
pub struct Reader<'a> {
    sources: &'a Sources,
    prefix: String,
    issues: Vec<Issue>,
}

impl<'a> Reader<'a> {
    pub fn new(sources: &'a Sources) -> Self {
        Self {
            sources,
            prefix: sources.param_prefix(),
            issues: Vec::new(),
        }
    }

    pub fn param_path(&self, relative: &str) -> String {
        format!("{}/{}", self.prefix, relative.trim_start_matches('/'))
    }

    /// 項目の生の値と、その出どころ。
    pub fn raw(&self, key: &Key) -> Option<(Origin, &'a str)> {
        if let Some(v) = self.sources.env_var(key.env) {
            return Some((Origin::Env, v));
        }
        let path = self.param_path(key.param?);
        self.sources
            .parameter(&path)
            .map(|v| (Origin::Parameter, v))
    }

    /// 値があればパースする。なければ `None`。不正なら問題として記録して `None`。
    pub fn optional<T: ConfigValue>(&mut self, key: &Key) -> Option<T> {
        let (origin, raw) = self.raw(key)?;
        let parsed = T::parse_value(raw);
        if parsed.is_none() {
            self.issues.push(Issue::Invalid {
                key: key.env.to_string(),
                origin,
                value: raw.to_string(),
                expected: T::EXPECTED,
            });
        }
        parsed
    }

    /// 値がなければ既定値を使う。不正な値は既定値で置き換えず、問題として記録する。
    pub fn or_default<T: ConfigValue>(&mut self, key: &Key, default: T) -> T {
        if self.raw(key).is_none() {
            return default;
        }
        self.optional(key).unwrap_or(default)
    }

    /// 必須の項目。なければ問題として記録する。
    pub fn required<T: ConfigValue>(&mut self, key: &Key) -> Option<T> {
        if self.raw(key).is_none() {
            self.issues.push(Issue::Missing {
                key: key.env.to_string(),
            });
            return None;
        }
        self.optional(key)
    }

    /// 範囲の条件を確かめ、満たさなければ問題として記録する。
    pub fn ensure(&mut self, ok: bool, key: &Key, reason: impl Into<String>) {
        if !ok {
            self.issues.push(Issue::OutOfRange {
                key: key.env.to_string(),
                reason: reason.into(),
            });
        }
    }

    /// 複数の項目の組み合わせの条件を確かめる。
    pub fn ensure_consistent(&mut self, ok: bool, keys: &[&Key], reason: impl Into<String>) {
        if !ok {
            self.issues.push(Issue::Conflict {
                keys: keys.iter().map(|k| k.env.to_string()).collect(),
                reason: reason.into(),
            });
        }
    }

    pub fn push(&mut self, issue: Issue) {
        self.issues.push(issue);
    }

    pub fn has_issues(&self) -> bool {
        !self.issues.is_empty()
    }

    /// 問題がなければ `build` の結果を返す。
    ///
    /// 必須の項目が `None` のときは必ず問題が記録されているので、`build` の中では `?` で取り出せばよい。
    pub fn finish<T>(self, build: impl FnOnce() -> Option<T>) -> Result<T, ConfigError> {
        if let Some(err) = ConfigError::from_issues(self.issues) {
            return Err(err);
        }
        Ok(build().expect("required values are present when there are no issues"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TABLE: Key = Key::both("TABLE_NAME", "dynamodb/table");
    const LIMIT: Key = Key::both("LIMIT", "limit");

    fn sources(env: &[(&str, &str)], params: &[(&str, &str)]) -> Sources {
        Sources::new(env.iter().copied(), params.iter().copied())
    }

    #[test]
    fn プレフィックスは段階から決まる() {
        assert_eq!(sources(&[], &[]).param_prefix(), "/relay/dev");
        assert_eq!(
            sources(&[("RELAY_STAGE", "prod")], &[]).param_prefix(),
            "/relay/prod"
        );
        assert_eq!(
            sources(&[("RELAY_PARAM_PREFIX", "/custom/")], &[]).param_prefix(),
            "/custom"
        );
    }

    #[test]
    fn 環境変数がパラメータより優先される() {
        let s = sources(
            &[("TABLE_NAME", "from-env")],
            &[("/relay/dev/dynamodb/table", "from-param")],
        );
        let r = Reader::new(&s);
        assert_eq!(r.raw(&TABLE), Some((Origin::Env, "from-env")));

        let s = sources(&[], &[("/relay/dev/dynamodb/table", "from-param")]);
        let r = Reader::new(&s);
        assert_eq!(r.raw(&TABLE), Some((Origin::Parameter, "from-param")));
    }

    #[test]
    fn 空の環境変数はないものとして扱う() {
        let s = sources(
            &[("TABLE_NAME", "  ")],
            &[("/relay/dev/dynamodb/table", "from-param")],
        );
        let r = Reader::new(&s);
        assert_eq!(r.raw(&TABLE), Some((Origin::Parameter, "from-param")));
    }

    #[test]
    fn 問題をまとめて報告する() {
        let s = sources(&[("LIMIT", "ten")], &[]);
        let mut r = Reader::new(&s);
        let table = r.required::<String>(&TABLE);
        let limit = r.or_default::<u32>(&LIMIT, 10);
        assert_eq!(limit, 10);
        let err = r.finish(|| Some((table?, limit))).unwrap_err();
        assert_eq!(err.issues().len(), 2);
        assert_eq!(err.missing_keys(), vec!["TABLE_NAME"]);
        assert!(matches!(
            &err.issues()[1],
            Issue::Invalid { key, origin: Origin::Env, value, .. } if key == "LIMIT" && value == "ten"
        ));
    }

    #[test]
    fn 範囲と組み合わせの検査() {
        let s = sources(&[], &[]);
        let mut r = Reader::new(&s);
        r.ensure(true, &LIMIT, "unused");
        assert!(!r.has_issues());
        r.ensure(false, &LIMIT, "must be positive");
        r.ensure_consistent(false, &[&LIMIT, &TABLE], "conflict");
        let err = r.finish(|| Some(())).unwrap_err();
        assert_eq!(err.issues().len(), 2);
    }
}
