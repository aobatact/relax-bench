//! チャンネル、購読、テンプレート、配信、監査ログなどのモデル。
//!
//! 通知そのもの（[`relay_domain::Notice`]）以外のモデルをまとめた最下層のクレート。
//! DynamoDB のリポジトリ、配信、API、認可の各クレートがこれを使う。
//! 時刻はすべて UNIX 時刻（ミリ秒）の `u64` で表す。

pub mod audit;
pub mod channel;
pub mod delivery;
pub mod error;
pub mod id;
pub mod page;
pub mod subscription;
pub mod template;
pub mod tenant;
pub mod validation;

pub use audit::{Actor, AuditAction, AuditEvent, AuditTarget, json_diff};
pub use channel::{
    Channel, ChannelChanges, ChannelKind, ChannelName, ChannelSettings, ChannelSettingsInput,
    CreateChannel, NewChannel, UpdateChannel,
};
pub use delivery::{Attempt, AttemptOutcome, Delivery, DeliveryStatus, RetryPolicy};
pub use error::ModelError;
pub use id::{
    ApiKeyId, AuditEventId, ChannelId, DeliveryId, ModelId, NoticeId, SubscriptionId, TemplateId,
    TenantId, UserId,
};
pub use page::{Page, PageCursor, PageRequest};
pub use subscription::{
    ChatRoom, CreateSubscription, Destination, DestinationInput, DestinationKind, EmailAddress,
    FilterDecision, FilterInput, NewSubscription, QuietHours, QuietHoursInput, SigningSecret,
    SkipReason, Subscription, SubscriptionChanges, SubscriptionFilter, UpdateSubscription,
    WebhookUrl,
};
pub use template::{
    CreateTemplate, NewTemplate, ReviseTemplate, Template, TemplateContent, TemplateVariable,
};
pub use tenant::{
    ApiKey, ApiKeyStatus, CreateApiKey, CreateTenant, KeyHash, NewApiKey, NewTenant, Plan,
    PlanLimits, Scope, Tenant, TenantStatus,
};
pub use validation::{ErrorCode, FieldError, Invalid, Patch, ValidationErrors};
