//! Webhook の送り手。
//!
//! 本文はテンプレートで作った JSON をそのまま送り、購読ごとの共有シークレットで署名する。
//! 受け手は [`SIGNATURE_HEADER`] を `relay_crypto::verify` と同じ手順で検証できる。

use std::time::Duration;

use relay_model::{AttemptOutcome, Destination};
use reqwest::header::{CONTENT_TYPE, HeaderMap, RETRY_AFTER};

use crate::notice::BoxFuture;
use crate::transport::{Outgoing, Transport, misrouted};

/// 本文の署名（`sha256=<base64>`）。
pub const SIGNATURE_HEADER: &str = "x-relay-signature";
/// 配信の ID。受け手が重複を見分けるのに使う。
pub const DELIVERY_HEADER: &str = "x-relay-delivery";
/// 何回目の試行か。
pub const ATTEMPT_HEADER: &str = "x-relay-attempt";

/// 応答の本文のうち、エラーの記録に残す長さ。
const MAX_ERROR_CHARS: usize = 200;

#[derive(Debug, Clone)]
pub struct WebhookSender {
    client: reqwest::Client,
}

impl WebhookSender {
    /// `timeout` はリクエスト全体の上限。リダイレクトはたどらない（送り先を購読の URL に限るため）。
    pub fn new(
        timeout: Duration,
        connect_timeout: Duration,
        user_agent: &str,
    ) -> Result<Self, reqwest::Error> {
        let client = reqwest::Client::builder()
            .timeout(timeout)
            .connect_timeout(connect_timeout)
            .user_agent(user_agent)
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        Ok(Self { client })
    }

    async fn post(&self, out: Outgoing<'_>) -> AttemptOutcome {
        let Destination::Webhook { url, secret } = out.destination else {
            return misrouted("webhook", out.destination);
        };
        let body = out.message.body.clone();
        let signature = relay_crypto::sign(secret.expose().as_bytes(), body.as_bytes());
        let result = self
            .client
            .post(url.as_str())
            .header(CONTENT_TYPE, "application/json")
            .header(SIGNATURE_HEADER, signature)
            .header(DELIVERY_HEADER, out.delivery.id.as_str())
            .header(ATTEMPT_HEADER, out.attempt.to_string())
            .body(body)
            .send()
            .await;
        match result {
            Ok(resp) => outcome_of(resp.status().as_u16(), resp.headers(), out.now),
            Err(e) if e.is_timeout() => AttemptOutcome::Timeout,
            Err(e) => AttemptOutcome::NetworkError {
                message: error_chain(&e).chars().take(MAX_ERROR_CHARS).collect(),
            },
        }
    }
}

impl Transport for WebhookSender {
    fn send<'a>(&'a self, out: Outgoing<'a>) -> BoxFuture<'a, AttemptOutcome> {
        Box::pin(self.post(out))
    }
}

fn outcome_of(status: u16, headers: &HeaderMap, now: u64) -> AttemptOutcome {
    if (200..300).contains(&status) {
        return AttemptOutcome::Success { status };
    }
    let retry_after_ms = headers
        .get(RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| parse_retry_after(v, now));
    AttemptOutcome::HttpError {
        status,
        retry_after_ms,
    }
}

/// reqwest のエラーは原因を `source` にたどらないと分からないので、つなげて 1 行にする。
fn error_chain(e: &dyn std::error::Error) -> String {
    let mut msg = e.to_string();
    let mut cur = e.source();
    while let Some(s) = cur {
        msg.push_str(": ");
        msg.push_str(&s.to_string());
        cur = s.source();
    }
    msg
}

/// `Retry-After` の値を、今からの待ち時間（ミリ秒）にする。
///
/// 秒数（`120`）と HTTP の日時（`Wed, 21 Oct 2015 07:28:00 GMT`）の両方を受ける。過去の日時なら 0。
pub fn parse_retry_after(value: &str, now: u64) -> Option<u64> {
    let value = value.trim();
    if let Ok(secs) = value.parse::<u64>() {
        return Some(secs.saturating_mul(1000));
    }
    let at = parse_http_date(value)?;
    Some(at.saturating_sub(now))
}

/// IMF-fixdate（`Sun, 06 Nov 1994 08:49:37 GMT`）を UNIX 時刻（ミリ秒）にする。
fn parse_http_date(s: &str) -> Option<u64> {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let (_weekday, rest) = s.split_once(", ")?;
    let parts: Vec<&str> = rest.split(' ').collect();
    let [day, month, year, time, "GMT"] = parts.as_slice() else {
        return None;
    };
    let day: u64 = day.parse().ok()?;
    let month = MONTHS.iter().position(|m| m == month)? as u64 + 1;
    let year: u64 = year.parse().ok()?;
    let hms: Vec<u64> = time
        .split(':')
        .map(|p| p.parse().ok())
        .collect::<Option<_>>()?;
    let [h, m, sec] = hms.as_slice() else {
        return None;
    };
    if !(1..=31).contains(&day) || year < 1970 || *h > 23 || *m > 59 || *sec > 60 {
        return None;
    }
    let days = days_from_civil(year, month, day);
    Some(((days * 24 + h) * 60 + m) * 60_000 + sec * 1000)
}

/// 1970-01-01 からの日数（グレゴリオ暦）。
fn days_from_civil(year: u64, month: u64, day: u64) -> u64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y / 400;
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

#[cfg(test)]
mod tests {
    use relay_model::Delivery;
    use relay_template::RenderedMessage;
    use relay_test_util::fixture::TEST_SIGNING_SECRET;
    use relay_test_util::fixture::{delivery, notice, subscription};
    use relay_test_util::{FIXED_NOW, Reply, WebhookReceiver};

    use super::*;

    fn sender(timeout: Duration) -> WebhookSender {
        WebhookSender::new(timeout, Duration::from_secs(1), "relay-test").unwrap()
    }

    fn message() -> RenderedMessage {
        RenderedMessage {
            subject: None,
            body: r#"{"text":"hello"}"#.into(),
        }
    }

    async fn send_to(s: &WebhookSender, dest: &Destination, d: &Delivery) -> AttemptOutcome {
        let msg = message();
        let out = Outgoing {
            delivery: d,
            attempt: 2,
            destination: dest,
            message: &msg,
            now: FIXED_NOW,
        };
        s.send(out).await
    }

    #[tokio::test]
    async fn posts_signed_body() {
        let hook = WebhookReceiver::start().await;
        let dest = hook.destination();
        let d = delivery(&subscription(dest.clone()), &notice());
        let outcome = send_to(&sender(Duration::from_secs(5)), &dest, &d).await;
        assert_eq!(outcome, AttemptOutcome::Success { status: 200 });

        let [req] = hook.received().await.try_into().unwrap();
        assert_eq!(req.json(), serde_json::json!({"text": "hello"}));
        assert_eq!(req.verify(TEST_SIGNING_SECRET.as_bytes()), Ok(()));
        assert_eq!(req.header(DELIVERY_HEADER), Some(d.id.as_str()));
        assert_eq!(req.header(ATTEMPT_HEADER), Some("2"));
        assert_eq!(req.header("content-type"), Some("application/json"));
    }

    #[tokio::test]
    async fn reads_retry_after_from_rate_limit() {
        let hook = WebhookReceiver::replying(&[Reply::RateLimited(30)], Reply::Status(200)).await;
        let dest = hook.destination();
        let d = delivery(&subscription(dest.clone()), &notice());
        let s = sender(Duration::from_secs(5));
        let outcome = send_to(&s, &dest, &d).await;
        assert_eq!(
            outcome,
            AttemptOutcome::HttpError {
                status: 429,
                retry_after_ms: Some(30_000)
            }
        );
        assert!(send_to(&s, &dest, &d).await.is_success());
    }

    #[tokio::test]
    async fn slow_receiver_times_out() {
        use wiremock::matchers::method;
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_millis(500)))
            .mount(&server)
            .await;
        let dest = relay_test_util::fixture::webhook_subscription(&server.uri()).destination;
        let d = delivery(&subscription(dest.clone()), &notice());
        let outcome = send_to(&sender(Duration::from_millis(50)), &dest, &d).await;
        assert_eq!(outcome, AttemptOutcome::Timeout);
    }

    #[test]
    fn retry_after_forms() {
        assert_eq!(parse_retry_after("120", 0), Some(120_000));
        assert_eq!(parse_retry_after(" 0 ", 0), Some(0));
        // 1994-11-06T08:49:37Z = 784111777 秒
        let at = 784_111_777_000;
        assert_eq!(
            parse_retry_after("Sun, 06 Nov 1994 08:49:37 GMT", at - 5_000),
            Some(5_000)
        );
        assert_eq!(
            parse_retry_after("Sun, 06 Nov 1994 08:49:37 GMT", at + 1),
            Some(0)
        );
        assert_eq!(
            parse_retry_after("Thu, 01 Jan 1970 00:00:00 GMT", 0),
            Some(0)
        );
        assert_eq!(
            parse_retry_after("Wed, 29 Feb 2024 12:00:00 GMT", 0),
            Some(1_709_208_000_000)
        );
        assert_eq!(parse_retry_after("soon", 0), None);
        assert_eq!(parse_retry_after("Sun, 06 Foo 1994 08:49:37 GMT", 0), None);
        assert_eq!(parse_retry_after("Sun, 06 Nov 1994 25:49:37 GMT", 0), None);
    }
}
