//! 入力の検証と、そのエラー。
//!
//! 作成用・更新用の入力型は、検証で見つかった問題をフィールドごとに [`FieldError`] として集め、
//! まとめて [`ValidationErrors`] で返す。API はこれをそのまま JSON でクライアントに返せる。

use std::fmt;

use relay_domain::DomainError;
use serde::{Deserialize, Deserializer, Serialize};

/// 検証エラーの種類。クライアントが機械的に扱うためのコード。
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, strum::Display, strum::AsRefStr,
)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub enum ErrorCode {
    /// 必須の値がない。
    Required,
    /// 空文字列や空白だけ。
    Empty,
    TooLong,
    TooShort,
    OutOfRange,
    /// 形式が正しくない（ID、URL、メールアドレスなど）。
    InvalidFormat,
    /// 列挙の値として知らないもの。
    UnknownValue,
    Duplicate,
    /// 他のフィールドとの組み合わせが正しくない。
    Conflict,
}

/// どのフィールドかを決める前の、値ひとつについての検証エラー。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Invalid {
    pub code: ErrorCode,
    pub message: String,
}

impl Invalid {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    /// フィールド名をつけて [`FieldError`] にする。
    pub fn at(self, field: impl Into<String>) -> FieldError {
        FieldError {
            field: field.into(),
            code: self.code,
            message: self.message,
        }
    }
}

impl fmt::Display for Invalid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for Invalid {}

impl From<DomainError> for Invalid {
    fn from(e: DomainError) -> Self {
        let code = match e {
            DomainError::EmptyId(_) | DomainError::EmptyText => ErrorCode::Empty,
            DomainError::TextTooLong { .. } => ErrorCode::TooLong,
            DomainError::UnknownKind(_) => ErrorCode::UnknownValue,
            DomainError::InvalidId { .. } | DomainError::InvalidCursor(_) => {
                ErrorCode::InvalidFormat
            }
        };
        Self::new(code, e.to_string())
    }
}

/// フィールドひとつについての検証エラー。`field` は `destination.url` や `scopes[1]` のような経路。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FieldError {
    pub field: String,
    pub code: ErrorCode,
    pub message: String,
}

impl fmt::Display for FieldError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {} ({})", self.field, self.message, self.code)
    }
}

/// 1 つ以上の [`FieldError`]。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ValidationErrors(Vec<FieldError>);

impl ValidationErrors {
    /// エラーが 1 件だけのもの。
    pub fn single(field: impl Into<String>, invalid: Invalid) -> Self {
        Self(vec![invalid.at(field)])
    }

    pub fn errors(&self) -> &[FieldError] {
        &self.0
    }

    pub fn into_errors(self) -> Vec<FieldError> {
        self.0
    }

    /// 指定したフィールドのエラー。
    pub fn get(&self, field: &str) -> Option<&FieldError> {
        self.0.iter().find(|e| e.field == field)
    }

    pub fn has(&self, field: &str, code: ErrorCode) -> bool {
        self.0.iter().any(|e| e.field == field && e.code == code)
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl fmt::Display for ValidationErrors {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "validation failed")?;
        for (i, e) in self.0.iter().enumerate() {
            f.write_str(if i == 0 { ": " } else { "; " })?;
            write!(f, "{e}")?;
        }
        Ok(())
    }
}

impl std::error::Error for ValidationErrors {}

/// 検証中のエラーを集める。入れ子の入力は [`Validator::nested`] で経路の接頭辞をつける。
#[derive(Debug, Default)]
pub(crate) struct Validator {
    prefix: String,
    errors: Vec<FieldError>,
}

impl Validator {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    fn path(&self, field: &str) -> String {
        if self.prefix.is_empty() {
            field.to_string()
        } else if field.starts_with('[') {
            format!("{}{field}", self.prefix)
        } else {
            format!("{}.{field}", self.prefix)
        }
    }

    pub(crate) fn push(&mut self, field: &str, invalid: Invalid) {
        let path = self.path(field);
        self.errors.push(invalid.at(path));
    }

    /// 結果を見て、エラーなら記録して `None` を返す。
    pub(crate) fn check<T, E: Into<Invalid>>(
        &mut self,
        field: &str,
        result: Result<T, E>,
    ) -> Option<T> {
        match result {
            Ok(v) => Some(v),
            Err(e) => {
                self.push(field, e.into());
                None
            }
        }
    }

    /// 入れ子の入力を検証する。`f` の中で記録したエラーには `field.` の接頭辞がつく。
    pub(crate) fn nested<T>(&mut self, field: &str, f: impl FnOnce(&mut Validator) -> T) -> T {
        let mut inner = Validator {
            prefix: self.path(field),
            errors: Vec::new(),
        };
        let out = f(&mut inner);
        self.errors.append(&mut inner.errors);
        out
    }

    pub(crate) fn finish(self) -> Result<(), ValidationErrors> {
        if self.errors.is_empty() {
            Ok(())
        } else {
            Err(ValidationErrors(self.errors))
        }
    }
}

/// 前後の空白を落とし、空でなく、`max` 文字以下で、制御文字を含まない文字列にする。
pub(crate) fn text(raw: &str, max: usize) -> Result<String, Invalid> {
    let t = raw.trim();
    if t.is_empty() {
        return Err(Invalid::new(ErrorCode::Empty, "must not be empty"));
    }
    let len = t.chars().count();
    if len > max {
        return Err(Invalid::new(
            ErrorCode::TooLong,
            format!("must be at most {max} characters (got {len})"),
        ));
    }
    if t.chars().any(|c| c.is_control() && c != '\n' && c != '\t') {
        return Err(Invalid::new(
            ErrorCode::InvalidFormat,
            "must not contain control characters",
        ));
    }
    Ok(t.to_string())
}

/// 任意の説明文。空白だけなら `None` にする。
pub(crate) fn optional_text(raw: Option<&str>, max: usize) -> Result<Option<String>, Invalid> {
    match raw {
        Some(s) if !s.trim().is_empty() => text(s, max).map(Some),
        _ => Ok(None),
    }
}

/// 数値が範囲内かどうか。
pub(crate) fn in_range<T: PartialOrd + fmt::Display + Copy>(
    value: T,
    min: T,
    max: T,
) -> Result<T, Invalid> {
    if value < min || value > max {
        Err(Invalid::new(
            ErrorCode::OutOfRange,
            format!("must be between {min} and {max} (got {value})"),
        ))
    } else {
        Ok(value)
    }
}

/// strum の `EnumString` を持つ列挙を、知らない値をエラーにして読む。
pub(crate) fn parse_enum<T: std::str::FromStr>(raw: &str, what: &str) -> Result<T, Invalid> {
    raw.trim()
        .parse()
        .map_err(|_| Invalid::new(ErrorCode::UnknownValue, format!("unknown {what}: {raw:?}")))
}

/// 更新用の入力で、フィールドを「変えない」「消す」「この値にする」のどれにするかを表す。
///
/// JSON でフィールドがなければ `Keep`、`null` なら `Clear`、値があれば `Set`。
/// 構造体のフィールドには `#[serde(default)]` をつけて使う。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Patch<T> {
    #[default]
    Keep,
    Clear,
    Set(T),
}

impl<T> Patch<T> {
    pub fn is_keep(&self) -> bool {
        matches!(self, Self::Keep)
    }

    /// 今の値に当てはめた結果。
    pub fn apply_to(self, current: Option<T>) -> Option<T> {
        match self {
            Self::Keep => current,
            Self::Clear => None,
            Self::Set(v) => Some(v),
        }
    }

    pub fn map<U>(self, f: impl FnOnce(T) -> U) -> Patch<U> {
        match self {
            Self::Keep => Patch::Keep,
            Self::Clear => Patch::Clear,
            Self::Set(v) => Patch::Set(f(v)),
        }
    }

    pub fn as_ref(&self) -> Patch<&T> {
        match self {
            Self::Keep => Patch::Keep,
            Self::Clear => Patch::Clear,
            Self::Set(v) => Patch::Set(v),
        }
    }
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Patch<T> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Ok(match Option::<T>::deserialize(d)? {
            Some(v) => Self::Set(v),
            None => Self::Clear,
        })
    }
}

impl<T: Serialize> Serialize for Patch<T> {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Set(v) => s.serialize_some(v),
            Self::Keep | Self::Clear => s.serialize_none(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validator_collects_nested_paths() {
        let mut v = Validator::new();
        v.push("name", Invalid::new(ErrorCode::Empty, "must not be empty"));
        v.nested("destination", |v| {
            v.push("url", Invalid::new(ErrorCode::InvalidFormat, "bad"));
            v.nested("headers", |v| {
                v.push("[0]", Invalid::new(ErrorCode::Empty, "x"))
            });
        });
        let errs = v.finish().unwrap_err();
        let fields: Vec<_> = errs.errors().iter().map(|e| e.field.as_str()).collect();
        assert_eq!(
            fields,
            ["name", "destination.url", "destination.headers[0]"]
        );
        assert!(errs.has("destination.url", ErrorCode::InvalidFormat));
    }

    #[test]
    fn validator_check_keeps_ok_values() {
        let mut v = Validator::new();
        assert_eq!(v.check::<_, Invalid>("a", Ok(1)), Some(1));
        assert_eq!(v.check("b", in_range(5, 1, 3)), None);
        assert!(v.finish().unwrap_err().has("b", ErrorCode::OutOfRange));
    }

    #[test]
    fn domain_error_maps_to_code() {
        let inv: Invalid = DomainError::EmptyId("user id").into();
        assert_eq!(inv.code, ErrorCode::Empty);
        let inv: Invalid = DomainError::InvalidId {
            kind: "user id",
            value: "x".into(),
        }
        .into();
        assert_eq!(inv.code, ErrorCode::InvalidFormat);
    }

    #[test]
    fn text_trims_and_limits() {
        assert_eq!(text("  hi ", 5).unwrap(), "hi");
        assert_eq!(text("   ", 5).unwrap_err().code, ErrorCode::Empty);
        assert_eq!(
            text("あいうえおか", 5).unwrap_err().code,
            ErrorCode::TooLong
        );
        assert_eq!(
            text("a\u{7}b", 5).unwrap_err().code,
            ErrorCode::InvalidFormat
        );
        assert_eq!(text("a\nb", 5).unwrap(), "a\nb");
    }

    #[test]
    fn optional_text_treats_blank_as_none() {
        assert_eq!(optional_text(None, 3).unwrap(), None);
        assert_eq!(optional_text(Some("  "), 3).unwrap(), None);
        assert_eq!(optional_text(Some(" ab "), 3).unwrap(), Some("ab".into()));
        assert!(optional_text(Some("abcd"), 3).is_err());
    }

    #[test]
    fn errors_serialize_as_array() {
        let errs = ValidationErrors::single("name", Invalid::new(ErrorCode::TooLong, "long"));
        let v = serde_json::to_value(&errs).unwrap();
        assert_eq!(
            v,
            serde_json::json!([{ "field": "name", "code": "too_long", "message": "long" }])
        );
        assert_eq!(errs.to_string(), "validation failed: name: long (too_long)");
    }

    #[derive(Debug, Deserialize)]
    struct Body {
        #[serde(default)]
        note: Patch<String>,
    }

    #[test]
    fn patch_distinguishes_missing_null_and_value() {
        let b: Body = serde_json::from_str("{}").unwrap();
        assert_eq!(b.note, Patch::Keep);
        let b: Body = serde_json::from_str(r#"{"note":null}"#).unwrap();
        assert_eq!(b.note, Patch::Clear);
        let b: Body = serde_json::from_str(r#"{"note":"x"}"#).unwrap();
        assert_eq!(b.note, Patch::Set("x".into()));
    }

    #[test]
    fn patch_apply_to() {
        assert_eq!(Patch::Keep.apply_to(Some(1)), Some(1));
        assert_eq!(Patch::Clear.apply_to(Some(1)), None);
        assert_eq!(Patch::Set(2).apply_to(Some(1)), Some(2));
        assert_eq!(Patch::Set(2).map(|n| n * 10), Patch::Set(20));
    }
}
