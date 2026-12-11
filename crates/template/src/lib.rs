//! 通知の本文を、配信先ごとの形に整えるテンプレート。
//!
//! 字句解析、構文解析、評価の順に処理する。
//! テンプレートは [`Template::parse`] で一度だけ解析し、通知ごとに [`Template::render`] で評価する。
//!
//! ```
//! use relay_template::{Context, Escape, RenderOptions, Template};
//!
//! let t = Template::parse("<b>{{ user | upper }}</b>", Escape::Html).unwrap();
//! let mut ctx = Context::new();
//! ctx.insert("user", "a&b").unwrap();
//! assert_eq!(t.render(&ctx, &RenderOptions::default()).unwrap(), "<b>A&amp;B</b>");
//! ```
//!
//! 構文:
//!
//! - `{{ notice.text }}`: 値を出す。`a.b`、`a[0]`、`a["key"]` で中をたどる
//! - `{{ x | truncate(20) | upper }}`: フィルタ。`upper` `lower` `capitalize` `trim` `oneline`
//!   `truncate(n[, suffix])` `default(v)` `length` `join([sep])` `first` `last`
//!   `replace(from, to)` `date(format[, offset])` `json` `safe`
//! - `{% if cond %}` / `{% elif cond %}` / `{% else %}` / `{% endif %}`。条件には `==` `!=` `<` `<=`
//!   `>` `>=` `and` `or` `not` と括弧を使える
//! - `{% for x in xs %}` / `{% else %}` / `{% endfor %}`。中では `loop.index` `loop.first` などを使える
//! - `{# comment #}`。タグの内側の端に `-` を書くと、隣の空白を削る（`{{- x -}}`）

mod context;
mod defaults;
mod error;
mod escape;
mod filters;
mod lexer;
mod parser;
mod render;
mod template;
mod value;

pub use context::{ChannelInfo, Context, NotAnObject, Target};
pub use defaults::{
    CHAT_BODY, EMAIL_BODY, EMAIL_SUBJECT, MessageTemplate, RenderedMessage, SMS_BODY,
    TemplateRegistry, TemplateSource, WEBHOOK_BODY,
};
pub use error::{Position, RenderError, RenderErrorKind, SyntaxError, SyntaxErrorKind, TemplateError};
pub use escape::Escape;
pub use render::{RenderOptions, Undefined};
pub use template::Template;
