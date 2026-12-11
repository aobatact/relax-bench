//! API キーの検証と、操作ごとの権限の判定。
//!
//! 認証の流れは次のとおり。
//!
//! 1. `Authorization: Bearer <key>` を解析する（[`header`]）
//! 2. キーの形式を確かめ、ハッシュを計算する（[`key`]）
//! 3. ハッシュでキーの記録とテナントを引き、状態を確かめる（[`Authenticator`]）
//! 4. 得られた [`Principal`] で、操作ごとに必要なスコープを確かめる（[`Operation`]）
//!
//! キーの記録の保存先はこのクレートでは持たない。[`ApiKeyLookup`] と [`TenantLookup`] を
//! DynamoDB のリポジトリなどが実装する。

pub mod authenticator;
pub mod error;
pub mod header;
pub mod key;
pub mod lookup;
pub mod memory;
pub mod operation;
pub mod principal;
pub mod quota;

pub use authenticator::Authenticator;
pub use error::{AuthError, AuthzError};
pub use header::{HeaderError, parse_bearer};
pub use key::{GeneratedKey, KEY_RANDOM_BYTES, KeyError, KeyHasher, ParsedKey};
pub use lookup::{ApiKeyLookup, LookupError, TenantLookup};
pub use memory::MemoryAuthStore;
pub use operation::Operation;
pub use principal::Principal;
pub use quota::{QuotaExceeded, QuotaResource, check_quota};
