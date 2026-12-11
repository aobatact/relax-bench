//! テンプレートから参照する値の入れ物と、通知とチャンネルからの組み立て。

use std::collections::BTreeMap;
use std::fmt;

use relay_domain::{ChannelId, Notice};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::escape::Escape;
use crate::parser::Segment;

/// 配信先の種類。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Target {
    Webhook,
    Email,
    Chat,
    Sms,
}

impl Target {
    pub const ALL: [Self; 4] = [Self::Webhook, Self::Email, Self::Chat, Self::Sms];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Webhook => "webhook",
            Self::Email => "email",
            Self::Chat => "chat",
            Self::Sms => "sms",
        }
    }

    /// 本文に使うエスケープ。
    pub fn body_escape(self) -> Escape {
        match self {
            Self::Webhook => Escape::JsonString,
            Self::Email => Escape::Html,
            Self::Chat => Escape::Markdown,
            Self::Sms => Escape::Plain,
        }
    }
}

impl fmt::Display for Target {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// テンプレートに渡すチャンネルの情報。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelInfo {
    pub id: ChannelId,
    /// 表示名。空なら ID で代える。
    #[serde(default)]
    pub name: String,
    pub target: Target,
    /// 日時を表示するときの UTC からのずれ（分）
    #[serde(default)]
    pub utc_offset_minutes: i32,
    /// 利用者が付けた任意のラベル。`channel.labels.team` のように参照する。
    #[serde(default)]
    pub labels: BTreeMap<String, String>,
}

impl ChannelInfo {
    pub fn new(id: ChannelId, target: Target) -> Self {
        Self {
            id,
            name: String::new(),
            target,
            utc_offset_minutes: 0,
            labels: BTreeMap::new(),
        }
    }

    pub fn display_name(&self) -> &str {
        if self.name.is_empty() { self.id.as_str() } else { &self.name }
    }
}

/// テンプレートから参照できる値の集まり。最上位はオブジェクト。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Context {
    root: Map<String, Value>,
}

/// コンテキストを JSON オブジェクト以外から作ろうとした。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotAnObject(pub &'static str);

impl fmt::Display for NotAnObject {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "context root must be an object, got {}", self.0)
    }
}

impl std::error::Error for NotAnObject {}

impl Context {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn from_value(value: Value) -> Result<Self, NotAnObject> {
        match value {
            Value::Object(root) => Ok(Self { root }),
            other => Err(NotAnObject(crate::error::type_name(&other))),
        }
    }

    /// 値を `key` の名前で入れる。同じ名前があれば置き換える。
    pub fn insert(&mut self, key: impl Into<String>, value: impl Serialize) -> Result<(), serde_json::Error> {
        self.root.insert(key.into(), serde_json::to_value(value)?);
        Ok(())
    }

    /// 値を入れる。`serde_json::Value` をそのまま入れるとき用で、失敗しない。
    pub fn insert_value(&mut self, key: impl Into<String>, value: Value) {
        self.root.insert(key.into(), value);
    }

    pub fn get(&self, key: &str) -> Option<&Value> {
        self.root.get(key)
    }

    pub fn into_value(self) -> Value {
        Value::Object(self.root)
    }

    /// 通知とチャンネルからコンテキストを組み立てる。
    ///
    /// - `notice`: `id`、`channel_id`、`sender`、`kind`、`text`、`sent_at`（ミリ秒）に加えて、
    ///   本文を行に分けた `lines` と、外部に転送する種類かどうかの `forwarded`
    /// - `channel`: `id`、`name`（空なら ID）、`target`、`utc_offset`（分）、`labels`
    pub fn for_notice(notice: &Notice, channel: &ChannelInfo) -> Self {
        let notice_value = serde_json::json!({
            "id": notice.id.as_str(),
            "channel_id": notice.channel_id.as_str(),
            "sender": notice.sender.as_str(),
            "kind": notice.kind.as_ref(),
            "text": notice.text,
            "lines": notice.text.lines().collect::<Vec<_>>(),
            "sent_at": notice.sent_at,
            "forwarded": notice.kind.is_forwarded(),
        });
        let channel_value = serde_json::json!({
            "id": channel.id.as_str(),
            "name": channel.display_name(),
            "target": channel.target.as_str(),
            "utc_offset": channel.utc_offset_minutes,
            "labels": channel.labels,
        });
        let mut ctx = Self::new();
        ctx.insert_value("notice", notice_value);
        ctx.insert_value("channel", channel_value);
        ctx
    }

    /// パスの先頭以外をたどる。見つからなければ `None`。
    pub(crate) fn walk<'v>(start: &'v Value, rest: &[Segment]) -> Option<&'v Value> {
        rest.iter().try_fold(start, |v, seg| match (seg, v) {
            (Segment::Key(k), Value::Object(map)) => map.get(k),
            (Segment::Index(i), Value::Array(items)) => items.get(*i),
            _ => None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use relay_domain::{NoticeId, NoticeKind, UserId};
    use serde_json::json;

    fn notice(kind: NoticeKind, text: &str) -> Notice {
        Notice {
            id: NoticeId::new("n_42").unwrap(),
            channel_id: ChannelId::new("c_ops").unwrap(),
            sender: UserId::new("u_alice").unwrap(),
            kind,
            text: text.into(),
            sent_at: 1_700_000_000_000,
        }
    }

    #[test]
    fn for_notice_builds_both_objects() {
        let mut channel = ChannelInfo::new(ChannelId::new("c_ops").unwrap(), Target::Chat);
        channel.labels.insert("team".into(), "infra".into());
        channel.utc_offset_minutes = 540;
        let ctx = Context::for_notice(&notice(NoticeKind::Text, "a\nb"), &channel);
        let v = ctx.into_value();
        assert_eq!(v["notice"]["kind"], "text");
        assert_eq!(v["notice"]["lines"], json!(["a", "b"]));
        assert_eq!(v["notice"]["sent_at"], 1_700_000_000_000_u64);
        assert_eq!(v["notice"]["forwarded"], true);
        assert_eq!(v["channel"]["name"], "c_ops");
        assert_eq!(v["channel"]["target"], "chat");
        assert_eq!(v["channel"]["utc_offset"], 540);
        assert_eq!(v["channel"]["labels"]["team"], "infra");
    }

    #[test]
    fn system_notice_is_not_forwarded() {
        let channel = ChannelInfo::new(ChannelId::new("c_ops").unwrap(), Target::Sms);
        let ctx = Context::for_notice(&notice(NoticeKind::System, "x"), &channel);
        assert_eq!(ctx.get("notice").unwrap()["forwarded"], false);
    }

    #[test]
    fn display_name_falls_back_to_id() {
        let mut channel = ChannelInfo::new(ChannelId::new("c_ops").unwrap(), Target::Email);
        assert_eq!(channel.display_name(), "c_ops");
        channel.name = "Operations".into();
        assert_eq!(channel.display_name(), "Operations");
    }

    #[test]
    fn channel_info_deserializes_with_defaults() {
        let channel: ChannelInfo =
            serde_json::from_value(json!({"id": "c_ops", "target": "webhook"})).unwrap();
        assert_eq!(channel, ChannelInfo::new(ChannelId::new("c_ops").unwrap(), Target::Webhook));
        assert!(serde_json::from_value::<ChannelInfo>(json!({"id": "c_ops", "target": "fax"})).is_err());
    }

    #[test]
    fn from_value_requires_object() {
        assert!(Context::from_value(json!({"a": 1})).is_ok());
        assert_eq!(Context::from_value(json!([1])), Err(NotAnObject("array")));
    }

    #[test]
    fn insert_serializes_values() {
        let mut ctx = Context::new();
        ctx.insert("tags", vec!["a", "b"]).unwrap();
        ctx.insert("tags", vec!["c"]).unwrap();
        assert_eq!(ctx.get("tags"), Some(&json!(["c"])));
    }

    #[test]
    fn walk_follows_keys_and_indexes() {
        let v = json!({"a": [{"b": 1}]});
        let path = [Segment::Key("a".into()), Segment::Index(0), Segment::Key("b".into())];
        assert_eq!(Context::walk(&v, &path), Some(&json!(1)));
        assert_eq!(Context::walk(&v, &path[..1]), Some(&json!([{"b": 1}])));
        assert_eq!(Context::walk(&v, &[Segment::Index(0)]), None);
        assert_eq!(Context::walk(&v, &[Segment::Key("a".into()), Segment::Index(5)]), None);
    }

    #[test]
    fn target_escapes() {
        assert_eq!(Target::Webhook.body_escape(), Escape::JsonString);
        assert_eq!(Target::Email.body_escape(), Escape::Html);
        assert_eq!(Target::Chat.body_escape(), Escape::Markdown);
        assert_eq!(Target::Sms.body_escape(), Escape::Plain);
        assert_eq!(Target::Sms.to_string(), "sms");
    }
}
