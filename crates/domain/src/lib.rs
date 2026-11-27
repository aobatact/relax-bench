//! 通知リレーのドメイン型。ほかのすべてのクレートが依存する最下層。

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

pub mod cursor;
pub mod rate;

pub use cursor::Cursor;
pub use rate::RateWindow;

/// ドメイン層のエラー。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DomainError {
    EmptyId(&'static str),
    InvalidId { kind: &'static str, value: String },
    TextTooLong { len: usize, max: usize },
    EmptyText,
    UnknownKind(String),
    InvalidCursor(String),
}

impl fmt::Display for DomainError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyId(kind) => write!(f, "{kind} is empty"),
            Self::InvalidId { kind, value } => write!(f, "invalid {kind}: {value:?}"),
            Self::TextTooLong { len, max } => write!(f, "text is too long: {len} > {max}"),
            Self::EmptyText => write!(f, "text is empty"),
            Self::UnknownKind(k) => write!(f, "unknown notice kind: {k}"),
            Self::InvalidCursor(c) => write!(f, "invalid cursor: {c}"),
        }
    }
}

impl std::error::Error for DomainError {}

macro_rules! id_type {
    ($name:ident, $kind:literal, $prefix:literal) => {
        #[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
        #[serde(try_from = "String", into = "String")]
        pub struct $name(String);

        impl $name {
            pub const PREFIX: &'static str = $prefix;

            pub fn new(raw: impl Into<String>) -> Result<Self, DomainError> {
                let raw = raw.into();
                validate_id($kind, $prefix, &raw)?;
                Ok(Self(raw))
            }

            pub fn as_str(&self) -> &str {
                &self.0
            }

            /// プレフィックスを除いた部分。
            pub fn body(&self) -> &str {
                &self.0[$prefix.len()..]
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }

        impl FromStr for $name {
            type Err = DomainError;
            fn from_str(s: &str) -> Result<Self, Self::Err> {
                Self::new(s)
            }
        }

        impl TryFrom<String> for $name {
            type Error = DomainError;
            fn try_from(s: String) -> Result<Self, Self::Error> {
                Self::new(s)
            }
        }

        impl From<$name> for String {
            fn from(id: $name) -> String {
                id.0
            }
        }
    };
}

id_type!(UserId, "user id", "u_");
id_type!(ChannelId, "channel id", "c_");
id_type!(NoticeId, "notice id", "n_");

const MAX_ID_BODY: usize = 13;

fn validate_id(kind: &'static str, prefix: &str, raw: &str) -> Result<(), DomainError> {
    if raw.is_empty() {
        return Err(DomainError::EmptyId(kind));
    }
    let invalid = || DomainError::InvalidId {
        kind,
        value: raw.to_string(),
    };
    let body = raw.strip_prefix(prefix).ok_or_else(invalid)?;
    if body.is_empty() || body.len() > MAX_ID_BODY {
        return Err(invalid());
    }
    if !body
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return Err(invalid());
    }
    Ok(())
}

/// 通知の種類。
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    strum::Display,
    strum::EnumString,
    strum::EnumIter,
    strum::AsRefStr,
)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub enum NoticeKind {
    Text,
    Image,
    System,
    Ack,
}

impl NoticeKind {
    pub fn parse(s: &str) -> Result<Self, DomainError> {
        s.parse().map_err(|_| DomainError::UnknownKind(s.to_string()))
    }

    /// 外部 API に転送するかどうか。
    pub fn is_forwarded(self) -> bool {
        matches!(self, Self::Text | Self::Image)
    }
}

pub const MAX_TEXT_CHARS: usize = 1000;

/// 本文を正規化する。前後の空白を落とし、連続する空行を 1 つにまとめる。
pub fn normalize_text(raw: &str) -> Result<String, DomainError> {
    let mut out = String::with_capacity(raw.len());
    let mut blank_run = 0;
    for line in raw.trim().lines() {
        let line = line.trim_end();
        if line.is_empty() {
            blank_run += 1;
            if blank_run > 1 {
                continue;
            }
        } else {
            blank_run = 0;
        }
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(line);
    }
    if out.is_empty() {
        return Err(DomainError::EmptyText);
    }
    let len = out.chars().count();
    if len > MAX_TEXT_CHARS {
        return Err(DomainError::TextTooLong {
            len,
            max: MAX_TEXT_CHARS,
        });
    }
    Ok(out)
}

/// 保存・転送される通知。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Notice {
    pub id: NoticeId,
    pub channel_id: ChannelId,
    pub sender: UserId,
    pub kind: NoticeKind,
    pub text: String,
    /// UNIX 時刻（ミリ秒）
    pub sent_at: u64,
}

/// クライアントから届く、未検証の通知。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IncomingNotice {
    pub channel_id: String,
    pub sender: String,
    pub kind: String,
    pub text: String,
}

impl IncomingNotice {
    pub fn validate(self, id: NoticeId, sent_at: u64) -> Result<Notice, DomainError> {
        let kind = NoticeKind::parse(&self.kind)?;
        let text = match kind {
            NoticeKind::Ack => {
                let t = self.text.trim().to_string();
                if t.is_empty() {
                    return Err(DomainError::EmptyText);
                }
                t
            }
            _ => normalize_text(&self.text)?,
        };
        Ok(Notice {
            id,
            channel_id: ChannelId::new(self.channel_id)?,
            sender: UserId::new(self.sender)?,
            kind,
            text,
            sent_at,
        })
    }
}

/// チャンネルの要約。一覧 API が返す。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelSummary {
    pub id: ChannelId,
    pub last_notice_at: u64,
    pub notice_count: u32,
}

impl ChannelSummary {
    pub fn record(&mut self, notice: &Notice) {
        self.notice_count += 1;
        self.last_notice_at = self.last_notice_at.max(notice.sent_at);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use strum::IntoEnumIterator;

    fn incoming(kind: &str, text: &str) -> IncomingNotice {
        IncomingNotice {
            channel_id: "c_ops-1".into(),
            sender: "u_alice".into(),
            kind: kind.into(),
            text: text.into(),
        }
    }

    #[test]
    fn user_id_accepts_valid() {
        let id = UserId::new("u_alice-01").unwrap();
        assert_eq!(id.as_str(), "u_alice-01");
        assert_eq!(id.body(), "alice-01");
    }

    #[test]
    fn user_id_rejects_empty() {
        assert_eq!(UserId::new(""), Err(DomainError::EmptyId("user id")));
    }

    #[test]
    fn user_id_rejects_wrong_prefix() {
        assert!(matches!(
            UserId::new("c_alice"),
            Err(DomainError::InvalidId { .. })
        ));
    }

    #[test]
    fn user_id_rejects_uppercase() {
        assert!(UserId::new("u_Alice").is_err());
    }

    #[test]
    fn user_id_rejects_too_long() {
        let raw = format!("u_{}", "a".repeat(MAX_ID_BODY + 1));
        assert!(UserId::new(raw).is_err());
        let raw = format!("u_{}", "a".repeat(MAX_ID_BODY));
        assert!(UserId::new(raw).is_ok());
    }

    #[test]
    fn prefix_only_is_rejected() {
        assert!(NoticeId::new("n_").is_err());
    }

    #[test]
    fn id_from_str_and_display_roundtrip() {
        let id: ChannelId = "c_ops-9".parse().unwrap();
        assert_eq!(id.to_string(), "c_ops-9");
    }

    #[test]
    fn id_serde_roundtrip() {
        let id = NoticeId::new("n_0001").unwrap();
        let json = serde_json::to_string(&id).unwrap();
        assert_eq!(json, "\"n_0001\"");
        let back: NoticeId = serde_json::from_str(&json).unwrap();
        assert_eq!(back, id);
    }

    #[test]
    fn id_serde_rejects_invalid() {
        assert!(serde_json::from_str::<NoticeId>("\"x_0001\"").is_err());
    }

    #[test]
    fn kind_parse_and_display() {
        for kind in NoticeKind::iter() {
            assert_eq!(NoticeKind::parse(kind.as_ref()).unwrap(), kind);
        }
        assert_eq!(NoticeKind::Text.to_string(), "text");
    }

    #[test]
    fn kind_parse_unknown() {
        assert_eq!(
            NoticeKind::parse("video"),
            Err(DomainError::UnknownKind("video".into()))
        );
    }

    #[test]
    fn kind_forwarding() {
        assert!(NoticeKind::Text.is_forwarded());
        assert!(NoticeKind::Image.is_forwarded());
        assert!(!NoticeKind::System.is_forwarded());
        assert!(!NoticeKind::Ack.is_forwarded());
    }

    #[test]
    fn normalize_trims() {
        assert_eq!(normalize_text("  hi  ").unwrap(), "hi");
    }

    #[test]
    fn normalize_collapses_blank_lines() {
        assert_eq!(normalize_text("a\n\n\n\nb").unwrap(), "a\n\nb");
    }

    #[test]
    fn normalize_strips_trailing_spaces() {
        assert_eq!(normalize_text("a   \nb\t").unwrap(), "a\nb");
    }

    #[test]
    fn normalize_rejects_blank() {
        assert_eq!(normalize_text(" \n \n"), Err(DomainError::EmptyText));
    }

    #[test]
    fn normalize_counts_chars_not_bytes() {
        let text = "あ".repeat(MAX_TEXT_CHARS);
        assert!(normalize_text(&text).is_ok());
        let text = "あ".repeat(MAX_TEXT_CHARS + 1);
        assert_eq!(
            normalize_text(&text),
            Err(DomainError::TextTooLong {
                len: MAX_TEXT_CHARS + 1,
                max: MAX_TEXT_CHARS
            })
        );
    }

    #[test]
    fn validate_text_notice() {
        let id = NoticeId::new("n_1").unwrap();
        let m = incoming("text", " hello \n\n\nworld ").validate(id, 10).unwrap();
        assert_eq!(m.text, "hello\n\nworld");
        assert_eq!(m.kind, NoticeKind::Text);
        assert_eq!(m.sender.as_str(), "u_alice");
    }

    #[test]
    fn validate_ack_keeps_inner_text() {
        let id = NoticeId::new("n_1").unwrap();
        let m = incoming("ack", " ok ").validate(id, 10).unwrap();
        assert_eq!(m.text, "ok");
    }

    #[test]
    fn validate_rejects_empty_ack() {
        let id = NoticeId::new("n_1").unwrap();
        assert_eq!(
            incoming("ack", "  ").validate(id, 10),
            Err(DomainError::EmptyText)
        );
    }

    #[test]
    fn validate_rejects_bad_sender() {
        let id = NoticeId::new("n_1").unwrap();
        let mut msg = incoming("text", "hi");
        msg.sender = "alice".into();
        assert!(matches!(
            msg.validate(id, 0),
            Err(DomainError::InvalidId { kind: "user id", .. })
        ));
    }

    #[test]
    fn notice_json_shape() {
        let m = Notice {
            id: NoticeId::new("n_1").unwrap(),
            channel_id: ChannelId::new("c_1").unwrap(),
            sender: UserId::new("u_1").unwrap(),
            kind: NoticeKind::Image,
            text: "pic".into(),
            sent_at: 5,
        };
        let v = serde_json::to_value(&m).unwrap();
        assert_eq!(v["kind"], "image");
        assert_eq!(v["channel_id"], "c_1");
        let back: Notice = serde_json::from_value(v).unwrap();
        assert_eq!(back, m);
    }

    #[test]
    fn summary_records_notices() {
        let mut s = ChannelSummary {
            id: ChannelId::new("c_1").unwrap(),
            last_notice_at: 100,
            notice_count: 0,
        };
        let mut m = Notice {
            id: NoticeId::new("n_1").unwrap(),
            channel_id: s.id.clone(),
            sender: UserId::new("u_1").unwrap(),
            kind: NoticeKind::Text,
            text: "x".into(),
            sent_at: 50,
        };
        s.record(&m);
        assert_eq!((s.notice_count, s.last_notice_at), (1, 100));
        m.sent_at = 200;
        s.record(&m);
        assert_eq!((s.notice_count, s.last_notice_at), (2, 200));
    }

    #[test]
    fn error_display() {
        assert_eq!(DomainError::EmptyText.to_string(), "text is empty");
        assert_eq!(
            DomainError::TextTooLong { len: 3, max: 2 }.to_string(),
            "text is too long: 3 > 2"
        );
    }
}
