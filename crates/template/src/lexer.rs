//! 字句解析。テンプレートの文字列を、位置つきのトークンの列にする。
//!
//! タグの外側は `Text` トークンになる。`{{ ... }}` と `{% ... %}` の内側は、
//! 識別子や文字列などの細かいトークンに分ける。`{# ... #}` はコメントで、トークンを出さない。
//! 開始タグの直後や終了タグの直前に `-` を書くと、隣の `Text` の空白を削る。

use crate::error::{Position, SyntaxError, SyntaxErrorKind};

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Tok {
    Text(String),
    /// `{{`
    VarStart,
    /// `}}`
    VarEnd,
    /// `{%`
    BlockStart,
    /// `%}`
    BlockEnd,
    Ident(String),
    Str(String),
    Int(i64),
    Float(f64),
    Dot,
    Pipe,
    Comma,
    LParen,
    RParen,
    LBracket,
    RBracket,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

impl Tok {
    /// エラーメッセージに出す、トークンの説明。
    pub(crate) fn describe(&self) -> String {
        match self {
            Self::Text(_) => "text".into(),
            Self::VarStart => "`{{`".into(),
            Self::VarEnd => "`}}`".into(),
            Self::BlockStart => "`{%`".into(),
            Self::BlockEnd => "`%}`".into(),
            Self::Ident(name) => format!("`{name}`"),
            Self::Str(s) => format!("string {s:?}"),
            Self::Int(n) => format!("number {n}"),
            Self::Float(n) => format!("number {n}"),
            Self::Dot => "`.`".into(),
            Self::Pipe => "`|`".into(),
            Self::Comma => "`,`".into(),
            Self::LParen => "`(`".into(),
            Self::RParen => "`)`".into(),
            Self::LBracket => "`[`".into(),
            Self::RBracket => "`]`".into(),
            Self::Eq => "`==`".into(),
            Self::Ne => "`!=`".into(),
            Self::Lt => "`<`".into(),
            Self::Le => "`<=`".into(),
            Self::Gt => "`>`".into(),
            Self::Ge => "`>=`".into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Token {
    pub tok: Tok,
    pub pos: Position,
}

/// テンプレートをトークンに分ける。
pub(crate) fn tokenize(src: &str) -> Result<Vec<Token>, SyntaxError> {
    let mut lexer = Lexer {
        src,
        offset: 0,
        line: 1,
        column: 1,
        tokens: Vec::new(),
        trim_next_text: false,
    };
    lexer.run()?;
    Ok(lexer.tokens)
}

struct Lexer<'a> {
    src: &'a str,
    /// バイト単位の現在位置
    offset: usize,
    line: u32,
    column: u32,
    tokens: Vec<Token>,
    trim_next_text: bool,
}

impl Lexer<'_> {
    fn pos(&self) -> Position {
        Position::new(self.line, self.column)
    }

    fn rest(&self) -> &str {
        &self.src[self.offset..]
    }

    fn peek(&self) -> Option<char> {
        self.rest().chars().next()
    }

    fn bump(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.offset += c.len_utf8();
        if c == '\n' {
            self.line += 1;
            self.column = 1;
        } else {
            self.column += 1;
        }
        Some(c)
    }

    fn bump_n(&mut self, n: usize) {
        for _ in 0..n {
            self.bump();
        }
    }

    fn push(&mut self, tok: Tok, pos: Position) {
        self.tokens.push(Token { tok, pos });
    }

    fn run(&mut self) -> Result<(), SyntaxError> {
        while self.offset < self.src.len() {
            let start = self.pos();
            let text_len = find_tag_start(self.rest()).unwrap_or(self.rest().len());
            if text_len > 0 {
                let mut text = self.rest()[..text_len].to_string();
                self.advance_bytes(text_len);
                if std::mem::take(&mut self.trim_next_text) {
                    text = text.trim_start().to_string();
                }
                if !text.is_empty() {
                    self.push(Tok::Text(text), start);
                }
                continue;
            }
            self.lex_tag()?;
        }
        Ok(())
    }

    /// 改行を含むかもしれない部分を、位置を数えながら読み飛ばす。
    fn advance_bytes(&mut self, len: usize) {
        let end = self.offset + len;
        while self.offset < end {
            self.bump();
        }
    }

    /// 直前の `Text` の末尾の空白を削る。空になったら取り除く。
    fn trim_previous_text(&mut self) {
        if let Some(Token { tok: Tok::Text(text), .. }) = self.tokens.last_mut() {
            let trimmed_len = text.trim_end().len();
            text.truncate(trimmed_len);
            if text.is_empty() {
                self.tokens.pop();
            }
        }
    }

    fn lex_tag(&mut self) -> Result<(), SyntaxError> {
        let start = self.pos();
        let opener = &self.rest()[..2];
        let (start_tok, close) = match opener {
            "{{" => (Tok::VarStart, "}}"),
            "{%" => (Tok::BlockStart, "%}"),
            _ => return self.lex_comment(),
        };
        self.bump_n(2);
        if self.peek() == Some('-') {
            self.bump();
            self.trim_previous_text();
        }
        self.push(start_tok, start);
        loop {
            self.skip_whitespace();
            let pos = self.pos();
            let rest = self.rest();
            if rest.is_empty() {
                return Err(SyntaxError::new(start, SyntaxErrorKind::UnclosedTag(close)));
            }
            // `-}}` のような、空白を削る指定つきの終わり
            let (trim, closer_at) = if rest.starts_with('-') && is_closer(&rest[1..]) {
                (true, 1)
            } else {
                (false, 0)
            };
            if is_closer(&rest[closer_at..]) {
                let closer = &rest[closer_at..closer_at + 2];
                let tok = if closer == "}}" { Tok::VarEnd } else { Tok::BlockEnd };
                self.bump_n(closer_at + 2);
                // 閉じ方の食い違い（`{{ x %}` など）は構文解析で検出する
                self.push(tok, pos);
                self.trim_next_text = trim;
                return Ok(());
            }
            let tok = self.lex_inner_token(pos)?;
            self.push(tok, pos);
        }
    }

    fn lex_comment(&mut self) -> Result<(), SyntaxError> {
        let start = self.pos();
        self.bump_n(2);
        if self.peek() == Some('-') {
            self.trim_previous_text();
        }
        let Some(end) = self.rest().find("#}") else {
            return Err(SyntaxError::new(start, SyntaxErrorKind::UnclosedComment));
        };
        let trim = self.rest()[..end].ends_with('-');
        self.advance_bytes(end + 2);
        self.trim_next_text = trim;
        Ok(())
    }

    fn skip_whitespace(&mut self) {
        while self.peek().is_some_and(char::is_whitespace) {
            self.bump();
        }
    }

    fn lex_inner_token(&mut self, pos: Position) -> Result<Tok, SyntaxError> {
        let c = self.peek().expect("caller checked that input remains");
        let two = self.rest().get(..2).unwrap_or("");
        let op = match two {
            "==" => Some(Tok::Eq),
            "!=" => Some(Tok::Ne),
            "<=" => Some(Tok::Le),
            ">=" => Some(Tok::Ge),
            _ => None,
        };
        if let Some(op) = op {
            self.bump_n(2);
            return Ok(op);
        }
        let single = match c {
            '.' => Some(Tok::Dot),
            '|' => Some(Tok::Pipe),
            ',' => Some(Tok::Comma),
            '(' => Some(Tok::LParen),
            ')' => Some(Tok::RParen),
            '[' => Some(Tok::LBracket),
            ']' => Some(Tok::RBracket),
            '<' => Some(Tok::Lt),
            '>' => Some(Tok::Gt),
            _ => None,
        };
        if let Some(tok) = single {
            self.bump();
            return Ok(tok);
        }
        if c == '"' || c == '\'' {
            return self.lex_string(pos);
        }
        let next_is_digit = self.rest()[c.len_utf8()..]
            .chars()
            .next()
            .is_some_and(|d| d.is_ascii_digit());
        if c.is_ascii_digit() || (c == '-' && next_is_digit) {
            return self.lex_number(pos);
        }
        if c.is_ascii_alphabetic() || c == '_' {
            let mut name = String::new();
            while let Some(c) = self.peek().filter(|c| c.is_ascii_alphanumeric() || *c == '_') {
                name.push(c);
                self.bump();
            }
            return Ok(Tok::Ident(name));
        }
        Err(SyntaxError::new(pos, SyntaxErrorKind::UnexpectedChar(c)))
    }

    fn lex_string(&mut self, pos: Position) -> Result<Tok, SyntaxError> {
        let quote = self.bump().expect("caller saw the quote");
        let mut value = String::new();
        loop {
            match self.bump() {
                None => return Err(SyntaxError::new(pos, SyntaxErrorKind::UnterminatedString)),
                Some(c) if c == quote => return Ok(Tok::Str(value)),
                Some('\\') => {
                    let escaped = match self.bump() {
                        Some('n') => '\n',
                        Some('t') => '\t',
                        Some(c @ ('\\' | '"' | '\'')) => c,
                        Some(c) => {
                            let at = Position::new(self.line, self.column - 1);
                            return Err(SyntaxError::new(at, SyntaxErrorKind::UnexpectedChar(c)));
                        }
                        None => {
                            return Err(SyntaxError::new(pos, SyntaxErrorKind::UnterminatedString));
                        }
                    };
                    value.push(escaped);
                }
                Some(c) => value.push(c),
            }
        }
    }

    fn lex_number(&mut self, pos: Position) -> Result<Tok, SyntaxError> {
        let mut raw = String::new();
        if self.peek() == Some('-') {
            raw.push('-');
            self.bump();
        }
        let mut is_float = false;
        while let Some(c) = self.peek() {
            if c.is_ascii_digit() {
                raw.push(c);
            } else if c == '.' && !is_float && self.rest()[1..].starts_with(|d: char| d.is_ascii_digit()) {
                is_float = true;
                raw.push(c);
            } else {
                break;
            }
            self.bump();
        }
        let invalid = || SyntaxError::new(pos, SyntaxErrorKind::InvalidNumber(raw.clone()));
        if is_float {
            raw.parse().map(Tok::Float).map_err(|_| invalid())
        } else {
            raw.parse().map(Tok::Int).map_err(|_| invalid())
        }
    }
}

fn is_closer(s: &str) -> bool {
    s.starts_with("}}") || s.starts_with("%}")
}

/// 次のタグ（`{{`、`{%`、`{#`）の開始位置をバイト単位で返す。
fn find_tag_start(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    (0..bytes.len().saturating_sub(1))
        .find(|&i| bytes[i] == b'{' && matches!(bytes[i + 1], b'{' | b'%' | b'#'))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn toks(src: &str) -> Vec<Tok> {
        tokenize(src).unwrap().into_iter().map(|t| t.tok).collect()
    }

    fn err(src: &str) -> SyntaxError {
        tokenize(src).unwrap_err()
    }

    #[test]
    fn plain_text_is_single_token() {
        assert_eq!(toks("hello, world"), vec![Tok::Text("hello, world".into())]);
    }

    #[test]
    fn single_brace_is_text() {
        assert_eq!(toks("{ a } {"), vec![Tok::Text("{ a } {".into())]);
    }

    #[test]
    fn variable_tag() {
        assert_eq!(
            toks("Hi {{ notice.text }}!"),
            vec![
                Tok::Text("Hi ".into()),
                Tok::VarStart,
                Tok::Ident("notice".into()),
                Tok::Dot,
                Tok::Ident("text".into()),
                Tok::VarEnd,
                Tok::Text("!".into()),
            ]
        );
    }

    #[test]
    fn filter_with_arguments() {
        assert_eq!(
            toks(r#"{{x|truncate(10, "..")}}"#),
            vec![
                Tok::VarStart,
                Tok::Ident("x".into()),
                Tok::Pipe,
                Tok::Ident("truncate".into()),
                Tok::LParen,
                Tok::Int(10),
                Tok::Comma,
                Tok::Str("..".into()),
                Tok::RParen,
                Tok::VarEnd,
            ]
        );
    }

    #[test]
    fn comparison_operators() {
        assert_eq!(
            toks("{% a == b != c < d <= e > f >= g %}")
                .into_iter()
                .filter(|t| !matches!(t, Tok::Ident(_)))
                .collect::<Vec<_>>(),
            vec![
                Tok::BlockStart,
                Tok::Eq,
                Tok::Ne,
                Tok::Lt,
                Tok::Le,
                Tok::Gt,
                Tok::Ge,
                Tok::BlockEnd,
            ]
        );
    }

    #[test]
    fn numbers() {
        assert_eq!(
            toks("{{ 42 -7 1.5 x[0] }}")[1..6],
            [Tok::Int(42), Tok::Int(-7), Tok::Float(1.5), Tok::Ident("x".into()), Tok::LBracket]
        );
    }

    #[test]
    fn string_escapes_and_single_quotes() {
        assert_eq!(
            toks(r#"{{ "a\"b\n" 'c\'d' }}"#)[1..3],
            [Tok::Str("a\"b\n".into()), Tok::Str("c'd".into())]
        );
    }

    #[test]
    fn multibyte_text_keeps_columns_in_chars() {
        let tokens = tokenize("通知: {{ x }}").unwrap();
        assert_eq!(tokens[1].pos, Position::new(1, 5));
        assert_eq!(tokens[2].pos, Position::new(1, 8));
    }

    #[test]
    fn positions_track_lines() {
        let tokens = tokenize("line1\n  {% if a %}\n{{ b }}").unwrap();
        assert_eq!(tokens[1].pos, Position::new(2, 3));
        assert_eq!(tokens[2].pos, Position::new(2, 6));
        let var = tokens.iter().find(|t| t.tok == Tok::VarStart).unwrap();
        assert_eq!(var.pos, Position::new(3, 1));
    }

    #[test]
    fn comments_are_dropped() {
        assert_eq!(
            toks("a{# note {{ x }} #}b"),
            vec![Tok::Text("a".into()), Tok::Text("b".into())]
        );
    }

    #[test]
    fn trim_markers_remove_adjacent_whitespace() {
        assert_eq!(
            toks("a  \n {{- x -}} \n b"),
            vec![
                Tok::Text("a".into()),
                Tok::VarStart,
                Tok::Ident("x".into()),
                Tok::VarEnd,
                Tok::Text("b".into()),
            ]
        );
    }

    #[test]
    fn trim_marker_on_comment() {
        assert_eq!(
            toks("a \n{#- c -#}\n b"),
            vec![Tok::Text("a".into()), Tok::Text("b".into())]
        );
    }

    #[test]
    fn unclosed_tag_points_at_opening() {
        let e = err("ok\n  {{ notice.text ");
        assert_eq!(e.pos, Position::new(2, 3));
        assert_eq!(e.kind, SyntaxErrorKind::UnclosedTag("}}"));
    }

    #[test]
    fn unclosed_block_tag() {
        let e = err("{% if x ");
        assert_eq!(e.kind, SyntaxErrorKind::UnclosedTag("%}"));
    }

    #[test]
    fn unclosed_comment() {
        let e = err("a\nb {# never");
        assert_eq!((e.pos, e.kind), (Position::new(2, 3), SyntaxErrorKind::UnclosedComment));
    }

    #[test]
    fn unterminated_string_points_at_quote() {
        let e = err(r#"{{ x | default("abc }}"#);
        assert_eq!(e.pos, Position::new(1, 16));
        assert_eq!(e.kind, SyntaxErrorKind::UnterminatedString);
    }

    #[test]
    fn unexpected_character() {
        let e = err("{{ a + b }}");
        assert_eq!((e.pos, e.kind), (Position::new(1, 6), SyntaxErrorKind::UnexpectedChar('+')));
    }

    #[test]
    fn unknown_string_escape() {
        let e = err(r#"{{ "a\qb" }}"#);
        assert_eq!((e.pos, e.kind), (Position::new(1, 7), SyntaxErrorKind::UnexpectedChar('q')));
    }

    #[test]
    fn number_overflow_is_invalid() {
        let e = err("{{ 99999999999999999999 }}");
        assert!(matches!(e.kind, SyntaxErrorKind::InvalidNumber(_)));
    }
}
