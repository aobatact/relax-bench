//! 購読。チャンネルに届いた通知を、購読者の配信先へ転送する設定。

use std::fmt;

use relay_domain::{Notice, NoticeKind};
use serde::{Deserialize, Serialize};

use crate::channel::parse_kinds;
use crate::error::ModelError;
use crate::id::{ChannelId, SubscriptionId, TenantId, UserId};
use crate::validation::{self, ErrorCode, Invalid, ValidationErrors, Validator};

const MINUTES_PER_DAY: u16 = 24 * 60;
const MS_PER_MINUTE: u64 = 60_000;

pub const MAX_URL_LEN: usize = 2048;
pub const MAX_KEYWORDS: usize = 20;
pub const MAX_KEYWORD_CHARS: usize = 50;

/// Webhook の送り先の URL。`https` のみ。ローカルの開発用に `localhost` と `127.0.0.1` だけは
/// `http` も許す。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct WebhookUrl(String);

impl WebhookUrl {
    pub fn new(raw: impl Into<String>) -> Result<Self, Invalid> {
        let raw = raw.into();
        let url = raw.trim();
        let invalid = |msg: &str| Err(Invalid::new(ErrorCode::InvalidFormat, msg));
        if url.is_empty() {
            return Err(Invalid::new(ErrorCode::Empty, "url must not be empty"));
        }
        if url.len() > MAX_URL_LEN {
            return Err(Invalid::new(
                ErrorCode::TooLong,
                format!("url must be at most {MAX_URL_LEN} bytes"),
            ));
        }
        if url.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return invalid("url must not contain whitespace");
        }
        let Some((scheme, rest)) = url.split_once("://") else {
            return invalid("url must have a scheme");
        };
        let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
        if authority.contains('@') {
            return invalid("url must not contain credentials");
        }
        let host = match authority.rsplit_once(':') {
            Some((h, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => h,
            Some(_) => return invalid("url has an invalid port"),
            None => authority,
        };
        if host.is_empty() {
            return invalid("url must have a host");
        }
        match scheme.to_ascii_lowercase().as_str() {
            "https" => {}
            "http" if matches!(host, "localhost" | "127.0.0.1") => {}
            "http" => return invalid("url must use https"),
            _ => return invalid("url scheme must be https"),
        }
        Ok(Self(url.to_string()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// ホスト名（ポートを除く）。ログや監査で送り先を示すのに使う。
    pub fn host(&self) -> &str {
        let rest = self.0.split_once("://").map_or("", |(_, r)| r);
        let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
        authority.rsplit_once(':').map_or(authority, |(h, _)| h)
    }
}

impl fmt::Display for WebhookUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl TryFrom<String> for WebhookUrl {
    type Error = Invalid;
    fn try_from(s: String) -> Result<Self, Self::Error> {
        Self::new(s)
    }
}

impl From<WebhookUrl> for String {
    fn from(u: WebhookUrl) -> String {
        u.0
    }
}

/// Webhook の署名に使う共有シークレット。32〜128 文字の表示可能な ASCII。
///
/// `Debug` では中身を出さない。
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct SigningSecret(String);

impl SigningSecret {
    pub const MIN_LEN: usize = 32;
    pub const MAX_LEN: usize = 128;

    pub fn new(raw: impl Into<String>) -> Result<Self, Invalid> {
        let raw = raw.into();
        if raw.len() < Self::MIN_LEN {
            return Err(Invalid::new(
                ErrorCode::TooShort,
                format!("secret must be at least {} characters", Self::MIN_LEN),
            ));
        }
        if raw.len() > Self::MAX_LEN {
            return Err(Invalid::new(
                ErrorCode::TooLong,
                format!("secret must be at most {} characters", Self::MAX_LEN),
            ));
        }
        if !raw.bytes().all(|b| b.is_ascii_graphic()) {
            return Err(Invalid::new(
                ErrorCode::InvalidFormat,
                "secret must be printable ASCII without spaces",
            ));
        }
        Ok(Self(raw))
    }

    /// 署名の計算に使う生の値。
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for SigningSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SigningSecret(***)")
    }
}

impl TryFrom<String> for SigningSecret {
    type Error = Invalid;
    fn try_from(s: String) -> Result<Self, Self::Error> {
        Self::new(s)
    }
}

impl From<SigningSecret> for String {
    fn from(s: SigningSecret) -> String {
        s.0
    }
}

/// メールアドレス。ドメイン部は小文字にそろえる。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct EmailAddress(String);

impl EmailAddress {
    pub const MAX_LEN: usize = 254;

    pub fn new(raw: impl Into<String>) -> Result<Self, Invalid> {
        let raw = raw.into();
        let addr = raw.trim();
        let invalid = || Invalid::new(ErrorCode::InvalidFormat, "not a valid email address");
        if addr.is_empty() {
            return Err(Invalid::new(
                ErrorCode::Empty,
                "email address must not be empty",
            ));
        }
        if addr.len() > Self::MAX_LEN {
            return Err(Invalid::new(
                ErrorCode::TooLong,
                "email address is too long",
            ));
        }
        let (local, domain) = addr.rsplit_once('@').ok_or_else(invalid)?;
        let local_ok = !local.is_empty()
            && local.len() <= 64
            && !local.starts_with('.')
            && !local.ends_with('.')
            && !local.contains("..")
            && local
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._%+-".contains(&b));
        let labels: Vec<&str> = domain.split('.').collect();
        let domain_ok = labels.len() >= 2
            && labels.iter().all(|l| {
                !l.is_empty()
                    && !l.starts_with('-')
                    && !l.ends_with('-')
                    && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            });
        if !local_ok || !domain_ok {
            return Err(invalid());
        }
        Ok(Self(format!("{local}@{}", domain.to_ascii_lowercase())))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn domain(&self) -> &str {
        self.0.rsplit_once('@').map_or("", |(_, d)| d)
    }
}

impl TryFrom<String> for EmailAddress {
    type Error = Invalid;
    fn try_from(s: String) -> Result<Self, Self::Error> {
        Self::new(s)
    }
}

impl From<EmailAddress> for String {
    fn from(e: EmailAddress) -> String {
        e.0
    }
}

/// チャットのルーム。`<ワークスペース>/<ルーム>` の形。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ChatRoom(String);

impl ChatRoom {
    pub const MAX_LEN: usize = 120;

    pub fn new(raw: impl Into<String>) -> Result<Self, Invalid> {
        let raw = raw.into();
        let room = raw.trim();
        if room.is_empty() {
            return Err(Invalid::new(ErrorCode::Empty, "room must not be empty"));
        }
        if room.len() > Self::MAX_LEN {
            return Err(Invalid::new(ErrorCode::TooLong, "room is too long"));
        }
        let valid_part = |p: &str| {
            !p.is_empty()
                && p.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        };
        match room.split_once('/') {
            Some((ws, name)) if valid_part(ws) && valid_part(name) => Ok(Self(room.to_string())),
            _ => Err(Invalid::new(
                ErrorCode::InvalidFormat,
                "room must look like <workspace>/<room>",
            )),
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn workspace(&self) -> &str {
        self.0.split_once('/').map_or("", |(w, _)| w)
    }

    pub fn room(&self) -> &str {
        self.0.split_once('/').map_or("", |(_, r)| r)
    }
}

impl TryFrom<String> for ChatRoom {
    type Error = Invalid;
    fn try_from(s: String) -> Result<Self, Self::Error> {
        Self::new(s)
    }
}

impl From<ChatRoom> for String {
    fn from(r: ChatRoom) -> String {
        r.0
    }
}

/// 配信先の種類。テンプレートは種類ごとに作る。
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
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub enum DestinationKind {
    Webhook,
    Email,
    Chat,
}

/// 配信先。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Destination {
    Webhook {
        url: WebhookUrl,
        secret: SigningSecret,
    },
    Email {
        address: EmailAddress,
    },
    Chat {
        room: ChatRoom,
    },
}

impl Destination {
    pub fn kind(&self) -> DestinationKind {
        match self {
            Self::Webhook { .. } => DestinationKind::Webhook,
            Self::Email { .. } => DestinationKind::Email,
            Self::Chat { .. } => DestinationKind::Chat,
        }
    }

    /// 秘密を含まない、人が読むための送り先の説明。
    pub fn describe(&self) -> String {
        match self {
            Self::Webhook { url, .. } => format!("webhook {}", url.host()),
            Self::Email { address } => format!("email {}", address.as_str()),
            Self::Chat { room } => format!("chat {}", room.as_str()),
        }
    }
}

/// 配信先の入力。`type` で種類を選ぶ。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DestinationInput {
    Webhook { url: String, secret: String },
    Email { address: String },
    Chat { room: String },
}

impl DestinationInput {
    fn validate(&self, v: &mut Validator) -> Option<Destination> {
        match self {
            Self::Webhook { url, secret } => {
                let url = v.check("url", WebhookUrl::new(url.as_str()));
                let secret = v.check("secret", SigningSecret::new(secret.as_str()));
                Some(Destination::Webhook {
                    url: url?,
                    secret: secret?,
                })
            }
            Self::Email { address } => v
                .check("address", EmailAddress::new(address.as_str()))
                .map(|address| Destination::Email { address }),
            Self::Chat { room } => v
                .check("room", ChatRoom::new(room.as_str()))
                .map(|room| Destination::Chat { room }),
        }
    }
}

/// 静かな時間帯。この間に届いた通知は、時間帯が終わるまで配信を遅らせる。
///
/// 開始と終了は、`utc_offset_minutes` で表す地方時の 0 時からの分。開始が終了より後なら
/// 日をまたぐ（22:00〜07:00 など）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuietHours {
    pub start_minute: u16,
    pub end_minute: u16,
    pub utc_offset_minutes: i16,
}

impl QuietHours {
    /// UTC から ±14 時間まで。
    pub const MAX_OFFSET_MINUTES: i16 = 14 * 60;

    pub fn new(
        start_minute: u16,
        end_minute: u16,
        utc_offset_minutes: i16,
    ) -> Result<Self, Invalid> {
        if start_minute >= MINUTES_PER_DAY || end_minute >= MINUTES_PER_DAY {
            return Err(Invalid::new(
                ErrorCode::OutOfRange,
                "time must be before 24:00",
            ));
        }
        if start_minute == end_minute {
            return Err(Invalid::new(
                ErrorCode::Conflict,
                "start and end must differ",
            ));
        }
        validation::in_range(
            utc_offset_minutes,
            -Self::MAX_OFFSET_MINUTES,
            Self::MAX_OFFSET_MINUTES,
        )?;
        Ok(Self {
            start_minute,
            end_minute,
            utc_offset_minutes,
        })
    }

    /// `now`（UNIX ミリ秒）の地方時の、0 時からの分。
    fn local_minute(&self, now: u64) -> u16 {
        let minutes = (now / MS_PER_MINUTE) as i64 + i64::from(self.utc_offset_minutes);
        minutes.rem_euclid(i64::from(MINUTES_PER_DAY)) as u16
    }

    pub fn contains(&self, now: u64) -> bool {
        let m = self.local_minute(now);
        if self.start_minute < self.end_minute {
            (self.start_minute..self.end_minute).contains(&m)
        } else {
            m >= self.start_minute || m < self.end_minute
        }
    }

    /// `now` から見て、次に静かな時間帯が終わる時刻（UNIX ミリ秒）。
    pub fn next_end(&self, now: u64) -> u64 {
        let m = self.local_minute(now);
        let mut wait =
            (i32::from(self.end_minute) - i32::from(m)).rem_euclid(i32::from(MINUTES_PER_DAY));
        if wait == 0 {
            wait = i32::from(MINUTES_PER_DAY);
        }
        now - now % MS_PER_MINUTE + wait as u64 * MS_PER_MINUTE
    }
}

/// 静かな時間帯の入力。時刻は `"22:00"` の形。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuietHoursInput {
    pub start: String,
    pub end: String,
    #[serde(default)]
    pub utc_offset_minutes: i16,
}

/// `HH:MM` を 0 時からの分にする。
fn parse_clock(raw: &str) -> Result<u16, Invalid> {
    let invalid = || {
        Invalid::new(
            ErrorCode::InvalidFormat,
            format!("expected HH:MM, got {raw:?}"),
        )
    };
    let (h, m) = raw.trim().split_once(':').ok_or_else(invalid)?;
    if h.len() != 2 || m.len() != 2 {
        return Err(invalid());
    }
    let h: u16 = h.parse().map_err(|_| invalid())?;
    let m: u16 = m.parse().map_err(|_| invalid())?;
    if h >= 24 || m >= 60 {
        return Err(Invalid::new(
            ErrorCode::OutOfRange,
            format!("{raw:?} is not a valid time"),
        ));
    }
    Ok(h * 60 + m)
}

impl QuietHoursInput {
    fn validate(&self, v: &mut Validator) -> Option<QuietHours> {
        let start = v.check("start", parse_clock(&self.start));
        let end = v.check("end", parse_clock(&self.end));
        let (start, end) = (start?, end?);
        let field = if start == end {
            "end"
        } else {
            "utc_offset_minutes"
        };
        v.check(field, QuietHours::new(start, end, self.utc_offset_minutes))
    }
}

/// 購読のフィルタ。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SubscriptionFilter {
    /// 転送する通知の種類。空ならすべて。
    pub kinds: Vec<NoticeKind>,
    /// どれかを本文に含む通知だけを転送する（小文字で比べる）。空ならすべて。
    pub keywords: Vec<String>,
    pub quiet_hours: Option<QuietHours>,
}

impl SubscriptionFilter {
    fn kind_matches(&self, kind: NoticeKind) -> bool {
        self.kinds.is_empty() || self.kinds.contains(&kind)
    }

    fn keywords_match(&self, text: &str) -> bool {
        if self.keywords.is_empty() {
            return true;
        }
        let text = text.to_lowercase();
        self.keywords.iter().any(|k| text.contains(k.as_str()))
    }
}

/// フィルタの入力。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FilterInput {
    pub kinds: Vec<String>,
    pub keywords: Vec<String>,
    pub quiet_hours: Option<QuietHoursInput>,
}

impl FilterInput {
    fn validate(&self, v: &mut Validator) -> SubscriptionFilter {
        let kinds = parse_kinds(&self.kinds, "kinds", v);
        if self.keywords.len() > MAX_KEYWORDS {
            v.push(
                "keywords",
                Invalid::new(
                    ErrorCode::TooLong,
                    format!("at most {MAX_KEYWORDS} keywords are allowed"),
                ),
            );
        }
        let mut keywords: Vec<String> = Vec::with_capacity(self.keywords.len());
        for (i, raw) in self.keywords.iter().enumerate() {
            let field = format!("keywords[{i}]");
            let Some(k) = v.check(&field, validation::text(raw, MAX_KEYWORD_CHARS)) else {
                continue;
            };
            let k = k.to_lowercase();
            if keywords.contains(&k) {
                v.push(
                    &field,
                    Invalid::new(ErrorCode::Duplicate, format!("{k:?} is listed twice")),
                );
            } else {
                keywords.push(k);
            }
        }
        let quiet_hours = self
            .quiet_hours
            .as_ref()
            .and_then(|q| v.nested("quiet_hours", |v| q.validate(v)));
        SubscriptionFilter {
            kinds,
            keywords,
            quiet_hours,
        }
    }
}

/// 通知を配信しない理由。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, strum::Display)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub enum SkipReason {
    Paused,
    /// 外部へ転送しない種類（[`NoticeKind::is_forwarded`]）。
    NotForwarded,
    KindFiltered,
    NoKeywordMatch,
}

/// 通知を購読者へどう扱うか。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "decision", rename_all = "snake_case")]
pub enum FilterDecision {
    Deliver,
    Skip {
        reason: SkipReason,
    },
    /// 静かな時間帯なので、`until` まで遅らせる。
    Defer {
        until: u64,
    },
}

/// 購読。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Subscription {
    pub id: SubscriptionId,
    pub tenant_id: TenantId,
    pub channel_id: ChannelId,
    pub subscriber: UserId,
    pub destination: Destination,
    #[serde(default)]
    pub filter: SubscriptionFilter,
    #[serde(default)]
    pub paused_at: Option<u64>,
    pub created_at: u64,
    pub updated_at: u64,
}

impl Subscription {
    pub fn new(id: SubscriptionId, tenant_id: TenantId, input: NewSubscription, now: u64) -> Self {
        Self {
            id,
            tenant_id,
            channel_id: input.channel_id,
            subscriber: input.subscriber,
            destination: input.destination,
            filter: input.filter,
            paused_at: None,
            created_at: now,
            updated_at: now,
        }
    }

    pub fn is_paused(&self) -> bool {
        self.paused_at.is_some()
    }

    pub fn pause(&mut self, now: u64) -> Result<(), ModelError> {
        if self.is_paused() {
            return Err(ModelError::transition("subscription", "paused", "paused"));
        }
        self.paused_at = Some(now);
        self.updated_at = now;
        Ok(())
    }

    pub fn resume(&mut self, now: u64) -> Result<(), ModelError> {
        if !self.is_paused() {
            return Err(ModelError::transition("subscription", "active", "active"));
        }
        self.paused_at = None;
        self.updated_at = now;
        Ok(())
    }

    /// 通知をこの購読へ配信するかを決める。`now` は静かな時間帯の判定に使う。
    pub fn evaluate(&self, notice: &Notice, now: u64) -> FilterDecision {
        let skip = |reason| FilterDecision::Skip { reason };
        if self.is_paused() {
            return skip(SkipReason::Paused);
        }
        if !notice.kind.is_forwarded() {
            return skip(SkipReason::NotForwarded);
        }
        if !self.filter.kind_matches(notice.kind) {
            return skip(SkipReason::KindFiltered);
        }
        if !self.filter.keywords_match(&notice.text) {
            return skip(SkipReason::NoKeywordMatch);
        }
        match self.filter.quiet_hours {
            Some(q) if q.contains(now) => FilterDecision::Defer {
                until: q.next_end(now),
            },
            _ => FilterDecision::Deliver,
        }
    }

    /// 変更を当てはめる。何か変わったら `true`。
    pub fn apply(&mut self, changes: SubscriptionChanges, now: u64) -> bool {
        let before = self.clone();
        match changes.paused {
            Some(true) if !self.is_paused() => self.paused_at = Some(now),
            Some(false) => self.paused_at = None,
            _ => {}
        }
        if let Some(d) = changes.destination {
            self.destination = d;
        }
        if let Some(f) = changes.filter {
            self.filter = f;
        }
        let changed = *self != before;
        if changed {
            self.updated_at = now;
        }
        changed
    }
}

/// 購読を作る API の入力。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateSubscription {
    pub channel_id: String,
    pub subscriber: String,
    pub destination: DestinationInput,
    #[serde(default)]
    pub filter: Option<FilterInput>,
}

/// 検証済みの購読作成の入力。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewSubscription {
    pub channel_id: ChannelId,
    pub subscriber: UserId,
    pub destination: Destination,
    pub filter: SubscriptionFilter,
}

impl CreateSubscription {
    pub fn validate(&self) -> Result<NewSubscription, ValidationErrors> {
        let mut v = Validator::new();
        let channel_id = v.check("channel_id", ChannelId::new(self.channel_id.trim()));
        let subscriber = v.check("subscriber", UserId::new(self.subscriber.trim()));
        let destination = v.nested("destination", |v| self.destination.validate(v));
        let filter = self
            .filter
            .as_ref()
            .map(|f| v.nested("filter", |v| f.validate(v)))
            .unwrap_or_default();
        v.finish()?;
        let (Some(channel_id), Some(subscriber), Some(destination)) =
            (channel_id, subscriber, destination)
        else {
            unreachable!("errors were recorded")
        };
        Ok(NewSubscription {
            channel_id,
            subscriber,
            destination,
            filter,
        })
    }
}

/// 購読を更新する API の入力。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UpdateSubscription {
    pub destination: Option<DestinationInput>,
    pub filter: Option<FilterInput>,
    pub paused: Option<bool>,
}

/// 検証済みの購読の変更。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SubscriptionChanges {
    pub destination: Option<Destination>,
    pub filter: Option<SubscriptionFilter>,
    pub paused: Option<bool>,
}

impl UpdateSubscription {
    pub fn validate(&self) -> Result<SubscriptionChanges, ValidationErrors> {
        let mut v = Validator::new();
        if *self == Self::default() {
            v.push(
                "",
                Invalid::new(ErrorCode::Required, "at least one field must be specified"),
            );
        }
        let destination = self
            .destination
            .as_ref()
            .and_then(|d| v.nested("destination", |v| d.validate(v)));
        let filter = self
            .filter
            .as_ref()
            .map(|f| v.nested("filter", |v| f.validate(v)));
        v.finish()?;
        Ok(SubscriptionChanges {
            destination,
            filter,
            paused: self.paused,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use relay_domain::NoticeId;
    use serde_json::json;

    const SECRET: &str = "0123456789abcdef0123456789abcdef";

    fn notice(kind: NoticeKind, text: &str) -> Notice {
        Notice {
            id: NoticeId::new("n_1").unwrap(),
            channel_id: ChannelId::new("c_ops").unwrap(),
            sender: UserId::new("u_bot").unwrap(),
            kind,
            text: text.into(),
            sent_at: 0,
        }
    }

    fn subscription(filter: serde_json::Value) -> Subscription {
        let input: CreateSubscription = serde_json::from_value(json!({
            "channel_id": "c_ops",
            "subscriber": "u_alice",
            "destination": { "type": "webhook", "url": "https://hooks.example.com/x", "secret": SECRET },
            "filter": filter,
        }))
        .unwrap();
        Subscription::new(
            SubscriptionId::new("s_1").unwrap(),
            TenantId::new("t_1").unwrap(),
            input.validate().unwrap(),
            10,
        )
    }

    /// 1970-01-01 の `h:m`（UTC）の UNIX ミリ秒。
    fn at(h: u64, m: u64) -> u64 {
        (h * 60 + m) * MS_PER_MINUTE
    }

    #[test]
    fn webhook_url_accepts() {
        let u = WebhookUrl::new(" https://hooks.example.com:8443/a?b=c ").unwrap();
        assert_eq!(u.host(), "hooks.example.com");
        assert!(WebhookUrl::new("http://localhost:3000/hook").is_ok());
        assert!(WebhookUrl::new("http://127.0.0.1/hook").is_ok());
    }

    #[test]
    fn webhook_url_rejects() {
        let code = |s: &str| WebhookUrl::new(s).unwrap_err().code;
        assert_eq!(code(""), ErrorCode::Empty);
        assert_eq!(
            code(&format!("https://a/{}", "x".repeat(MAX_URL_LEN))),
            ErrorCode::TooLong
        );
        for bad in [
            "hooks.example.com",
            "http://hooks.example.com",
            "ftp://hooks.example.com",
            "https://user:pw@hooks.example.com",
            "https:///path",
            "https://a b",
            "https://host:port/",
        ] {
            assert_eq!(code(bad), ErrorCode::InvalidFormat, "{bad}");
        }
    }

    #[test]
    fn signing_secret_hides_value() {
        let s = SigningSecret::new(SECRET).unwrap();
        assert_eq!(format!("{s:?}"), "SigningSecret(***)");
        assert_eq!(s.expose(), SECRET);
        assert_eq!(
            SigningSecret::new("short").unwrap_err().code,
            ErrorCode::TooShort
        );
        assert_eq!(
            SigningSecret::new("x".repeat(129)).unwrap_err().code,
            ErrorCode::TooLong
        );
        assert_eq!(
            SigningSecret::new(format!("{SECRET} ")).unwrap_err().code,
            ErrorCode::InvalidFormat
        );
    }

    #[test]
    fn email_address() {
        let e = EmailAddress::new(" Ops.Team+alerts@Example.COM ").unwrap();
        assert_eq!(e.as_str(), "Ops.Team+alerts@example.com");
        assert_eq!(e.domain(), "example.com");
        for bad in [
            "",
            "no-at",
            "@example.com",
            "a@b",
            "a..b@example.com",
            "a@-x.com",
            "a@x..com",
        ] {
            assert!(EmailAddress::new(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn chat_room() {
        let r = ChatRoom::new("eng/ops-alerts").unwrap();
        assert_eq!((r.workspace(), r.room()), ("eng", "ops-alerts"));
        for bad in ["", "ops", "/ops", "eng/", "eng/a b", "a/b/c"] {
            assert!(ChatRoom::new(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn destination_json_shape() {
        let d = Destination::Email {
            address: EmailAddress::new("a@example.com").unwrap(),
        };
        let v = serde_json::to_value(&d).unwrap();
        assert_eq!(v, json!({ "type": "email", "address": "a@example.com" }));
        assert_eq!(serde_json::from_value::<Destination>(v).unwrap(), d);
        assert_eq!(d.kind(), DestinationKind::Email);
    }

    #[test]
    fn destination_describe_hides_secret() {
        let s = subscription(json!(null));
        let text = s.destination.describe();
        assert_eq!(text, "webhook hooks.example.com");
        assert!(!format!("{:?}", s.destination).contains(SECRET));
    }

    #[test]
    fn quiet_hours_same_day() {
        let q = QuietHours::new(9 * 60, 17 * 60, 0).unwrap();
        assert!(!q.contains(at(8, 59)));
        assert!(q.contains(at(9, 0)));
        assert!(!q.contains(at(17, 0)));
        assert_eq!(q.next_end(at(10, 30) + 1234), at(17, 0));
    }

    #[test]
    fn quiet_hours_across_midnight_with_offset() {
        // 地方時 22:00〜07:00、UTC+9。UTC 13:00 は地方時 22:00。
        let q = QuietHours::new(22 * 60, 7 * 60, 9 * 60).unwrap();
        assert!(!q.contains(at(12, 59)));
        assert!(q.contains(at(13, 0)));
        assert!(q.contains(at(21, 59)));
        assert!(!q.contains(at(22, 0)));
        assert_eq!(q.next_end(at(13, 0)), at(22, 0));
    }

    #[test]
    fn quiet_hours_validation() {
        assert_eq!(
            QuietHours::new(1440, 0, 0).unwrap_err().code,
            ErrorCode::OutOfRange
        );
        assert_eq!(
            QuietHours::new(60, 60, 0).unwrap_err().code,
            ErrorCode::Conflict
        );
        assert_eq!(
            QuietHours::new(0, 60, 900).unwrap_err().code,
            ErrorCode::OutOfRange
        );
    }

    #[test]
    fn parse_clock_formats() {
        assert_eq!(parse_clock("07:30").unwrap(), 450);
        assert_eq!(
            parse_clock("7:30").unwrap_err().code,
            ErrorCode::InvalidFormat
        );
        assert_eq!(
            parse_clock("24:00").unwrap_err().code,
            ErrorCode::OutOfRange
        );
        assert_eq!(
            parse_clock("noon").unwrap_err().code,
            ErrorCode::InvalidFormat
        );
    }

    #[test]
    fn evaluate_filters() {
        let s = subscription(json!({ "kinds": ["text"], "keywords": ["Error", "timeout"] }));
        assert_eq!(s.filter.keywords, ["error", "timeout"]);
        assert_eq!(
            s.evaluate(&notice(NoticeKind::Text, "DB ERROR"), 0),
            FilterDecision::Deliver
        );
        assert_eq!(
            s.evaluate(&notice(NoticeKind::Text, "all good"), 0),
            FilterDecision::Skip {
                reason: SkipReason::NoKeywordMatch
            }
        );
        assert_eq!(
            s.evaluate(&notice(NoticeKind::Image, "error.png"), 0),
            FilterDecision::Skip {
                reason: SkipReason::KindFiltered
            }
        );
        assert_eq!(
            s.evaluate(&notice(NoticeKind::Ack, "error"), 0),
            FilterDecision::Skip {
                reason: SkipReason::NotForwarded
            }
        );
    }

    #[test]
    fn evaluate_defers_in_quiet_hours() {
        let s = subscription(json!({ "quiet_hours": { "start": "00:00", "end": "06:00" } }));
        let n = notice(NoticeKind::Text, "hi");
        assert_eq!(
            s.evaluate(&n, at(3, 0)),
            FilterDecision::Defer { until: at(6, 0) }
        );
        assert_eq!(s.evaluate(&n, at(6, 0)), FilterDecision::Deliver);
    }

    #[test]
    fn pause_and_resume() {
        let mut s = subscription(json!(null));
        s.pause(20).unwrap();
        assert_eq!(
            s.evaluate(&notice(NoticeKind::Text, "x"), 0),
            FilterDecision::Skip {
                reason: SkipReason::Paused
            }
        );
        assert!(s.pause(30).is_err());
        s.resume(40).unwrap();
        assert!(s.resume(50).is_err());
        assert_eq!(s.updated_at, 40);
    }

    #[test]
    fn create_reports_nested_errors() {
        let input: CreateSubscription = serde_json::from_value(json!({
            "channel_id": "ops",
            "subscriber": "u_alice",
            "destination": { "type": "webhook", "url": "http://example.com", "secret": "x" },
            "filter": {
                "kinds": ["text", "audio"],
                "keywords": ["a", " A ", ""],
                "quiet_hours": { "start": "25:00", "end": "07:00" }
            }
        }))
        .unwrap();
        let errs = input.validate().unwrap_err();
        assert!(errs.has("channel_id", ErrorCode::InvalidFormat));
        assert!(errs.has("destination.url", ErrorCode::InvalidFormat));
        assert!(errs.has("destination.secret", ErrorCode::TooShort));
        assert!(errs.has("filter.kinds[1]", ErrorCode::UnknownValue));
        assert!(errs.has("filter.keywords[1]", ErrorCode::Duplicate));
        assert!(errs.has("filter.keywords[2]", ErrorCode::Empty));
        assert!(errs.has("filter.quiet_hours.start", ErrorCode::OutOfRange));
        assert_eq!(errs.len(), 7);
    }

    #[test]
    fn create_rejects_too_many_keywords() {
        let keywords: Vec<String> = (0..=MAX_KEYWORDS).map(|i| format!("k{i}")).collect();
        let input = CreateSubscription {
            channel_id: "c_1".into(),
            subscriber: "u_1".into(),
            destination: DestinationInput::Chat {
                room: "eng/ops".into(),
            },
            filter: Some(FilterInput {
                keywords,
                ..Default::default()
            }),
        };
        assert!(
            input
                .validate()
                .unwrap_err()
                .has("filter.keywords", ErrorCode::TooLong)
        );
    }

    #[test]
    fn unknown_destination_type_is_a_json_error() {
        let r = serde_json::from_value::<DestinationInput>(json!({ "type": "sms", "to": "1" }));
        assert!(r.is_err());
    }

    #[test]
    fn update_changes_destination_and_pause() {
        let mut s = subscription(json!(null));
        let input: UpdateSubscription = serde_json::from_value(json!({
            "destination": { "type": "email", "address": "ops@example.com" },
            "paused": true
        }))
        .unwrap();
        let changes = input.validate().unwrap();
        assert!(s.apply(changes, 99));
        assert_eq!(s.destination.kind(), DestinationKind::Email);
        assert_eq!(s.paused_at, Some(99));
        assert_eq!(s.updated_at, 99);

        let same = UpdateSubscription {
            paused: Some(true),
            ..Default::default()
        };
        assert!(!s.apply(same.validate().unwrap(), 100));
        assert_eq!(s.paused_at, Some(99));
    }

    #[test]
    fn update_requires_some_field() {
        let errs = UpdateSubscription::default().validate().unwrap_err();
        assert!(errs.has("", ErrorCode::Required));
        let errs = UpdateSubscription {
            destination: Some(DestinationInput::Email {
                address: "x".into(),
            }),
            ..Default::default()
        }
        .validate()
        .unwrap_err();
        assert!(errs.has("destination.address", ErrorCode::InvalidFormat));
    }

    #[test]
    fn subscription_json_roundtrip() {
        let s = subscription(
            json!({ "quiet_hours": { "start": "22:00", "end": "07:00", "utc_offset_minutes": 540 } }),
        );
        let v = serde_json::to_value(&s).unwrap();
        assert_eq!(v["destination"]["type"], "webhook");
        assert_eq!(v["filter"]["quiet_hours"]["start_minute"], 1320);
        assert_eq!(serde_json::from_value::<Subscription>(v).unwrap(), s);
    }
}
