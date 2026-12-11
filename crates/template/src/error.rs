//! テンプレートのエラー。構文エラーも評価時のエラーも、テンプレート内の位置を持つ。

use std::fmt;

/// テンプレートの中の位置。行と列は 1 から数える。列は文字単位。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Position {
    pub line: u32,
    pub column: u32,
}

impl Position {
    pub const START: Self = Self { line: 1, column: 1 };

    pub const fn new(line: u32, column: u32) -> Self {
        Self { line, column }
    }
}

impl fmt::Display for Position {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.line, self.column)
    }
}

/// 構文エラーの中身。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyntaxErrorKind {
    UnclosedTag(&'static str),
    UnclosedComment,
    UnterminatedString,
    UnexpectedChar(char),
    InvalidNumber(String),
    UnexpectedToken { found: String, expected: &'static str },
    UnknownFilter(String),
    FilterArity { filter: &'static str, expected: &'static str, found: usize },
    UnknownTag(String),
    /// 対応する開始タグのない `endif` など。
    UnexpectedEndTag(String),
    /// `if` や `for` が閉じられないまま終わった。開始タグの位置を持つ。
    UnclosedBlock { tag: &'static str, opened_at: Position },
}

impl fmt::Display for SyntaxErrorKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnclosedTag(close) => write!(f, "tag is not closed with `{close}`"),
            Self::UnclosedComment => write!(f, "comment is not closed with `#}}`"),
            Self::UnterminatedString => write!(f, "string literal is not terminated"),
            Self::UnexpectedChar(c) => write!(f, "unexpected character {c:?}"),
            Self::InvalidNumber(n) => write!(f, "invalid number: {n}"),
            Self::UnexpectedToken { found, expected } => {
                write!(f, "unexpected {found}, expected {expected}")
            }
            Self::UnknownFilter(name) => write!(f, "unknown filter `{name}`"),
            Self::FilterArity { filter, expected, found } => write!(
                f,
                "filter `{filter}` takes {expected} argument(s), but {found} given"
            ),
            Self::UnknownTag(name) => write!(f, "unknown tag `{name}`"),
            Self::UnexpectedEndTag(name) => write!(f, "unexpected `{name}`"),
            Self::UnclosedBlock { tag, opened_at } => {
                write!(f, "`{tag}` opened at {opened_at} is not closed")
            }
        }
    }
}

/// テンプレートを解析できなかったときのエラー。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyntaxError {
    pub pos: Position,
    pub kind: SyntaxErrorKind,
}

impl SyntaxError {
    pub(crate) fn new(pos: Position, kind: SyntaxErrorKind) -> Self {
        Self { pos, kind }
    }
}

impl fmt::Display for SyntaxError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "syntax error at {}: {}", self.pos, self.kind)
    }
}

impl std::error::Error for SyntaxError {}

/// 評価時のエラーの中身。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RenderErrorKind {
    /// 厳格モードで、未定義の変数を参照した。
    Undefined(String),
    NotIterable(&'static str),
    /// フィルタに渡した値の型が合わない。
    InvalidFilterInput { filter: &'static str, found: &'static str },
    InvalidFilterArgument { filter: &'static str, reason: String },
    /// 比較できない型どうしを比べた。
    IncomparableTypes { left: &'static str, right: &'static str },
    OutputTooLarge { limit: usize },
}

impl fmt::Display for RenderErrorKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Undefined(path) => write!(f, "`{path}` is undefined"),
            Self::NotIterable(ty) => write!(f, "{ty} is not iterable"),
            Self::InvalidFilterInput { filter, found } => {
                write!(f, "filter `{filter}` cannot be applied to {found}")
            }
            Self::InvalidFilterArgument { filter, reason } => {
                write!(f, "invalid argument for filter `{filter}`: {reason}")
            }
            Self::IncomparableTypes { left, right } => {
                write!(f, "cannot compare {left} with {right}")
            }
            Self::OutputTooLarge { limit } => write!(f, "output exceeds {limit} bytes"),
        }
    }
}

/// テンプレートの評価に失敗したときのエラー。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderError {
    pub pos: Position,
    pub kind: RenderErrorKind,
}

impl RenderError {
    pub(crate) fn new(pos: Position, kind: RenderErrorKind) -> Self {
        Self { pos, kind }
    }
}

impl fmt::Display for RenderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "render error at {}: {}", self.pos, self.kind)
    }
}

impl std::error::Error for RenderError {}

/// このクレートの関数が返すエラー。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TemplateError {
    Syntax(SyntaxError),
    Render(RenderError),
}

impl TemplateError {
    pub fn position(&self) -> Position {
        match self {
            Self::Syntax(e) => e.pos,
            Self::Render(e) => e.pos,
        }
    }
}

impl fmt::Display for TemplateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Syntax(e) => e.fmt(f),
            Self::Render(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for TemplateError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Syntax(e) => Some(e),
            Self::Render(e) => Some(e),
        }
    }
}

impl From<SyntaxError> for TemplateError {
    fn from(e: SyntaxError) -> Self {
        Self::Syntax(e)
    }
}

impl From<RenderError> for TemplateError {
    fn from(e: RenderError) -> Self {
        Self::Render(e)
    }
}

/// エラーメッセージに出す、JSON の値の型の名前。
pub(crate) fn type_name(v: &serde_json::Value) -> &'static str {
    use serde_json::Value;
    match v {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn position_display() {
        assert_eq!(Position::new(3, 14).to_string(), "3:14");
    }

    #[test]
    fn syntax_error_display_has_position() {
        let e = SyntaxError::new(
            Position::new(2, 5),
            SyntaxErrorKind::UnknownFilter("shout".into()),
        );
        assert_eq!(e.to_string(), "syntax error at 2:5: unknown filter `shout`");
    }

    #[test]
    fn unclosed_block_mentions_opening_tag() {
        let kind = SyntaxErrorKind::UnclosedBlock {
            tag: "if",
            opened_at: Position::new(1, 3),
        };
        assert_eq!(kind.to_string(), "`if` opened at 1:3 is not closed");
    }

    #[test]
    fn template_error_position() {
        let e: TemplateError =
            RenderError::new(Position::new(4, 2), RenderErrorKind::Undefined("x".into())).into();
        assert_eq!(e.position(), Position::new(4, 2));
        assert_eq!(e.to_string(), "render error at 4:2: `x` is undefined");
    }
}
