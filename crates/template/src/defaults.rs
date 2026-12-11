//! 配信先ごとの既定のテンプレートと、チャンネルごとの上書きを引くレジストリ。

use std::collections::HashMap;

use relay_domain::{ChannelId, Notice};
use serde::{Deserialize, Serialize};

use crate::context::{ChannelInfo, Context, Target};
use crate::error::{SyntaxError, TemplateError};
use crate::escape::Escape;
use crate::render::RenderOptions;
use crate::template::Template;

/// Webhook の本文。JSON として読める形にする。
pub const WEBHOOK_BODY: &str = r#"{"id": "{{ notice.id }}", "channel": "{{ channel.id }}", "kind": "{{ notice.kind }}", "sender": "{{ notice.sender }}", "text": "{{ notice.text }}", "sent_at": {{ notice.sent_at }}, "labels": {{ channel.labels | json }}}"#;

/// メールの件名。ヘッダに入るので 1 行にまとめる。
pub const EMAIL_SUBJECT: &str =
    "[{{ channel.name }}] {{ notice.text | oneline | truncate(60) }}";

/// メールの本文（HTML）。
pub const EMAIL_BODY: &str = r#"<p><strong>{{ notice.sender }}</strong> <small>{{ notice.sent_at | date("%Y-%m-%d %H:%M %z", channel.utc_offset) }}</small></p>
{% if notice.kind == "image" -%}
<p><img src="{{ notice.text }}" alt="image from {{ notice.sender }}"></p>
{%- else -%}
{% for line in notice.lines %}{% if line %}<p>{{ line }}</p>{% endif %}{% endfor %}
{%- endif %}
"#;

/// チャットの本文（マークダウン）。
pub const CHAT_BODY: &str = r#"{% if notice.kind == "system" %}_system_{% else %}*{{ notice.sender }}*{% endif %} in #{{ channel.name }} ({{ notice.sent_at | date("%H:%M", channel.utc_offset) }})
{{ notice.text }}"#;

/// SMS の本文。短く 1 行にする。
pub const SMS_BODY: &str =
    "{{ channel.name }}: {{ notice.text | oneline | truncate(140) }}";

/// 件名と本文の組。件名があるのはメールだけ。
#[derive(Debug, Clone, PartialEq)]
pub struct MessageTemplate {
    pub subject: Option<Template>,
    pub body: Template,
}

/// テンプレートを評価した結果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RenderedMessage {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
    pub body: String,
}

/// チャンネルごとのテンプレートの定義。設定から読む。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TemplateSource {
    #[serde(default)]
    pub subject: Option<String>,
    pub body: String,
}

impl MessageTemplate {
    /// 配信先に合わせたエスケープで解析する。件名はプレーンテキストとして扱う。
    pub fn parse(source: &TemplateSource, target: Target) -> Result<Self, SyntaxError> {
        let subject = source
            .subject
            .as_deref()
            .map(|s| Template::parse(s, Escape::Plain))
            .transpose()?;
        Ok(Self {
            subject,
            body: Template::parse(source.body.as_str(), target.body_escape())?,
        })
    }

    /// 配信先の既定のテンプレート。
    pub fn default_for(target: Target) -> Self {
        let (subject, body) = match target {
            Target::Webhook => (None, WEBHOOK_BODY),
            Target::Email => (Some(EMAIL_SUBJECT), EMAIL_BODY),
            Target::Chat => (None, CHAT_BODY),
            Target::Sms => (None, SMS_BODY),
        };
        let source = TemplateSource {
            subject: subject.map(str::to_string),
            body: body.to_string(),
        };
        Self::parse(&source, target).expect("built-in templates are valid")
    }

    pub fn render(&self, ctx: &Context, options: &RenderOptions) -> Result<RenderedMessage, TemplateError> {
        let subject = match &self.subject {
            // 件名にはヘッダを壊す改行を残さない
            Some(t) => Some(t.render(ctx, options)?.split_whitespace().collect::<Vec<_>>().join(" ")),
            None => None,
        };
        Ok(RenderedMessage {
            subject,
            body: self.body.render(ctx, options)?,
        })
    }
}

/// 配信先ごとの既定と、チャンネルごとの上書きを持つ。
#[derive(Debug, Clone)]
pub struct TemplateRegistry {
    defaults: HashMap<Target, MessageTemplate>,
    overrides: HashMap<ChannelId, MessageTemplate>,
    options: RenderOptions,
}

impl Default for TemplateRegistry {
    fn default() -> Self {
        Self::new(RenderOptions::default())
    }
}

impl TemplateRegistry {
    pub fn new(options: RenderOptions) -> Self {
        let defaults = Target::ALL
            .into_iter()
            .map(|t| (t, MessageTemplate::default_for(t)))
            .collect();
        Self {
            defaults,
            overrides: HashMap::new(),
            options,
        }
    }

    /// チャンネルのテンプレートを上書きする。解析に失敗したら何も変えない。
    pub fn set_override(&mut self, channel: &ChannelInfo, source: &TemplateSource) -> Result<(), SyntaxError> {
        let template = MessageTemplate::parse(source, channel.target)?;
        self.overrides.insert(channel.id.clone(), template);
        Ok(())
    }

    pub fn remove_override(&mut self, channel: &ChannelId) -> bool {
        self.overrides.remove(channel).is_some()
    }

    /// チャンネルに使うテンプレート。上書きがなければ配信先の既定。
    pub fn resolve(&self, channel: &ChannelInfo) -> &MessageTemplate {
        self.overrides
            .get(&channel.id)
            .unwrap_or_else(|| &self.defaults[&channel.target])
    }

    /// 通知をチャンネルの形に整える。
    pub fn render_notice(&self, notice: &Notice, channel: &ChannelInfo) -> Result<RenderedMessage, TemplateError> {
        let ctx = Context::for_notice(notice, channel);
        self.resolve(channel).render(&ctx, &self.options)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::{Position, RenderErrorKind};
    use relay_domain::{NoticeId, NoticeKind, UserId};
    use serde_json::Value;

    /// 2024-02-29T12:34:56.789Z
    const SENT_AT: u64 = 1_709_210_096_789;

    fn notice(kind: NoticeKind, text: &str) -> Notice {
        Notice {
            id: NoticeId::new("n_7").unwrap(),
            channel_id: ChannelId::new("c_ops").unwrap(),
            sender: UserId::new("u_bob").unwrap(),
            kind,
            text: text.into(),
            sent_at: SENT_AT,
        }
    }

    fn channel(target: Target) -> ChannelInfo {
        let mut c = ChannelInfo::new(ChannelId::new("c_ops").unwrap(), target);
        c.name = "ops-alerts".into();
        c.utc_offset_minutes = 540;
        c
    }

    fn render(kind: NoticeKind, text: &str, target: Target) -> RenderedMessage {
        TemplateRegistry::default()
            .render_notice(&notice(kind, text), &channel(target))
            .unwrap()
    }

    #[test]
    fn all_defaults_parse() {
        for target in Target::ALL {
            let t = MessageTemplate::default_for(target);
            assert_eq!(t.subject.is_some(), target == Target::Email, "{target}");
            assert_eq!(t.body.escape(), target.body_escape());
        }
    }

    #[test]
    fn webhook_default_is_valid_json() {
        let text = "line \"one\"\nline \\two\\ </script>";
        let mut ch = channel(Target::Webhook);
        ch.labels.insert("env".into(), "prod".into());
        let out = TemplateRegistry::default()
            .render_notice(&notice(NoticeKind::Text, text), &ch)
            .unwrap();
        let v: Value = serde_json::from_str(&out.body).unwrap();
        assert_eq!(v["text"], text);
        assert_eq!(v["id"], "n_7");
        assert_eq!(v["sent_at"], SENT_AT);
        assert_eq!(v["labels"]["env"], "prod");
        assert!(out.subject.is_none());
    }

    #[test]
    fn email_default_escapes_html_and_splits_lines() {
        let out = render(NoticeKind::Text, "<b>hi</b>\n\nsecond & last", Target::Email);
        assert_eq!(out.subject.as_deref(), Some("[ops-alerts] <b>hi</b> second & last"));
        assert_eq!(
            out.body,
            "<p><strong>u_bob</strong> <small>2024-02-29 21:34 +09:00</small></p>\n\
             <p>&lt;b&gt;hi&lt;/b&gt;</p><p>second &amp; last</p>\n"
        );
    }

    #[test]
    fn email_subject_is_truncated_to_one_line() {
        let text = format!("{}\n{}", "a".repeat(40), "b".repeat(40));
        let subject = render(NoticeKind::Text, &text, Target::Email).subject.unwrap();
        assert_eq!(subject.chars().count(), "[ops-alerts] ".chars().count() + 60);
        assert!(subject.ends_with('…'));
        assert!(!subject.contains('\n'));
    }

    #[test]
    fn email_default_for_image() {
        let out = render(NoticeKind::Image, "https://img.example/a.png?x=1&y=2", Target::Email);
        assert!(
            out.body.contains(r#"<p><img src="https://img.example/a.png?x=1&amp;y=2" alt="image from u_bob"></p>"#),
            "{}",
            out.body
        );
        assert!(!out.body.contains("<p>https"));
    }

    #[test]
    fn chat_default_escapes_markdown() {
        let out = render(NoticeKind::Text, "deploy *now* @here", Target::Chat);
        assert_eq!(out.body, "*u\\_bob* in #ops-alerts (21:34)\ndeploy \\*now\\* @\u{200b}here");
    }

    #[test]
    fn chat_default_for_system_notice() {
        let out = render(NoticeKind::System, "maintenance", Target::Chat);
        assert!(out.body.starts_with("_system_ in #ops-alerts"));
    }

    #[test]
    fn sms_default_is_one_short_line() {
        let out = render(NoticeKind::Text, &"x\n".repeat(200), Target::Sms);
        assert!(!out.body.contains('\n'));
        assert_eq!(out.body.chars().count(), "ops-alerts: ".len() + 140);
    }

    #[test]
    fn channel_name_falls_back_to_id() {
        let mut ch = channel(Target::Sms);
        ch.name.clear();
        let out = TemplateRegistry::default()
            .render_notice(&notice(NoticeKind::Text, "hi"), &ch)
            .unwrap();
        assert_eq!(out.body, "c_ops: hi");
    }

    #[test]
    fn override_takes_precedence_and_can_be_removed() {
        let mut registry = TemplateRegistry::default();
        let ch = channel(Target::Chat);
        let source = TemplateSource {
            subject: None,
            body: "{{ notice.kind | upper }}: {{ notice.text }}".into(),
        };
        registry.set_override(&ch, &source).unwrap();
        let out = registry.render_notice(&notice(NoticeKind::Text, "a_b"), &ch).unwrap();
        assert_eq!(out.body, "TEXT: a\\_b");
        // ほかのチャンネルには効かない
        let mut other = channel(Target::Chat);
        other.id = ChannelId::new("c_other").unwrap();
        assert!(registry.render_notice(&notice(NoticeKind::Text, "x"), &other).unwrap().body.starts_with('*'));
        assert!(registry.remove_override(&ch.id));
        assert!(!registry.remove_override(&ch.id));
        assert!(registry.render_notice(&notice(NoticeKind::Text, "x"), &ch).unwrap().body.starts_with('*'));
    }

    #[test]
    fn invalid_override_is_rejected_with_position() {
        let mut registry = TemplateRegistry::default();
        let ch = channel(Target::Email);
        let source = TemplateSource {
            subject: Some("ok".into()),
            body: "<p>\n{% if notice.text %}".into(),
        };
        let e = registry.set_override(&ch, &source).unwrap_err();
        assert_eq!(e.pos, Position::new(2, 21));
        assert_eq!(registry.resolve(&ch), &MessageTemplate::default_for(Target::Email));
    }

    #[test]
    fn strict_registry_reports_undefined_in_override() {
        let mut registry = TemplateRegistry::default();
        let ch = channel(Target::Sms);
        let source = TemplateSource { subject: None, body: "{{ notice.priority }}".into() };
        registry.set_override(&ch, &source).unwrap();
        let e = registry.render_notice(&notice(NoticeKind::Text, "x"), &ch).unwrap_err();
        let TemplateError::Render(e) = e else { panic!() };
        assert_eq!(e.kind, RenderErrorKind::Undefined("notice.priority".into()));

        let mut lenient = TemplateRegistry::new(RenderOptions::lenient());
        lenient.set_override(&ch, &source).unwrap();
        assert_eq!(lenient.render_notice(&notice(NoticeKind::Text, "x"), &ch).unwrap().body, "");
    }

    #[test]
    fn template_source_from_json() {
        let source: TemplateSource = serde_json::from_str(r#"{"body": "{{ notice.text }}"}"#).unwrap();
        assert_eq!(source.subject, None);
        let rendered = RenderedMessage { subject: None, body: "b".into() };
        assert_eq!(serde_json::to_string(&rendered).unwrap(), r#"{"body":"b"}"#);
    }
}
