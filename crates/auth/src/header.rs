//! `Authorization` ヘッダの解析。

use std::fmt;

/// 1 つのヘッダの値として受け付ける長さの上限。これより長いものはキーとして読まない。
pub const MAX_HEADER_LEN: usize = 512;

/// `Authorization` ヘッダを読めなかったときのエラー。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HeaderError {
    /// ヘッダがない。
    Missing,
    /// `Bearer` 以外の方式（`Basic` など）。方式の名前を持つ。
    UnsupportedScheme(String),
    /// 方式の後に資格情報がない。
    EmptyCredentials,
    /// 長すぎる、空白を含むなど、形が崩れている。
    Malformed,
}

impl fmt::Display for HeaderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing => f.write_str("authorization header is missing"),
            Self::UnsupportedScheme(s) => write!(f, "unsupported authorization scheme: {s}"),
            Self::EmptyCredentials => f.write_str("bearer token is empty"),
            Self::Malformed => f.write_str("authorization header is malformed"),
        }
    }
}

impl std::error::Error for HeaderError {}

/// `Authorization: Bearer <token>` からトークンを取り出す。
///
/// 方式の名前は大文字と小文字を区別しない（RFC 9110）。方式とトークンの間の空白は 1 つ以上を許し、
/// 前後の空白は取り除く。トークンの中の空白は許さない。
pub fn parse_bearer(value: Option<&str>) -> Result<&str, HeaderError> {
    let value = value.ok_or(HeaderError::Missing)?.trim();
    if value.is_empty() {
        return Err(HeaderError::Missing);
    }
    if value.len() > MAX_HEADER_LEN {
        return Err(HeaderError::Malformed);
    }
    let (scheme, rest) = match value.split_once([' ', '\t']) {
        Some((scheme, rest)) => (scheme, rest.trim_start()),
        None => (value, ""),
    };
    if !scheme.eq_ignore_ascii_case("bearer") {
        return Err(HeaderError::UnsupportedScheme(scheme.to_string()));
    }
    if rest.is_empty() {
        return Err(HeaderError::EmptyCredentials);
    }
    if rest.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(HeaderError::Malformed);
    }
    Ok(rest)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_token_leniently() {
        for raw in [
            "Bearer tok",
            "bearer tok",
            "BEARER   tok  ",
            "  Bearer\ttok",
        ] {
            assert_eq!(parse_bearer(Some(raw)), Ok("tok"), "{raw:?}");
        }
    }

    #[test]
    fn rejects_bad_headers() {
        use HeaderError::*;
        let long = format!("Bearer {}", "a".repeat(MAX_HEADER_LEN));
        let cases = [
            ("   ", Missing),
            ("Basic dXNlcjpwYXNz", UnsupportedScheme("Basic".into())),
            ("rk_abc", UnsupportedScheme("rk_abc".into())),
            ("Bearer", EmptyCredentials),
            ("Bearer   ", EmptyCredentials),
            ("Bearer a b", Malformed),
            ("Bearer a\u{0}b", Malformed),
            (long.as_str(), Malformed),
        ];
        for (raw, want) in cases {
            assert_eq!(parse_bearer(Some(raw)), Err(want), "{raw:?}");
        }
        assert_eq!(parse_bearer(None), Err(Missing));
    }
}
