//! 配信のテンプレート。配信先の種類ごとに、通知を送る形を決める。
//!
//! 本文には `{{ notice.text }}` のように変数を埋め込める。ここでは書式と変数名の検証だけを行い、
//! 埋め込みは配信の側で行う。テンプレートを変えるたびに版の番号が 1 つ増える。

use serde::{Deserialize, Serialize};

use crate::id::{TemplateId, TenantId, UserId};
use crate::subscription::DestinationKind;
use crate::validation::{self, ErrorCode, Invalid, ValidationErrors, Validator};

pub const MAX_TEMPLATE_NAME_CHARS: usize = 64;
pub const MAX_SUBJECT_CHARS: usize = 200;

/// 本文に埋め込める変数。
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Hash,
    PartialOrd,
    Ord,
    Serialize,
    Deserialize,
    strum::Display,
    strum::EnumString,
    strum::EnumIter,
    strum::AsRefStr,
)]
pub enum TemplateVariable {
    #[serde(rename = "notice.id")]
    #[strum(serialize = "notice.id")]
    NoticeId,
    #[serde(rename = "notice.kind")]
    #[strum(serialize = "notice.kind")]
    NoticeKind,
    #[serde(rename = "notice.text")]
    #[strum(serialize = "notice.text")]
    NoticeText,
    #[serde(rename = "notice.sent_at")]
    #[strum(serialize = "notice.sent_at")]
    NoticeSentAt,
    #[serde(rename = "channel.id")]
    #[strum(serialize = "channel.id")]
    ChannelId,
    #[serde(rename = "channel.name")]
    #[strum(serialize = "channel.name")]
    ChannelName,
    #[serde(rename = "sender")]
    #[strum(serialize = "sender")]
    Sender,
}

/// 本文の中の変数を、出てくる順に（重複を除いて）返す。
pub fn parse_variables(body: &str) -> Result<Vec<TemplateVariable>, Invalid> {
    let mut out = Vec::new();
    let mut rest = body;
    while let Some(open) = rest.find("{{") {
        let after = &rest[open + 2..];
        let close = after
            .find("}}")
            .ok_or_else(|| Invalid::new(ErrorCode::InvalidFormat, "unclosed '{{' in template"))?;
        let name = after[..close].trim();
        if name.is_empty() {
            return Err(Invalid::new(
                ErrorCode::InvalidFormat,
                "empty variable '{{}}'",
            ));
        }
        if name.contains("{{") {
            return Err(Invalid::new(
                ErrorCode::InvalidFormat,
                "nested '{{' in template",
            ));
        }
        let var: TemplateVariable = name.parse().map_err(|_| {
            Invalid::new(
                ErrorCode::UnknownValue,
                format!("unknown variable {name:?}"),
            )
        })?;
        if !out.contains(&var) {
            out.push(var);
        }
        rest = &after[close + 2..];
    }
    Ok(out)
}

/// 配信先の種類ごとの本文の長さの上限。
pub fn max_body_chars(kind: DestinationKind) -> usize {
    match kind {
        DestinationKind::Webhook => 16_384,
        DestinationKind::Email => 65_536,
        DestinationKind::Chat => 4_000,
    }
}

/// テンプレートの中身。件名はメールのときだけ必須で、ほかの種類では指定できない。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TemplateContent {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
    pub body: String,
}

impl TemplateContent {
    fn validate(
        kind: DestinationKind,
        subject: Option<&str>,
        body: &str,
        v: &mut Validator,
    ) -> Option<Self> {
        let subject = match (kind, subject) {
            (DestinationKind::Email, None) => {
                v.push(
                    "subject",
                    Invalid::new(ErrorCode::Required, "email templates need a subject"),
                );
                None
            }
            (DestinationKind::Email, Some(s)) => v
                .check("subject", validation::text(s, MAX_SUBJECT_CHARS))
                .and_then(|s| v.check("subject", parse_variables(&s)).map(|_| Some(s))),
            (_, Some(_)) => {
                v.push(
                    "subject",
                    Invalid::new(
                        ErrorCode::Conflict,
                        format!("{kind} templates cannot have a subject"),
                    ),
                );
                None
            }
            (_, None) => Some(None),
        };
        let body = v
            .check("body", validation::text(body, max_body_chars(kind)))
            .and_then(|b| v.check("body", parse_variables(&b)).map(|_| b));
        Some(Self {
            subject: subject?,
            body: body?,
        })
    }
}

/// テンプレートの 1 つの版。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Template {
    pub id: TemplateId,
    pub tenant_id: TenantId,
    pub name: String,
    pub destination_kind: DestinationKind,
    /// 1 から始まる版の番号。
    pub version: u32,
    #[serde(flatten)]
    pub content: TemplateContent,
    pub created_by: UserId,
    pub created_at: u64,
}

impl Template {
    /// 最初の版を作る。
    pub fn create(
        id: TemplateId,
        tenant_id: TenantId,
        input: NewTemplate,
        created_by: UserId,
        now: u64,
    ) -> Self {
        Self {
            id,
            tenant_id,
            name: input.name,
            destination_kind: input.destination_kind,
            version: 1,
            content: input.content,
            created_by,
            created_at: now,
        }
    }

    /// 中身を変えた次の版を作る。今の版はそのまま残す。
    pub fn revise(&self, content: TemplateContent, author: UserId, now: u64) -> Self {
        Self {
            version: self.version + 1,
            content,
            created_by: author,
            created_at: now,
            ..self.clone()
        }
    }

    /// 本文と件名で使っている変数。
    pub fn variables(&self) -> Vec<TemplateVariable> {
        let mut vars = parse_variables(&self.content.body).unwrap_or_default();
        if let Some(subject) = &self.content.subject {
            for v in parse_variables(subject).unwrap_or_default() {
                if !vars.contains(&v) {
                    vars.push(v);
                }
            }
        }
        vars
    }
}

/// テンプレートを作る API の入力。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateTemplate {
    pub name: String,
    pub destination_kind: String,
    #[serde(default)]
    pub subject: Option<String>,
    pub body: String,
}

/// 検証済みのテンプレート作成の入力。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewTemplate {
    pub name: String,
    pub destination_kind: DestinationKind,
    pub content: TemplateContent,
}

impl CreateTemplate {
    pub fn validate(&self) -> Result<NewTemplate, ValidationErrors> {
        let mut v = Validator::new();
        let name = v.check(
            "name",
            validation::text(&self.name, MAX_TEMPLATE_NAME_CHARS),
        );
        let kind = v.check(
            "destination_kind",
            validation::parse_enum::<DestinationKind>(&self.destination_kind, "destination kind"),
        );
        let content = kind.and_then(|k| {
            TemplateContent::validate(k, self.subject.as_deref(), &self.body, &mut v)
        });
        v.finish()?;
        let (Some(name), Some(destination_kind), Some(content)) = (name, kind, content) else {
            unreachable!("errors were recorded")
        };
        Ok(NewTemplate {
            name,
            destination_kind,
            content,
        })
    }
}

/// テンプレートの新しい版を作る API の入力。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviseTemplate {
    #[serde(default)]
    pub subject: Option<String>,
    pub body: String,
}

impl ReviseTemplate {
    /// 今のテンプレートの配信先の種類に合わせて検証する。
    pub fn validate(&self, current: &Template) -> Result<TemplateContent, ValidationErrors> {
        let mut v = Validator::new();
        let content = TemplateContent::validate(
            current.destination_kind,
            self.subject.as_deref(),
            &self.body,
            &mut v,
        );
        v.finish()?;
        Ok(content.expect("content is valid when there are no errors"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use strum::IntoEnumIterator;

    fn template(kind: &str, subject: Option<&str>) -> Template {
        let input = CreateTemplate {
            name: "default".into(),
            destination_kind: kind.into(),
            subject: subject.map(Into::into),
            body: "[{{ channel.name }}] {{notice.text}}".into(),
        };
        Template::create(
            TemplateId::new("tp_default").unwrap(),
            TenantId::new("t_1").unwrap(),
            input.validate().unwrap(),
            UserId::new("u_alice").unwrap(),
            100,
        )
    }

    #[test]
    fn variables_roundtrip_names() {
        for v in TemplateVariable::iter() {
            assert_eq!(v.as_ref().parse::<TemplateVariable>().unwrap(), v);
        }
    }

    #[test]
    fn parse_variables_in_order_without_duplicates() {
        let vars = parse_variables("{{sender}}: {{ notice.text }} ({{sender}})").unwrap();
        assert_eq!(
            vars,
            [TemplateVariable::Sender, TemplateVariable::NoticeText]
        );
        assert!(parse_variables("no variables").unwrap().is_empty());
    }

    #[test]
    fn parse_variables_errors() {
        let code = |s: &str| parse_variables(s).unwrap_err().code;
        assert_eq!(code("{{ notice.text"), ErrorCode::InvalidFormat);
        assert_eq!(code("{{  }}"), ErrorCode::InvalidFormat);
        assert_eq!(code("{{ a {{ b }}"), ErrorCode::InvalidFormat);
        assert_eq!(code("{{ notice.secret }}"), ErrorCode::UnknownValue);
    }

    #[test]
    fn create_first_version() {
        let t = template("chat", None);
        assert_eq!(t.version, 1);
        assert_eq!(t.destination_kind, DestinationKind::Chat);
        assert_eq!(
            t.variables(),
            [TemplateVariable::ChannelName, TemplateVariable::NoticeText]
        );
    }

    #[test]
    fn email_requires_subject() {
        let errs = CreateTemplate {
            name: "mail".into(),
            destination_kind: "email".into(),
            subject: None,
            body: "hi".into(),
        }
        .validate()
        .unwrap_err();
        assert!(errs.has("subject", ErrorCode::Required));

        let t = template("email", Some("[{{ channel.name }}] {{ sender }}"));
        assert!(t.variables().contains(&TemplateVariable::Sender));
    }

    #[test]
    fn subject_is_rejected_for_non_email() {
        let errs = CreateTemplate {
            name: "hook".into(),
            destination_kind: "webhook".into(),
            subject: Some("x".into()),
            body: "{}".into(),
        }
        .validate()
        .unwrap_err();
        assert!(errs.has("subject", ErrorCode::Conflict));
    }

    #[test]
    fn create_reports_all_fields() {
        let errs = CreateTemplate {
            name: " ".into(),
            destination_kind: "sms".into(),
            subject: None,
            body: "x".into(),
        }
        .validate()
        .unwrap_err();
        assert!(errs.has("name", ErrorCode::Empty));
        assert!(errs.has("destination_kind", ErrorCode::UnknownValue));
    }

    #[test]
    fn body_limit_depends_on_kind() {
        let body = "x".repeat(max_body_chars(DestinationKind::Chat) + 1);
        let chat = CreateTemplate {
            name: "n".into(),
            destination_kind: "chat".into(),
            subject: None,
            body: body.clone(),
        };
        assert!(chat.validate().unwrap_err().has("body", ErrorCode::TooLong));
        let hook = CreateTemplate {
            destination_kind: "webhook".into(),
            ..chat
        };
        assert!(hook.validate().is_ok());
    }

    #[test]
    fn revise_bumps_version() {
        let t = template("chat", None);
        let content = ReviseTemplate {
            subject: None,
            body: "{{ notice.kind }}".into(),
        }
        .validate(&t)
        .unwrap();
        let t2 = t.revise(content, UserId::new("u_bob").unwrap(), 200);
        assert_eq!((t2.version, t2.created_at), (2, 200));
        assert_eq!(t2.id, t.id);
        assert_eq!(t2.created_by.as_str(), "u_bob");
        assert_eq!(t.version, 1);
    }

    #[test]
    fn revise_validates_against_kind() {
        let t = template("email", Some("s"));
        let errs = ReviseTemplate {
            subject: None,
            body: "{{ bad }}".into(),
        }
        .validate(&t)
        .unwrap_err();
        assert!(errs.has("subject", ErrorCode::Required));
        assert!(errs.has("body", ErrorCode::UnknownValue));
    }

    #[test]
    fn template_json_is_flat() {
        let t = template("email", Some("hello"));
        let v = serde_json::to_value(&t).unwrap();
        assert_eq!(v["subject"], "hello");
        assert_eq!(v["destination_kind"], "email");
        assert_eq!(v["version"], json!(1));
        assert_eq!(serde_json::from_value::<Template>(v).unwrap(), t);
    }
}
