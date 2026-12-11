//! `wiremock` で立てる Webhook の受け口。配信のテストで、届いた本文と署名を確かめる。

use relay_crypto::SignatureError;
use relay_model::{Destination, SigningSecret, WebhookUrl};
use serde_json::Value;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

use crate::api::SIGNATURE_HEADER;
use crate::fixture::TEST_SIGNING_SECRET;

/// 受け口のパス。
pub const HOOK_PATH: &str = "/hook";

/// 受け口の応答の仕方。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reply {
    Status(u16),
    /// 429 と、`Retry-After` の秒数。
    RateLimited(u64),
}

impl Reply {
    fn template(self) -> ResponseTemplate {
        match self {
            Self::Status(s) => ResponseTemplate::new(s),
            Self::RateLimited(secs) => {
                ResponseTemplate::new(429).insert_header("retry-after", secs.to_string())
            }
        }
    }
}

/// Webhook の受け口。`POST /hook` を受けて記録する。
pub struct WebhookReceiver {
    server: MockServer,
}

impl WebhookReceiver {
    /// いつも 200 を返す受け口。
    pub async fn start() -> Self {
        Self::replying(&[], Reply::Status(200)).await
    }

    /// はじめの何回かは `first` の順に応え、その後はずっと `then` で応える。
    ///
    /// 「2 回 503 を返してから 200」のような再試行のテストに使う。
    pub async fn replying(first: &[Reply], then: Reply) -> Self {
        let server = MockServer::start().await;
        // 優先度の数字が小さいものから当たり、回数を使い切ったものは当たらなくなる。
        for (i, reply) in first.iter().enumerate() {
            Mock::given(method("POST"))
                .and(path(HOOK_PATH))
                .respond_with(reply.template())
                .up_to_n_times(1)
                .with_priority(u8::try_from(i + 1).expect("at most 254 scripted replies"))
                .mount(&server)
                .await;
        }
        Mock::given(method("POST"))
            .and(path(HOOK_PATH))
            .respond_with(then.template())
            .with_priority(u8::MAX)
            .mount(&server)
            .await;
        Self { server }
    }

    /// 受け口の URL（`http://127.0.0.1:<port>/hook`）。
    pub fn url(&self) -> WebhookUrl {
        WebhookUrl::new(format!("{}{HOOK_PATH}", self.server.uri()))
            .expect("loopback http url is allowed")
    }

    /// この受け口へ [`TEST_SIGNING_SECRET`] で署名して送る配信先。
    pub fn destination(&self) -> Destination {
        Destination::Webhook {
            url: self.url(),
            secret: SigningSecret::new(TEST_SIGNING_SECRET).expect("test secret is valid"),
        }
    }

    /// これまでに受けたリクエスト。
    pub async fn received(&self) -> Vec<ReceivedWebhook> {
        let requests = self.server.received_requests().await;
        requests
            .expect("request recording is enabled")
            .into_iter()
            .map(ReceivedWebhook)
            .collect()
    }
}

/// 受けた Webhook 1 件。`wiremock` の記録をそのまま持つ。
#[derive(Debug, Clone)]
pub struct ReceivedWebhook(pub Request);

impl ReceivedWebhook {
    /// ヘッダの値。名前は大文字と小文字を区別しない。
    pub fn header(&self, name: &str) -> Option<&str> {
        self.0.headers.get(name).and_then(|v| v.to_str().ok())
    }

    pub fn signature(&self) -> Option<&str> {
        self.header(SIGNATURE_HEADER)
    }

    #[track_caller]
    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.0.body).unwrap_or_else(|e| {
            panic!(
                "webhook body is not json ({e}): {}",
                String::from_utf8_lossy(&self.0.body)
            )
        })
    }

    /// 署名が `secret` で本文に対して正しいか。署名のヘッダがなければ `MissingPrefix`。
    pub fn verify(&self, secret: &[u8]) -> Result<(), SignatureError> {
        let sig = self.signature().ok_or(SignatureError::MissingPrefix)?;
        relay_crypto::verify(secret, &self.0.body, sig)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn post(hook: &WebhookReceiver, body: &'static str, signature: Option<&str>) -> u16 {
        let mut req = reqwest::Client::new()
            .post(hook.url().as_str())
            .header("content-type", "application/json")
            .body(body);
        if let Some(sig) = signature {
            req = req.header(SIGNATURE_HEADER, sig);
        }
        req.send().await.unwrap().status().as_u16()
    }

    #[tokio::test]
    async fn records_body_and_verifies_signature() {
        let hook = WebhookReceiver::start().await;
        let body = r#"{"text":"hi"}"#;
        let sig = relay_crypto::sign(TEST_SIGNING_SECRET.as_bytes(), body.as_bytes());
        assert_eq!(post(&hook, body, Some(&sig)).await, 200);

        let got = hook.received().await.remove(0);
        assert_eq!(got.json()["text"], "hi");
        assert_eq!(got.header("Content-Type"), Some("application/json"));
        assert_eq!(got.verify(TEST_SIGNING_SECRET.as_bytes()), Ok(()));
        assert_eq!(got.verify(b"other"), Err(SignatureError::Mismatch));
        let Destination::Webhook { url, .. } = hook.destination() else {
            panic!("not a webhook destination");
        };
        assert_eq!(url, hook.url());
    }

    #[tokio::test]
    async fn scripted_replies_then_fallback() {
        let first = [Reply::Status(503), Reply::RateLimited(3)];
        let hook = WebhookReceiver::replying(&first, Reply::Status(204)).await;
        let mut statuses = Vec::new();
        for _ in 0..4 {
            statuses.push(post(&hook, "{}", None).await);
        }
        assert_eq!(statuses, [503, 429, 204, 204]);
        let received = hook.received().await;
        assert_eq!(received.len(), 4);
        assert_eq!(received[0].signature(), None);
        assert!(received[0].verify(TEST_SIGNING_SECRET.as_bytes()).is_err());
    }
}
