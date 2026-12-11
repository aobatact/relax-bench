//! 認証された主体。

use std::collections::BTreeSet;

use relay_model::{Actor, ApiKey, ApiKeyId, Plan, Scope, Tenant, TenantId};

use crate::error::AuthzError;
use crate::operation::Operation;

/// 認証に成功した要求の主体。ハンドラはこれを受け取って操作ごとに認可を判定する。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Principal {
    pub tenant_id: TenantId,
    pub plan: Plan,
    pub key_id: ApiKeyId,
    pub scopes: BTreeSet<Scope>,
}

impl Principal {
    pub fn new(tenant: &Tenant, key: &ApiKey) -> Self {
        Self {
            tenant_id: tenant.id.clone(),
            plan: tenant.plan,
            key_id: key.id.clone(),
            scopes: key.scopes.clone(),
        }
    }

    /// 監査ログに記録する操作者。
    pub fn actor(&self) -> Actor {
        Actor::ApiKey {
            id: self.key_id.clone(),
        }
    }

    /// `operation` をしてよいか。
    pub fn authorize(&self, operation: Operation) -> Result<(), AuthzError> {
        let missing = operation.missing_scopes(&self.scopes);
        if missing.is_empty() {
            Ok(())
        } else {
            Err(AuthzError::MissingScope { operation, missing })
        }
    }

    /// `owner` のテナントに属するリソースに対して `operation` をしてよいか。
    ///
    /// 別のテナントのリソースなら、スコープより先にそれを返す。
    /// スコープ不足を先に返すと、リソースが存在することを知らせてしまう。
    pub fn authorize_on(&self, operation: Operation, owner: &TenantId) -> Result<(), AuthzError> {
        if owner != &self.tenant_id {
            return Err(AuthzError::ForeignTenant { operation });
        }
        self.authorize(operation)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn principal(scopes: &[Scope]) -> Principal {
        Principal {
            tenant_id: TenantId::new("t_1").unwrap(),
            plan: Plan::Standard,
            key_id: ApiKeyId::new("k_1").unwrap(),
            scopes: scopes.iter().copied().collect(),
        }
    }

    #[test]
    fn authorize_by_scope() {
        let p = principal(&[Scope::ChannelsWrite, Scope::TemplatesWrite]);
        assert_eq!(p.authorize(Operation::CreateChannel), Ok(()));
        assert_eq!(p.authorize(Operation::ReviseTemplate), Ok(()));
        let (operation, missing) = (Operation::ReadAuditLog, vec![Scope::AuditRead]);
        let want = AuthzError::MissingScope { operation, missing };
        assert_eq!(p.authorize(operation), Err(want));
        let id = ApiKeyId::new("k_1").unwrap();
        assert_eq!(p.actor(), Actor::ApiKey { id });
    }

    #[test]
    fn foreign_tenant_is_reported_before_scope() {
        let p = principal(&[Scope::NoticesRead]);
        let other = TenantId::new("t_2").unwrap();
        let op = Operation::UpdateSubscription;
        let foreign = p.authorize_on(op, &other);
        assert_eq!(foreign, Err(AuthzError::ForeignTenant { operation: op }));
        let own = p.authorize_on(op, &p.tenant_id);
        assert!(matches!(own, Err(AuthzError::MissingScope { .. })));
        assert_eq!(p.authorize_on(Operation::ReadNotices, &p.tenant_id), Ok(()));
    }
}
