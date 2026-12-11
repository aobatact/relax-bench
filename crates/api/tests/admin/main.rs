//! 管理用の API（`/v1/...`）の結合テスト。エンドポイントごとにモジュールを分ける。
//!
//! DynamoDB は `aws-smithy-mocks` でモックし、API キーとテナントはメモリに置く。

#[path = "../common/mod.rs"]
mod common;

mod auth;
mod channels;
mod ops;
mod subscriptions;
mod templates;
