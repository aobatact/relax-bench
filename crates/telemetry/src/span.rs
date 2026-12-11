//! 共通のフィールドを持つ span。

use tracing::Span;
use tracing::field::Empty;

/// API のリクエストを表す span に載せる値。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RequestContext {
    /// API Gateway が付けるリクエスト ID
    pub request_id: String,
    /// X-Ray のトレース ID（`Root=` の値）
    pub trace_id: Option<String>,
    pub method: String,
    pub path: String,
}

impl RequestContext {
    pub fn new(
        request_id: impl Into<String>,
        method: impl Into<String>,
        path: impl Into<String>,
    ) -> Self {
        Self {
            request_id: request_id.into(),
            trace_id: None,
            method: method.into(),
            path: path.into(),
        }
    }

    /// `X-Amzn-Trace-Id` ヘッダ（または `_X_AMZN_TRACE_ID` 環境変数）の値からトレース ID を付ける。
    pub fn with_trace_header(mut self, header: &str) -> Self {
        self.trace_id = trace_root(header).map(str::to_string);
        self
    }
}

/// `Root=1-...;Parent=...;Sampled=1` から `Root` の値を取り出す。
pub fn trace_root(header: &str) -> Option<&str> {
    header
        .split(';')
        .filter_map(|kv| kv.trim().split_once('='))
        .find(|(k, _)| k.eq_ignore_ascii_case("root"))
        .map(|(_, v)| v)
        .filter(|v| !v.is_empty())
}

/// リクエスト 1 件の span。`status`、`sender`、`notice_id` は処理の途中で [`record_status`] などで埋める。
pub fn request_span(ctx: &RequestContext) -> Span {
    tracing::info_span!(
        "request",
        request_id = %ctx.request_id,
        trace_id = ctx.trace_id.as_deref(),
        method = %ctx.method,
        path = %ctx.path,
        status = Empty,
        sender = Empty,
        notice_id = Empty,
    )
}

/// キューのメッセージ 1 件を購読者へ配信する span。
pub fn delivery_span(message_id: &str, notice_id: &str, subscriber: &str, attempt: u32) -> Span {
    tracing::info_span!(
        "delivery",
        message_id = %message_id,
        notice_id = %notice_id,
        subscriber = %subscriber,
        attempt = attempt,
        status = Empty,
    )
}

/// 応答の HTTP ステータスを span に記録する。
pub fn record_status(span: &Span, status: u16) {
    span.record("status", status);
}

/// 認証で分かった送信者と、受け付けた通知の ID を記録する。
pub fn record_notice(span: &Span, sender: &str, notice_id: &str) {
    span.record("sender", sender);
    span.record("notice_id", notice_id);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::capture;

    #[test]
    fn トレース_id_を取り出す() {
        let h = "Root=1-5759e988-bd862e3fe1be46a994272793;Parent=53995c3f42cd8ad8;Sampled=1";
        assert_eq!(trace_root(h), Some("1-5759e988-bd862e3fe1be46a994272793"));
        assert_eq!(trace_root("Parent=1; root=1-abc"), Some("1-abc"));
        assert_eq!(trace_root("Root="), None);
        assert_eq!(trace_root("garbage"), None);
    }

    #[test]
    fn リクエストの_span_のフィールドがイベントに載る() {
        let ctx = RequestContext::new("req-42", "POST", "/notices").with_trace_header("Root=1-abc");
        let (_, logs) = capture(|| {
            let span = request_span(&ctx);
            let _g = span.enter();
            record_notice(&span, "u_alice", "n_01");
            record_status(&span, 202);
            tracing::info!("done");
        });
        let line = &logs.lines()[0];
        assert_eq!(line["request_id"], "req-42");
        assert_eq!(line["trace_id"], "1-abc");
        assert_eq!(line["method"], "POST");
        assert_eq!(line["path"], "/notices");
        assert_eq!(line["status"], 202);
        assert_eq!(line["sender"], "u_alice");
        assert_eq!(line["notice_id"], "n_01");
    }

    #[test]
    fn 埋めていないフィールドは出さない() {
        let (_, logs) = capture(|| {
            let span = delivery_span("m-1", "n_01", "sub_9", 3);
            let _g = span.enter();
            tracing::info!("start");
        });
        let line = &logs.lines()[0];
        assert_eq!(line["attempt"], 3);
        assert_eq!(line["subscriber"], "sub_9");
        assert!(line.get("status").is_none());
        assert_eq!(line["spans"], serde_json::json!(["delivery"]));
    }
}
