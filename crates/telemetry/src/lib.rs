//! ログの初期化と、構造化したログのイベント。
//!
//! - [`init_lambda`] / [`init_local`]: `tracing-subscriber` の初期化
//! - [`request_span`] / [`delivery_span`]: 共通のフィールドを持つ span
//! - モジュール [`event`]: 業務上のイベント（通知の受付、配信の成否、レート制限、認可の拒否）
//! - [`Redacted`] / [`Masked`]: 秘密の値をログに出さないための型
//! - モジュール [`testing`]: テストでログの JSON を取り出す道具

pub mod event;
pub mod init;
pub mod json;
pub mod redact;
pub mod span;
pub mod testing;

pub use event::{
    AuthorizationDenied, BusinessEvent, DeliveryFailed, DeliverySucceeded, DenyReason,
    FailureReason, NoticeAccepted, RateLimited, emit,
};
pub use init::{
    InitError, LogFormat, TelemetryConfig, build_subscriber, init, init_lambda, init_local,
};
pub use json::JsonLayer;
pub use redact::{Masked, REDACTED, Redacted, is_sensitive_field};
pub use span::{
    RequestContext, delivery_span, record_notice, record_status, request_span, trace_root,
};
