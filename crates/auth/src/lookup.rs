//! 認証に使う記録の検索。
//!
//! 実装は保存先ごとのクレート（DynamoDB のリポジトリなど）が持つ。
//! テストやローカルでの実行には [`crate::MemoryAuthStore`] を使う。

use std::fmt;
use std::future::Future;

use relay_model::{ApiKey, KeyHash, Tenant, TenantId};

/// 保存先からの読み出しに失敗した。認証の失敗とは区別して、サーバ側の障害として扱う。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LookupError {
    pub message: String,
}

impl LookupError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl fmt::Display for LookupError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "credential lookup failed: {}", self.message)
    }
}

impl std::error::Error for LookupError {}

/// キーのハッシュから API キーの記録を引く。
pub trait ApiKeyLookup: Send + Sync {
    /// 見つからなければ `Ok(None)`。失効済みや期限切れのキーも返す（状態の判定は呼び出し側で行う）。
    fn find_by_hash(
        &self,
        hash: &KeyHash,
    ) -> impl Future<Output = Result<Option<ApiKey>, LookupError>> + Send;
}

/// テナントを ID で引く。
pub trait TenantLookup: Send + Sync {
    fn find_tenant(
        &self,
        id: &TenantId,
    ) -> impl Future<Output = Result<Option<Tenant>, LookupError>> + Send;
}
