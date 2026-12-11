//! メモリ上に記録を持つ [`ApiKeyLookup`] と [`TenantLookup`] の実装。テストとローカルでの実行用。

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard};

use relay_model::{ApiKey, ApiKeyId, KeyHash, Tenant, TenantId};

use crate::lookup::{ApiKeyLookup, LookupError, TenantLookup};

#[derive(Debug, Default)]
struct State {
    keys: HashMap<KeyHash, ApiKey>,
    tenants: HashMap<TenantId, Tenant>,
    /// 次の読み出しを失敗させる。障害のときの振る舞いを試すために使う。
    fail_next: Option<String>,
}

/// メモリ上の認証用の記録。
#[derive(Debug, Default)]
pub struct MemoryAuthStore {
    state: Mutex<State>,
}

impl MemoryAuthStore {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn put_tenant(&self, tenant: Tenant) {
        self.lock().tenants.insert(tenant.id.clone(), tenant);
    }

    pub fn put_key(&self, key: ApiKey) {
        self.lock().keys.insert(key.key_hash.clone(), key);
    }

    /// ID でキーを引く。
    pub fn key(&self, id: &ApiKeyId) -> Option<ApiKey> {
        self.lock().keys.values().find(|k| &k.id == id).cloned()
    }

    /// 次の 1 回の読み出しを `message` で失敗させる。
    pub fn fail_next(&self, message: impl Into<String>) {
        self.lock().fail_next = Some(message.into());
    }

    fn take_failure(state: &mut State) -> Result<(), LookupError> {
        match state.fail_next.take() {
            Some(m) => Err(LookupError::new(m)),
            None => Ok(()),
        }
    }
}

impl ApiKeyLookup for MemoryAuthStore {
    async fn find_by_hash(&self, hash: &KeyHash) -> Result<Option<ApiKey>, LookupError> {
        let mut state = self.lock();
        Self::take_failure(&mut state)?;
        Ok(state.keys.get(hash).cloned())
    }
}

impl TenantLookup for MemoryAuthStore {
    async fn find_tenant(&self, id: &TenantId) -> Result<Option<Tenant>, LookupError> {
        let mut state = self.lock();
        Self::take_failure(&mut state)?;
        Ok(state.tenants.get(id).cloned())
    }
}
