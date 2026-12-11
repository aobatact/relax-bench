//! 環境変数とパラメータストアの値から作る設定。
//!
//! Lambda の関数ごとの設定（[`ApiConfig`]、[`WorkerConfig`]）を、環境変数とパラメータストアの
//! キーと値の一覧から組み立てる。パラメータストアからの取得はこのクレートではしない。
//! 不足や不正な値は、最初の 1 つで止めずに [`ConfigError`] にまとめて報告する。

pub mod api;
pub mod common;
pub mod error;
pub mod source;
pub mod value;
pub mod worker;

pub use api::ApiConfig;
pub use common::{Feature, FeatureFlags, LogConfig, RateLimit, RetryPolicy, SecretRef};
pub use error::{ConfigError, Issue, Origin};
pub use source::{Key, Reader, Sources};
pub use value::{ConfigValue, LogLevel, Seconds, Stage, Url};
pub use worker::WorkerConfig;
