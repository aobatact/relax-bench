//! 構文木の評価。

use serde_json::{Map, Value};

use crate::context::Context;
use crate::error::{Position, RenderError, RenderErrorKind, type_name};
use crate::escape::Escape;
use crate::filters::Filter;
use crate::parser::{Expr, ExprKind, Node, Segment, path_to_string};
use crate::value::{compare, display, is_truthy};

/// 未定義の変数の扱い。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Undefined {
    /// 未定義の変数を出力したり、フィルタや比較に使ったりするとエラーにする。
    /// `if` の条件と `default` フィルタの入力では、未定義でもエラーにしない。
    #[default]
    Strict,
    /// 未定義の変数を `null`（出力すると空文字列）として扱う。
    Lenient,
}

/// 評価の設定。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RenderOptions {
    pub undefined: Undefined,
    /// 出力の上限（バイト）。超えたら評価を打ち切ってエラーにする。
    pub max_output_bytes: usize,
}

impl Default for RenderOptions {
    fn default() -> Self {
        Self {
            undefined: Undefined::Strict,
            max_output_bytes: 256 * 1024,
        }
    }
}

impl RenderOptions {
    pub fn lenient() -> Self {
        Self {
            undefined: Undefined::Lenient,
            ..Self::default()
        }
    }
}

/// 式を評価した結果。
#[derive(Debug, Clone, PartialEq)]
struct Evaluated {
    value: Value,
    /// `safe` や `json` を通った値。エスケープしない。
    safe: bool,
    /// 未定義の変数を参照したときの、そのパス。
    undefined: Option<String>,
}

impl Evaluated {
    fn plain(value: Value) -> Self {
        Self { value, safe: false, undefined: None }
    }
}

pub(crate) struct Renderer<'a> {
    ctx: &'a Context,
    options: RenderOptions,
    escape: Escape,
    /// `for` で作られた変数。内側ほど後ろ。
    scopes: Vec<(String, Value)>,
    out: String,
}

impl<'a> Renderer<'a> {
    pub(crate) fn new(ctx: &'a Context, options: RenderOptions, escape: Escape) -> Self {
        Self { ctx, options, escape, scopes: Vec::new(), out: String::new() }
    }

    pub(crate) fn render(mut self, nodes: &[Node]) -> Result<String, RenderError> {
        self.render_nodes(nodes)?;
        Ok(self.out)
    }

    fn check_size(&self, pos: Position) -> Result<(), RenderError> {
        let limit = self.options.max_output_bytes;
        if self.out.len() > limit {
            return Err(RenderError::new(pos, RenderErrorKind::OutputTooLarge { limit }));
        }
        Ok(())
    }

    fn render_nodes(&mut self, nodes: &[Node]) -> Result<(), RenderError> {
        for node in nodes {
            match node {
                Node::Text(text) => self.out.push_str(text),
                Node::Output(expr) => {
                    let ev = self.eval(expr)?;
                    let ev = self.require_defined(ev, expr.pos)?;
                    let text = display(&ev.value);
                    if ev.safe {
                        self.out.push_str(&text);
                    } else {
                        self.escape.escape_into(&text, &mut self.out);
                    }
                    self.check_size(expr.pos)?;
                }
                Node::If { branches, otherwise } => {
                    let mut chosen = otherwise.as_deref();
                    for (cond, body) in branches {
                        if is_truthy(&self.eval(cond)?.value) {
                            chosen = Some(body);
                            break;
                        }
                    }
                    if let Some(body) = chosen {
                        self.render_nodes(body)?;
                    }
                }
                Node::For { var, iterable, body, empty } => {
                    self.render_for(var, iterable, body, empty.as_deref())?;
                }
            }
        }
        Ok(())
    }

    fn render_for(
        &mut self,
        var: &str,
        iterable: &Expr,
        body: &[Node],
        empty: Option<&[Node]>,
    ) -> Result<(), RenderError> {
        let ev = self.eval(iterable)?;
        let ev = self.require_defined(ev, iterable.pos)?;
        let items: Vec<Value> = match ev.value {
            Value::Array(items) => items,
            // オブジェクトは `{ key, value }` の並びとして回す
            Value::Object(map) => map
                .into_iter()
                .map(|(key, value)| serde_json::json!({ "key": key, "value": value }))
                .collect(),
            Value::Null => Vec::new(),
            other => {
                return Err(RenderError::new(
                    iterable.pos,
                    RenderErrorKind::NotIterable(type_name(&other)),
                ));
            }
        };
        if items.is_empty() {
            if let Some(empty) = empty {
                self.render_nodes(empty)?;
            }
            return Ok(());
        }
        let length = items.len();
        for (index, item) in items.into_iter().enumerate() {
            let mut loop_info = Map::new();
            loop_info.insert("index".into(), Value::from(index + 1));
            loop_info.insert("index0".into(), Value::from(index));
            loop_info.insert("first".into(), Value::Bool(index == 0));
            loop_info.insert("last".into(), Value::Bool(index + 1 == length));
            loop_info.insert("length".into(), Value::from(length));
            self.scopes.push(("loop".into(), Value::Object(loop_info)));
            self.scopes.push((var.to_string(), item));
            let result = self.render_nodes(body);
            self.scopes.truncate(self.scopes.len() - 2);
            result?;
        }
        Ok(())
    }

    /// 厳格モードなら、未定義の値をエラーにする。寛容モードなら `null` にする。
    fn require_defined(&self, ev: Evaluated, pos: Position) -> Result<Evaluated, RenderError> {
        match (&ev.undefined, self.options.undefined) {
            (Some(path), Undefined::Strict) => {
                Err(RenderError::new(pos, RenderErrorKind::Undefined(path.clone())))
            }
            (Some(_), Undefined::Lenient) => Ok(Evaluated::plain(Value::Null)),
            (None, _) => Ok(ev),
        }
    }

    fn lookup(&self, segments: &[Segment]) -> Evaluated {
        let Some((Segment::Key(head), rest)) = segments.split_first() else {
            unreachable!("parser always starts a path with a name");
        };
        let start = self
            .scopes
            .iter()
            .rev()
            .find(|(name, _)| name == head)
            .map(|(_, v)| v)
            .or_else(|| self.ctx.get(head));
        match start.and_then(|v| Context::walk(v, rest)) {
            Some(v) => Evaluated::plain(v.clone()),
            None => Evaluated {
                value: Value::Null,
                safe: false,
                undefined: Some(path_to_string(segments)),
            },
        }
    }

    fn eval(&self, expr: &Expr) -> Result<Evaluated, RenderError> {
        match &expr.kind {
            ExprKind::Literal(v) => Ok(Evaluated::plain(v.clone())),
            ExprKind::Path(segments) => Ok(self.lookup(segments)),
            ExprKind::Not(inner) => {
                let v = self.eval(inner)?;
                Ok(Evaluated::plain(Value::Bool(!is_truthy(&v.value))))
            }
            ExprKind::And(l, r) => {
                let left = self.eval(l)?;
                if !is_truthy(&left.value) {
                    return Ok(Evaluated::plain(Value::Bool(false)));
                }
                let right = self.eval(r)?;
                Ok(Evaluated::plain(Value::Bool(is_truthy(&right.value))))
            }
            ExprKind::Or(l, r) => {
                let left = self.eval(l)?;
                if is_truthy(&left.value) {
                    return Ok(Evaluated::plain(Value::Bool(true)));
                }
                let right = self.eval(r)?;
                Ok(Evaluated::plain(Value::Bool(is_truthy(&right.value))))
            }
            ExprKind::Compare(op, l, r) => {
                let left = self.eval(l)?;
                let left = self.require_defined(left, l.pos)?;
                let right = self.eval(r)?;
                let right = self.require_defined(right, r.pos)?;
                let result = compare(*op, &left.value, &right.value)
                    .map_err(|kind| RenderError::new(expr.pos, kind))?;
                Ok(Evaluated::plain(Value::Bool(result)))
            }
            ExprKind::Filter { input, filter, args } => self.eval_filter(expr.pos, input, *filter, args),
        }
    }

    fn eval_filter(
        &self,
        pos: Position,
        input: &Expr,
        filter: Filter,
        args: &[Expr],
    ) -> Result<Evaluated, RenderError> {
        let input = self.eval(input)?;
        if filter == Filter::Default {
            // 未定義、`null`、空文字列のときに引数の値に代える
            let missing = input.undefined.is_some()
                || matches!(&input.value, Value::Null)
                || matches!(&input.value, Value::String(s) if s.is_empty());
            if !missing {
                return Ok(input);
            }
            let fallback = self.eval(&args[0])?;
            return self.require_defined(fallback, args[0].pos);
        }
        let input = self.require_defined(input, pos)?;
        if filter == Filter::Safe {
            return Ok(Evaluated { safe: true, ..input });
        }
        let mut arg_values = Vec::with_capacity(args.len());
        for arg in args {
            let ev = self.eval(arg)?;
            arg_values.push(self.require_defined(ev, arg.pos)?.value);
        }
        let value = filter
            .apply(input.value, &arg_values)
            .map_err(|kind| RenderError::new(pos, kind))?;
        Ok(Evaluated {
            value,
            safe: filter == Filter::Json,
            undefined: None,
        })
    }
}
