//! DynamoDB への通知の保存と取得。

use std::collections::HashMap;

use aws_sdk_dynamodb::Client;
use aws_sdk_dynamodb::types::AttributeValue;
use relay_domain::{ChannelId, Cursor, Notice, NoticeId, NoticeKind, UserId};

pub type Item = HashMap<String, AttributeValue>;

#[derive(Debug)]
pub enum StoreError {
    Missing(&'static str),
    Malformed(&'static str, String),
    Sdk(String),
}

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Missing(k) => write!(f, "attribute {k} is missing"),
            Self::Malformed(k, why) => write!(f, "attribute {k} is malformed: {why}"),
            Self::Sdk(e) => write!(f, "dynamodb error: {e}"),
        }
    }
}

impl std::error::Error for StoreError {}

pub fn pk(channel: &ChannelId) -> String {
    format!("chan#{channel}")
}

pub fn sk(sent_at: u64, id: &NoticeId) -> String {
    format!("msg#{sent_at:020}#{id}")
}

/// `Notice` を DynamoDB のアイテムに変換する。
pub fn to_item(m: &Notice) -> Item {
    HashMap::from([
        ("pk".into(), AttributeValue::S(pk(&m.channel_id))),
        ("sk".into(), AttributeValue::S(sk(m.sent_at, &m.id))),
        ("id".into(), AttributeValue::S(m.id.to_string())),
        ("sender".into(), AttributeValue::S(m.sender.to_string())),
        ("kind".into(), AttributeValue::S(m.kind.to_string())),
        ("text".into(), AttributeValue::S(m.text.clone())),
        ("sent_at".into(), AttributeValue::N(m.sent_at.to_string())),
    ])
}

fn get_s<'a>(item: &'a Item, key: &'static str) -> Result<&'a str, StoreError> {
    match item.get(key) {
        Some(AttributeValue::S(s)) => Ok(s),
        Some(_) => Err(StoreError::Malformed(key, "not a string".into())),
        None => Err(StoreError::Missing(key)),
    }
}

/// DynamoDB のアイテムを `Notice` に戻す。
pub fn from_item(item: &Item) -> Result<Notice, StoreError> {
    let malformed = |k: &'static str| move |e: relay_domain::DomainError| StoreError::Malformed(k, e.to_string());
    let chan = get_s(item, "pk")?
        .strip_prefix("chan#")
        .ok_or_else(|| StoreError::Malformed("pk", "no chan# prefix".into()))?;
    let sent_at = match item.get("sent_at") {
        Some(AttributeValue::N(n)) => n
            .parse()
            .map_err(|_| StoreError::Malformed("sent_at", n.clone()))?,
        Some(_) => return Err(StoreError::Malformed("sent_at", "not a number".into())),
        None => return Err(StoreError::Missing("sent_at")),
    };
    Ok(Notice {
        id: NoticeId::new(get_s(item, "id")?).map_err(malformed("id"))?,
        channel_id: ChannelId::new(chan).map_err(malformed("pk"))?,
        sender: UserId::new(get_s(item, "sender")?).map_err(malformed("sender"))?,
        kind: NoticeKind::parse(get_s(item, "kind")?).map_err(malformed("kind"))?,
        text: get_s(item, "text")?.to_string(),
        sent_at,
    })
}

pub struct NoticeStore {
    client: Client,
    table: String,
}

pub struct Page {
    pub notices: Vec<Notice>,
    pub next: Option<Cursor>,
}

impl NoticeStore {
    pub fn new(client: Client, table: impl Into<String>) -> Self {
        Self {
            client,
            table: table.into(),
        }
    }

    pub async fn put(&self, m: &Notice) -> Result<(), StoreError> {
        self.client
            .put_item()
            .table_name(&self.table)
            .set_item(Some(to_item(m)))
            .condition_expression("attribute_not_exists(pk)")
            .send()
            .await
            .map_err(|e| StoreError::Sdk(e.to_string()))?;
        tracing::debug!(id = %m.id, "stored notice");
        Ok(())
    }

    /// 新しい順に `limit` 件取る。
    pub async fn list(
        &self,
        channel: &ChannelId,
        limit: i32,
        after: Option<&Cursor>,
    ) -> Result<Page, StoreError> {
        let mut q = self
            .client
            .query()
            .table_name(&self.table)
            .key_condition_expression("pk = :pk")
            .expression_attribute_values(":pk", AttributeValue::S(pk(channel)))
            .scan_index_forward(false)
            .limit(limit);
        if let Some(c) = after {
            q = q
                .exclusive_start_key("pk", AttributeValue::S(pk(channel)))
                .exclusive_start_key("sk", AttributeValue::S(sk(c.sent_at, &c.notice_id)));
        }
        let out = q.send().await.map_err(|e| StoreError::Sdk(e.to_string()))?;
        let notices = out
            .items()
            .iter()
            .map(from_item)
            .collect::<Result<Vec<_>, _>>()?;
        let next = match out.last_evaluated_key() {
            Some(_) => notices.last().map(|m| Cursor {
                sent_at: m.sent_at,
                notice_id: m.id.clone(),
            }),
            None => None,
        };
        Ok(Page { notices, next })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) fn sample() -> Notice {
        Notice {
            id: NoticeId::new("n_1").unwrap(),
            channel_id: ChannelId::new("c_ops").unwrap(),
            sender: UserId::new("u_alice").unwrap(),
            kind: NoticeKind::Text,
            text: "hello".into(),
            sent_at: 1_700_000_000_000,
        }
    }

    #[test]
    fn keys() {
        let m = sample();
        assert_eq!(pk(&m.channel_id), "chan#c_ops");
        assert_eq!(sk(m.sent_at, &m.id), "msg#00000001700000000000#n_1");
    }

    #[test]
    fn sort_keys_order_by_time() {
        let id = NoticeId::new("n_1").unwrap();
        assert!(sk(9, &id) < sk(10, &id));
    }

    #[test]
    fn item_roundtrip() {
        let m = sample();
        assert_eq!(from_item(&to_item(&m)).unwrap(), m);
    }

    #[test]
    fn from_item_missing_attribute() {
        let mut item = to_item(&sample());
        item.remove("sender");
        assert!(matches!(from_item(&item), Err(StoreError::Missing("sender"))));
    }

    #[test]
    fn from_item_wrong_type() {
        let mut item = to_item(&sample());
        item.insert("text".into(), AttributeValue::N("1".into()));
        assert!(matches!(
            from_item(&item),
            Err(StoreError::Malformed("text", _))
        ));
    }

    #[test]
    fn from_item_bad_kind() {
        let mut item = to_item(&sample());
        item.insert("kind".into(), AttributeValue::S("video".into()));
        assert!(matches!(
            from_item(&item),
            Err(StoreError::Malformed("kind", _))
        ));
    }

    #[test]
    fn from_item_bad_number() {
        let mut item = to_item(&sample());
        item.insert("sent_at".into(), AttributeValue::N("x".into()));
        assert!(matches!(
            from_item(&item),
            Err(StoreError::Malformed("sent_at", _))
        ));
    }
}

#[cfg(test)]
mod mock_tests {
    use super::*;
    use aws_sdk_dynamodb::operation::put_item::PutItemOutput;
    use aws_sdk_dynamodb::operation::query::QueryOutput;
    use aws_smithy_mocks::{mock, mock_client};

    fn sample(n: u64) -> Notice {
        Notice {
            id: NoticeId::new(format!("n_{n}")).unwrap(),
            channel_id: ChannelId::new("c_ops").unwrap(),
            sender: UserId::new("u_alice").unwrap(),
            kind: NoticeKind::Text,
            text: format!("hello {n}"),
            sent_at: 1000 + n,
        }
    }

    #[tokio::test]
    async fn put_sends_item_with_condition() {
        let rule = mock!(Client::put_item)
            .match_requests(|r| {
                r.table_name() == Some("notices")
                    && r.condition_expression() == Some("attribute_not_exists(pk)")
                    && r.item().and_then(|i| i.get("id")) == Some(&AttributeValue::S("n_1".into()))
            })
            .then_output(|| PutItemOutput::builder().build());
        let client = mock_client!(aws_sdk_dynamodb, [&rule]);
        let store = NoticeStore::new(client, "notices");
        store.put(&sample(1)).await.unwrap();
        assert_eq!(rule.num_calls(), 1);
    }

    #[tokio::test]
    async fn list_returns_notices_and_cursor() {
        let rule = mock!(Client::query)
            .match_requests(|r| r.scan_index_forward() == Some(false) && r.limit() == Some(2))
            .then_output(|| {
                QueryOutput::builder()
                    .items(to_item(&sample(2)))
                    .items(to_item(&sample(1)))
                    .last_evaluated_key("pk", AttributeValue::S("chan#c_ops".into()))
                    .build()
            });
        let client = mock_client!(aws_sdk_dynamodb, [&rule]);
        let store = NoticeStore::new(client, "notices");
        let page = store
            .list(&ChannelId::new("c_ops").unwrap(), 2, None)
            .await
            .unwrap();
        assert_eq!(page.notices.len(), 2);
        assert_eq!(page.notices[0].text, "hello 2");
        let next = page.next.unwrap();
        assert_eq!(next.notice_id.as_str(), "n_1");
        assert_eq!(next.sent_at, 1001);
    }

    #[tokio::test]
    async fn list_last_page_has_no_cursor() {
        let rule = mock!(Client::query).then_output(|| {
            QueryOutput::builder().items(to_item(&sample(1))).build()
        });
        let client = mock_client!(aws_sdk_dynamodb, [&rule]);
        let store = NoticeStore::new(client, "notices");
        let page = store
            .list(&ChannelId::new("c_ops").unwrap(), 10, None)
            .await
            .unwrap();
        assert!(page.next.is_none());
    }

    #[tokio::test]
    async fn list_passes_start_key_from_cursor() {
        let rule = mock!(Client::query)
            .match_requests(|r| {
                r.exclusive_start_key().and_then(|k| k.get("sk"))
                    == Some(&AttributeValue::S(sk(1005, &NoticeId::new("n_5").unwrap())))
            })
            .then_output(|| QueryOutput::builder().build());
        let client = mock_client!(aws_sdk_dynamodb, [&rule]);
        let store = NoticeStore::new(client, "notices");
        let cursor = Cursor {
            sent_at: 1005,
            notice_id: NoticeId::new("n_5").unwrap(),
        };
        let page = store
            .list(&ChannelId::new("c_ops").unwrap(), 10, Some(&cursor))
            .await
            .unwrap();
        assert!(page.notices.is_empty());
        assert_eq!(rule.num_calls(), 1);
    }

    #[tokio::test]
    async fn list_propagates_malformed_item() {
        let rule = mock!(Client::query).then_output(|| {
            let mut item = to_item(&sample(1));
            item.remove("text");
            QueryOutput::builder().items(item).build()
        });
        let client = mock_client!(aws_sdk_dynamodb, [&rule]);
        let store = NoticeStore::new(client, "notices");
        let err = store
            .list(&ChannelId::new("c_ops").unwrap(), 10, None)
            .await
            .err()
            .unwrap();
        assert!(matches!(err, StoreError::Missing("text")));
    }
}
