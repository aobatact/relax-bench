//! `Authorization` ヘッダから主体を求める。

use relay_model::{ApiKey, ApiKeyId, ApiKeyStatus, NewApiKey, TenantId, UserId};

use crate::error::AuthError;
use crate::header::parse_bearer;
use crate::key::{KEY_RANDOM_BYTES, KeyHasher, ParsedKey};
use crate::lookup::{ApiKeyLookup, TenantLookup};
use crate::principal::Principal;

/// API キーで要求を認証する。
pub struct Authenticator<S> {
    store: S,
    hasher: KeyHasher,
}

impl<S> Authenticator<S>
where
    S: ApiKeyLookup + TenantLookup,
{
    pub fn new(store: S, hasher: KeyHasher) -> Self {
        Self { store, hasher }
    }

    pub fn store(&self) -> &S {
        &self.store
    }

    /// `Authorization` ヘッダの値から主体を求める。`now` は UNIX 時刻（ミリ秒）。
    ///
    /// キーの状態（失効、期限切れ）を先に、テナントの状態を後に確かめる。
    /// 失効したキーで停止中のテナントを探れないようにするため。
    pub async fn authenticate(
        &self,
        authorization: Option<&str>,
        now: u64,
    ) -> Result<Principal, AuthError> {
        let token = parse_bearer(authorization)?;
        let key = ParsedKey::parse(token)?;
        let record = self.find_key(&key).await?;

        match record.status(now) {
            ApiKeyStatus::Active => {}
            ApiKeyStatus::Revoked => {
                return Err(AuthError::KeyRevoked {
                    key_id: record.id,
                    revoked_at: record.revoked_at.unwrap_or_default(),
                });
            }
            ApiKeyStatus::Expired => {
                return Err(AuthError::KeyExpired {
                    key_id: record.id,
                    expired_at: record.expires_at.unwrap_or_default(),
                });
            }
        }

        let tenant = self
            .store
            .find_tenant(&record.tenant_id)
            .await?
            .ok_or_else(|| AuthError::TenantNotFound {
                tenant_id: record.tenant_id.clone(),
            })?;
        if !tenant.is_active() {
            return Err(AuthError::TenantSuspended {
                tenant_id: tenant.id,
            });
        }

        Ok(Principal::new(&tenant, &record))
    }

    /// ハッシュで記録を引き、保存されたハッシュと接頭辞が本当に一致するかを確かめる。
    ///
    /// 保存先はハッシュをキーに引くので通常は一致するが、索引の不整合などで
    /// 別のキーの記録が返っても通さないよう、定数時間で照合し直す。
    async fn find_key(&self, key: &ParsedKey) -> Result<ApiKey, AuthError> {
        let hash = self.hasher.hash(key);
        let record = self
            .store
            .find_by_hash(&hash)
            .await?
            .ok_or(AuthError::UnknownKey)?;
        if !self.hasher.verify(key, &record.key_hash)
            || record.display_prefix != key.display_prefix()
        {
            return Err(AuthError::UnknownKey);
        }
        Ok(record)
    }

    /// 新しいキーを発行する。返したキーの文字列は利用者に一度だけ見せ、記録だけを保存する。
    pub fn issue(
        &self,
        random: &[u8; KEY_RANDOM_BYTES],
        id: ApiKeyId,
        tenant_id: TenantId,
        input: NewApiKey,
        created_by: UserId,
        now: u64,
    ) -> (ApiKey, ParsedKey) {
        let generated = self.hasher.generate(random);
        let record = ApiKey::issue(
            id,
            tenant_id,
            input,
            generated.hash,
            generated.key.display_prefix(),
            created_by,
            now,
        );
        (record, generated.key)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use relay_model::{NewTenant, Plan, Scope, Tenant};

    use super::*;
    use crate::header::HeaderError;
    use crate::key::KeyError;
    use crate::lookup::LookupError;
    use crate::memory::MemoryAuthStore;
    use crate::operation::Operation;

    const NOW: u64 = 1_700_000_000_000;

    fn tenant_id() -> TenantId {
        TenantId::new("t_acme").unwrap()
    }

    fn tenant() -> Tenant {
        Tenant::new(
            tenant_id(),
            NewTenant {
                name: "Example".into(),
                plan: Plan::Standard,
            },
            0,
        )
    }

    fn auth() -> Authenticator<MemoryAuthStore> {
        let store = MemoryAuthStore::default();
        store.put_tenant(tenant());
        Authenticator::new(store, KeyHasher::new(b"test-pepper".to_vec()))
    }

    /// キーを発行して保存し、`Authorization` ヘッダの値を返す。
    fn issue(
        auth: &Authenticator<MemoryAuthStore>,
        seed: u8,
        scopes: &[Scope],
        expires_at: Option<u64>,
    ) -> String {
        let (record, key) = auth.issue(
            &[seed; KEY_RANDOM_BYTES],
            ApiKeyId::new(format!("k_{seed}")).unwrap(),
            tenant_id(),
            NewApiKey {
                name: "ci".into(),
                scopes: scopes.iter().copied().collect(),
                expires_at,
            },
            UserId::new("u_admin").unwrap(),
            NOW - 1_000,
        );
        auth.store().put_key(record);
        format!("Bearer {}", key.expose())
    }

    #[tokio::test]
    async fn authenticates_active_key() {
        let auth = auth();
        let header = issue(&auth, 1, &[Scope::ChannelsWrite], None);
        let p = auth.authenticate(Some(&header), NOW).await.unwrap();
        assert_eq!(p.tenant_id, tenant_id());
        assert_eq!(p.plan, Plan::Standard);
        assert_eq!(p.key_id.as_str(), "k_1");
        assert_eq!(p.scopes, BTreeSet::from([Scope::ChannelsWrite]));
        assert_eq!(p.authorize(Operation::CreateChannel), Ok(()));
        assert!(p.authorize(Operation::ReadAuditLog).is_err());
    }

    #[tokio::test]
    async fn malformed_or_unknown_credentials() {
        let auth = auth();
        issue(&auth, 1, &[Scope::Admin], None);
        let other = KeyHasher::new(b"x".to_vec()).generate(&[2; KEY_RANDOM_BYTES]);
        let unknown = format!("Bearer {}", other.key.expose());
        let cases = [
            (None, AuthError::Header(HeaderError::Missing)),
            (Some("Bearer tok"), KeyError.into()),
            (Some(unknown.as_str()), AuthError::UnknownKey),
        ];
        for (header, want) in cases {
            assert_eq!(auth.authenticate(header, NOW).await, Err(want));
        }
    }

    /// 保存先が別のキーの記録を返しても通さない。
    #[tokio::test]
    async fn mismatched_record_is_rejected() {
        let auth = auth();
        let header = issue(&auth, 4, &[Scope::Admin], None);
        let mut record = auth.store().key(&ApiKeyId::new("k_4").unwrap()).unwrap();
        record.display_prefix = "rk_00000000".into();
        auth.store().put_key(record);
        let result = auth.authenticate(Some(&header), NOW).await;
        assert_eq!(result, Err(AuthError::UnknownKey));
    }

    #[tokio::test]
    async fn key_states_are_distinguished() {
        let auth = auth();
        let revoked = issue(&auth, 5, &[Scope::Admin], None);
        let mut record = auth.store().key(&ApiKeyId::new("k_5").unwrap()).unwrap();
        record.revoke(NOW - 10).unwrap();
        auth.store().put_key(record);
        let key_id = ApiKeyId::new("k_5").unwrap();
        let revoked_at = NOW - 10;
        let want = AuthError::KeyRevoked { key_id, revoked_at };
        assert_eq!(auth.authenticate(Some(&revoked), NOW).await, Err(want));

        let expiring = issue(&auth, 6, &[Scope::Admin], Some(NOW));
        assert!(auth.authenticate(Some(&expiring), NOW - 1).await.is_ok());
        let key_id = ApiKeyId::new("k_6").unwrap();
        let want = AuthError::KeyExpired {
            key_id,
            expired_at: NOW,
        };
        assert_eq!(auth.authenticate(Some(&expiring), NOW).await, Err(want));
    }

    #[tokio::test]
    async fn tenant_states_are_distinguished() {
        let auth = auth();
        let header = issue(&auth, 7, &[Scope::Admin], None);
        let mut t = tenant();
        t.suspend(NOW - 5).unwrap();
        auth.store().put_tenant(t);
        let want = AuthError::TenantSuspended {
            tenant_id: tenant_id(),
        };
        assert_eq!(auth.authenticate(Some(&header), NOW).await, Err(want));

        let orphan = Authenticator::new(MemoryAuthStore::default(), KeyHasher::new(b"p".to_vec()));
        let header = issue(&orphan, 8, &[Scope::Admin], None);
        let want = AuthError::TenantNotFound {
            tenant_id: tenant_id(),
        };
        assert_eq!(orphan.authenticate(Some(&header), NOW).await, Err(want));
    }

    #[tokio::test]
    async fn lookup_failure_is_unavailable() {
        let auth = auth();
        let header = issue(&auth, 9, &[Scope::Admin], None);
        auth.store().fail_next("ProvisionedThroughputExceeded");
        let want = LookupError::new("ProvisionedThroughputExceeded").into();
        assert_eq!(auth.authenticate(Some(&header), NOW).await, Err(want));
    }
}
