//! ワーカーのキューに積むメッセージの本文。
//!
//! API は通知を受け付けると [`WorkerMessage::ExpandNotice`] を積む。ワーカーは展開して作った配信ごとに
//! [`WorkerMessage::RunDelivery`] を同じキューに積み、次の呼び出しで送る。

use aws_sdk_sqs::Client;
use relay_delivery::DeliveryError;
use relay_domain::Notice;
use relay_model::{DeliveryId, TenantId};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WorkerMessage {
    /// 通知をチャンネルの購読ごとの配信にする。
    ExpandNotice { tenant_id: TenantId, notice: Notice },
    /// 配信を 1 段進める。
    RunDelivery { delivery_id: DeliveryId },
}

impl WorkerMessage {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::ExpandNotice { .. } => "expand_notice",
            Self::RunDelivery { .. } => "run_delivery",
        }
    }

    pub fn to_body(&self) -> String {
        serde_json::to_string(self).expect("worker message serializes")
    }
}

/// ワーカー自身のキュー。
#[derive(Debug, Clone)]
pub struct WorkQueue {
    client: Client,
    url: String,
}

impl WorkQueue {
    pub fn new(client: Client, url: impl Into<String>) -> Self {
        Self {
            client,
            url: url.into(),
        }
    }

    pub async fn push(&self, message: &WorkerMessage) -> Result<(), DeliveryError> {
        self.client
            .send_message()
            .queue_url(&self.url)
            .message_body(message.to_body())
            .send()
            .await
            .map_err(|e| {
                DeliveryError::Queue(aws_sdk_sqs::error::DisplayErrorContext(e).to_string())
            })?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use relay_test_util::fixture::notice;
    use serde_json::json;

    use super::*;

    #[test]
    fn tagged_bodies() {
        let run: WorkerMessage =
            serde_json::from_value(json!({"type": "run_delivery", "delivery_id": "d_abc"}))
                .unwrap();
        assert_eq!(
            run,
            WorkerMessage::RunDelivery {
                delivery_id: "d_abc".parse().unwrap()
            }
        );

        let n = notice();
        let expand = WorkerMessage::ExpandNotice {
            tenant_id: "t_main".parse().unwrap(),
            notice: n.clone(),
        };
        let body: serde_json::Value = serde_json::from_str(&expand.to_body()).unwrap();
        assert_eq!(body["type"], "expand_notice");
        assert_eq!(body["notice"]["id"], n.id.as_str());
        assert_eq!(
            serde_json::from_value::<WorkerMessage>(body).unwrap(),
            expand
        );
    }

    #[test]
    fn rejects_unknown_or_invalid_bodies() {
        let parse = |v: serde_json::Value| serde_json::from_value::<WorkerMessage>(v);
        assert!(parse(json!({"type": "sweep"})).is_err());
        assert!(parse(json!({"type": "run_delivery", "delivery_id": "x_1"})).is_err());
        assert!(parse(json!({"delivery_id": "d_1"})).is_err());
    }
}
