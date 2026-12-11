//! 1 行 1 イベントの JSON でログを書く `tracing-subscriber` のレイヤ。
//!
//! span のフィールドは外側から順にイベントのフィールドへ平らに混ぜる（内側が優先）。
//! 名前から秘密と分かるフィールドの値は [`REDACTED`] に置き換える。

use std::fmt;
use std::io::Write;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value};
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::{Event, Subscriber};
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::layer::{Context, Layer};
use tracing_subscriber::registry::LookupSpan;

use crate::redact::{REDACTED, is_sensitive_field};

/// イベントの JSON で、決まった意味を持つキー。span やイベントのフィールドはこれらを上書きしない。
const RESERVED: [&str; 5] = ["timestamp", "level", "target", "message", "spans"];

pub struct JsonLayer<W> {
    make_writer: W,
    static_fields: Map<String, Value>,
    with_timestamp: bool,
}

impl<W> JsonLayer<W>
where
    W: for<'w> MakeWriter<'w> + 'static,
{
    pub fn new(make_writer: W) -> Self {
        Self {
            make_writer,
            static_fields: Map::new(),
            with_timestamp: true,
        }
    }

    /// すべての行に付けるフィールド（サービス名、関数名など）。
    pub fn with_static_field(mut self, key: impl Into<String>, value: impl Into<Value>) -> Self {
        self.static_fields.insert(key.into(), value.into());
        self
    }

    /// 時刻を付けるか。Lambda では CloudWatch Logs が時刻を持つので省いてもよい。
    pub fn with_timestamp(mut self, on: bool) -> Self {
        self.with_timestamp = on;
        self
    }
}

/// span に貯めておくフィールド。
struct SpanFields(Map<String, Value>);

struct JsonVisitor<'a>(&'a mut Map<String, Value>);

impl JsonVisitor<'_> {
    fn insert(&mut self, field: &Field, value: Value) {
        let name = field.name();
        let value = if is_sensitive_field(name) {
            Value::from(REDACTED)
        } else {
            value
        };
        self.0.insert(name.to_string(), value);
    }
}

impl Visit for JsonVisitor<'_> {
    fn record_str(&mut self, field: &Field, value: &str) {
        self.insert(field, value.into());
    }

    fn record_bool(&mut self, field: &Field, value: bool) {
        self.insert(field, value.into());
    }

    fn record_i64(&mut self, field: &Field, value: i64) {
        self.insert(field, value.into());
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        self.insert(field, value.into());
    }

    fn record_f64(&mut self, field: &Field, value: f64) {
        self.insert(field, value.into());
    }

    fn record_error(&mut self, field: &Field, value: &(dyn std::error::Error + 'static)) {
        self.insert(field, value.to_string().into());
    }

    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        self.insert(field, format!("{value:?}").into());
    }
}

impl<S, W> Layer<S> for JsonLayer<W>
where
    S: Subscriber + for<'a> LookupSpan<'a>,
    W: for<'w> MakeWriter<'w> + 'static,
{
    fn on_new_span(&self, attrs: &Attributes<'_>, id: &Id, ctx: Context<'_, S>) {
        let Some(span) = ctx.span(id) else { return };
        let mut fields = Map::new();
        attrs.record(&mut JsonVisitor(&mut fields));
        span.extensions_mut().insert(SpanFields(fields));
    }

    fn on_record(&self, id: &Id, values: &Record<'_>, ctx: Context<'_, S>) {
        let Some(span) = ctx.span(id) else { return };
        let mut ext = span.extensions_mut();
        if let Some(SpanFields(fields)) = ext.get_mut::<SpanFields>() {
            values.record(&mut JsonVisitor(fields));
        }
    }

    fn on_event(&self, event: &Event<'_>, ctx: Context<'_, S>) {
        let meta = event.metadata();
        let mut line = Map::new();
        if self.with_timestamp {
            line.insert("timestamp".into(), rfc3339(SystemTime::now()).into());
        }
        line.insert("level".into(), meta.level().as_str().into());
        line.insert("target".into(), meta.target().into());
        for (k, v) in &self.static_fields {
            line.insert(k.clone(), v.clone());
        }

        let mut fields = Map::new();
        let mut spans = Vec::new();
        if let Some(scope) = ctx.event_scope(event) {
            for span in scope.from_root() {
                spans.push(Value::from(span.name()));
                if let Some(SpanFields(f)) = span.extensions().get::<SpanFields>() {
                    fields.extend(f.iter().map(|(k, v)| (k.clone(), v.clone())));
                }
            }
        }
        event.record(&mut JsonVisitor(&mut fields));

        if let Some(message) = fields.remove("message") {
            line.insert("message".into(), message);
        }
        for (k, v) in fields {
            if !RESERVED.contains(&k.as_str()) {
                line.insert(k, v);
            }
        }
        if !spans.is_empty() {
            line.insert("spans".into(), spans.into());
        }

        let mut buf = serde_json::to_vec(&line).expect("a JSON map always serializes");
        buf.push(b'\n');
        // ログの書き込みに失敗しても処理は止めない。
        let _ = self.make_writer.make_writer_for(meta).write_all(&buf);
    }
}

/// UTC の RFC 3339 の時刻（ミリ秒まで）。
pub fn rfc3339(time: SystemTime) -> String {
    let since = time.duration_since(UNIX_EPOCH).unwrap_or_default();
    let secs = since.as_secs();
    let (days, rem) = (secs / 86_400, secs % 86_400);
    let (year, month, day) = civil_from_days(days as i64);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60,
        since.subsec_millis()
    )
}

/// 1970-01-01 からの日数を、グレゴリオ暦の年月日にする。
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use serde_json::json;
    use tracing_subscriber::layer::SubscriberExt;

    use super::*;
    use crate::testing::CapturedLogs;

    fn run(f: impl FnOnce()) -> Vec<Value> {
        let logs = CapturedLogs::default();
        let layer = JsonLayer::new(logs.clone())
            .with_timestamp(false)
            .with_static_field("service", "relay-api");
        let subscriber = tracing_subscriber::registry().with(layer);
        tracing::subscriber::with_default(subscriber, f);
        logs.lines()
    }

    #[test]
    fn イベントを_1_行の_json_にする() {
        let lines = run(|| tracing::info!(count = 3_u64, ok = true, "stored"));
        assert_eq!(lines.len(), 1);
        assert_eq!(
            lines[0],
            json!({
                "level": "INFO",
                "target": "relay_telemetry::json::tests",
                "service": "relay-api",
                "message": "stored",
                "count": 3,
                "ok": true,
            })
        );
    }

    #[test]
    fn span_のフィールドを内側優先で混ぜる() {
        let lines = run(|| {
            let outer = tracing::info_span!("request", request_id = "req-1", attempt = 1_u64);
            let _o = outer.enter();
            let inner =
                tracing::info_span!("delivery", attempt = 2_u64, status = tracing::field::Empty);
            let _i = inner.enter();
            inner.record("status", 202_u64);
            tracing::warn!("slow");
        });
        let line = &lines[0];
        assert_eq!(line["request_id"], "req-1");
        assert_eq!(line["attempt"], 2);
        assert_eq!(line["status"], 202);
        assert_eq!(line["spans"], json!(["request", "delivery"]));
        assert_eq!(line["level"], "WARN");
    }

    #[test]
    fn 秘密のフィールドは値を出さない() {
        let lines = run(|| {
            let span = tracing::info_span!("request", authorization = "Bearer abc");
            let _g = span.enter();
            tracing::info!(
                signing_secret = "s3cr3t",
                token = 42_u64,
                user = "u_alice",
                "x"
            );
        });
        let line = &lines[0];
        assert_eq!(line["authorization"], REDACTED);
        assert_eq!(line["signing_secret"], REDACTED);
        assert_eq!(line["token"], REDACTED);
        assert_eq!(line["user"], "u_alice");
        assert!(!line.to_string().contains("s3cr3t"));
    }

    #[test]
    fn 予約したキーはフィールドで上書きされない() {
        let lines = run(|| tracing::error!(level = "fake", target = "x", "boom"));
        assert_eq!(lines[0]["level"], "ERROR");
        assert_eq!(lines[0]["target"], "relay_telemetry::json::tests");
    }

    #[test]
    fn エラーと_debug_の値は文字列にする() {
        let err = std::io::Error::other("disk full");
        let lines = run(
            || tracing::error!(error = &err as &dyn std::error::Error, kind = ?Some(1), "failed"),
        );
        assert_eq!(lines[0]["error"], "disk full");
        assert_eq!(lines[0]["kind"], "Some(1)");
    }

    #[test]
    fn 時刻を付けられる() {
        let logs = CapturedLogs::default();
        let subscriber = tracing_subscriber::registry().with(JsonLayer::new(logs.clone()));
        tracing::subscriber::with_default(subscriber, || tracing::info!("t"));
        let ts = logs.lines()[0]["timestamp"].as_str().unwrap().to_string();
        assert_eq!(ts.len(), "2024-01-01T00:00:00.000Z".len());
        assert!(ts.ends_with('Z'));
    }

    #[test]
    fn rfc3339_の書式() {
        assert_eq!(rfc3339(UNIX_EPOCH), "1970-01-01T00:00:00.000Z");
        let t = UNIX_EPOCH + Duration::from_millis(1_700_000_000_123);
        assert_eq!(rfc3339(t), "2023-11-14T22:13:20.123Z");
        // うるう日
        let t = UNIX_EPOCH + Duration::from_secs(951_782_400);
        assert_eq!(rfc3339(t), "2000-02-29T00:00:00.000Z");
    }
}
