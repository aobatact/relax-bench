//! モデルの ID 型。
//!
//! `relay_domain` の ID と同じく、`<接頭辞><本体>` の形で、本体は英小文字・数字・`-` の 1〜32 文字。
//! ユーザー、チャンネル、通知の ID は `relay_domain` のものをそのまま使う。

use std::fmt;
use std::str::FromStr;

use relay_domain::DomainError;
use serde::{Deserialize, Serialize};

pub use relay_domain::{ChannelId, NoticeId, UserId};

const MAX_ID_BODY: usize = 32;

/// ID 型に共通の操作。リポジトリのキーの組み立てなど、ID の種類を問わない処理で使う。
pub trait ModelId: Sized + Clone + Eq + fmt::Display + FromStr<Err = DomainError> {
    /// 接頭辞（`t_` など）。
    const PREFIX: &'static str;
    /// エラーメッセージに使う、ID の種類の名前。
    const KIND: &'static str;

    fn as_str(&self) -> &str;

    /// 接頭辞を除いた本体から ID を作る。
    fn from_body(body: &str) -> Result<Self, DomainError> {
        format!("{}{body}", Self::PREFIX).parse()
    }
}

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

macro_rules! id_type {
    ($(#[$doc:meta])* $name:ident, $kind:literal, $prefix:literal) => {
        $(#[$doc])*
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

            /// 接頭辞を除いた部分。
            pub fn body(&self) -> &str {
                &self.0[$prefix.len()..]
            }
        }

        impl ModelId for $name {
            const PREFIX: &'static str = $prefix;
            const KIND: &'static str = $kind;

            fn as_str(&self) -> &str {
                &self.0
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

id_type!(
    /// テナント。API キーやチャンネルはすべてどれかのテナントに属する。
    TenantId, "tenant id", "t_"
);
id_type!(
    /// API キー。キーそのものではなく、キーを識別するための ID。
    ApiKeyId, "api key id", "k_"
);
id_type!(
    /// 購読。
    SubscriptionId, "subscription id", "s_"
);
id_type!(
    /// テンプレート。版が変わっても同じ ID のまま。
    TemplateId, "template id", "tp_"
);
id_type!(
    /// 1 件の通知を 1 件の購読へ届ける配信。
    DeliveryId, "delivery id", "d_"
);
id_type!(
    /// 監査イベント。
    AuditEventId, "audit event id", "a_"
);

macro_rules! domain_model_id {
    ($name:ident, $kind:literal) => {
        impl ModelId for $name {
            const PREFIX: &'static str = $name::PREFIX;
            const KIND: &'static str = $kind;

            fn as_str(&self) -> &str {
                $name::as_str(self)
            }
        }
    };
}

domain_model_id!(UserId, "user id");
domain_model_id!(ChannelId, "channel id");
domain_model_id!(NoticeId, "notice id");

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tenant_id_accepts_valid() {
        let id = TenantId::new("t_acme-01").unwrap();
        assert_eq!(id.as_str(), "t_acme-01");
        assert_eq!(id.body(), "acme-01");
    }

    #[test]
    fn rejects_empty_and_prefix_only() {
        assert_eq!(ApiKeyId::new(""), Err(DomainError::EmptyId("api key id")));
        assert!(SubscriptionId::new("s_").is_err());
    }

    #[test]
    fn rejects_wrong_prefix() {
        assert!(matches!(
            DeliveryId::new("a_1"),
            Err(DomainError::InvalidId {
                kind: "delivery id",
                ..
            })
        ));
    }

    #[test]
    fn template_and_tenant_prefixes_do_not_overlap() {
        // `tp_x` は `t_` で始まらないので、テナント ID にはならない。
        assert!(TenantId::new("tp_x").is_err());
        assert!(TemplateId::new("t_x").is_err());
        assert!(TemplateId::new("tp_x").is_ok());
    }

    #[test]
    fn rejects_bad_body() {
        assert!(AuditEventId::new("a_ABC").is_err());
        assert!(AuditEventId::new("a_a b").is_err());
        assert!(AuditEventId::new(format!("a_{}", "1".repeat(MAX_ID_BODY + 1))).is_err());
        assert!(AuditEventId::new(format!("a_{}", "1".repeat(MAX_ID_BODY))).is_ok());
    }

    #[test]
    fn from_body_adds_prefix() {
        let id = DeliveryId::from_body("0001").unwrap();
        assert_eq!(id.as_str(), "d_0001");
        assert!(DeliveryId::from_body("").is_err());
    }

    #[test]
    fn domain_ids_implement_model_id() {
        let id = ChannelId::from_body("ops").unwrap();
        assert_eq!(id.as_str(), "c_ops");
        assert_eq!(<UserId as ModelId>::KIND, "user id");
        assert_eq!(<NoticeId as ModelId>::PREFIX, "n_");
    }

    #[test]
    fn serde_roundtrip_and_rejection() {
        let id = TemplateId::new("tp_welcome").unwrap();
        let json = serde_json::to_string(&id).unwrap();
        assert_eq!(json, "\"tp_welcome\"");
        assert_eq!(serde_json::from_str::<TemplateId>(&json).unwrap(), id);
        assert!(serde_json::from_str::<TemplateId>("\"t_welcome\"").is_err());
    }

    #[test]
    fn from_str_and_display() {
        let id: SubscriptionId = "s_42".parse().unwrap();
        assert_eq!(id.to_string(), "s_42");
    }
}
