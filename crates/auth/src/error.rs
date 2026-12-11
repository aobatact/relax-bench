//! 認証と認可のエラー。HTTP の応答に変換できるように、状態コードを持つ。

use std::fmt;

use relay_model::{ApiKeyId, Scope, TenantId};

use crate::header::HeaderError;
use crate::key::KeyError;
use crate::lookup::LookupError;
use crate::operation::Operation;

/// 認証（誰からの要求か）に失敗した。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthError {
    /// `Authorization` ヘッダがない、または読めない。
    Header(HeaderError),
    /// キーの形式が違う。
    MalformedKey(KeyError),
    /// 該当するキーがない。
    UnknownKey,
    KeyRevoked {
        key_id: ApiKeyId,
        revoked_at: u64,
    },
    KeyExpired {
        key_id: ApiKeyId,
        expired_at: u64,
    },
    /// キーの属するテナントがない。テナントの削除の途中などで起きる。
    TenantNotFound {
        tenant_id: TenantId,
    },
    TenantSuspended {
        tenant_id: TenantId,
    },
    /// 保存先から読めなかった。認証の失敗ではなくサーバ側の障害として扱う。
    Lookup(LookupError),
}

impl AuthError {
    pub fn status_code(&self) -> u16 {
        match self {
            Self::TenantSuspended { .. } => 403,
            Self::Lookup(_) => 503,
            _ => 401,
        }
    }

    /// キーがないのか形式が違うのかは区別しない。総当たりの手がかりを与えないため。
    pub fn code(&self) -> &'static str {
        match self {
            Self::Header(HeaderError::Missing) => "missing_credentials",
            Self::Header(_) => "invalid_authorization_header",
            Self::MalformedKey(_) | Self::UnknownKey | Self::TenantNotFound { .. } => {
                "invalid_api_key"
            }
            Self::KeyRevoked { .. } => "api_key_revoked",
            Self::KeyExpired { .. } => "api_key_expired",
            Self::TenantSuspended { .. } => "tenant_suspended",
            Self::Lookup(_) => "auth_unavailable",
        }
    }
}

impl fmt::Display for AuthError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Header(e) => write!(f, "{e}"),
            Self::MalformedKey(e) => write!(f, "{e}"),
            Self::UnknownKey => f.write_str("api key is not recognized"),
            Self::KeyRevoked { key_id, revoked_at } => {
                write!(f, "api key {key_id} was revoked at {revoked_at}")
            }
            Self::KeyExpired { key_id, expired_at } => {
                write!(f, "api key {key_id} expired at {expired_at}")
            }
            Self::TenantNotFound { tenant_id } => write!(f, "tenant {tenant_id} does not exist"),
            Self::TenantSuspended { tenant_id } => write!(f, "tenant {tenant_id} is suspended"),
            Self::Lookup(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for AuthError {}

impl From<HeaderError> for AuthError {
    fn from(e: HeaderError) -> Self {
        Self::Header(e)
    }
}

impl From<KeyError> for AuthError {
    fn from(e: KeyError) -> Self {
        Self::MalformedKey(e)
    }
}

impl From<LookupError> for AuthError {
    fn from(e: LookupError) -> Self {
        Self::Lookup(e)
    }
}

/// 認可（その操作をしてよいか）に失敗した。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthzError {
    /// キーのスコープが足りない。
    MissingScope {
        operation: Operation,
        missing: Vec<Scope>,
    },
    /// 別のテナントのリソースを操作しようとした。存在を知らせないため 404 で返す。
    ForeignTenant { operation: Operation },
}

impl AuthzError {
    pub fn status_code(&self) -> u16 {
        match self {
            Self::MissingScope { .. } => 403,
            Self::ForeignTenant { .. } => 404,
        }
    }
}

impl fmt::Display for AuthzError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingScope { operation, missing } => {
                let names: Vec<&str> = missing.iter().map(|s| s.as_ref()).collect();
                write!(f, "{operation} requires scope {}", names.join(", "))
            }
            Self::ForeignTenant { operation } => {
                write!(f, "{operation} targets a resource of another tenant")
            }
        }
    }
}

impl std::error::Error for AuthzError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auth_error_status_and_code() {
        let tenant_id = TenantId::new("t_1").unwrap();
        let suspended = AuthError::TenantSuspended { tenant_id };
        assert_eq!(suspended.status_code(), 403);
        assert_eq!(AuthError::Lookup(LookupError::new("x")).status_code(), 503);
        // 形式の誤りと未登録のキーは同じコードで返す。
        assert_eq!(
            AuthError::MalformedKey(KeyError).code(),
            AuthError::UnknownKey.code()
        );
        let key_id = ApiKeyId::new("k_1").unwrap();
        let revoked = AuthError::KeyRevoked {
            key_id,
            revoked_at: 5,
        };
        assert_eq!(
            (revoked.status_code(), revoked.code()),
            (401, "api_key_revoked")
        );
        assert_eq!(revoked.to_string(), "api key k_1 was revoked at 5");
    }

    #[test]
    fn authz_error_status_and_display() {
        let missing = vec![Scope::DeliveriesRead, Scope::NoticesWrite];
        let e = AuthzError::MissingScope {
            operation: Operation::Redeliver,
            missing,
        };
        let msg = "redeliver requires scope deliveries:read, notices:write";
        assert_eq!(e.to_string(), msg);
        assert_eq!(e.status_code(), 403);
        let foreign = AuthzError::ForeignTenant {
            operation: Operation::UpdateChannel,
        };
        assert_eq!(foreign.status_code(), 404);
    }
}
