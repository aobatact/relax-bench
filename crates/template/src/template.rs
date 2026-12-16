//! 事前に解析したテンプレート。

use crate::context::Context;
use crate::error::{Position, SyntaxError, TemplateError};
use crate::escape::Escape;
use crate::lexer::tokenize;
use crate::parser::{Node, parse};
use crate::render::{RenderOptions, Renderer};

/// 解析済みのテンプレート。同じテンプレートで何度でも評価できる。
#[derive(Debug, Clone, PartialEq)]
pub struct Template {
    source: String,
    nodes: Vec<Node>,
    escape: Escape,
}

impl Template {
    /// テンプレートを解析する。`escape` は `{{ ... }}` で出す値に当てるエスケープ。
    pub fn parse(source: impl Into<String>, escape: Escape) -> Result<Self, SyntaxError> {
        let source = source.into();
        let tokens = tokenize(&source)?;
        let nodes = parse(tokens, end_position(&source))?;
        Ok(Self { source, nodes, escape })
    }

    pub fn source(&self) -> &str {
        &self.source
    }

    pub fn escape(&self) -> Escape {
        self.escape
    }

    /// 同じ構文木のまま、エスケープだけを変えたテンプレートを返す。
    pub fn with_escape(mut self, escape: Escape) -> Self {
        self.escape = escape;
        self
    }

    pub fn render(&self, ctx: &Context, options: &RenderOptions) -> Result<String, TemplateError> {
        Ok(Renderer::new(ctx, *options, self.escape).render(&self.nodes)?)
    }
}

/// テキストの終わりの位置（最後の文字の次）。
fn end_position(source: &str) -> Position {
    let line = source.matches('\n').count() as u32 + 1;
    let last_line = source.rsplit('\n').next().unwrap_or("");
    Position::new(line, last_line.chars().count() as u32 + 1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::{RenderErrorKind, SyntaxErrorKind};
    use crate::render::Undefined;
    use serde_json::{Value, json};

    fn ctx(v: Value) -> Context {
        Context::from_value(v).unwrap()
    }

    fn sample() -> Context {
        ctx(json!({
            "notice": {
                "text": "Disk <full> & \"hot\"",
                "kind": "text",
                "sent_at": 1_709_210_096_789_u64,
                "tags": ["db", "prod"],
                "count": 3,
                "empty": "",
                "nothing": null,
            },
            "channel": {"name": "ops", "labels": {"team": "infra", "tier": "1"}},
            "users": [{"name": "a"}, {"name": "b"}, {"name": "c"}],
        }))
    }

    fn render_with(src: &str, escape: Escape, options: RenderOptions) -> Result<String, TemplateError> {
        Template::parse(src, escape).map_err(TemplateError::from)?.render(&sample(), &options)
    }

    fn render(src: &str) -> String {
        render_with(src, Escape::Plain, RenderOptions::default()).unwrap()
    }

    fn render_err(src: &str) -> crate::error::RenderError {
        match render_with(src, Escape::Plain, RenderOptions::default()) {
            Err(TemplateError::Render(e)) => e,
            other => panic!("expected render error, got {other:?}"),
        }
    }

    #[test]
    fn text_only() {
        assert_eq!(render("just text\n"), "just text\n");
        assert_eq!(render(""), "");
    }

    #[test]
    fn variables_and_literals() {
        assert_eq!(render("{{ channel.name }}/{{ notice.count }}/{{ 'x' }}/{{ 2.5 }}"), "ops/3/x/2.5");
        assert_eq!(render("{{ users[1].name }}{{ users.2.name }}"), "bc");
        assert_eq!(render("[{{ notice.nothing }}]"), "[]");
        assert_eq!(render("{{ notice.tags }}"), r#"["db","prod"]"#);
    }

    #[test]
    fn filters_in_templates() {
        assert_eq!(render("{{ channel.name | upper }}"), "OPS");
        assert_eq!(render("{{ notice.text | truncate(6) }}"), "Disk…");
        assert_eq!(render("{{ notice.tags | join('+') | upper }}"), "DB+PROD");
        assert_eq!(render("{{ notice.tags | length }}"), "2");
        assert_eq!(render("{{ notice.sent_at | date('%Y-%m-%d %H:%M', '+09:00') }}"), "2024-02-29 21:34");
        assert_eq!(render("{{ notice.kind | replace('t', 'T') | capitalize }}"), "TexT");
    }

    #[test]
    fn filter_arguments_can_be_variables() {
        assert_eq!(render("{{ notice.missing | default(channel.name) }}"), "ops");
        assert_eq!(render("{{ notice.tags | join('') | truncate(notice.count, '') }}"), "dbp");
    }

    #[test]
    fn default_replaces_missing_null_and_empty() {
        assert_eq!(render("{{ notice.missing | default('-') }}"), "-");
        assert_eq!(render("{{ notice.nothing | default('-') }}"), "-");
        assert_eq!(render("{{ notice.empty | default('-') }}"), "-");
        assert_eq!(render("{{ notice.count | default('-') }}"), "3");
        assert_eq!(render("{{ nope.deeper.still | default('ok') }}"), "ok");
    }

    #[test]
    fn if_elif_else() {
        let src = "{% if notice.count > 5 %}many{% elif notice.count > 1 %}some{% else %}one{% endif %}";
        assert_eq!(render(src), "some");
        assert_eq!(render("{% if notice.kind == 'text' and not notice.empty %}T{% endif %}"), "T");
        assert_eq!(render("{% if notice.nothing or notice.empty %}x{% else %}y{% endif %}"), "y");
    }

    #[test]
    fn if_on_undefined_is_false_even_in_strict_mode() {
        assert_eq!(render("{% if notice.missing %}x{% else %}none{% endif %}"), "none");
        assert_eq!(render("{% if not notice.missing.deep %}none{% endif %}"), "none");
    }

    #[test]
    fn for_loop_with_loop_variables() {
        let src = "{% for u in users %}{{ loop.index }}:{{ u.name }}{% if not loop.last %}, {% endif %}{% endfor %}";
        assert_eq!(render(src), "1:a, 2:b, 3:c");
        assert_eq!(
            render("{% for u in users %}{% if loop.first %}{{ loop.length }}{% endif %}{{ loop.index0 }}{% endfor %}"),
            "3012"
        );
    }

    #[test]
    fn for_over_object_and_empty() {
        let src = "{% for l in channel.labels %}{{ l.key }}={{ l.value }};{% endfor %}";
        assert_eq!(render(src), "team=infra;tier=1;");
        assert_eq!(render("{% for t in notice.nothing %}x{% else %}empty{% endfor %}"), "empty");
        assert_eq!(render("{% for t in notice.tags %}{% else %}empty{% endfor %}"), "");
    }

    #[test]
    fn nested_loops_shadow_and_restore() {
        let src = "{% for x in notice.tags %}{% for x in users %}{{ x.name }}{% endfor %}{{ x }}{% endfor %}{{ x | default('gone') }}";
        assert_eq!(render(src), "abcdbabcprodgone");
    }

    #[test]
    fn for_over_scalar_is_error() {
        let e = render_err("ok\n{% for c in notice.count %}{% endfor %}");
        assert_eq!(e.pos, Position::new(2, 13));
        assert_eq!(e.kind, RenderErrorKind::NotIterable("number"));
    }

    #[test]
    fn whitespace_control() {
        let src = "items:\n{%- for t in notice.tags %}\n  - {{ t }}\n{%- endfor %}\n";
        assert_eq!(render(src), "items:\n  - db\n  - prod\n");
    }

    #[test]
    fn strict_mode_reports_undefined_with_position() {
        let e = render_err("Hello\n  {{ notice.sender }}");
        assert_eq!(e.pos, Position::new(2, 6));
        assert_eq!(e.kind, RenderErrorKind::Undefined("notice.sender".into()));
    }

    #[test]
    fn strict_mode_reports_undefined_in_filter_input_and_args() {
        let e = render_err("{{ nope | upper }}");
        assert_eq!((e.pos, e.kind), (Position::new(1, 11), RenderErrorKind::Undefined("nope".into())));
        let e = render_err("{{ 'x' | truncate(width) }}");
        assert_eq!((e.pos, e.kind), (Position::new(1, 19), RenderErrorKind::Undefined("width".into())));
        let e = render_err("{{ nope | default(also_nope) }}");
        assert_eq!(e.kind, RenderErrorKind::Undefined("also_nope".into()));
    }

    #[test]
    fn strict_mode_reports_undefined_in_comparison() {
        let e = render_err("{% if users[9].name == 'a' %}{% endif %}");
        assert_eq!((e.pos, e.kind), (Position::new(1, 7), RenderErrorKind::Undefined("users[9].name".into())));
    }

    #[test]
    fn lenient_mode_renders_undefined_as_empty() {
        let out = render_with(
            "[{{ nope }}][{{ notice.x | upper }}][{% if nope == null %}eq{% endif %}]{% for a in nope %}x{% endfor %}",
            Escape::Plain,
            RenderOptions::lenient(),
        );
        assert_eq!(out.unwrap(), "[][][eq]");
    }

    #[test]
    fn undefined_policy_default_is_strict() {
        assert_eq!(RenderOptions::default().undefined, Undefined::Strict);
    }

    #[test]
    fn filter_type_errors_have_position() {
        let e = render_err("{{ users |\n upper }}");
        assert_eq!(e.pos, Position::new(2, 2));
        assert_eq!(e.kind, RenderErrorKind::InvalidFilterInput { filter: "upper", found: "array" });
        let e = render_err("{{ notice.sent_at | date('%Q') }}");
        assert!(matches!(e.kind, RenderErrorKind::InvalidFilterArgument { filter: "date", .. }));
    }

    #[test]
    fn comparison_type_error_has_position() {
        let e = render_err("{% if notice.kind < 3 %}{% endif %}");
        assert_eq!(e.pos, Position::new(1, 19));
        assert_eq!(e.kind, RenderErrorKind::IncomparableTypes { left: "string", right: "number" });
    }

    #[test]
    fn html_escape_applies_to_values_only() {
        let out = render_with("<p>{{ notice.text }}</p>", Escape::Html, RenderOptions::default()).unwrap();
        assert_eq!(out, "<p>Disk &lt;full&gt; &amp; &quot;hot&quot;</p>");
    }

    #[test]
    fn safe_skips_escaping() {
        let out = render_with("{{ notice.text | safe }}", Escape::Html, RenderOptions::default()).unwrap();
        assert_eq!(out, "Disk <full> & \"hot\"");
        // safe のあとに別のフィルタを通すと、またエスケープされる
        let out = render_with("{{ notice.text | safe | lower }}", Escape::Html, RenderOptions::default()).unwrap();
        assert_eq!(out, "disk &lt;full&gt; &amp; &quot;hot&quot;");
    }

    #[test]
    fn json_escape_produces_valid_json() {
        let src = r#"{"text": "{{ notice.text }}", "tags": {{ notice.tags | json }}, "n": {{ notice.count }}}"#;
        let out = render_with(src, Escape::JsonString, RenderOptions::default()).unwrap();
        let parsed: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(parsed["text"], "Disk <full> & \"hot\"");
        assert_eq!(parsed["tags"], json!(["db", "prod"]));
        assert_eq!(parsed["n"], 3);
    }

    #[test]
    fn markdown_escape() {
        let mut c = sample();
        c.insert("who", "*admin*_").unwrap();
        let t = Template::parse("**{{ who }}**", Escape::Markdown).unwrap();
        assert_eq!(t.render(&c, &RenderOptions::default()).unwrap(), r"**\*admin\*\_**");
    }

    #[test]
    fn output_limit() {
        let options = RenderOptions { max_output_bytes: 10, ..RenderOptions::default() };
        let out = render_with("{% for u in users %}{{ notice.text }}{% endfor %}", Escape::Plain, options);
        let Err(TemplateError::Render(e)) = out else { panic!("{out:?}") };
        assert_eq!(e.kind, RenderErrorKind::OutputTooLarge { limit: 10 });
    }

    #[test]
    fn template_is_reusable() {
        let t = Template::parse("{{ n }}", Escape::Plain).unwrap();
        for n in 0..3 {
            let c = ctx(json!({ "n": n }));
            assert_eq!(t.render(&c, &RenderOptions::default()).unwrap(), n.to_string());
        }
        assert_eq!(t.source(), "{{ n }}");
    }

    #[test]
    fn with_escape_changes_output() {
        let t = Template::parse("{{ notice.text }}", Escape::Plain).unwrap().with_escape(Escape::Html);
        assert_eq!(t.escape(), Escape::Html);
        assert!(t.render(&sample(), &RenderOptions::default()).unwrap().contains("&lt;"));
    }

    #[test]
    fn syntax_error_at_end_uses_end_position() {
        let e = Template::parse("{% if a %}\nab", Escape::Plain).unwrap_err();
        assert_eq!(e.pos, Position::new(2, 3));
        assert!(matches!(e.kind, SyntaxErrorKind::UnclosedBlock { tag: "if", .. }));
    }

    #[test]
    fn end_position_counts_chars() {
        assert_eq!(end_position(""), Position::new(1, 1));
        assert_eq!(end_position("ab\nあい"), Position::new(2, 3));
        assert_eq!(end_position("ab\n"), Position::new(2, 1));
    }
}
