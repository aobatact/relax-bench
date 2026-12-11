//! テナントと API キー。
//!
//! API キーそのものは保存しない。発行したときにハッシュだけを持ち、認証のときはハッシュを比べる。

use std::collections::BTreeSet;
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::error::ModelError;
use crate::id::{ApiKeyId, TenantId, UserId};
use crate::validation::{self, ErrorCode, Invalid, ValidationErrors, Validator};

pub const MAX_TENANT_NAME_CHARS: usize = 100;
pub const MAX_API_KEY_NAME_CHARS: usize = 64;

/// 契約の種類。
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Default,
    Serialize,
    Deserialize,
    strum::Display,
    strum::EnumString,
    strum::EnumIter,
    strum::AsRefStr,
)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub enum Plan {
    #[default]
    Free,
    Standard,
    Enterprise,
}

/// 契約ごとの上限。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanLimits {
    pub max_channels: u32,
    pub max_subscriptions_per_channel: u32,
    pub max_api_keys: u32,
    /// 1 か月の配信数の上限。
    pub monthly_deliveries: u64,
}

impl Plan {
    pub fn limits(self) -> PlanLimits {
        match self {
            Self::Free => PlanLimits {
                max_channels: 5,
                max_subscriptions_per_channel: 10,
                max_api_keys: 2,
                monthly_deliveries: 10_000,
            },
            Self::Standard => PlanLimits {
                max_channels: 100,
                max_subscriptions_per_channel: 200,
                max_api_keys: 20,
                monthly_deliveries: 1_000_000,
            },
            Self::Enterprise => PlanLimits {
                max_channels: 10_000,
                max_subscriptions_per_channel: 5_000,
                max_api_keys: 500,
                monthly_deliveries: 100_000_000,
            },
        }
    }
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, strum::Display, strum::AsRefStr,
)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub enum TenantStatus {
    Active,
    /// 支払いの遅れなどで止めている。API は使えず、配信も止まる。
    Suspended,
}

/// テナント。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tenant {
    pub id: TenantId,
    pub name: String,
    pub plan: Plan,
    pub status: TenantStatus,
    pub created_at: u64,
    pub updated_at: u64,
}

impl Tenant {
    pub fn new(id: TenantId, input: NewTenant, now: u64) -> Self {
        Self {
            id,
            name: input.name,
            plan: input.plan,
            status: TenantStatus::Active,
            created_at: now,
            updated_at: now,
        }
    }

    pub fn is_active(&self) -> bool {
        self.status == TenantStatus::Active
    }

    pub fn limits(&self) -> PlanLimits {
        self.plan.limits()
    }

    pub fn suspend(&mut self, now: u64) -> Result<(), ModelError> {
        self.set_status(TenantStatus::Suspended, now)
    }

    pub fn reactivate(&mut self, now: u64) -> Result<(), ModelError> {
        self.set_status(TenantStatus::Active, now)
    }

    fn set_status(&mut self, to: TenantStatus, now: u64) -> Result<(), ModelError> {
        if self.status == to {
            return Err(ModelError::transition("tenant", self.status, to));
        }
        self.status = to;
        self.updated_at = now;
        Ok(())
    }

    pub fn change_plan(&mut self, plan: Plan, now: u64) {
        if self.plan != plan {
            self.plan = plan;
            self.updated_at = now;
        }
    }
}

/// テナントを作る API の入力。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateTenant {
    pub name: String,
    #[serde(default)]
    pub plan: Option<String>,
}

/// 検証済みのテナント作成の入力。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewTenant {
    pub name: String,
    pub plan: Plan,
}

impl CreateTenant {
    pub fn validate(&self) -> Result<NewTenant, ValidationErrors> {
        let mut v = Validator::new();
        let name = v.check("name", validation::text(&self.name, MAX_TENANT_NAME_CHARS));
        let plan = match &self.plan {
            Some(p) => v.check("plan", validation::parse_enum(p, "plan")),
            None => Some(Plan::default()),
        };
        v.finish()?;
        let (Some(name), Some(plan)) = (name, plan) else {
            unreachable!("errors were recorded")
        };
        Ok(NewTenant { name, plan })
    }
}

/// API キーで許す操作の範囲。
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Serialize,
    Deserialize,
    strum::Display,
    strum::EnumString,
    strum::EnumIter,
    strum::AsRefStr,
)]
pub enum Scope {
    #[serde(rename = "notices:write")]
    #[strum(serialize = "notices:write")]
    NoticesWrite,
    #[serde(rename = "notices:read")]
    #[strum(serialize = "notices:read")]
    NoticesRead,
    #[serde(rename = "channels:read")]
    #[strum(serialize = "channels:read")]
    ChannelsRead,
    #[serde(rename = "channels:write")]
    #[strum(serialize = "channels:write")]
    ChannelsWrite,
    #[serde(rename = "subscriptions:read")]
    #[strum(serialize = "subscriptions:read")]
    SubscriptionsRead,
    #[serde(rename = "subscriptions:write")]
    #[strum(serialize = "subscriptions:write")]
    SubscriptionsWrite,
    #[serde(rename = "templates:write")]
    #[strum(serialize = "templates:write")]
    TemplatesWrite,
    #[serde(rename = "deliveries:read")]
    #[strum(serialize = "deliveries:read")]
    DeliveriesRead,
    #[serde(rename = "audit:read")]
    #[strum(serialize = "audit:read")]
    AuditRead,
    /// テナントのすべての操作。
    #[serde(rename = "admin")]
    #[strum(serialize = "admin")]
    Admin,
}

impl Scope {
    /// このスコープを持っていれば `required` の操作もできるか。
    pub fn covers(self, required: Scope) -> bool {
        if self == required || self == Self::Admin {
            return true;
        }
        // 書き込みは同じ対象の読み取りを含む。
        matches!(
            (self, required),
            (Self::NoticesWrite, Self::NoticesRead)
                | (Self::ChannelsWrite, Self::ChannelsRead)
                | (Self::SubscriptionsWrite, Self::SubscriptionsRead)
        )
    }
}

/// API キーの SHA-256 ハッシュ（64 文字の 16 進小文字）。
#[derive(Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct KeyHash(String);

impl KeyHash {
    pub fn new(hex: impl Into<String>) -> Result<Self, Invalid> {
        let hex = hex.into();
        if hex.len() != 64 || !hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
            return Err(Invalid::new(
                ErrorCode::InvalidFormat,
                "key hash must be 64 lowercase hex characters",
            ));
        }
        Ok(Self(hex))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for KeyHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "KeyHash({}…)", &self.0[..8])
    }
}

impl TryFrom<String> for KeyHash {
    type Error = Invalid;
    fn try_from(s: String) -> Result<Self, Self::Error> {
        Self::new(s)
    }
}

impl From<KeyHash> for String {
    fn from(h: KeyHash) -> String {
        h.0
    }
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, strum::Display, strum::AsRefStr,
)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub enum ApiKeyStatus {
    Active,
    Expired,
    Revoked,
}

/// API キーの記録。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiKey {
    pub id: ApiKeyId,
    pub tenant_id: TenantId,
    pub name: String,
    pub key_hash: KeyHash,
    /// 一覧でキーを見分けるための、キーの先頭の数文字。
    pub display_prefix: String,
    pub scopes: BTreeSet<Scope>,
    pub created_by: UserId,
    pub created_at: u64,
    #[serde(default)]
    pub expires_at: Option<u64>,
    #[serde(default)]
    pub revoked_at: Option<u64>,
    #[serde(default)]
    pub last_used_at: Option<u64>,
}

/// 検証済みの API キー作成の入力。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewApiKey {
    pub name: String,
    pub scopes: BTreeSet<Scope>,
    pub expires_at: Option<u64>,
}

impl ApiKey {
    /// 発行したキーの記録を作る。キーの生成とハッシュの計算は呼び出し側で行う。
    pub fn issue(
        id: ApiKeyId,
        tenant_id: TenantId,
        input: NewApiKey,
        key_hash: KeyHash,
        display_prefix: impl Into<String>,
        created_by: UserId,
        now: u64,
    ) -> Self {
        Self {
            id,
            tenant_id,
            name: input.name,
            key_hash,
            display_prefix: display_prefix.into(),
            scopes: input.scopes,
            created_by,
            created_at: now,
            expires_at: input.expires_at,
            revoked_at: None,
            last_used_at: None,
        }
    }

    pub fn status(&self, now: u64) -> ApiKeyStatus {
        if self.revoked_at.is_some() {
            ApiKeyStatus::Revoked
        } else if self.expires_at.is_some_and(|t| now >= t) {
            ApiKeyStatus::Expired
        } else {
            ApiKeyStatus::Active
        }
    }

    pub fn is_usable(&self, now: u64) -> bool {
        self.status(now) == ApiKeyStatus::Active
    }

    /// `required` の操作を許すスコープを持っているか。
    pub fn allows(&self, required: Scope) -> bool {
        self.scopes.iter().any(|s| s.covers(required))
    }

    /// 失効させる。失効済みならエラー。
    pub fn revoke(&mut self, now: u64) -> Result<(), ModelError> {
        if self.revoked_at.is_some() {
            return Err(ModelError::transition(
                "api key",
                ApiKeyStatus::Revoked,
                ApiKeyStatus::Revoked,
            ));
        }
        self.revoked_at = Some(now);
        Ok(())
    }

    /// 使われた時刻を記録する。
    pub fn touch(&mut self, now: u64) {
        self.last_used_at = Some(self.last_used_at.map_or(now, |t| t.max(now)));
    }
}

/// API キーを作る API の入力。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateApiKey {
    pub name: String,
    pub scopes: Vec<String>,
    #[serde(default)]
    pub expires_at: Option<u64>,
}

impl CreateApiKey {
    /// 有効期限は `now` より後でなければならない。
    pub fn validate(&self, now: u64) -> Result<NewApiKey, ValidationErrors> {
        let mut v = Validator::new();
        let name = v.check("name", validation::text(&self.name, MAX_API_KEY_NAME_CHARS));
        let mut scopes = BTreeSet::new();
        if self.scopes.is_empty() {
            v.push(
                "scopes",
                Invalid::new(ErrorCode::Required, "at least one scope is required"),
            );
        }
        for (i, raw) in self.scopes.iter().enumerate() {
            let field = format!("scopes[{i}]");
            if let Some(scope) = v.check(&field, validation::parse_enum::<Scope>(raw, "scope"))
                && !scopes.insert(scope)
            {
                v.push(
                    &field,
                    Invalid::new(ErrorCode::Duplicate, format!("{scope} is listed twice")),
                );
            }
        }
        if let Some(t) = self.expires_at
            && t <= now
        {
            v.push(
                "expires_at",
                Invalid::new(ErrorCode::OutOfRange, "must be in the future"),
            );
        }
        v.finish()?;
        Ok(NewApiKey {
            name: name.unwrap_or_default(),
            scopes,
            expires_at: self.expires_at,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use strum::IntoEnumIterator;

    fn hash() -> KeyHash {
        KeyHash::new("ab".repeat(32)).unwrap()
    }

    fn key(scopes: &[Scope], expires_at: Option<u64>) -> ApiKey {
        ApiKey::issue(
            ApiKeyId::new("k_1").unwrap(),
            TenantId::new("t_1").unwrap(),
            NewApiKey {
                name: "ci".into(),
                scopes: scopes.iter().copied().collect(),
                expires_at,
            },
            hash(),
            "rk_abcd",
            UserId::new("u_admin").unwrap(),
            1_000,
        )
    }

    #[test]
    fn plan_limits_grow_with_plan() {
        let free = Plan::Free.limits();
        let ent = Plan::Enterprise.limits();
        assert!(free.max_channels < ent.max_channels);
        assert!(free.monthly_deliveries < Plan::Standard.limits().monthly_deliveries);
    }

    #[test]
    fn tenant_suspend_and_reactivate() {
        let mut t = Tenant::new(
            TenantId::new("t_1").unwrap(),
            NewTenant {
                name: "Example".into(),
                plan: Plan::Free,
            },
            10,
        );
        assert!(t.is_active());
        t.suspend(20).unwrap();
        assert!(!t.is_active());
        assert_eq!(t.updated_at, 20);
        assert!(matches!(
            t.suspend(30),
            Err(ModelError::InvalidTransition { .. })
        ));
        t.reactivate(40).unwrap();
        t.change_plan(Plan::Standard, 50);
        assert_eq!((t.limits(), t.updated_at), (Plan::Standard.limits(), 50));
    }

    #[test]
    fn create_tenant_validates() {
        let ok = CreateTenant {
            name: " Example ".into(),
            plan: None,
        }
        .validate()
        .unwrap();
        assert_eq!(ok.name, "Example");
        assert_eq!(ok.plan, Plan::Free);

        let errs = CreateTenant {
            name: "".into(),
            plan: Some("gold".into()),
        }
        .validate()
        .unwrap_err();
        assert!(errs.has("name", ErrorCode::Empty));
        assert!(errs.has("plan", ErrorCode::UnknownValue));
    }

    #[test]
    fn scope_strings_roundtrip() {
        for s in Scope::iter() {
            assert_eq!(s.as_ref().parse::<Scope>().unwrap(), s);
            let json = serde_json::to_string(&s).unwrap();
            assert_eq!(json, format!("\"{s}\""));
        }
        assert_eq!(Scope::NoticesWrite.to_string(), "notices:write");
    }

    #[test]
    fn scope_coverage() {
        assert!(Scope::Admin.covers(Scope::AuditRead));
        assert!(Scope::ChannelsWrite.covers(Scope::ChannelsRead));
        assert!(!Scope::ChannelsRead.covers(Scope::ChannelsWrite));
        assert!(!Scope::NoticesWrite.covers(Scope::ChannelsRead));
    }

    #[test]
    fn key_hash_validation_and_debug() {
        assert!(KeyHash::new("AB".repeat(32)).is_err());
        assert!(KeyHash::new("ab").is_err());
        assert_eq!(format!("{:?}", hash()), "KeyHash(abababab…)");
        assert!(serde_json::from_str::<KeyHash>("\"zz\"").is_err());
    }

    #[test]
    fn api_key_status() {
        let k = key(&[Scope::NoticesWrite], Some(5_000));
        assert_eq!(k.status(4_999), ApiKeyStatus::Active);
        assert_eq!(k.status(5_000), ApiKeyStatus::Expired);
        let mut k = key(&[Scope::NoticesWrite], None);
        assert!(k.is_usable(u64::MAX));
        k.revoke(2_000).unwrap();
        assert_eq!(k.status(2_000), ApiKeyStatus::Revoked);
        assert!(k.revoke(3_000).is_err());
    }

    #[test]
    fn api_key_allows_by_scope() {
        let k = key(&[Scope::SubscriptionsWrite], None);
        assert!(k.allows(Scope::SubscriptionsRead));
        assert!(!k.allows(Scope::NoticesWrite));
        assert!(key(&[Scope::Admin], None).allows(Scope::TemplatesWrite));
    }

    #[test]
    fn api_key_touch_keeps_latest() {
        let mut k = key(&[], None);
        k.touch(10);
        k.touch(5);
        assert_eq!(k.last_used_at, Some(10));
    }

    #[test]
    fn api_key_does_not_store_plain_key() {
        let v = serde_json::to_value(key(&[Scope::Admin], None)).unwrap();
        assert_eq!(v["key_hash"], "ab".repeat(32));
        assert_eq!(v["scopes"], serde_json::json!(["admin"]));
        let back: ApiKey = serde_json::from_value(v).unwrap();
        assert_eq!(back, key(&[Scope::Admin], None));
    }

    #[test]
    fn create_api_key_validates() {
        let input: CreateApiKey = serde_json::from_value(serde_json::json!({
            "name": "deploy",
            "scopes": ["notices:write", "channels:read"],
            "expires_at": 2000
        }))
        .unwrap();
        let ok = input.validate(1000).unwrap();
        assert_eq!(ok.scopes.len(), 2);

        let bad = CreateApiKey {
            name: "x".repeat(MAX_API_KEY_NAME_CHARS + 1),
            scopes: vec!["admin".into(), "root".into(), "admin".into()],
            expires_at: Some(1000),
        };
        let errs = bad.validate(1000).unwrap_err();
        assert!(errs.has("name", ErrorCode::TooLong));
        assert!(errs.has("scopes[1]", ErrorCode::UnknownValue));
        assert!(errs.has("scopes[2]", ErrorCode::Duplicate));
        assert!(errs.has("expires_at", ErrorCode::OutOfRange));
    }

    #[test]
    fn create_api_key_requires_scope() {
        let errs = CreateApiKey {
            name: "x".into(),
            scopes: vec![],
            expires_at: None,
        }
        .validate(0)
        .unwrap_err();
        assert!(errs.has("scopes", ErrorCode::Required));
    }
}
