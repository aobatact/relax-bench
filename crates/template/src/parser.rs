//! 構文解析。トークンの列から構文木を作る。
//!
//! 文法の概略:
//!
//! ```text
//! node    := text | "{{" expr "}}" | if | for
//! if      := "{%" "if" expr "%}" node* ("{%" "elif" expr "%}" node*)*
//!            ("{%" "else" "%}" node*)? "{%" "endif" "%}"
//! for     := "{%" "for" ident "in" expr "%}" node* ("{%" "else" "%}" node*)? "{%" "endfor" "%}"
//! expr    := and ("or" and)*
//! and     := not ("and" not)*
//! not     := "not" not | compare
//! compare := filtered (("==" | "!=" | "<" | "<=" | ">" | ">=") filtered)?
//! filtered:= primary ("|" ident ("(" expr ("," expr)* ")")?)*
//! primary := literal | path | "(" expr ")"
//! path    := ident ("." ident | "[" int "]")*
//! ```

use serde_json::Value;

use crate::error::{Position, SyntaxError, SyntaxErrorKind};
use crate::filters::Filter;
use crate::lexer::{Tok, Token};

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Node {
    Text(String),
    Output(Expr),
    If {
        branches: Vec<(Expr, Vec<Node>)>,
        otherwise: Option<Vec<Node>>,
    },
    For {
        var: String,
        iterable: Expr,
        body: Vec<Node>,
        /// 繰り返す要素がないときに出す部分
        empty: Option<Vec<Node>>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CompareOp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Segment {
    Key(String),
    Index(usize),
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Expr {
    pub kind: ExprKind,
    pub pos: Position,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum ExprKind {
    Literal(Value),
    Path(Vec<Segment>),
    Filter {
        input: Box<Expr>,
        filter: Filter,
        args: Vec<Expr>,
    },
    Not(Box<Expr>),
    And(Box<Expr>, Box<Expr>),
    Or(Box<Expr>, Box<Expr>),
    Compare(CompareOp, Box<Expr>, Box<Expr>),
}

/// パスを `a.b[0]` の形の文字列に戻す。エラーメッセージに使う。
pub(crate) fn path_to_string(segments: &[Segment]) -> String {
    let mut out = String::new();
    for seg in segments {
        match seg {
            Segment::Key(k) if out.is_empty() => out.push_str(k),
            Segment::Key(k) => {
                out.push('.');
                out.push_str(k);
            }
            Segment::Index(i) => out.push_str(&format!("[{i}]")),
        }
    }
    out
}

pub(crate) fn parse(tokens: Vec<Token>, end_pos: Position) -> Result<Vec<Node>, SyntaxError> {
    let mut parser = Parser {
        tokens,
        index: 0,
        end_pos,
    };
    let (nodes, terminator) = parser.parse_nodes(&[])?;
    debug_assert!(terminator.is_none());
    Ok(nodes)
}

const KEYWORDS: &[&str] = &[
    "if", "elif", "else", "endif", "for", "in", "endfor", "and", "or", "not", "true", "false",
    "null",
];

/// ブロックを終わらせたタグの名前と位置。
type Terminator = (&'static str, Position);

struct Parser {
    tokens: Vec<Token>,
    index: usize,
    /// 入力の終わりの位置。末尾で切れたときのエラーに使う。
    end_pos: Position,
}

impl Parser {
    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.index)
    }

    fn peek_tok(&self) -> Option<&Tok> {
        self.peek().map(|t| &t.tok)
    }

    fn next(&mut self) -> Option<Token> {
        let token = self.tokens.get(self.index).cloned();
        self.index += 1;
        token
    }

    fn current_pos(&self) -> Position {
        self.peek().map_or(self.end_pos, |t| t.pos)
    }

    fn unexpected(&self, expected: &'static str) -> SyntaxError {
        let found = self
            .peek()
            .map_or_else(|| "end of template".to_string(), |t| t.tok.describe());
        SyntaxError::new(self.current_pos(), SyntaxErrorKind::UnexpectedToken { found, expected })
    }

    fn expect(&mut self, tok: &Tok, expected: &'static str) -> Result<Position, SyntaxError> {
        match self.peek() {
            Some(t) if &t.tok == tok => {
                let pos = t.pos;
                self.index += 1;
                Ok(pos)
            }
            _ => Err(self.unexpected(expected)),
        }
    }

    fn peek_keyword(&self, word: &str) -> bool {
        matches!(self.peek_tok(), Some(Tok::Ident(name)) if name == word)
    }

    fn eat_keyword(&mut self, word: &str) -> bool {
        let found = self.peek_keyword(word);
        if found {
            self.index += 1;
        }
        found
    }

    fn expect_identifier(&mut self, expected: &'static str) -> Result<String, SyntaxError> {
        match self.peek_tok() {
            Some(Tok::Ident(name)) if !KEYWORDS.contains(&name.as_str()) => {
                let name = name.clone();
                self.index += 1;
                Ok(name)
            }
            _ => Err(self.unexpected(expected)),
        }
    }

    /// `terminators` のどれかのタグか、入力の終わりまでノードを読む。
    /// 読んだタグの名前を返す（`{%` と名前は消費し、残りはそのまま）。
    fn parse_nodes(
        &mut self,
        terminators: &[&'static str],
    ) -> Result<(Vec<Node>, Option<Terminator>), SyntaxError> {
        let mut nodes = Vec::new();
        while let Some(token) = self.next() {
            match token.tok {
                Tok::Text(text) => nodes.push(Node::Text(text)),
                Tok::VarStart => {
                    let expr = self.parse_expr()?;
                    self.expect(&Tok::VarEnd, "`}}`")?;
                    nodes.push(Node::Output(expr));
                }
                Tok::BlockStart => {
                    let name_pos = self.current_pos();
                    let name = match self.next() {
                        Some(Token { tok: Tok::Ident(name), .. }) => name,
                        _ => {
                            self.index -= 1;
                            return Err(self.unexpected("tag name"));
                        }
                    };
                    if let Some(term) = terminators.iter().find(|t| **t == name) {
                        return Ok((nodes, Some((term, name_pos))));
                    }
                    match name.as_str() {
                        "if" => nodes.push(self.parse_if(token.pos)?),
                        "for" => nodes.push(self.parse_for(token.pos)?),
                        "elif" | "else" | "endif" | "endfor" => {
                            return Err(SyntaxError::new(
                                name_pos,
                                SyntaxErrorKind::UnexpectedEndTag(name),
                            ));
                        }
                        _ => {
                            return Err(SyntaxError::new(name_pos, SyntaxErrorKind::UnknownTag(name)));
                        }
                    }
                }
                other => {
                    // タグの外側では `Text` と開始タグしか現れない
                    return Err(SyntaxError::new(
                        token.pos,
                        SyntaxErrorKind::UnexpectedToken {
                            found: other.describe(),
                            expected: "text or tag",
                        },
                    ));
                }
            }
        }
        Ok((nodes, None))
    }

    fn parse_if(&mut self, opened_at: Position) -> Result<Node, SyntaxError> {
        let unclosed = SyntaxError::new(self.end_pos, SyntaxErrorKind::UnclosedBlock { tag: "if", opened_at });
        let mut branches = Vec::new();
        let mut cond = self.parse_expr()?;
        self.expect(&Tok::BlockEnd, "`%}`")?;
        loop {
            let (body, term) = self.parse_nodes(&["elif", "else", "endif"])?;
            branches.push((cond, body));
            match term {
                Some(("elif", _)) => {
                    cond = self.parse_expr()?;
                    self.expect(&Tok::BlockEnd, "`%}`")?;
                }
                Some(("else", _)) => {
                    self.expect(&Tok::BlockEnd, "`%}`")?;
                    let (otherwise, term) = self.parse_nodes(&["endif"])?;
                    if term.is_none() {
                        return Err(unclosed);
                    }
                    self.expect(&Tok::BlockEnd, "`%}`")?;
                    return Ok(Node::If { branches, otherwise: Some(otherwise) });
                }
                Some(_) => {
                    self.expect(&Tok::BlockEnd, "`%}`")?;
                    return Ok(Node::If { branches, otherwise: None });
                }
                None => return Err(unclosed),
            }
        }
    }

    fn parse_for(&mut self, opened_at: Position) -> Result<Node, SyntaxError> {
        let unclosed = SyntaxError::new(self.end_pos, SyntaxErrorKind::UnclosedBlock { tag: "for", opened_at });
        let var = self.expect_identifier("loop variable name")?;
        if !self.eat_keyword("in") {
            return Err(self.unexpected("`in`"));
        }
        let iterable = self.parse_expr()?;
        self.expect(&Tok::BlockEnd, "`%}`")?;
        let (body, term) = self.parse_nodes(&["else", "endfor"])?;
        let empty = match term {
            Some(("else", _)) => {
                self.expect(&Tok::BlockEnd, "`%}`")?;
                let (empty, term) = self.parse_nodes(&["endfor"])?;
                if term.is_none() {
                    return Err(unclosed);
                }
                Some(empty)
            }
            Some(_) => None,
            None => return Err(unclosed),
        };
        self.expect(&Tok::BlockEnd, "`%}`")?;
        Ok(Node::For { var, iterable, body, empty })
    }

    fn parse_expr(&mut self) -> Result<Expr, SyntaxError> {
        let mut left = self.parse_and()?;
        while self.peek_keyword("or") {
            let pos = self.current_pos();
            self.index += 1;
            let right = self.parse_and()?;
            left = Expr { kind: ExprKind::Or(Box::new(left), Box::new(right)), pos };
        }
        Ok(left)
    }

    fn parse_and(&mut self) -> Result<Expr, SyntaxError> {
        let mut left = self.parse_not()?;
        while self.peek_keyword("and") {
            let pos = self.current_pos();
            self.index += 1;
            let right = self.parse_not()?;
            left = Expr { kind: ExprKind::And(Box::new(left), Box::new(right)), pos };
        }
        Ok(left)
    }

    fn parse_not(&mut self) -> Result<Expr, SyntaxError> {
        if self.peek_keyword("not") {
            let pos = self.current_pos();
            self.index += 1;
            let inner = self.parse_not()?;
            return Ok(Expr { kind: ExprKind::Not(Box::new(inner)), pos });
        }
        self.parse_compare()
    }

    fn parse_compare(&mut self) -> Result<Expr, SyntaxError> {
        let left = self.parse_filtered()?;
        let op = match self.peek_tok() {
            Some(Tok::Eq) => CompareOp::Eq,
            Some(Tok::Ne) => CompareOp::Ne,
            Some(Tok::Lt) => CompareOp::Lt,
            Some(Tok::Le) => CompareOp::Le,
            Some(Tok::Gt) => CompareOp::Gt,
            Some(Tok::Ge) => CompareOp::Ge,
            _ => return Ok(left),
        };
        let pos = self.current_pos();
        self.index += 1;
        let right = self.parse_filtered()?;
        Ok(Expr { kind: ExprKind::Compare(op, Box::new(left), Box::new(right)), pos })
    }

    fn parse_filtered(&mut self) -> Result<Expr, SyntaxError> {
        let mut expr = self.parse_primary()?;
        while self.peek_tok() == Some(&Tok::Pipe) {
            self.index += 1;
            let name_pos = self.current_pos();
            let name = match self.peek_tok() {
                Some(Tok::Ident(name)) => name.clone(),
                _ => return Err(self.unexpected("filter name")),
            };
            self.index += 1;
            let mut args = Vec::new();
            if self.peek_tok() == Some(&Tok::LParen) {
                self.index += 1;
                if self.peek_tok() != Some(&Tok::RParen) {
                    loop {
                        args.push(self.parse_expr()?);
                        if self.peek_tok() == Some(&Tok::Comma) {
                            self.index += 1;
                        } else {
                            break;
                        }
                    }
                }
                self.expect(&Tok::RParen, "`,` or `)`")?;
            }
            let filter = Filter::resolve(&name, args.len())
                .map_err(|kind| SyntaxError::new(name_pos, kind))?;
            expr = Expr {
                kind: ExprKind::Filter { input: Box::new(expr), filter, args },
                pos: name_pos,
            };
        }
        Ok(expr)
    }

    fn parse_primary(&mut self) -> Result<Expr, SyntaxError> {
        let pos = self.current_pos();
        let literal = |v: Value| Ok(Expr { kind: ExprKind::Literal(v), pos });
        let Some(tok) = self.peek_tok().cloned() else {
            return Err(self.unexpected("expression"));
        };
        match tok {
            Tok::Str(s) => {
                self.index += 1;
                literal(Value::String(s))
            }
            Tok::Int(n) => {
                self.index += 1;
                literal(Value::from(n))
            }
            Tok::Float(n) => {
                self.index += 1;
                literal(Value::from(n))
            }
            Tok::LParen => {
                self.index += 1;
                let inner = self.parse_expr()?;
                self.expect(&Tok::RParen, "`)`")?;
                Ok(inner)
            }
            Tok::Ident(name) => match name.as_str() {
                "true" | "false" => {
                    self.index += 1;
                    literal(Value::Bool(name == "true"))
                }
                "null" => {
                    self.index += 1;
                    literal(Value::Null)
                }
                _ => self.parse_path(pos),
            },
            _ => Err(self.unexpected("expression")),
        }
    }

    fn parse_path(&mut self, pos: Position) -> Result<Expr, SyntaxError> {
        let mut segments = vec![Segment::Key(self.expect_identifier("variable name")?)];
        loop {
            match self.peek_tok() {
                Some(Tok::Dot) => {
                    self.index += 1;
                    // `.` のあとはキーワードも名前として使える（`notice.kind` など）
                    match self.peek_tok() {
                        Some(Tok::Ident(name)) => {
                            segments.push(Segment::Key(name.clone()));
                            self.index += 1;
                        }
                        Some(Tok::Int(n)) if *n >= 0 => {
                            segments.push(Segment::Index(*n as usize));
                            self.index += 1;
                        }
                        _ => return Err(self.unexpected("attribute name")),
                    }
                }
                Some(Tok::LBracket) => {
                    self.index += 1;
                    match self.peek_tok() {
                        Some(Tok::Int(n)) if *n >= 0 => {
                            segments.push(Segment::Index(*n as usize));
                            self.index += 1;
                        }
                        Some(Tok::Str(key)) => {
                            segments.push(Segment::Key(key.clone()));
                            self.index += 1;
                        }
                        _ => return Err(self.unexpected("index or key")),
                    }
                    self.expect(&Tok::RBracket, "`]`")?;
                }
                _ => break,
            }
        }
        Ok(Expr { kind: ExprKind::Path(segments), pos })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lexer::tokenize;

    fn parse_src(src: &str) -> Result<Vec<Node>, SyntaxError> {
        parse(tokenize(src)?, Position::new(9, 9))
    }

    fn output_expr(src: &str) -> Expr {
        match parse_src(src).unwrap().remove(0) {
            Node::Output(e) => e,
            other => panic!("not an output: {other:?}"),
        }
    }

    fn err(src: &str) -> SyntaxError {
        parse_src(src).unwrap_err()
    }

    fn key(k: &str) -> Segment {
        Segment::Key(k.into())
    }

    #[test]
    fn path_with_keys_and_indexes() {
        let e = output_expr(r#"{{ notice.lines[2]["x-y"].kind }}"#);
        assert_eq!(
            e.kind,
            ExprKind::Path(vec![key("notice"), key("lines"), Segment::Index(2), key("x-y"), key("kind")])
        );
        assert_eq!(e.pos, Position::new(1, 4));
    }

    #[test]
    fn path_to_string_roundtrip() {
        let segs = vec![key("a"), Segment::Index(0), key("b")];
        assert_eq!(path_to_string(&segs), "a[0].b");
    }

    #[test]
    fn literals() {
        assert_eq!(output_expr("{{ 'x' }}").kind, ExprKind::Literal(Value::from("x")));
        assert_eq!(output_expr("{{ true }}").kind, ExprKind::Literal(Value::Bool(true)));
        assert_eq!(output_expr("{{ null }}").kind, ExprKind::Literal(Value::Null));
        assert_eq!(output_expr("{{ -3 }}").kind, ExprKind::Literal(Value::from(-3)));
    }

    #[test]
    fn filters_chain_left_to_right() {
        let e = output_expr("{{ a | trim | truncate(5) }}");
        let ExprKind::Filter { input, filter, args } = e.kind else { panic!() };
        assert_eq!(filter, Filter::Truncate);
        assert_eq!(args.len(), 1);
        assert_eq!(e.pos, Position::new(1, 15));
        let ExprKind::Filter { filter: inner, .. } = input.kind else { panic!() };
        assert_eq!(inner, Filter::Trim);
    }

    #[test]
    fn boolean_precedence() {
        // a or (b and (not c))
        let e = output_expr("{{ a or b and not c }}");
        let ExprKind::Or(_, right) = e.kind else { panic!("{e:?}") };
        let ExprKind::And(_, right) = right.kind else { panic!() };
        assert!(matches!(right.kind, ExprKind::Not(_)));
    }

    #[test]
    fn parentheses_override_precedence() {
        let e = output_expr("{{ (a or b) and c }}");
        assert!(matches!(e.kind, ExprKind::And(..)));
    }

    #[test]
    fn comparison_binds_tighter_than_and() {
        let e = output_expr(r#"{{ kind == "text" and n >= 2 }}"#);
        let ExprKind::And(l, r) = e.kind else { panic!() };
        assert!(matches!(l.kind, ExprKind::Compare(CompareOp::Eq, ..)));
        assert!(matches!(r.kind, ExprKind::Compare(CompareOp::Ge, ..)));
    }

    #[test]
    fn if_elif_else() {
        let nodes = parse_src("{% if a %}1{% elif b %}2{% else %}3{% endif %}").unwrap();
        let [Node::If { branches, otherwise }] = nodes.as_slice() else { panic!() };
        assert_eq!(branches.len(), 2);
        assert_eq!(otherwise.as_deref(), Some(&[Node::Text("3".into())][..]));
    }

    #[test]
    fn for_with_else() {
        let nodes = parse_src("{% for x in xs %}{{ x }}{% else %}none{% endfor %}").unwrap();
        let [Node::For { var, body, empty, .. }] = nodes.as_slice() else { panic!() };
        assert_eq!(var, "x");
        assert_eq!(body.len(), 1);
        assert!(empty.is_some());
    }

    #[test]
    fn nested_blocks() {
        let src = "{% for x in xs %}{% if x %}{% for y in x %}{{ y }}{% endfor %}{% endif %}{% endfor %}";
        assert!(parse_src(src).is_ok());
    }

    #[test]
    fn keyword_attribute_names_are_allowed() {
        let e = output_expr("{{ notice.if }}");
        assert_eq!(e.kind, ExprKind::Path(vec![key("notice"), key("if")]));
    }

    #[test]
    fn unknown_filter_points_at_name() {
        let e = err("{{ a |\n  shout }}");
        assert_eq!(e.pos, Position::new(2, 3));
        assert_eq!(e.kind, SyntaxErrorKind::UnknownFilter("shout".into()));
    }

    #[test]
    fn filter_arity_is_checked() {
        let e = err("{{ a | truncate }}");
        assert!(matches!(e.kind, SyntaxErrorKind::FilterArity { filter: "truncate", found: 0, .. }));
        assert_eq!(e.pos, Position::new(1, 8));
    }

    #[test]
    fn mismatched_closer() {
        let e = err("{{ a %}");
        assert_eq!(e.pos, Position::new(1, 6));
        assert_eq!(
            e.kind,
            SyntaxErrorKind::UnexpectedToken { found: "`%}`".into(), expected: "`}}`" }
        );
    }

    #[test]
    fn empty_output_tag() {
        let e = err("ab{{ }}");
        assert_eq!(e.pos, Position::new(1, 6));
        assert!(matches!(e.kind, SyntaxErrorKind::UnexpectedToken { expected: "expression", .. }));
    }

    #[test]
    fn unclosed_if_reports_opening_position() {
        let e = err("x\n {% if a %}body");
        assert_eq!(e.pos, Position::new(9, 9));
        assert_eq!(
            e.kind,
            SyntaxErrorKind::UnclosedBlock { tag: "if", opened_at: Position::new(2, 2) }
        );
    }

    #[test]
    fn unclosed_for_after_else() {
        let e = err("{% for a in b %}{% else %}");
        assert!(matches!(e.kind, SyntaxErrorKind::UnclosedBlock { tag: "for", .. }));
    }

    #[test]
    fn stray_end_tag() {
        let e = err("a\n{% endif %}");
        assert_eq!(e.pos, Position::new(2, 4));
        assert_eq!(e.kind, SyntaxErrorKind::UnexpectedEndTag("endif".into()));
    }

    #[test]
    fn endfor_does_not_close_if() {
        let e = err("{% if a %}{% endfor %}");
        assert_eq!(e.kind, SyntaxErrorKind::UnexpectedEndTag("endfor".into()));
    }

    #[test]
    fn unknown_tag() {
        let e = err("{% include 'x' %}");
        assert_eq!((e.pos, e.kind), (Position::new(1, 4), SyntaxErrorKind::UnknownTag("include".into())));
    }

    #[test]
    fn for_requires_in() {
        let e = err("{% for x of xs %}{% endfor %}");
        assert_eq!(e.pos, Position::new(1, 10));
        assert!(matches!(e.kind, SyntaxErrorKind::UnexpectedToken { expected: "`in`", .. }));
    }

    #[test]
    fn loop_variable_cannot_be_keyword() {
        let e = err("{% for in in xs %}{% endfor %}");
        assert!(matches!(e.kind, SyntaxErrorKind::UnexpectedToken { expected: "loop variable name", .. }));
    }

    #[test]
    fn trailing_tokens_in_tag() {
        let e = err("{% if a b %}{% endif %}");
        assert_eq!(e.pos, Position::new(1, 9));
    }

    #[test]
    fn else_with_extra_tokens() {
        let e = err("{% if a %}{% else b %}{% endif %}");
        assert!(matches!(e.kind, SyntaxErrorKind::UnexpectedToken { expected: "`%}`", .. }));
    }
}
