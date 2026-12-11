//! 管理用の API（`/v1/...`）。
//!
//! 要求ごとに次の順で処理する。
//!
//! 1. `Authorization: Bearer <API キー>` を [`Authenticator`] で検証し、[`Principal`] を得る
//! 2. 操作ごとに認可する。個別のリソースは読んでから [`Principal::authorize_on`] で持ち主を確かめる
//! 3. 作成系は `Idempotency-Key` があれば [`IdempotencyStore`] で重複を防ぐ
//! 4. 変更系は監査イベントを記録する
//!
//! 使うリポジトリやレジストリは [`AdminServices`] にまとめ、[`crate::AppState::with_admin`] で渡す。

mod api_keys;
mod audit;
mod channels;
mod deliveries;
mod store;
mod subscriptions;
mod templates;
pub mod views;

use std::future::Future;
use std::sync::Arc;

use aws_sdk_dynamodb::Client;
use lambda_http::http::StatusCode;
use lambda_http::{Body, Request, Response};
use relay_auth::{
    ApiKeyLookup, AuthError, Authenticator, HeaderError, KeyHasher, LookupError, MemoryAuthStore,
    Operation, Principal, TenantLookup,
};
use relay_dynamo::{
    AuditRepo, ChannelRepo, Claim, DeliveryRepo, IdempotencyStore, RepoError, StoredResponse,
    SubscriptionRepo, Table, TemplateRepo, TenantRepo,
};
use relay_model::{
    ApiKey, AuditAction, AuditEvent, AuditTarget, KeyHash, ModelId, PageCursor, PageRequest,
    Tenant, TenantId, UserId,
};
use relay_telemetry::{AuthorizationDenied, DenyReason, emit};
use relay_template::TemplateRegistry;
use serde::de::DeserializeOwned;

use crate::response::ApiError;
use crate::router::{Endpoint, Matched};
use crate::{body_bytes, header};

pub use store::AdminStore;

/// 乱数でバッファを埋める関数。ID と API キーの生成に使う。テストでは決まった値を返すものに替える。
pub type RandomSource = fn(&mut [u8]);

/// OS の乱数（`/dev/urandom`）。Lambda の実行環境では必ず読める。
pub fn os_random(buf: &mut [u8]) {
    use std::io::Read;
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(buf))
        .expect("/dev/urandom is readable");
}

/// 冪等性のキーのヘッダ。
pub const IDEMPOTENCY_HEADER: &str = "idempotency-key";
/// 保存した応答を返したときにつけるヘッダ。
pub const REPLAYED_HEADER: &str = "idempotent-replayed";
const MAX_IDEMPOTENCY_KEY_LEN: usize = 128;

/// 認証に使う、API キーとテナントの記録の保存先。
///
/// `Authenticator` は保存先の型で決まるので、本番の DynamoDB とテスト用のメモリを列挙で切り替える。
pub enum AuthStore {
    Dynamo(TenantRepo),
    Memory(Arc<MemoryAuthStore>),
}

impl ApiKeyLookup for AuthStore {
    async fn find_by_hash(&self, hash: &KeyHash) -> Result<Option<ApiKey>, LookupError> {
        match self {
            Self::Dynamo(repo) => repo
                .find_api_key_by_hash(hash)
                .await
                .map_err(|e| LookupError::new(e.to_string())),
            Self::Memory(store) => store.find_by_hash(hash).await,
        }
    }
}

impl TenantLookup for AuthStore {
    async fn find_tenant(&self, id: &TenantId) -> Result<Option<Tenant>, LookupError> {
        match self {
            Self::Dynamo(repo) => match repo.get(id).await {
                Ok(t) => Ok(Some(t)),
                Err(RepoError::NotFound { .. }) => Ok(None),
                Err(e) => Err(LookupError::new(e.to_string())),
            },
            Self::Memory(store) => store.find_tenant(id).await,
        }
    }
}

/// 管理用の API が使うサービス。
pub struct AdminServices {
    pub channels: ChannelRepo,
    pub subscriptions: SubscriptionRepo,
    pub templates: TemplateRepo,
    pub deliveries: DeliveryRepo,
    pub audit: AuditRepo,
    pub tenants: TenantRepo,
    pub idempotency: IdempotencyStore,
    pub authenticator: Authenticator<AuthStore>,
    /// プレビューで、保存したテンプレートと並べて今の既定の形を見せるのに使う。
    pub registry: TemplateRegistry,
    store: AdminStore,
    random: RandomSource,
}

impl AdminServices {
    /// 冪等性のキーを覚えておく時間の既定（24 時間）。
    pub const DEFAULT_IDEMPOTENCY_TTL_MS: u64 = 24 * 60 * 60 * 1000;

    /// 1 つのテーブルにすべてのリポジトリを置く。認証も同じテーブルの API キーを引く。
    pub fn new(client: Client, table: impl Into<String>, hasher: KeyHasher) -> Self {
        let table = Table::new(client.clone(), table);
        let tenants = TenantRepo::new(table.clone());
        Self {
            channels: ChannelRepo::new(table.clone()),
            subscriptions: SubscriptionRepo::new(table.clone()),
            templates: TemplateRepo::new(table.clone()),
            deliveries: DeliveryRepo::new(table.clone()),
            audit: AuditRepo::new(table.clone()),
            idempotency: IdempotencyStore::new(table.clone(), Self::DEFAULT_IDEMPOTENCY_TTL_MS),
            authenticator: Authenticator::new(AuthStore::Dynamo(tenants.clone()), hasher),
            tenants,
            registry: TemplateRegistry::default(),
            store: AdminStore::new(client, table.name()),
            random: os_random,
        }
    }

    /// 認証の保存先を替える。ローカルでの実行やテストでメモリの記録を使うときに。
    pub fn with_auth_store(mut self, store: AuthStore, hasher: KeyHasher) -> Self {
        self.authenticator = Authenticator::new(store, hasher);
        self
    }

    pub fn with_registry(mut self, registry: TemplateRegistry) -> Self {
        self.registry = registry;
        self
    }

    /// 冪等性のキーの保存先を替える（覚えておく時間を変えるときなど）。
    pub fn with_idempotency(mut self, store: IdempotencyStore) -> Self {
        self.idempotency = store;
        self
    }

    pub fn with_random(mut self, random: RandomSource) -> Self {
        self.random = random;
        self
    }
}

/// 認証済みの 1 件の要求。ハンドラはこれを受け取る。
pub(crate) struct Ctx<'a> {
    pub svc: &'a AdminServices,
    pub req: &'a Request,
    pub principal: Principal,
    pub now: u64,
    pub request_id: &'a str,
}

impl Ctx<'_> {
    pub fn tenant(&self) -> &TenantId {
        &self.principal.tenant_id
    }

    /// 新しい ID。本体は時刻と乱数の 16 進（`c_18bcfe56800-3fa94b0c2d1e` など）。
    pub fn new_id<T: ModelId>(&self) -> T {
        let mut random = [0u8; 6];
        (self.svc.random)(&mut random);
        let random: String = random.iter().map(|b| format!("{b:02x}")).collect();
        T::from_body(&format!("{:x}-{random}", self.now)).expect("generated id is valid")
    }

    /// API キーで作ったものの作成者。キーの ID から作る利用者 ID。
    pub fn author(&self) -> UserId {
        UserId::new(format!("u_{}", self.principal.key_id.body())).expect("key id body is a valid user id body")
    }

    fn deny(&self, reason: DenyReason) {
        emit(&AuthorizationDenied {
            reason,
            principal: Some(self.principal.key_id.as_str()),
            credential: None,
            resource: self.req.uri().path(),
        });
    }

    /// テナント全体に対する操作（一覧や作成）を認可する。
    pub fn authorize(&self, operation: Operation) -> Result<(), ApiError> {
        self.principal.authorize(operation).map_err(|e| {
            self.deny(DenyReason::Forbidden);
            e.into()
        })
    }

    /// `owner` のテナントのリソースに対する操作を認可する。
    pub fn authorize_on(&self, operation: Operation, owner: &TenantId) -> Result<(), ApiError> {
        self.principal.authorize_on(operation, owner).map_err(|e| {
            self.deny(DenyReason::Forbidden);
            e.into()
        })
    }

    /// 本文を JSON として読む。
    pub fn body<T: DeserializeOwned>(&self) -> Result<T, ApiError> {
        serde_json::from_slice(body_bytes(self.req)).map_err(|e| ApiError::bad_request("bad_json", e))
    }

    /// クエリ文字列の `limit` と `cursor`。値の範囲とカーソルの中身はリポジトリが検証する。
    pub fn page(&self) -> Result<PageRequest, ApiError> {
        parse_page(self.req.uri().query().unwrap_or(""))
    }

    /// 監査イベントを作る。差分は呼び出し側で足す。
    pub fn event(&self, action: AuditAction, target: AuditTarget) -> AuditEvent {
        AuditEvent::new(
            self.new_id(),
            self.tenant().clone(),
            self.principal.actor(),
            action,
            target,
            self.now,
        )
        .expect("handlers pair actions with matching targets")
        .with_request_id(self.request_id)
    }

    /// 単独の監査イベントを書く。変更はもう済んでいるので、失敗しても要求は失敗にしない。
    pub async fn record(&self, event: AuditEvent) {
        if let Err(e) = self.svc.audit.record(&event).await {
            tracing::error!(error = %e, action = %event.action, "failed to record audit event");
        }
    }
}

pub(crate) fn parse_page(query: &str) -> Result<PageRequest, ApiError> {
    let mut page = PageRequest::default();
    for pair in query.split('&').filter(|p| !p.is_empty()) {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        match k {
            "limit" => {
                let n = v
                    .parse()
                    .map_err(|_| ApiError::bad_request("bad_query", format!("limit must be a number: {v}")))?;
                page.limit = Some(n);
            }
            "cursor" => page.cursor = Some(PageCursor::from(v.to_string())),
            _ => return Err(ApiError::bad_request("bad_query", format!("unknown parameter: {k}"))),
        }
    }
    Ok(page)
}

fn deny_reason(e: &AuthError) -> DenyReason {
    match e {
        AuthError::Header(HeaderError::Missing) => DenyReason::MissingCredential,
        AuthError::KeyExpired { .. } | AuthError::KeyRevoked { .. } => DenyReason::Expired,
        AuthError::TenantSuspended { .. } => DenyReason::Forbidden,
        _ => DenyReason::BadSignature,
    }
}

pub(crate) async fn handle(
    svc: &AdminServices,
    req: &Request,
    matched: &Matched<'_>,
    request_id: &str,
    now: u64,
) -> Result<Response<Body>, ApiError> {
    let authorization = header(req, "authorization");
    let principal = match svc.authenticator.authenticate(authorization, now).await {
        Ok(p) => p,
        Err(e) => {
            if !matches!(e, AuthError::Lookup(_)) {
                emit(&AuthorizationDenied {
                    reason: deny_reason(&e),
                    principal: None,
                    credential: authorization,
                    resource: req.uri().path(),
                });
            }
            return Err(e.into());
        }
    };
    tracing::Span::current().record("sender", principal.key_id.as_str());
    let ctx = Ctx {
        svc,
        req,
        principal,
        now,
        request_id,
    };
    let p = |i| matched.param(i);
    use Endpoint::*;
    match matched.endpoint {
        ListChannels => channels::list(&ctx).await,
        CreateChannel => idempotent(&ctx, channels::create(&ctx)).await,
        GetChannel => channels::get(&ctx, p(0)).await,
        UpdateChannel => channels::update(&ctx, p(0)).await,
        ArchiveChannel => channels::archive(&ctx, p(0)).await,
        ListSubscriptions => subscriptions::list(&ctx, p(0)).await,
        CreateSubscription => idempotent(&ctx, subscriptions::create(&ctx, p(0))).await,
        GetSubscription => subscriptions::get(&ctx, p(0), p(1)).await,
        UpdateSubscription => subscriptions::update(&ctx, p(0), p(1)).await,
        DeleteSubscription => subscriptions::delete(&ctx, p(0), p(1)).await,
        CreateTemplate => idempotent(&ctx, templates::create(&ctx)).await,
        GetTemplate => templates::latest(&ctx, p(0)).await,
        ListTemplateVersions => templates::versions(&ctx, p(0)).await,
        ReviseTemplate => idempotent(&ctx, templates::revise(&ctx, p(0))).await,
        PreviewTemplate => templates::preview(&ctx, p(0)).await,
        GetDelivery => deliveries::get(&ctx, p(0)).await,
        RedriveDelivery => deliveries::redrive(&ctx, p(0)).await,
        ListAuditEvents => audit::list(&ctx).await,
        ListTargetAuditEvents => audit::list_by_target(&ctx, p(0), p(1)).await,
        CreateApiKey => api_keys::issue(&ctx).await,
        RevokeApiKey => api_keys::revoke(&ctx, p(0)).await,
        Health | PostNotice | ListNotices => unreachable!("not an admin endpoint"),
    }
}

/// パスの ID を読む。形が違えば、どのみち存在しないので 404 にする。
pub(crate) fn path_id<T: ModelId>(raw: &str) -> Result<T, ApiError> {
    raw.parse()
        .map_err(|_| ApiError::new(StatusCode::NOT_FOUND, "not_found", format!("{} {raw} was not found", T::KIND)))
}

fn idempotency_key(req: &Request) -> Result<Option<&str>, ApiError> {
    let Some(key) = header(req, IDEMPOTENCY_HEADER) else {
        return Ok(None);
    };
    let valid = !key.is_empty()
        && key.len() <= MAX_IDEMPOTENCY_KEY_LEN
        && key.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.:".contains(&b));
    if !valid {
        return Err(ApiError::bad_request(
            "bad_idempotency_key",
            format!("{IDEMPOTENCY_HEADER} must be 1 to {MAX_IDEMPOTENCY_KEY_LEN} characters of [A-Za-z0-9-_.:]"),
        ));
    }
    Ok(Some(key))
}

/// 同じキーで中身の違う要求を見分けるための、メソッド、パス、本文のハッシュ。
fn fingerprint(req: &Request) -> String {
    let mut data = format!("{}\n{}\n", req.method(), req.uri().path()).into_bytes();
    data.extend_from_slice(body_bytes(req));
    let mac = relay_crypto::hmac_sha256(b"relay-idempotency", &data);
    mac.iter().map(|b| format!("{b:02x}")).collect()
}

fn replay(stored: StoredResponse) -> Response<Body> {
    Response::builder()
        .status(stored.status)
        .header("content-type", "application/json")
        .header(REPLAYED_HEADER, "true")
        .body(Body::Text(stored.body))
        .expect("valid response")
}

/// `Idempotency-Key` があれば、同じキーの 2 回目以降は 1 回目の応答を返す。
///
/// 成功した応答だけを残す。失敗したときはキーを手放し、直した要求を同じキーで送り直せるようにする。
pub(crate) async fn idempotent(
    ctx: &Ctx<'_>,
    run: impl Future<Output = Result<Response<Body>, ApiError>>,
) -> Result<Response<Body>, ApiError> {
    let Some(key) = idempotency_key(ctx.req)? else {
        return run.await;
    };
    let store = &ctx.svc.idempotency;
    match store.begin(ctx.tenant(), key, &fingerprint(ctx.req), ctx.now).await {
        Ok(Claim::Acquired) => {}
        Ok(Claim::InProgress) => {
            return Err(ApiError::conflict(
                "idempotency_in_progress",
                "a request with the same idempotency key is in progress",
            ));
        }
        Ok(Claim::Completed(stored)) => return Ok(replay(stored)),
        Err(RepoError::Conflict { .. }) => {
            return Err(ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "idempotency_key_reused",
                "the idempotency key was used for a different request",
            ));
        }
        Err(e) => return Err(e.into()),
    }
    let result = run.await;
    match &result {
        Ok(resp) if resp.status().is_success() => {
            let body = match resp.body() {
                Body::Text(s) => s.clone(),
                _ => String::new(),
            };
            let stored = StoredResponse {
                status: resp.status().as_u16(),
                body,
            };
            if let Err(e) = store.complete(ctx.tenant(), key, &stored).await {
                tracing::warn!(error = %e, "failed to store idempotent response");
            }
        }
        _ => {
            if let Err(e) = store.release(ctx.tenant(), key).await {
                tracing::warn!(error = %e, "failed to release idempotency key");
            }
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use lambda_http::http::Request as HttpRequest;

    fn request(method: &str, path: &str, body: &str) -> Request {
        HttpRequest::builder()
            .method(method)
            .uri(path)
            .body(Body::Text(body.into()))
            .unwrap()
    }

    #[test]
    fn page_query() {
        assert_eq!(parse_page("").unwrap(), PageRequest::default());
        let page = parse_page("limit=5&cursor=abc").unwrap();
        assert_eq!(page.limit, Some(5));
        assert_eq!(page.cursor.unwrap().as_str(), "abc");
        assert_eq!(parse_page("limit=x").unwrap_err().code(), "bad_query");
        assert_eq!(parse_page("order=asc").unwrap_err().code(), "bad_query");
    }

    #[test]
    fn fingerprint_covers_method_path_and_body() {
        let a = fingerprint(&request("POST", "/v1/channels", "{}"));
        assert_eq!(a, fingerprint(&request("POST", "/v1/channels", "{}")));
        assert_ne!(a, fingerprint(&request("POST", "/v1/channels", "{ }")));
        assert_ne!(a, fingerprint(&request("POST", "/v1/templates", "{}")));
        assert_eq!(a.len(), 64);
    }

    #[test]
    fn idempotency_key_format() {
        let mut req = request("POST", "/v1/channels", "{}");
        assert_eq!(idempotency_key(&req).unwrap(), None);
        req.headers_mut().insert(IDEMPOTENCY_HEADER, "order-1:a".parse().unwrap());
        assert_eq!(idempotency_key(&req).unwrap(), Some("order-1:a"));
        req.headers_mut().insert(IDEMPOTENCY_HEADER, "has space".parse().unwrap());
        assert_eq!(idempotency_key(&req).unwrap_err().code(), "bad_idempotency_key");
    }

    #[test]
    fn path_ids_that_do_not_parse_are_not_found() {
        let e = path_id::<TenantId>("nope").unwrap_err();
        assert_eq!(e.status(), StatusCode::NOT_FOUND);
    }
}
