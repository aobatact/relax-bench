//! AWS のクライアントをまとめて作る。転送キュー（SQS）と設定（SSM）の薄いラッパーも置く。

use aws_config::BehaviorVersion;
use relay_domain::Notice;

/// アプリが使う AWS クライアント一式。
#[derive(Clone)]
pub struct AwsClients {
    pub dynamodb: aws_sdk_dynamodb::Client,
    pub kms: aws_sdk_kms::Client,
    pub sns: aws_sdk_sns::Client,
    pub sqs: aws_sdk_sqs::Client,
    pub ssm: aws_sdk_ssm::Client,
}

impl AwsClients {
    pub async fn from_env() -> Self {
        let conf = aws_config::defaults(BehaviorVersion::latest()).load().await;
        Self {
            dynamodb: aws_sdk_dynamodb::Client::new(&conf),
            kms: aws_sdk_kms::Client::new(&conf),
            sns: aws_sdk_sns::Client::new(&conf),
            sqs: aws_sdk_sqs::Client::new(&conf),
            ssm: aws_sdk_ssm::Client::new(&conf),
        }
    }
}

#[derive(Debug)]
pub struct AwsError(pub String);

impl std::fmt::Display for AwsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "aws error: {}", self.0)
    }
}

impl std::error::Error for AwsError {}

/// 外部 API に転送する通知を積むキュー。
#[derive(Clone)]
pub struct ForwardQueue {
    client: aws_sdk_sqs::Client,
    url: String,
}

impl ForwardQueue {
    pub fn new(client: aws_sdk_sqs::Client, url: impl Into<String>) -> Self {
        Self {
            client,
            url: url.into(),
        }
    }

    pub fn body(m: &Notice) -> String {
        serde_json::to_string(m).expect("Notice is always serializable")
    }

    /// 同じチャンネルの順序を保つため、チャンネル ID をグループ ID にする。
    pub async fn enqueue(&self, m: &Notice) -> Result<String, AwsError> {
        let out = self
            .client
            .send_message()
            .queue_url(&self.url)
            .message_body(Self::body(m))
            .message_group_id(m.channel_id.as_str())
            .message_deduplication_id(m.id.as_str())
            .send()
            .await
            .map_err(|e| AwsError(e.to_string()))?;
        Ok(out.message_id().unwrap_or_default().to_string())
    }
}

/// SSM パラメータストアから設定値を読む。
pub async fn read_secret(client: &aws_sdk_ssm::Client, name: &str) -> Result<String, AwsError> {
    let out = client
        .get_parameter()
        .name(name)
        .with_decryption(true)
        .send()
        .await
        .map_err(|e| AwsError(e.to_string()))?;
    out.parameter()
        .and_then(|p| p.value())
        .map(str::to_string)
        .ok_or_else(|| AwsError(format!("parameter {name} has no value")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use aws_sdk_sqs::operation::send_message::SendMessageOutput;
    use aws_sdk_ssm::operation::get_parameter::GetParameterOutput;
    use aws_sdk_ssm::types::Parameter;
    use aws_smithy_mocks::{mock, mock_client};
    use relay_domain::{ChannelId, NoticeId, NoticeKind, UserId};

    fn sample() -> Notice {
        Notice {
            id: NoticeId::new("n_7").unwrap(),
            channel_id: ChannelId::new("c_ops").unwrap(),
            sender: UserId::new("u_bob").unwrap(),
            kind: NoticeKind::Text,
            text: "hi".into(),
            sent_at: 42,
        }
    }

    #[test]
    fn body_is_notice_json() {
        let v: serde_json::Value = serde_json::from_str(&ForwardQueue::body(&sample())).unwrap();
        assert_eq!(v["id"], "n_7");
        assert_eq!(v["sent_at"], 42);
    }

    #[tokio::test]
    async fn enqueue_uses_channel_as_group() {
        let rule = mock!(aws_sdk_sqs::Client::send_message)
            .match_requests(|r| {
                r.message_group_id() == Some("c_ops")
                    && r.message_deduplication_id() == Some("n_7")
                    && r.queue_url() == Some("https://sqs/q.fifo")
            })
            .then_output(|| SendMessageOutput::builder().message_id("sqs-1").build());
        let client = mock_client!(aws_sdk_sqs, [&rule]);
        let q = ForwardQueue::new(client, "https://sqs/q.fifo");
        assert_eq!(q.enqueue(&sample()).await.unwrap(), "sqs-1");
    }

    #[tokio::test]
    async fn read_secret_returns_value() {
        let rule = mock!(aws_sdk_ssm::Client::get_parameter)
            .match_requests(|r| r.name() == Some("/relay/secret") && r.with_decryption() == Some(true))
            .then_output(|| {
                GetParameterOutput::builder()
                    .parameter(Parameter::builder().value("s3cr3t").build())
                    .build()
            });
        let client = mock_client!(aws_sdk_ssm, [&rule]);
        assert_eq!(read_secret(&client, "/relay/secret").await.unwrap(), "s3cr3t");
    }

    #[tokio::test]
    async fn read_secret_without_value_is_error() {
        let rule = mock!(aws_sdk_ssm::Client::get_parameter)
            .then_output(|| GetParameterOutput::builder().build());
        let client = mock_client!(aws_sdk_ssm, [&rule]);
        let err = read_secret(&client, "/x").await.unwrap_err();
        assert!(err.0.contains("/x"));
    }
}
