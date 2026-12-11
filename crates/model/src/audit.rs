//! 監査イベント。だれが、いつ、どの対象に、何をしたかを残す。

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::error::ModelError;
use crate::id::{
    ApiKeyId, AuditEventId, ChannelId, DeliveryId, SubscriptionId, TemplateId, TenantId, UserId,
};

/// 操作した主体。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Actor {
    User {
        id: UserId,
    },
    ApiKey {
        id: ApiKeyId,
    },
    /// サービス自身（ワーカーや定期実行など）。
    System {
        component: String,
    },
}

impl Actor {
    pub fn system(component: impl Into<String>) -> Self {
        Self::System {
            component: component.into(),
        }
    }

    /// ログや画面に出す短い表記。
    pub fn label(&self) -> String {
        match self {
            Self::User { id } => id.to_string(),
            Self::ApiKey { id } => id.to_string(),
            Self::System { component } => format!("system:{component}"),
        }
    }
}

impl From<UserId> for Actor {
    fn from(id: UserId) -> Self {
        Self::User { id }
    }
}

impl From<ApiKeyId> for Actor {
    fn from(id: ApiKeyId) -> Self {
        Self::ApiKey { id }
    }
}

/// 操作の対象。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "id", rename_all = "snake_case")]
pub enum AuditTarget {
    Tenant(TenantId),
    ApiKey(ApiKeyId),
    Channel(ChannelId),
    Subscription(SubscriptionId),
    Template(TemplateId),
    Delivery(DeliveryId),
}

impl AuditTarget {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Tenant(_) => "tenant",
            Self::ApiKey(_) => "api_key",
            Self::Channel(_) => "channel",
            Self::Subscription(_) => "subscription",
            Self::Template(_) => "template",
            Self::Delivery(_) => "delivery",
        }
    }

    pub fn id(&self) -> &str {
        match self {
            Self::Tenant(id) => id.as_str(),
            Self::ApiKey(id) => id.as_str(),
            Self::Channel(id) => id.as_str(),
            Self::Subscription(id) => id.as_str(),
            Self::Template(id) => id.as_str(),
            Self::Delivery(id) => id.as_str(),
        }
    }
}

/// 操作の種類。文字列は `<対象>.<動詞>` の形。
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Hash,
    Serialize,
    Deserialize,
    strum::Display,
    strum::EnumString,
    strum::EnumIter,
    strum::AsRefStr,
    strum::IntoStaticStr,
)]
pub enum AuditAction {
    #[serde(rename = "tenant.created")]
    #[strum(serialize = "tenant.created")]
    TenantCreated,
    #[serde(rename = "tenant.updated")]
    #[strum(serialize = "tenant.updated")]
    TenantUpdated,
    #[serde(rename = "tenant.suspended")]
    #[strum(serialize = "tenant.suspended")]
    TenantSuspended,
    #[serde(rename = "api_key.created")]
    #[strum(serialize = "api_key.created")]
    ApiKeyCreated,
    #[serde(rename = "api_key.revoked")]
    #[strum(serialize = "api_key.revoked")]
    ApiKeyRevoked,
    #[serde(rename = "channel.created")]
    #[strum(serialize = "channel.created")]
    ChannelCreated,
    #[serde(rename = "channel.updated")]
    #[strum(serialize = "channel.updated")]
    ChannelUpdated,
    #[serde(rename = "channel.archived")]
    #[strum(serialize = "channel.archived")]
    ChannelArchived,
    #[serde(rename = "channel.unarchived")]
    #[strum(serialize = "channel.unarchived")]
    ChannelUnarchived,
    #[serde(rename = "subscription.created")]
    #[strum(serialize = "subscription.created")]
    SubscriptionCreated,
    #[serde(rename = "subscription.updated")]
    #[strum(serialize = "subscription.updated")]
    SubscriptionUpdated,
    #[serde(rename = "subscription.paused")]
    #[strum(serialize = "subscription.paused")]
    SubscriptionPaused,
    #[serde(rename = "subscription.resumed")]
    #[strum(serialize = "subscription.resumed")]
    SubscriptionResumed,
    #[serde(rename = "subscription.deleted")]
    #[strum(serialize = "subscription.deleted")]
    SubscriptionDeleted,
    #[serde(rename = "template.created")]
    #[strum(serialize = "template.created")]
    TemplateCreated,
    #[serde(rename = "template.revised")]
    #[strum(serialize = "template.revised")]
    TemplateRevised,
    #[serde(rename = "delivery.redriven")]
    #[strum(serialize = "delivery.redriven")]
    DeliveryRedriven,
    #[serde(rename = "delivery.dead_lettered")]
    #[strum(serialize = "delivery.dead_lettered")]
    DeliveryDeadLettered,
}

impl AuditAction {
    /// この操作の対象の種類（[`AuditTarget::kind`] と同じ文字列）。
    pub fn target_kind(self) -> &'static str {
        let name: &'static str = self.into();
        name.split_once('.').map_or("", |(k, _)| k)
    }
}

/// 監査イベント。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditEvent {
    pub id: AuditEventId,
    pub tenant_id: TenantId,
    pub actor: Actor,
    pub action: AuditAction,
    pub target: AuditTarget,
    pub at: u64,
    /// 変わったフィールドの差分（[`json_diff`] の形）。作成なら作った値、削除なら `null`。
    #[serde(default)]
    pub diff: Value,
    /// 操作を起こした API の要求 ID。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
}

impl AuditEvent {
    /// 操作と対象の種類が合わなければエラー。
    pub fn new(
        id: AuditEventId,
        tenant_id: TenantId,
        actor: Actor,
        action: AuditAction,
        target: AuditTarget,
        at: u64,
    ) -> Result<Self, ModelError> {
        if action.target_kind() != target.kind() {
            return Err(ModelError::not_allowed(
                "audit event",
                format!("{action} cannot target a {}", target.kind()),
            ));
        }
        Ok(Self {
            id,
            tenant_id,
            actor,
            action,
            target,
            at,
            diff: Value::Null,
            request_id: None,
        })
    }

    /// 作った値をそのまま差分として持たせる。
    pub fn with_created<T: Serialize>(mut self, created: &T) -> Self {
        self.diff = to_value(created);
        self
    }

    /// 変更前後の値から差分を作って持たせる。
    pub fn with_changes<T: Serialize>(mut self, before: &T, after: &T) -> Self {
        self.diff = json_diff(&to_value(before), &to_value(after));
        self
    }

    pub fn with_request_id(mut self, request_id: impl Into<String>) -> Self {
        self.request_id = Some(request_id.into());
        self
    }

    /// 差分に記録されたフィールドの名前（入れ子は `a.b`）。
    pub fn changed_fields(&self) -> Vec<String> {
        fn walk(prefix: &str, v: &Value, out: &mut Vec<String>) {
            let Value::Object(map) = v else { return };
            for (k, v) in map {
                let path = if prefix.is_empty() {
                    k.clone()
                } else {
                    format!("{prefix}.{k}")
                };
                let is_leaf = v.get("before").is_some() || v.get("after").is_some();
                if is_leaf {
                    out.push(path);
                } else {
                    walk(&path, v, out);
                }
            }
        }
        let mut out = Vec::new();
        if self.action.as_ref().ends_with(".updated") || self.action.as_ref().ends_with(".revised")
        {
            walk("", &self.diff, &mut out);
        }
        out
    }
}

fn to_value<T: Serialize>(v: &T) -> Value {
    serde_json::to_value(v).expect("audited models serialize to JSON")
}

/// 2 つの JSON の差分。
///
/// オブジェクトどうしはキーごとに比べて入れ子にし、変わった値は `{"before": .., "after": ..}`
/// にする。なくなったキーは `after` を、増えたキーは `before` を持たない。同じなら `{}`。
pub fn json_diff(before: &Value, after: &Value) -> Value {
    match (before, after) {
        (Value::Object(b), Value::Object(a)) => {
            let mut out = Map::new();
            for (k, bv) in b {
                match a.get(k) {
                    Some(av) if av == bv => {}
                    Some(av) if av.is_object() && bv.is_object() => {
                        out.insert(k.clone(), json_diff(bv, av));
                    }
                    Some(av) => {
                        out.insert(k.clone(), change(Some(bv), Some(av)));
                    }
                    None => {
                        out.insert(k.clone(), change(Some(bv), None));
                    }
                }
            }
            for (k, av) in a {
                if !b.contains_key(k) {
                    out.insert(k.clone(), change(None, Some(av)));
                }
            }
            Value::Object(out)
        }
        _ if before == after => Value::Object(Map::new()),
        _ => change(Some(before), Some(after)),
    }
}

fn change(before: Option<&Value>, after: Option<&Value>) -> Value {
    let mut m = Map::new();
    if let Some(b) = before {
        m.insert("before".into(), b.clone());
    }
    if let Some(a) = after {
        m.insert("after".into(), a.clone());
    }
    Value::Object(m)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use strum::IntoEnumIterator;

    fn event(action: AuditAction, target: AuditTarget) -> Result<AuditEvent, ModelError> {
        AuditEvent::new(
            AuditEventId::new("a_1").unwrap(),
            TenantId::new("t_1").unwrap(),
            UserId::new("u_alice").unwrap().into(),
            action,
            target,
            1_000,
        )
    }

    fn channel() -> AuditTarget {
        AuditTarget::Channel(ChannelId::new("c_ops").unwrap())
    }

    #[test]
    fn every_action_has_a_target_kind() {
        let kinds = [
            "tenant",
            "api_key",
            "channel",
            "subscription",
            "template",
            "delivery",
        ];
        for a in AuditAction::iter() {
            assert!(kinds.contains(&a.target_kind()), "{a}");
            assert_eq!(a.as_ref().parse::<AuditAction>().unwrap(), a);
        }
    }

    #[test]
    fn rejects_mismatched_target() {
        assert!(event(AuditAction::ChannelCreated, channel()).is_ok());
        let err = event(AuditAction::TemplateRevised, channel()).unwrap_err();
        assert_eq!(
            err.to_string(),
            "audit event: template.revised cannot target a channel"
        );
    }

    #[test]
    fn actor_labels_and_json() {
        let k: Actor = ApiKeyId::new("k_ci").unwrap().into();
        assert_eq!(k.label(), "k_ci");
        assert_eq!(Actor::system("worker").label(), "system:worker");
        assert_eq!(
            serde_json::to_value(&k).unwrap(),
            json!({ "type": "api_key", "id": "k_ci" })
        );
    }

    #[test]
    fn target_json_shape() {
        let t = channel();
        let v = serde_json::to_value(&t).unwrap();
        assert_eq!(v, json!({ "type": "channel", "id": "c_ops" }));
        assert_eq!((t.kind(), t.id()), ("channel", "c_ops"));
        assert!(
            serde_json::from_value::<AuditTarget>(json!({ "type": "channel", "id": "s_1" }))
                .is_err()
        );
    }

    #[test]
    fn diff_nested_objects() {
        let before = json!({ "name": "a", "settings": { "days": 30, "sig": true }, "gone": 1 });
        let after = json!({ "name": "b", "settings": { "days": 7, "sig": true }, "new": [1] });
        assert_eq!(
            json_diff(&before, &after),
            json!({
                "name": { "before": "a", "after": "b" },
                "settings": { "days": { "before": 30, "after": 7 } },
                "gone": { "before": 1 },
                "new": { "after": [1] },
            })
        );
    }

    #[test]
    fn diff_of_equal_values_is_empty() {
        assert_eq!(json_diff(&json!({ "a": 1 }), &json!({ "a": 1 })), json!({}));
        assert_eq!(json_diff(&json!(1), &json!(1)), json!({}));
        assert_eq!(
            json_diff(&json!(1), &json!("1")),
            json!({ "before": 1, "after": "1" })
        );
    }

    #[derive(Serialize)]
    struct Settings {
        name: String,
        limit: u32,
    }

    #[test]
    fn with_changes_records_fields() {
        let before = Settings {
            name: "ops".into(),
            limit: 10,
        };
        let after = Settings {
            name: "ops".into(),
            limit: 20,
        };
        let e = event(AuditAction::ChannelUpdated, channel())
            .unwrap()
            .with_changes(&before, &after)
            .with_request_id("req-1");
        assert_eq!(e.diff, json!({ "limit": { "before": 10, "after": 20 } }));
        assert_eq!(e.changed_fields(), ["limit"]);
        assert_eq!(e.request_id.as_deref(), Some("req-1"));
    }

    #[test]
    fn created_event_keeps_value() {
        let e = event(AuditAction::ChannelCreated, channel())
            .unwrap()
            .with_created(&Settings {
                name: "ops".into(),
                limit: 1,
            });
        assert_eq!(e.diff["name"], "ops");
        assert!(e.changed_fields().is_empty());
    }

    #[test]
    fn event_json_roundtrip() {
        let e = event(AuditAction::ChannelArchived, channel()).unwrap();
        let v = serde_json::to_value(&e).unwrap();
        assert_eq!(v["action"], "channel.archived");
        assert_eq!(v["actor"]["type"], "user");
        assert!(v.get("request_id").is_none());
        assert_eq!(serde_json::from_value::<AuditEvent>(v).unwrap(), e);
    }
}
