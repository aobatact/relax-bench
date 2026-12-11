//! 配信する通知の本文を読む。
//!
//! 配信のアイテムは通知の ID しか持たないので、送るときに通知そのものを読み直す。

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Mutex;

use relay_domain::{ChannelId, Notice, NoticeId};
use relay_store::NoticeStore;

use crate::error::DeliveryError;

/// `Send` な、トレイトオブジェクトから返す Future。
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// 配信のもとになった通知を探す。
pub trait NoticeSource: Send + Sync {
    /// `channel` の通知 `id` を探す。`received_by` は配信を作った時刻で、通知はそれ以前に届いている。
    /// 見つからなければ `None`（保存期間を過ぎて消えたなど）。
    fn find<'a>(
        &'a self,
        channel: &'a ChannelId,
        id: &'a NoticeId,
        received_by: u64,
    ) -> BoxFuture<'a, Result<Option<Notice>, DeliveryError>>;
}

/// 通知の保存先（[`NoticeStore`]）を新しい順にたどって探す。
///
/// 保存先は ID で直接引けないので、配信を作った時刻から `lookback_ms` 前までをたどる。
/// 再試行の待ち時間の上限よりも十分に長くしておく。
pub struct StoreNotices {
    store: NoticeStore,
    page_size: i32,
    lookback_ms: u64,
}

impl StoreNotices {
    pub const DEFAULT_PAGE_SIZE: i32 = 100;
    pub const DEFAULT_LOOKBACK_MS: u64 = 24 * 60 * 60 * 1000;

    pub fn new(store: NoticeStore) -> Self {
        Self {
            store,
            page_size: Self::DEFAULT_PAGE_SIZE,
            lookback_ms: Self::DEFAULT_LOOKBACK_MS,
        }
    }

    pub fn with_lookback(mut self, lookback_ms: u64) -> Self {
        self.lookback_ms = lookback_ms;
        self
    }

    async fn scan(
        &self,
        channel: &ChannelId,
        id: &NoticeId,
        received_by: u64,
    ) -> Result<Option<Notice>, DeliveryError> {
        let oldest = received_by.saturating_sub(self.lookback_ms);
        let mut cursor = None;
        loop {
            let page = self
                .store
                .list(channel, self.page_size, cursor.as_ref())
                .await
                .map_err(|e| DeliveryError::NoticeStore(e.to_string()))?;
            if let Some(found) = page.notices.iter().find(|n| &n.id == id) {
                return Ok(Some(found.clone()));
            }
            let past_window = page.notices.last().is_some_and(|n| n.sent_at < oldest);
            match page.next {
                Some(next) if !past_window => cursor = Some(next),
                _ => return Ok(None),
            }
        }
    }
}

impl NoticeSource for StoreNotices {
    fn find<'a>(
        &'a self,
        channel: &'a ChannelId,
        id: &'a NoticeId,
        received_by: u64,
    ) -> BoxFuture<'a, Result<Option<Notice>, DeliveryError>> {
        Box::pin(self.scan(channel, id, received_by))
    }
}

/// メモリに置いた通知。ローカルでの実行とテストで使う。
#[derive(Debug, Default)]
pub struct MemoryNotices {
    notices: Mutex<HashMap<NoticeId, Notice>>,
}

impl MemoryNotices {
    pub fn new(notices: impl IntoIterator<Item = Notice>) -> Self {
        let this = Self::default();
        notices.into_iter().for_each(|n| this.insert(n));
        this
    }

    pub fn insert(&self, notice: Notice) {
        let mut map = self.notices.lock().expect("notice map lock");
        map.insert(notice.id.clone(), notice);
    }
}

impl NoticeSource for MemoryNotices {
    fn find<'a>(
        &'a self,
        channel: &'a ChannelId,
        id: &'a NoticeId,
        _received_by: u64,
    ) -> BoxFuture<'a, Result<Option<Notice>, DeliveryError>> {
        let map = self.notices.lock().expect("notice map lock");
        let found = map.get(id).filter(|n| &n.channel_id == channel).cloned();
        Box::pin(std::future::ready(Ok(found)))
    }
}

#[cfg(test)]
mod tests {
    use aws_sdk_dynamodb::types::AttributeValue;
    use relay_test_util::dynamo::{client, query_page};
    use relay_test_util::fixture::notice;

    use super::*;

    fn store(rules: &[&aws_smithy_mocks::Rule]) -> StoreNotices {
        StoreNotices::new(NoticeStore::new(client(rules), "notices"))
    }

    fn last_key() -> Option<relay_test_util::dynamo::Item> {
        Some(relay_test_util::dynamo::item([(
            "pk",
            AttributeValue::S("x".into()),
        )]))
    }

    #[tokio::test]
    async fn store_finds_notice_on_a_later_page() {
        let (a, b) = (notice(), notice());
        let first = query_page(vec![relay_store::to_item(&a)], last_key());
        let second = query_page(vec![relay_store::to_item(&b)], None);
        let rules = aws_smithy_mocks::RuleMode::Sequential;
        let ddb = aws_smithy_mocks::mock_client!(aws_sdk_dynamodb, rules, [&first, &second]);
        let s = StoreNotices::new(NoticeStore::new(ddb, "notices"));
        let found = s.find(&b.channel_id, &b.id, b.sent_at).await.unwrap();
        assert_eq!(found, Some(b));
    }

    #[tokio::test]
    async fn store_stops_past_the_lookback_window() {
        let old = Notice {
            sent_at: 0,
            ..notice()
        };
        let wanted = notice();
        // 続きのページがあっても、窓より古い通知に達したらたどるのをやめる。
        let page = query_page(vec![relay_store::to_item(&old)], last_key());
        let s = store(&[&page]).with_lookback(1_000);
        let found = s.find(&wanted.channel_id, &wanted.id, wanted.sent_at);
        assert_eq!(found.await.unwrap(), None);
        assert_eq!(page.num_calls(), 1);
    }
}
