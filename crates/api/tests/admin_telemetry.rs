//! リクエストの span と、認可の拒否のログ。
//!
//! ログの取り出しはスレッドごとの subscriber を使う。ほかのテストと同じプロセスで並行に走ると
//! コールサイトの関心のキャッシュが入れ替わって取りこぼすことがあるので、このファイルには 1 件だけ置く。

mod common;

use common::*;
use lambda_http::http::{Method, StatusCode};
use relay_model::Scope;

#[tokio::test]
async fn requests_run_in_a_span_and_denials_are_logged() {
    let (_guard, logs) = relay_telemetry::testing::capture_default();
    let h = harness(&[]);
    let token = h.key(&[Scope::AuditRead]);
    let resp = h.send(req(Method::POST, "/v1/channels", &token).text("{}")).await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    let denied = logs.events("authorization_denied");
    assert_eq!(denied.len(), 1, "{}", logs.text());
    assert_eq!(denied[0]["reason"], "forbidden");
    assert_eq!(denied[0]["spans"], serde_json::json!(["request"]));
    assert_eq!(denied[0]["path"], "/v1/channels");
    assert_eq!(denied[0]["sender"], denied[0]["principal"]);
}
