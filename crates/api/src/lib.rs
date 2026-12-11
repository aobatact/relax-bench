//! Lambda のハンドラ。
//!
//! - `POST /notices`: 署名を検証し、保存して、転送キューに積む
//! - `GET /channels/{id}/notices?limit=&cursor=`: 新しい順に返す
//! - `/v1/...`: 管理用の API。`Authorization: Bearer <API キー>` で認証する。
//!   [`AppState::with_admin`] で [`AdminServices`] を渡したときだけ使え、渡していなければ 503 を返す
//!
//! パスとメソッドの対応は [`router`]、エラーからステータスへの対応は [`ApiError`] にまとめる。
//! どのリクエストも `relay-telemetry` の `request` span の中で処理する。

pub mod admin;
mod notices;
pub mod response;
pub mod router;

use std::sync::atomic::{AtomicU64, Ordering};

use lambda_http::http::header::{ALLOW, HeaderValue};
use lambda_http::http::StatusCode;
use lambda_http::{Body, Request, RequestExt, Response};
use relay_aws::ForwardQueue;
use relay_domain::NoticeId;
use relay_store::NoticeStore;
use relay_telemetry::{RequestContext, record_status, request_span};
use tracing::Instrument;

pub use admin::{AdminServices, AuthStore, RandomSource};
pub use notices::{ListQuery, parse_query};
pub use response::ApiError;
pub use router::{Endpoint, RouteError, route};

use response::{error, json};
use router::Matched;

pub const SIGNATURE_HEADER: &str = "x-relay-signature";
/// 応答につける、リクエスト ID のヘッダ。
pub const REQUEST_ID_HEADER: &str = "x-request-id";

pub struct AppState {
    pub store: NoticeStore,
    pub queue: ForwardQueue,
    pub secret: Vec<u8>,
    pub clock: fn() -> u64,
    seq: AtomicU64,
    admin: Option<AdminServices>,
}

impl AppState {
    pub fn new(store: NoticeStore, queue: ForwardQueue, secret: Vec<u8>, clock: fn() -> u64) -> Self {
        Self {
            store,
            queue,
            secret,
            clock,
            seq: AtomicU64::new(0),
            admin: None,
        }
    }

    /// 管理用の API を有効にする。
    pub fn with_admin(mut self, admin: AdminServices) -> Self {
        self.admin = Some(admin);
        self
    }

    pub fn admin(&self) -> Option<&AdminServices> {
        self.admin.as_ref()
    }

    fn next_seq(&self) -> u64 {
        self.seq.fetch_add(1, Ordering::Relaxed)
    }

    fn next_id(&self, now: u64) -> NoticeId {
        let n = self.next_seq();
        NoticeId::new(format!("n_{now:x}-{n}")).expect("generated id is valid")
    }
}

pub(crate) fn body_bytes(req: &Request) -> &[u8] {
    match req.body() {
        Body::Text(s) => s.as_bytes(),
        Body::Binary(b) => b,
        _ => &[],
    }
}

pub(crate) fn header<'r>(req: &'r Request, name: &str) -> Option<&'r str> {
    req.headers().get(name).and_then(|v| v.to_str().ok())
}

/// Lambda の要求 ID。なければクライアントの付けた ID、それもなければ自分で振る。
fn request_id(state: &AppState, req: &Request) -> String {
    if let Some(ctx) = req.lambda_context_ref() {
        return ctx.request_id.clone();
    }
    let given = header(req, REQUEST_ID_HEADER)
        .filter(|v| !v.is_empty() && v.len() <= 64 && v.bytes().all(|b| b.is_ascii_graphic()));
    match given {
        Some(v) => v.to_string(),
        None => format!("req-{:x}-{}", (state.clock)(), state.next_seq()),
    }
}

pub async fn handle(state: &AppState, req: Request) -> Response<Body> {
    let request_id = request_id(state, &req);
    let mut ctx = RequestContext::new(&request_id, req.method().as_str(), req.uri().path());
    if let Some(trace) = header(&req, "x-amzn-trace-id") {
        ctx = ctx.with_trace_header(trace);
    }
    let span = request_span(&ctx);
    let mut resp = dispatch(state, req, &request_id).instrument(span.clone()).await;
    record_status(&span, resp.status().as_u16());
    if let Ok(v) = HeaderValue::from_str(&request_id) {
        resp.headers_mut().insert(REQUEST_ID_HEADER, v);
    }
    resp
}

async fn dispatch(state: &AppState, req: Request, request_id: &str) -> Response<Body> {
    let path = req.uri().path().trim_end_matches('/').to_string();
    let matched = match route(req.method(), &path) {
        Ok(m) => m,
        Err(RouteError::NotFound) => return error(StatusCode::NOT_FOUND, "not_found", path),
        Err(RouteError::MethodNotAllowed(allowed)) => {
            let allowed: Vec<&str> = allowed.iter().map(|m| m.as_str()).collect();
            let mut resp = error(
                StatusCode::METHOD_NOT_ALLOWED,
                "method_not_allowed",
                format!("{} {path} is not supported", req.method()),
            );
            let allow = HeaderValue::from_str(&allowed.join(", ")).expect("method names are ascii");
            resp.headers_mut().insert(ALLOW, allow);
            return resp;
        }
    };
    match matched.endpoint {
        Endpoint::Health => json(StatusCode::OK, &serde_json::json!({"ok": true})),
        Endpoint::PostNotice => notices::post_notice(state, &req).await,
        Endpoint::ListNotices => {
            let query = req.uri().query().unwrap_or("");
            notices::list_notices(state, matched.param(0), query).await
        }
        _ => admin_request(state, &req, &matched, request_id).await,
    }
}

async fn admin_request(
    state: &AppState,
    req: &Request,
    matched: &Matched<'_>,
    request_id: &str,
) -> Response<Body> {
    let Some(admin) = &state.admin else {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "admin_api_disabled",
            "the admin api is not configured",
        );
    };
    let now = (state.clock)();
    match admin::handle(admin, req, matched, request_id, now).await {
        Ok(resp) => resp,
        Err(e) => e.into_response(),
    }
}
