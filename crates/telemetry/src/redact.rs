//! 秘密の値をログに出さないための型。

use std::fmt;

use serde::{Serialize, Serializer};

/// マスクした値を表す文字列。
pub const REDACTED: &str = "[REDACTED]";

/// 中身を表示しない入れ物。`Debug`、`Display`、`Serialize` のどれでも `[REDACTED]` になる。
///
/// 中身を使うときは [`Redacted::expose`] で明示的に取り出す。
#[derive(Clone, PartialEq, Eq, Default)]
pub struct Redacted<T>(T);

impl<T> Redacted<T> {
    pub fn new(value: T) -> Self {
        Self(value)
    }

    pub fn expose(&self) -> &T {
        &self.0
    }

    pub fn into_inner(self) -> T {
        self.0
    }
}

impl<T> From<T> for Redacted<T> {
    fn from(value: T) -> Self {
        Self(value)
    }
}

impl<T> fmt::Debug for Redacted<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(REDACTED)
    }
}

impl<T> fmt::Display for Redacted<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(REDACTED)
    }
}

impl<T> Serialize for Redacted<T> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(REDACTED)
    }
}

/// トークンの末尾だけを見せる表示。どのトークンが使われたかの手がかりを残すためのもの。
///
/// 短いトークンは末尾から推測されやすいので、すべて隠す。
#[derive(Clone, Copy)]
pub struct Masked<'a>(pub &'a str);

impl Masked<'_> {
    /// 末尾を見せるのに必要な長さ
    pub const MIN_LEN: usize = 16;
    const VISIBLE: usize = 4;
}

impl fmt::Display for Masked<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let chars: Vec<char> = self.0.chars().collect();
        if chars.len() < Self::MIN_LEN {
            return f.write_str("****");
        }
        let tail: String = chars[chars.len() - Self::VISIBLE..].iter().collect();
        write!(f, "****{tail}")
    }
}

impl fmt::Debug for Masked<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "\"{self}\"")
    }
}

/// フィールド名を `_` や `.` で区切ったとき、この語を含むものは値を出さない。
const SENSITIVE_WORDS: [&str; 7] = [
    "secret",
    "token",
    "password",
    "authorization",
    "signature",
    "apikey",
    "cookie",
];

/// 名前から見て、値をログに出してはいけないフィールドか。
///
/// [`crate::JsonLayer`] はこれに当たるフィールドの値を、型にかかわらず `[REDACTED]` に置き換える。
pub fn is_sensitive_field(name: &str) -> bool {
    let lower = name.to_ascii_lowercase().replace('-', "_");
    lower
        .split(['_', '.'])
        .any(|word| SENSITIVE_WORDS.contains(&word))
        || lower.contains("api_key")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 隠した値はどの書式でも出ない() {
        let r = Redacted::new("s3cr3t".to_string());
        assert_eq!(format!("{r}"), REDACTED);
        assert_eq!(format!("{r:?}"), REDACTED);
        assert_eq!(serde_json::to_string(&r).unwrap(), "\"[REDACTED]\"");
        assert_eq!(r.expose(), "s3cr3t");
    }

    #[test]
    fn 隠した値を含む構造体の_debug() {
        #[derive(Debug)]
        #[allow(dead_code)]
        struct Credentials {
            user: &'static str,
            password: Redacted<&'static str>,
        }
        let c = Credentials {
            user: "u_alice",
            password: "hunter2".into(),
        };
        let text = format!("{c:?}");
        assert!(text.contains("u_alice"));
        assert!(!text.contains("hunter2"));
    }

    #[test]
    fn 長いトークンは末尾_4_文字だけ見せる() {
        assert_eq!(Masked("tok_0123456789abcdef").to_string(), "****cdef");
        assert_eq!(Masked("short").to_string(), "****");
        assert_eq!(Masked("").to_string(), "****");
        // 文字単位で数える
        assert_eq!(
            format!("{:?}", Masked("あいうえおかきくけこさしすせそたちつ")),
            "\"****そたちつ\""
        );
    }

    #[test]
    fn 名前で秘密のフィールドを見分ける() {
        for name in [
            "secret",
            "signing_secret",
            "access_token",
            "Authorization",
            "x-api-key",
            "api_key",
            "http.cookie",
        ] {
            assert!(is_sensitive_field(name), "{name}");
        }
        for name in [
            "request_id",
            "notice_id",
            "status",
            "tokenizer",
            "credential_hint",
        ] {
            assert!(!is_sensitive_field(name), "{name}");
        }
    }
}
