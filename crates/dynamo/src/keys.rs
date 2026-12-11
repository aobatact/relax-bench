//! テーブルのキーの設計。キーの文字列はすべてここで組み立てる。
//!
//! 1 つのテーブルに全モデルを入れる。主キーは `pk` / `sk`、GSI は 2 つ。
//!
//! | モデル | pk | sk | gsi1 (pk / sk) | gsi2 (pk / sk) |
//! |---|---|---|---|---|
//! | テナント | `TENANT#<t>` | `TENANT` | | |
//! | API キー | `TENANT#<t>` | `APIKEY#<k>` | `KEYHASH#<hash>` / `APIKEY` | |
//! | チャンネル | `TENANT#<t>` | `CHANNEL#<c>` | | |
//! | チャンネル名の予約 | `TENANT#<t>` | `CHANNELNAME#<name>` | | |
//! | 購読 | `TENANT#<t>#CHANNEL#<c>` | `SUB#<s>` | `SUBSCRIBER#<t>#<u>` / `SUB#<s>` | |
//! | テンプレートの版 | `TENANT#<t>` | `TEMPLATE#<tp>#V#<版>` | | |
//! | 配信 | `DELIVERY#<d>` | `DELIVERY` | | `DUE#<状態>` / `<次の時刻>#<d>` |
//! | 監査イベント | `AUDIT#<t>` | `<時刻>#<a>` | `AUDITTARGET#<t>#<種類>#<id>` / `<時刻>#<a>` | |
//! | 冪等性のキー | `IDEMPOTENCY#<t>#<キー>` | `IDEMPOTENCY` | | |
//! | ロック | `LOCK#<名前>` | `LOCK` | | |
//!
//! 時刻と版の番号は桁をそろえて 0 で埋め、文字列の順と数の順を一致させる。
//! 配信の gsi2 は、送る必要のある状態のときだけ書く疎なインデックス。

use std::collections::HashMap;

use aws_sdk_dynamodb::types::AttributeValue;
use relay_model::{
    ApiKeyId, AuditEventId, AuditTarget, ChannelId, ChannelName, DeliveryId, DeliveryStatus,
    KeyHash, SubscriptionId, TemplateId, TenantId, UserId,
};

pub const PK: &str = "pk";
pub const SK: &str = "sk";

/// GSI の名前と、キーの属性の名前。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Index {
    pub name: &'static str,
    pub pk_attr: &'static str,
    pub sk_attr: &'static str,
}

impl Index {
    pub const GSI1: Self = Self {
        name: "gsi1",
        pk_attr: "gsi1pk",
        sk_attr: "gsi1sk",
    };
    pub const GSI2: Self = Self {
        name: "gsi2",
        pk_attr: "gsi2pk",
        sk_attr: "gsi2sk",
    };
}

/// 主キー。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Key {
    pub pk: String,
    pub sk: String,
}

impl Key {
    pub fn new(pk: impl Into<String>, sk: impl Into<String>) -> Self {
        Self {
            pk: pk.into(),
            sk: sk.into(),
        }
    }

    pub fn to_item(&self) -> HashMap<String, AttributeValue> {
        HashMap::from([
            (PK.to_string(), AttributeValue::S(self.pk.clone())),
            (SK.to_string(), AttributeValue::S(self.sk.clone())),
        ])
    }

    pub fn tenant(t: &TenantId) -> Self {
        Self::new(tenant_partition(t), "TENANT")
    }

    pub fn api_key(t: &TenantId, k: &ApiKeyId) -> Self {
        Self::new(tenant_partition(t), format!("{API_KEY_PREFIX}{k}"))
    }

    pub fn channel(t: &TenantId, c: &ChannelId) -> Self {
        Self::new(tenant_partition(t), format!("{CHANNEL_PREFIX}{c}"))
    }

    /// チャンネル名の予約。同じテナントで名前が重ならないようにするためのアイテム。
    pub fn channel_name(t: &TenantId, name: &ChannelName) -> Self {
        Self::new(tenant_partition(t), format!("CHANNELNAME#{name}"))
    }

    pub fn subscription(t: &TenantId, c: &ChannelId, s: &SubscriptionId) -> Self {
        Self::new(channel_partition(t, c), format!("{SUBSCRIPTION_PREFIX}{s}"))
    }

    pub fn template_version(t: &TenantId, tp: &TemplateId, version: u32) -> Self {
        Self::new(
            tenant_partition(t),
            format!("{}{version:010}", template_prefix(tp)),
        )
    }

    pub fn delivery(d: &DeliveryId) -> Self {
        Self::new(format!("DELIVERY#{d}"), "DELIVERY")
    }

    pub fn audit_event(t: &TenantId, at: u64, a: &AuditEventId) -> Self {
        Self::new(audit_partition(t), time_sort(at, a.as_str()))
    }

    pub fn idempotency(t: &TenantId, key: &str) -> Self {
        Self::new(format!("IDEMPOTENCY#{t}#{key}"), "IDEMPOTENCY")
    }

    pub fn lock(name: &str) -> Self {
        Self::new(format!("LOCK#{name}"), "LOCK")
    }
}

pub const API_KEY_PREFIX: &str = "APIKEY#";
pub const CHANNEL_PREFIX: &str = "CHANNEL#";
pub const SUBSCRIPTION_PREFIX: &str = "SUB#";

/// `<時刻>#<id>` の形のソートキー。時刻（ミリ秒）は文字列の順で並ぶように 0 で埋める。
pub fn time_sort(at: u64, id: &str) -> String {
    format!("{at:020}#{id}")
}

pub fn tenant_partition(t: &TenantId) -> String {
    format!("TENANT#{t}")
}

pub fn channel_partition(t: &TenantId, c: &ChannelId) -> String {
    format!("TENANT#{t}#CHANNEL#{c}")
}

/// テンプレートの全版に共通するソートキーの接頭辞。
pub fn template_prefix(tp: &TemplateId) -> String {
    format!("TEMPLATE#{tp}#V#")
}

pub fn audit_partition(t: &TenantId) -> String {
    format!("AUDIT#{t}")
}

/// gsi1: キーのハッシュから API キーを引く。
pub fn key_hash_partition(hash: &KeyHash) -> String {
    format!("KEYHASH#{}", hash.as_str())
}

/// gsi1: 購読者ごとの購読。
pub fn subscriber_partition(t: &TenantId, u: &UserId) -> String {
    format!("SUBSCRIBER#{t}#{u}")
}

/// gsi2: 送る時刻を待っている配信。状態ごとに分ける。
pub fn due_partition(status: DeliveryStatus) -> String {
    format!("DUE#{status}")
}

/// gsi1: 対象ごとの監査イベント。
pub fn audit_target_partition(t: &TenantId, target: &AuditTarget) -> String {
    format!("AUDITTARGET#{t}#{}#{}", target.kind(), target.id())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tenant_scoped_keys_share_partition() {
        let t = TenantId::new("t_acme").unwrap();
        let c = ChannelId::new("c_ops").unwrap();
        assert_eq!(Key::tenant(&t), Key::new("TENANT#t_acme", "TENANT"));
        assert_eq!(Key::channel(&t, &c).pk, Key::tenant(&t).pk);
        assert_eq!(Key::channel(&t, &c).sk, "CHANNEL#c_ops");
        let name = ChannelName::new("ops").unwrap();
        assert_eq!(Key::channel_name(&t, &name).sk, "CHANNELNAME#ops");
        // 名前の予約はチャンネルの一覧（`CHANNEL#` で始まるもの）に混ざらない。
        assert!(!Key::channel_name(&t, &name).sk.starts_with(CHANNEL_PREFIX));
    }

    #[test]
    fn template_versions_sort_numerically() {
        let tp = TemplateId::new("tp_welcome").unwrap();
        let t = TenantId::new("t_acme").unwrap();
        let (v9, v10) = (
            Key::template_version(&t, &tp, 9),
            Key::template_version(&t, &tp, 10),
        );
        assert_eq!(v9.sk, "TEMPLATE#tp_welcome#V#0000000009");
        assert!(v9.sk < v10.sk);
        assert!(v10.sk.starts_with(&template_prefix(&tp)));
    }
}
