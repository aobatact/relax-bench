//! SQS のイベントを受けて配信を進める Lambda 関数。
//!
//! - SQS のイベントとバッチの部分的な失敗の応答（[`event`]）
//! - キューのメッセージの本文。通知の展開と配信の実行の 2 種類（[`message`]）
//! - メッセージを処理するハンドラ（[`handler`]）
//! - 設定からハンドラを組み立てる（[`deps`]）

pub mod deps;
pub mod event;
pub mod handler;
pub mod message;

pub use deps::{BuildError, WorkerEnv, build, retry_policy};
pub use event::{BatchItemFailure, SqsBatchResponse, SqsEvent, SqsRecord};
pub use handler::{Handled, MessageError, Worker};
pub use message::{WorkQueue, WorkerMessage};
