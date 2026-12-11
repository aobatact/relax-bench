//! モデルを DynamoDB に保存するリポジトリ。
//!
//! 全モデルを 1 つのテーブルに入れる。キーの設計は [`keys`] にまとめてある。
//! 一覧は [`relay_model::Page`] で返し、DynamoDB の `LastEvaluatedKey` をカーソルにする。
//! エラーは [`RepoError`] の 1 つで、[`RepoError::kind`] で 404 や 409 に対応づける。

pub mod attr;
pub mod audit;
pub mod channel;
pub mod delivery;
pub mod error;
pub mod idempotency;
pub mod keys;
pub mod lock;
pub mod subscription;
pub mod table;
pub mod template;
pub mod tenant;

pub use attr::{AttributeError, FromItem, Item, ItemBuilder, ItemReader, Problem, ToItem};
pub use audit::AuditRepo;
pub use channel::ChannelRepo;
pub use delivery::{DeliveryRepo, Versioned};
pub use error::{ErrorKind, RepoError};
pub use idempotency::{Claim, IdempotencyStore, StoredResponse};
pub use keys::{Index, Key};
pub use lock::{Lease, LockManager};
pub use subscription::SubscriptionRepo;
pub use table::Table;
pub use template::TemplateRepo;
pub use tenant::TenantRepo;
