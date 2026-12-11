//! API のハンドラに渡すリクエストを作り、返ってきたレスポンスを読む。

use lambda_http::http::{Method, Request as HttpRequest, StatusCode};
use lambda_http::{Body, Request, Response};
use serde_json::Value;

/// 署名のヘッダ。`relay_api::SIGNATURE_HEADER` と同じ値。
///
/// `relay-api` のテストからこのクレートを使うので、循環しないよう定数を自前で持つ。
pub const SIGNATURE_HEADER: &str = "x-relay-signature";

/// API の Webhook の署名に使う、テストの共有シークレット。
pub const TEST_SECRET: &[u8] = b"test-secret";

/// API のリクエストのビルダー。本文があれば、既定で [`TEST_SECRET`] で署名する。
#[derive(Debug, Clone)]
pub struct ApiRequest {
    method: Method,
    /// クエリ文字列を含めてよい。
    uri: String,
    headers: Vec<(String, String)>,
    body: Option<String>,
    /// 本文に署名するシークレット。`None` なら署名のヘッダをつけない。
    secret: Option<Vec<u8>>,
}

impl ApiRequest {
    pub fn new(method: Method, uri: &str) -> Self {
        Self {
            method,
            uri: uri.into(),
            headers: Vec::new(),
            body: None,
            secret: Some(TEST_SECRET.to_vec()),
        }
    }

    pub fn post(uri: &str) -> Self {
        Self::new(Method::POST, uri)
    }

    pub fn header(mut self, name: &str, value: impl Into<String>) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }

    pub fn bearer(self, token: &str) -> Self {
        self.header("authorization", format!("Bearer {token}"))
    }

    pub fn json(self, body: &Value) -> Self {
        self.header("content-type", "application/json")
            .text(body.to_string())
    }

    /// 本文を文字列のまま入れる。JSON として壊れた本文を試すときに使う。
    pub fn text(mut self, body: impl Into<String>) -> Self {
        self.body = Some(body.into());
        self
    }

    /// 別のシークレットで署名する。
    pub fn signed_with(mut self, secret: &[u8]) -> Self {
        self.secret = Some(secret.to_vec());
        self
    }

    /// 署名のヘッダをつけない。壊れた署名は、これに [`ApiRequest::header`] でつけて試す。
    pub fn unsigned(mut self) -> Self {
        self.secret = None;
        self
    }

    pub fn build(self) -> Request {
        let mut b = HttpRequest::builder().method(self.method).uri(self.uri);
        for (name, value) in &self.headers {
            b = b.header(name, value);
        }
        if let (Some(secret), Some(body)) = (&self.secret, &self.body) {
            b = b.header(
                SIGNATURE_HEADER,
                relay_crypto::sign(secret, body.as_bytes()),
            );
        }
        let body = self.body.map_or(Body::Empty, Body::Text);
        b.body(body).expect("valid test request")
    }
}

/// 本文のない GET。`uri` にはクエリ文字列を含めてよい。
pub fn get(uri: &str) -> Request {
    ApiRequest::new(Method::GET, uri).build()
}

/// [`TEST_SECRET`] で署名した JSON の POST。
pub fn signed_post(uri: &str, body: &Value) -> Request {
    ApiRequest::post(uri).json(body).build()
}

/// レスポンスの本文を JSON として読む。テキストでもバイナリでもよい。
#[track_caller]
pub fn body_json(resp: &Response<Body>) -> Value {
    let bytes: &[u8] = match resp.body() {
        Body::Text(s) => s.as_bytes(),
        Body::Binary(b) => b,
        other => panic!("unexpected body: {other:?}"),
    };
    serde_json::from_slice(bytes).unwrap_or_else(|e| {
        panic!(
            "response is not json ({e}): {}",
            String::from_utf8_lossy(bytes)
        )
    })
}

/// ステータスとエラーの種類（`{"error": ...}`）を確かめる。違えば本文を添えて panic する。
#[track_caller]
pub fn assert_error(resp: &Response<Body>, status: StatusCode, error: &str) {
    let body = body_json(resp);
    assert_eq!(resp.status(), status, "unexpected status, body: {body}");
    assert_eq!(body["error"], error, "unexpected error, body: {body}");
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn signature(req: &Request) -> Option<&str> {
        req.headers()
            .get(SIGNATURE_HEADER)
            .map(|v| v.to_str().unwrap())
    }

    #[test]
    fn signed_post_signs_the_body() {
        let req = signed_post("/notices", &json!({"text": "hi"}));
        let Body::Text(body) = req.body() else {
            panic!("no text body")
        };
        let sig = signature(&req).unwrap();
        assert_eq!(
            relay_crypto::verify(TEST_SECRET, body.as_bytes(), sig),
            Ok(())
        );
        assert_eq!(req.headers()["content-type"], "application/json");
    }

    #[test]
    fn signature_variants() {
        let req = ApiRequest::post("/n").text("{}").signed_with(b"other");
        let req = req.build();
        assert!(relay_crypto::verify(TEST_SECRET, b"{}", signature(&req).unwrap()).is_err());
        let req = ApiRequest::post("/n").text("{}").unsigned().build();
        assert_eq!(signature(&req), None);
        let req = ApiRequest::post("/n")
            .unsigned()
            .header(SIGNATURE_HEADER, "x");
        let req = req.bearer("tok").build();
        assert_eq!(signature(&req), Some("x"));
        assert_eq!(req.headers()["authorization"], "Bearer tok");
    }

    #[test]
    fn get_keeps_query_and_has_no_body() {
        let req = get("/channels/c_ops/notices?limit=2");
        assert_eq!(req.uri().path(), "/channels/c_ops/notices");
        assert_eq!(req.uri().query(), Some("limit=2"));
        assert_eq!(signature(&req), None);
        assert!(matches!(req.body(), Body::Empty));
    }

    fn response(status: StatusCode, body: Body) -> Response<Body> {
        Response::builder().status(status).body(body).unwrap()
    }

    #[test]
    fn reads_json_and_checks_errors() {
        let r = response(StatusCode::OK, Body::Binary(br#"{"a":2}"#.to_vec()));
        assert_eq!(body_json(&r)["a"], 2);
        let body = Body::Text(r#"{"error":"bad_signature","detail":""}"#.into());
        let r = response(StatusCode::UNAUTHORIZED, body);
        assert_error(&r, StatusCode::UNAUTHORIZED, "bad_signature");
    }
}
