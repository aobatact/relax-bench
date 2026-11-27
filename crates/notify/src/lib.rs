//! 外部の通知 API のクライアント。

use relay_domain::{ChannelId, Notice};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use serde::{Deserialize, Serialize};

const PATH_SEGMENT: &AsciiSet = &NON_ALPHANUMERIC.remove(b'-').remove(b'_').remove(b'.');

#[derive(Debug)]
pub enum ClientError {
    Http(String),
    Status { status: u16, body: String },
    RateLimited { retry_after: Option<u64> },
    Decode(String),
}

impl std::fmt::Display for ClientError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Http(e) => write!(f, "http error: {e}"),
            Self::Status { status, body } => write!(f, "unexpected status {status}: {body}"),
            Self::RateLimited { retry_after } => write!(f, "rate limited (retry after {retry_after:?})"),
            Self::Decode(e) => write!(f, "decode error: {e}"),
        }
    }
}

impl std::error::Error for ClientError {}

#[derive(Debug, Serialize)]
struct PostBody<'a> {
    text: &'a str,
    kind: &'a str,
    client_notice_id: &'a str,
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
pub struct Posted {
    pub remote_id: String,
}

#[derive(Clone)]
pub struct NotifyClient {
    http: reqwest::Client,
    base: String,
    token: String,
}

impl NotifyClient {
    pub fn new(base: impl Into<String>, token: impl Into<String>) -> Self {
        Self {
            http: reqwest::Client::new(),
            base: base.into().trim_end_matches('/').to_string(),
            token: token.into(),
        }
    }

    pub fn notices_url(&self, channel: &ChannelId) -> String {
        format!(
            "{}/v1/channels/{}/notices",
            self.base,
            utf8_percent_encode(channel.as_str(), PATH_SEGMENT)
        )
    }

    pub async fn post(&self, m: &Notice) -> Result<Posted, ClientError> {
        let resp = self
            .http
            .post(self.notices_url(&m.channel_id))
            .bearer_auth(&self.token)
            .json(&PostBody {
                text: &m.text,
                kind: m.kind.as_ref(),
                client_notice_id: m.id.as_str(),
            })
            .send()
            .await
            .map_err(|e| ClientError::Http(e.to_string()))?;
        let status = resp.status().as_u16();
        if status == 429 {
            let retry_after = resp
                .headers()
                .get("retry-after")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.parse().ok());
            return Err(ClientError::RateLimited { retry_after });
        }
        if !(200..300).contains(&status) {
            let body = resp.text().await.unwrap_or_default();
            tracing::warn!(status, "notify api returned an error");
            return Err(ClientError::Status { status, body });
        }
        resp.json().await.map_err(|e| ClientError::Decode(e.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use relay_domain::{NoticeId, NoticeKind, UserId};
    use wiremock::matchers::{body_json, header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn sample() -> Notice {
        Notice {
            id: NoticeId::new("n_1").unwrap(),
            channel_id: ChannelId::new("c_ops-1").unwrap(),
            sender: UserId::new("u_alice").unwrap(),
            kind: NoticeKind::Text,
            text: "hello".into(),
            sent_at: 1,
        }
    }

    #[test]
    fn url_trims_trailing_slash() {
        let c = NotifyClient::new("https://notify.example/", "t");
        assert_eq!(
            c.notices_url(&ChannelId::new("c_a-b").unwrap()),
            "https://notify.example/v1/channels/c_a-b/notices"
        );
    }

    #[tokio::test]
    async fn post_sends_json_and_token() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/channels/c_ops-1/notices"))
            .and(header("authorization", "Bearer tok"))
            .and(body_json(serde_json::json!({
                "text": "hello",
                "kind": "text",
                "client_notice_id": "n_1"
            })))
            .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({"remote_id": "r-9"})))
            .expect(1)
            .mount(&server)
            .await;
        let c = NotifyClient::new(server.uri(), "tok");
        assert_eq!(
            c.post(&sample()).await.unwrap(),
            Posted { remote_id: "r-9".into() }
        );
    }

    #[tokio::test]
    async fn post_maps_rate_limit() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(429).insert_header("retry-after", "7"))
            .mount(&server)
            .await;
        let c = NotifyClient::new(server.uri(), "tok");
        assert!(matches!(
            c.post(&sample()).await,
            Err(ClientError::RateLimited { retry_after: Some(7) })
        ));
    }

    #[tokio::test]
    async fn post_maps_server_error() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(503).set_body_string("down"))
            .mount(&server)
            .await;
        let c = NotifyClient::new(server.uri(), "tok");
        match c.post(&sample()).await {
            Err(ClientError::Status { status, body }) => {
                assert_eq!(status, 503);
                assert_eq!(body, "down");
            }
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[tokio::test]
    async fn post_rejects_bad_json() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_string("not json"))
            .mount(&server)
            .await;
        let c = NotifyClient::new(server.uri(), "tok");
        assert!(matches!(c.post(&sample()).await, Err(ClientError::Decode(_))));
    }
}
