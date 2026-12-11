//! SQS のイベントソースから Lambda に渡るイベントと、バッチの部分的な失敗の応答。
//!
//! 関数の設定で `ReportBatchItemFailures` を有効にしておくと、応答に載せたメッセージだけが
//! キューに戻り、ほかは消える。

use serde::{Deserialize, Serialize};

/// SQS のイベント。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SqsEvent {
    #[serde(rename = "Records", default)]
    pub records: Vec<SqsRecord>,
}

/// SQS のメッセージ 1 件。使わないフィールドは読まない。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SqsRecord {
    pub message_id: String,
    #[serde(default)]
    pub body: String,
    #[serde(default)]
    pub attributes: RecordAttributes,
    #[serde(rename = "eventSourceARN", default)]
    pub event_source_arn: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordAttributes {
    /// 何回目の受信か。SQS は文字列で渡す。
    #[serde(rename = "ApproximateReceiveCount", default)]
    pub approximate_receive_count: Option<String>,
}

impl SqsRecord {
    pub fn receive_count(&self) -> u32 {
        self.attributes
            .approximate_receive_count
            .as_deref()
            .and_then(|c| c.parse().ok())
            .unwrap_or(1)
    }
}

/// バッチの応答。失敗したメッセージの ID を返す。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SqsBatchResponse {
    pub batch_item_failures: Vec<BatchItemFailure>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchItemFailure {
    pub item_identifier: String,
}

impl SqsBatchResponse {
    pub fn fail(&mut self, message_id: impl Into<String>) {
        self.batch_item_failures.push(BatchItemFailure {
            item_identifier: message_id.into(),
        });
    }

    pub fn failed_ids(&self) -> Vec<&str> {
        self.batch_item_failures
            .iter()
            .map(|f| f.item_identifier.as_str())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn reads_lambda_event() {
        let raw = json!({
            "Records": [{
                "messageId": "059f36b4-87a3-44ab-83d2-661975830a7d",
                "body": "{\"type\":\"run_delivery\",\"delivery_id\":\"d_1\"}",
                "attributes": {
                    "ApproximateReceiveCount": "3",
                    "SentTimestamp": "1545082649183"
                },
                "eventSource": "aws:sqs",
                "eventSourceARN": "arn:aws:sqs:us-east-2:123456789012:relay-work",
                "awsRegion": "us-east-2"
            }]
        });
        let event: SqsEvent = serde_json::from_value(raw).unwrap();
        let [r] = event.records.as_slice() else {
            panic!("{event:?}")
        };
        assert_eq!(r.message_id, "059f36b4-87a3-44ab-83d2-661975830a7d");
        assert_eq!(r.receive_count(), 3);
        assert!(r.event_source_arn.ends_with(":relay-work"));
    }

    #[test]
    fn writes_partial_failures() {
        let mut resp = SqsBatchResponse::default();
        resp.fail("m-2");
        assert_eq!(
            serde_json::to_value(&resp).unwrap(),
            json!({"batchItemFailures": [{"itemIdentifier": "m-2"}]})
        );
        assert_eq!(
            serde_json::to_value(SqsBatchResponse::default()).unwrap(),
            json!({"batchItemFailures": []})
        );
    }
}
