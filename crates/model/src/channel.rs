//! チャンネル。通知はチャンネルに送られ、購読はチャンネルに対して作る。

use std::fmt;

use relay_domain::NoticeKind;
use serde::{Deserialize, Serialize};

use crate::error::ModelError;
use crate::id::{ChannelId, TenantId, UserId};
use crate::validation::{self, ErrorCode, Invalid, Patch, ValidationErrors, Validator};

pub const MAX_CHANNEL_NAME_CHARS: usize = 64;
pub const MAX_DESCRIPTION_CHARS: usize = 500;

/// チャンネル名。英小文字・数字・`-`・`_`・`.` の 1〜64 文字で、英小文字か数字で始まり、
/// `-` や `.` で終わらない。
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ChannelName(String);

impl ChannelName {
    pub fn new(raw: impl Into<String>) -> Result<Self, Invalid> {
        let raw = raw.into();
        let name = raw.trim();
        if name.is_empty() {
            return Err(Invalid::new(
                ErrorCode::Empty,
                "channel name must not be empty",
            ));
        }
        if name.len() > MAX_CHANNEL_NAME_CHARS {
            return Err(Invalid::new(
                ErrorCode::TooLong,
                format!("channel name must be at most {MAX_CHANNEL_NAME_CHARS} characters"),
            ));
        }
        let allowed = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b"-_.".contains(&b);
        if let Some(bad) = name.chars().find(|c| !c.is_ascii() || !allowed(*c as u8)) {
            return Err(Invalid::new(
                ErrorCode::InvalidFormat,
                format!("channel name must not contain {bad:?}"),
            ));
        }
        let first = name.as_bytes()[0];
        if !(first.is_ascii_lowercase() || first.is_ascii_digit()) {
            return Err(Invalid::new(
                ErrorCode::InvalidFormat,
                "channel name must start with a letter or digit",
            ));
        }
        if name.ends_with(['-', '.']) {
            return Err(Invalid::new(
                ErrorCode::InvalidFormat,
                "channel name must not end with '-' or '.'",
            ));
        }
        if name.contains("..") {
            return Err(Invalid::new(
                ErrorCode::InvalidFormat,
                "channel name must not contain '..'",
            ));
        }
        Ok(Self(name.to_string()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ChannelName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl TryFrom<String> for ChannelName {
    type Error = Invalid;
    fn try_from(s: String) -> Result<Self, Self::Error> {
        Self::new(s)
    }
}

impl From<ChannelName> for String {
    fn from(n: ChannelName) -> String {
        n.0
    }
}

/// チャンネルの種類。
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
pub enum ChannelKind {
    /// テナントのだれでも購読できる。
    #[default]
    Public,
    /// 招かれた人だけが購読できる。
    Private,
    /// サービスが作って管理する。API からは名前の変更やアーカイブができない。
    System,
}

impl ChannelKind {
    /// API から作れる種類か。
    pub fn is_user_creatable(self) -> bool {
        !matches!(self, Self::System)
    }
}

/// チャンネルごとの設定。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ChannelSettings {
    /// 通知を残す日数。
    pub retention_days: u32,
    /// 受け付ける通知の種類。空ならすべて。
    pub allowed_kinds: Vec<NoticeKind>,
    /// チャンネルあたりの購読数の上限。
    pub max_subscriptions: u32,
    /// Webhook の配信に署名を必須にするか。
    pub require_signature: bool,
}

impl ChannelSettings {
    pub const MAX_RETENTION_DAYS: u32 = 365;
    pub const MAX_SUBSCRIPTIONS: u32 = 5_000;

    /// この種類の通知を受け付けるか。
    pub fn accepts(&self, kind: NoticeKind) -> bool {
        self.allowed_kinds.is_empty() || self.allowed_kinds.contains(&kind)
    }

    /// 通知を消してよい時刻（これより前に送られた通知は消せる）。
    pub fn retention_cutoff(&self, now: u64) -> u64 {
        now.saturating_sub(u64::from(self.retention_days) * 24 * 60 * 60 * 1000)
    }
}

impl Default for ChannelSettings {
    fn default() -> Self {
        Self {
            retention_days: 30,
            allowed_kinds: Vec::new(),
            max_subscriptions: 100,
            require_signature: true,
        }
    }
}

/// チャンネル設定の入力。指定したフィールドだけを変える。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ChannelSettingsInput {
    pub retention_days: Option<u32>,
    pub allowed_kinds: Option<Vec<String>>,
    pub max_subscriptions: Option<u32>,
    pub require_signature: Option<bool>,
}

impl ChannelSettingsInput {
    fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// `base` に入力を当てはめた設定。エラーは `v` に記録する。
    fn apply(&self, base: &ChannelSettings, v: &mut Validator) -> ChannelSettings {
        let mut out = base.clone();
        if let Some(days) = self.retention_days
            && let Some(days) = v.check(
                "retention_days",
                validation::in_range(days, 1, ChannelSettings::MAX_RETENTION_DAYS),
            )
        {
            out.retention_days = days;
        }
        if let Some(n) = self.max_subscriptions
            && let Some(n) = v.check(
                "max_subscriptions",
                validation::in_range(n, 1, ChannelSettings::MAX_SUBSCRIPTIONS),
            )
        {
            out.max_subscriptions = n;
        }
        if let Some(kinds) = &self.allowed_kinds {
            out.allowed_kinds = parse_kinds(kinds, "allowed_kinds", v);
        }
        if let Some(b) = self.require_signature {
            out.require_signature = b;
        }
        out
    }
}

/// 通知の種類の一覧を読む。重複はエラー。
pub(crate) fn parse_kinds(raw: &[String], field: &str, v: &mut Validator) -> Vec<NoticeKind> {
    let mut out = Vec::with_capacity(raw.len());
    for (i, k) in raw.iter().enumerate() {
        let path = format!("{field}[{i}]");
        if let Some(kind) = v.check(&path, NoticeKind::parse(k.trim())) {
            if out.contains(&kind) {
                v.push(
                    &path,
                    Invalid::new(ErrorCode::Duplicate, format!("{kind} is listed twice")),
                );
            } else {
                out.push(kind);
            }
        }
    }
    out
}

/// チャンネル。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Channel {
    pub id: ChannelId,
    pub tenant_id: TenantId,
    pub name: ChannelName,
    #[serde(default)]
    pub description: Option<String>,
    pub kind: ChannelKind,
    pub created_by: UserId,
    pub created_at: u64,
    pub updated_at: u64,
    #[serde(default)]
    pub archived_at: Option<u64>,
    #[serde(default)]
    pub settings: ChannelSettings,
}

impl Channel {
    pub fn new(
        id: ChannelId,
        tenant_id: TenantId,
        input: NewChannel,
        created_by: UserId,
        now: u64,
    ) -> Self {
        Self {
            id,
            tenant_id,
            name: input.name,
            description: input.description,
            kind: input.kind,
            created_by,
            created_at: now,
            updated_at: now,
            archived_at: None,
            settings: input.settings,
        }
    }

    pub fn is_archived(&self) -> bool {
        self.archived_at.is_some()
    }

    /// 通知を受け付けられるか。アーカイブ済みや、許していない種類なら受け付けない。
    pub fn accepts(&self, kind: NoticeKind) -> bool {
        !self.is_archived() && self.settings.accepts(kind)
    }

    fn ensure_user_managed(&self, what: &str) -> Result<(), ModelError> {
        if self.kind == ChannelKind::System {
            return Err(ModelError::not_allowed(
                "channel",
                format!("system channels cannot be {what}"),
            ));
        }
        Ok(())
    }

    pub fn archive(&mut self, now: u64) -> Result<(), ModelError> {
        self.ensure_user_managed("archived")?;
        if self.is_archived() {
            return Err(ModelError::transition("channel", "archived", "archived"));
        }
        self.archived_at = Some(now);
        self.updated_at = now;
        Ok(())
    }

    pub fn unarchive(&mut self, now: u64) -> Result<(), ModelError> {
        if !self.is_archived() {
            return Err(ModelError::transition("channel", "active", "active"));
        }
        self.archived_at = None;
        self.updated_at = now;
        Ok(())
    }

    /// 変更を当てはめる。何か変わったら `true`。アーカイブ済みのチャンネルは変えられない。
    pub fn apply(&mut self, changes: ChannelChanges, now: u64) -> Result<bool, ModelError> {
        if self.is_archived() {
            return Err(ModelError::not_allowed(
                "channel",
                "archived channels cannot be updated",
            ));
        }
        if changes.name.as_ref().is_some_and(|n| *n != self.name) {
            self.ensure_user_managed("renamed")?;
        }
        let before = self.clone();
        if let Some(name) = changes.name {
            self.name = name;
        }
        self.description = changes.description.apply_to(self.description.take());
        if let Some(settings) = changes.settings {
            self.settings = settings;
        }
        let changed = *self != before;
        if changed {
            self.updated_at = now;
        }
        Ok(changed)
    }
}

/// チャンネルを作る API の入力。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateChannel {
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub settings: Option<ChannelSettingsInput>,
}

/// 検証済みのチャンネル作成の入力。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewChannel {
    pub name: ChannelName,
    pub description: Option<String>,
    pub kind: ChannelKind,
    pub settings: ChannelSettings,
}

impl CreateChannel {
    pub fn validate(&self) -> Result<NewChannel, ValidationErrors> {
        let mut v = Validator::new();
        let name = v.check("name", ChannelName::new(self.name.as_str()));
        let description = v.check(
            "description",
            validation::optional_text(self.description.as_deref(), MAX_DESCRIPTION_CHARS),
        );
        let kind = match &self.kind {
            None => Some(ChannelKind::default()),
            Some(raw) => v
                .check(
                    "kind",
                    validation::parse_enum::<ChannelKind>(raw, "channel kind"),
                )
                .and_then(|k| {
                    if k.is_user_creatable() {
                        Some(k)
                    } else {
                        v.push(
                            "kind",
                            Invalid::new(ErrorCode::UnknownValue, format!("{k} cannot be created")),
                        );
                        None
                    }
                }),
        };
        let settings = match &self.settings {
            Some(input) => v.nested("settings", |v| input.apply(&ChannelSettings::default(), v)),
            None => ChannelSettings::default(),
        };
        v.finish()?;
        let (Some(name), Some(description), Some(kind)) = (name, description, kind) else {
            unreachable!("errors were recorded")
        };
        Ok(NewChannel {
            name,
            description,
            kind,
            settings,
        })
    }
}

/// チャンネルを更新する API の入力。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateChannel {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub description: Patch<String>,
    #[serde(default)]
    pub settings: Option<ChannelSettingsInput>,
}

/// 検証済みのチャンネルの変更。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ChannelChanges {
    pub name: Option<ChannelName>,
    pub description: Patch<String>,
    pub settings: Option<ChannelSettings>,
}

impl UpdateChannel {
    /// 今の設定 `current` に入力を当てはめて検証する。何も指定がなければエラー。
    pub fn validate(&self, current: &ChannelSettings) -> Result<ChannelChanges, ValidationErrors> {
        let mut v = Validator::new();
        let no_settings = self.settings.as_ref().is_none_or(|s| s.is_empty());
        if self.name.is_none() && self.description.is_keep() && no_settings {
            v.push(
                "",
                Invalid::new(ErrorCode::Required, "at least one field must be specified"),
            );
        }
        let name = match &self.name {
            Some(raw) => v.check("name", ChannelName::new(raw.as_str())),
            None => None,
        };
        let description = match &self.description {
            Patch::Keep => Patch::Keep,
            Patch::Clear => Patch::Clear,
            Patch::Set(s) => {
                match v.check(
                    "description",
                    validation::optional_text(Some(s), MAX_DESCRIPTION_CHARS),
                ) {
                    Some(Some(s)) => Patch::Set(s),
                    _ => Patch::Clear,
                }
            }
        };
        let settings = self
            .settings
            .as_ref()
            .filter(|s| !s.is_empty())
            .map(|input| v.nested("settings", |v| input.apply(current, v)));
        v.finish()?;
        Ok(ChannelChanges {
            name,
            description,
            settings,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn channel(kind: ChannelKind) -> Channel {
        let input = CreateChannel {
            name: "ops-alerts".into(),
            description: Some("本番の警報".into()),
            kind: None,
            settings: None,
        }
        .validate()
        .unwrap();
        let mut c = Channel::new(
            ChannelId::new("c_ops").unwrap(),
            TenantId::new("t_1").unwrap(),
            input,
            UserId::new("u_alice").unwrap(),
            100,
        );
        c.kind = kind;
        c
    }

    #[test]
    fn name_accepts_valid() {
        for ok in ["ops", "ops-alerts", "team_a.prod", "9lives", "a"] {
            assert!(ChannelName::new(ok).is_ok(), "{ok}");
        }
        assert_eq!(ChannelName::new("  ops ").unwrap().as_str(), "ops");
    }

    #[test]
    fn name_rejects_invalid() {
        let code = |s: &str| ChannelName::new(s).unwrap_err().code;
        assert_eq!(code(""), ErrorCode::Empty);
        assert_eq!(code(&"a".repeat(65)), ErrorCode::TooLong);
        for bad in [
            "Ops",
            "ops alerts",
            "-ops",
            "ops-",
            "ops.",
            "a..b",
            "_x",
            "日本",
        ] {
            assert_eq!(code(bad), ErrorCode::InvalidFormat, "{bad}");
        }
    }

    #[test]
    fn name_serde() {
        assert!(serde_json::from_value::<ChannelName>(json!("OPS")).is_err());
        let n: ChannelName = serde_json::from_value(json!("ops")).unwrap();
        assert_eq!(serde_json::to_value(n).unwrap(), json!("ops"));
    }

    #[test]
    fn settings_accepts_kinds() {
        let mut s = ChannelSettings::default();
        assert!(s.accepts(NoticeKind::System));
        s.allowed_kinds = vec![NoticeKind::Text];
        assert!(s.accepts(NoticeKind::Text));
        assert!(!s.accepts(NoticeKind::Image));
    }

    #[test]
    fn retention_cutoff() {
        let s = ChannelSettings {
            retention_days: 1,
            ..Default::default()
        };
        assert_eq!(s.retention_cutoff(86_400_000 + 5), 5);
        assert_eq!(s.retention_cutoff(10), 0);
    }

    #[test]
    fn create_from_json_with_settings() {
        let input: CreateChannel = serde_json::from_value(json!({
            "name": "billing",
            "kind": "private",
            "settings": { "retention_days": 7, "allowed_kinds": ["text", "image"] }
        }))
        .unwrap();
        let new = input.validate().unwrap();
        assert_eq!(new.kind, ChannelKind::Private);
        assert_eq!(new.settings.retention_days, 7);
        assert_eq!(new.settings.max_subscriptions, 100);
        assert_eq!(
            new.settings.allowed_kinds,
            [NoticeKind::Text, NoticeKind::Image]
        );
        assert_eq!(new.description, None);
    }

    #[test]
    fn create_collects_all_errors() {
        let input: CreateChannel = serde_json::from_value(json!({
            "name": "Bad Name",
            "description": "x".repeat(MAX_DESCRIPTION_CHARS + 1),
            "kind": "system",
            "settings": { "retention_days": 0, "allowed_kinds": ["text", "video", "text"] }
        }))
        .unwrap();
        let errs = input.validate().unwrap_err();
        assert!(errs.has("name", ErrorCode::InvalidFormat));
        assert!(errs.has("description", ErrorCode::TooLong));
        assert!(errs.has("kind", ErrorCode::UnknownValue));
        assert!(errs.has("settings.retention_days", ErrorCode::OutOfRange));
        assert!(errs.has("settings.allowed_kinds[1]", ErrorCode::UnknownValue));
        assert!(errs.has("settings.allowed_kinds[2]", ErrorCode::Duplicate));
        assert_eq!(errs.len(), 6);
    }

    #[test]
    fn archive_and_unarchive() {
        let mut c = channel(ChannelKind::Public);
        assert!(c.accepts(NoticeKind::Text));
        c.archive(200).unwrap();
        assert!(!c.accepts(NoticeKind::Text));
        assert!(matches!(
            c.archive(300),
            Err(ModelError::InvalidTransition { .. })
        ));
        c.unarchive(400).unwrap();
        assert_eq!(c.updated_at, 400);
        assert!(c.unarchive(500).is_err());
    }

    #[test]
    fn system_channel_cannot_be_archived_or_renamed() {
        let mut c = channel(ChannelKind::System);
        assert!(matches!(c.archive(1), Err(ModelError::NotAllowed { .. })));
        let changes = UpdateChannel {
            name: Some("other".into()),
            ..Default::default()
        }
        .validate(&c.settings)
        .unwrap();
        assert!(matches!(
            c.apply(changes, 1),
            Err(ModelError::NotAllowed { .. })
        ));
    }

    #[test]
    fn update_requires_some_field() {
        let errs = UpdateChannel::default()
            .validate(&ChannelSettings::default())
            .unwrap_err();
        assert!(errs.has("", ErrorCode::Required));
    }

    #[test]
    fn update_applies_patch() {
        let mut c = channel(ChannelKind::Public);
        let input: UpdateChannel = serde_json::from_value(json!({
            "description": null,
            "settings": { "max_subscriptions": 10 }
        }))
        .unwrap();
        let changes = input.validate(&c.settings).unwrap();
        assert!(c.apply(changes, 500).unwrap());
        assert_eq!(c.description, None);
        assert_eq!(c.settings.max_subscriptions, 10);
        assert_eq!(c.settings.retention_days, 30);
        assert_eq!(c.updated_at, 500);
    }

    #[test]
    fn update_without_real_change_keeps_timestamp() {
        let mut c = channel(ChannelKind::Public);
        let changes = UpdateChannel {
            name: Some("ops-alerts".into()),
            ..Default::default()
        }
        .validate(&c.settings)
        .unwrap();
        assert!(!c.apply(changes, 999).unwrap());
        assert_eq!(c.updated_at, 100);
    }

    #[test]
    fn archived_channel_cannot_be_updated() {
        let mut c = channel(ChannelKind::Public);
        c.archive(1).unwrap();
        let changes = UpdateChannel {
            description: Patch::Set("x".into()),
            ..Default::default()
        }
        .validate(&c.settings)
        .unwrap();
        assert!(c.apply(changes, 2).is_err());
    }

    #[test]
    fn channel_json_roundtrip_with_defaults() {
        let c = channel(ChannelKind::Private);
        let mut v = serde_json::to_value(&c).unwrap();
        assert_eq!(v["kind"], "private");
        let back: Channel = serde_json::from_value(v.clone()).unwrap();
        assert_eq!(back, c);
        // 古いレコードには settings がない。
        v.as_object_mut().unwrap().remove("settings");
        let old: Channel = serde_json::from_value(v).unwrap();
        assert_eq!(old.settings, ChannelSettings::default());
    }
}
