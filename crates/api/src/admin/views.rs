//! 応答の本文に使う型。
//!
//! モデルをそのまま serde で返すと秘密が漏れるもの（購読の署名用シークレット、API キーのハッシュ）は
//! ここで応答用の形に変える。監査ログの差分にも同じ形を使い、秘密を記録しない。

use std::collections::BTreeSet;

use relay_model::{
    ApiKey, ApiKeyId, ApiKeyStatus, ChannelId, Delivery, Destination, Page, PageCursor, Scope,
    Subscription, SubscriptionFilter, SubscriptionId, Template, TemplateVariable, TenantId, UserId,
};
use serde::Serialize;

/// 一覧の 1 ページ。
#[derive(Debug, Serialize)]
pub struct PageView<T> {
    pub items: Vec<T>,
    pub next_cursor: Option<PageCursor>,
}

impl<T> PageView<T> {
    pub fn from_page<M>(page: Page<M>, f: impl FnMut(M) -> T) -> Self {
        let page = page.map(f);
        Self {
            items: page.items,
            next_cursor: page.next_cursor,
        }
    }
}

/// 配信先。Webhook の署名用シークレットは出さず、設定済みであることだけを示す。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DestinationView {
    Webhook { url: String, secret_configured: bool },
    Email { address: String },
    Chat { room: String },
}

impl From<&Destination> for DestinationView {
    fn from(d: &Destination) -> Self {
        match d {
            Destination::Webhook { url, .. } => Self::Webhook {
                url: url.to_string(),
                secret_configured: true,
            },
            Destination::Email { address } => Self::Email {
                address: address.as_str().to_string(),
            },
            Destination::Chat { room } => Self::Chat {
                room: room.as_str().to_string(),
            },
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SubscriptionView {
    pub id: SubscriptionId,
    pub tenant_id: TenantId,
    pub channel_id: ChannelId,
    pub subscriber: UserId,
    pub destination: DestinationView,
    pub filter: SubscriptionFilter,
    pub paused: bool,
    pub paused_at: Option<u64>,
    pub created_at: u64,
    pub updated_at: u64,
}

impl From<&Subscription> for SubscriptionView {
    fn from(s: &Subscription) -> Self {
        Self {
            id: s.id.clone(),
            tenant_id: s.tenant_id.clone(),
            channel_id: s.channel_id.clone(),
            subscriber: s.subscriber.clone(),
            destination: (&s.destination).into(),
            filter: s.filter.clone(),
            paused: s.is_paused(),
            paused_at: s.paused_at,
            created_at: s.created_at,
            updated_at: s.updated_at,
        }
    }
}

/// API キーの記録。ハッシュは出さない。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ApiKeyView {
    pub id: ApiKeyId,
    pub name: String,
    pub display_prefix: String,
    pub scopes: BTreeSet<Scope>,
    pub status: ApiKeyStatus,
    pub created_by: UserId,
    pub created_at: u64,
    pub expires_at: Option<u64>,
    pub revoked_at: Option<u64>,
}

impl ApiKeyView {
    pub fn new(key: &ApiKey, now: u64) -> Self {
        Self {
            id: key.id.clone(),
            name: key.name.clone(),
            display_prefix: key.display_prefix.clone(),
            scopes: key.scopes.clone(),
            status: key.status(now),
            created_by: key.created_by.clone(),
            created_at: key.created_at,
            expires_at: key.expires_at,
            revoked_at: key.revoked_at,
        }
    }
}

/// 発行したばかりのキー。`key` を返すのはこの応答の 1 回だけ。
#[derive(Debug, Serialize)]
pub struct IssuedKeyView<'a> {
    pub api_key: ApiKeyView,
    pub key: &'a str,
}

/// テンプレートの版と、使っている変数。
#[derive(Debug, Serialize)]
pub struct TemplateView<'a> {
    #[serde(flatten)]
    pub template: &'a Template,
    pub variables: Vec<TemplateVariable>,
}

impl<'a> From<&'a Template> for TemplateView<'a> {
    fn from(template: &'a Template) -> Self {
        Self {
            template,
            variables: template.variables(),
        }
    }
}

/// 配信と、楽観的ロックの版の番号。
#[derive(Debug, Serialize)]
pub struct DeliveryView<'a> {
    #[serde(flatten)]
    pub delivery: &'a Delivery,
    pub version: u64,
}

#[cfg(test)]
mod tests {
    use super::*;
    use relay_model::{SigningSecret, WebhookUrl};

    #[test]
    fn webhook_secret_is_not_serialized() {
        let secret = "whsec-super-secret-0123456789abcdefgh";
        let d = Destination::Webhook {
            url: WebhookUrl::new("https://hooks.example.com/x").unwrap(),
            secret: SigningSecret::new(secret).unwrap(),
        };
        let v = serde_json::to_value(DestinationView::from(&d)).unwrap();
        assert_eq!(v["type"], "webhook");
        assert_eq!(v["secret_configured"], true);
        assert!(!v.to_string().contains(secret));
    }
}
