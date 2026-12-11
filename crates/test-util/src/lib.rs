//! テストで共通に使う、モックとフィクスチャ。
//!
//! API、配信、ワーカーの各クレートのテストから dev-dependencies として使う。本番のコードからは
//! 使わない。
//!
//! - [`fixture`]（通知、テナント、API キー、チャンネル、購読、テンプレート、配信）
//! - [`clock`]（固定の時刻と、テストの中から進められる時刻）
//! - [`api`]（署名つきの API リクエストを作り、レスポンスの JSON を読む）
//! - [`dynamo`] と [`sqs`]（`aws-smithy-mocks` のルールとモックのクライアント）
//! - [`webhook`]（`wiremock` で立てる Webhook の受け口）

pub mod api;
pub mod clock;
pub mod dynamo;
pub mod fixture;
pub mod ids;
pub mod recorded;
pub mod sqs;
pub mod webhook;

pub use api::{
    ApiRequest, SIGNATURE_HEADER, TEST_SECRET, assert_error, body_json, get, signed_post,
};
pub use clock::{FIXED_NOW, GlobalClock, ThreadClock, fixed_clock};
pub use ids::{fresh_id, id};
pub use recorded::Recorded;
pub use webhook::{ReceivedWebhook, Reply, WebhookReceiver};
