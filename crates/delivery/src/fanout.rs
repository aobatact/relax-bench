//! 通知の展開。届いた通知を、チャンネルの購読ごとの配信にする。
//!
//! 購読のフィルタ（[`Subscription::evaluate`]）で、配信する、飛ばす、静かな時間帯の後まで遅らせるを決め、
//! 配信するものと遅らせるものは配信を作って保存する。配信の ID は通知と購読から決まるので、
//! 同じ通知を二度展開しても配信は重ならない。

use relay_domain::Notice;
use relay_dynamo::{DeliveryRepo, RepoError, SubscriptionRepo};
use relay_model::{
    Delivery, DeliveryId, FilterDecision, PageRequest, SkipReason, Subscription, SubscriptionId,
    TenantId,
};

use crate::error::DeliveryError;
use crate::ids;

/// 購読を読むときの 1 ページの件数。
const SUBSCRIPTION_PAGE: u32 = PageRequest::MAX_LIMIT;

/// 展開の結果。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FanOutReport {
    /// 今すぐ送る配信。呼び出し側が配信の実行を依頼する。
    pub ready: Vec<DeliveryId>,
    /// 静かな時間帯の後に送る配信と、その時刻。期限が来たら掃除の処理が拾う。
    pub deferred: Vec<(DeliveryId, u64)>,
    pub skipped: Vec<(SubscriptionId, SkipReason)>,
    /// 前の展開ですでに作られていた配信。状態は前の処理に任せる。
    pub duplicates: Vec<DeliveryId>,
}

impl FanOutReport {
    /// 作った配信の数（重複を除く）。
    pub fn created(&self) -> usize {
        self.ready.len() + self.deferred.len()
    }
}

#[derive(Debug, Clone)]
pub struct FanOut {
    subscriptions: SubscriptionRepo,
    deliveries: DeliveryRepo,
    clock: fn() -> u64,
}

impl FanOut {
    pub fn new(
        subscriptions: SubscriptionRepo,
        deliveries: DeliveryRepo,
        clock: fn() -> u64,
    ) -> Self {
        Self {
            subscriptions,
            deliveries,
            clock,
        }
    }

    /// `tenant` のチャンネルに届いた `notice` を展開する。
    ///
    /// 途中で失敗したら、それまでに作った配信は残したままエラーを返す。やり直せば残りを作る。
    pub async fn expand(
        &self,
        tenant: &TenantId,
        notice: &Notice,
    ) -> Result<FanOutReport, DeliveryError> {
        let now = (self.clock)();
        let mut report = FanOutReport::default();
        let mut page = PageRequest::first(SUBSCRIPTION_PAGE);
        loop {
            let subs = self
                .subscriptions
                .list_by_channel(tenant, &notice.channel_id, &page)
                .await?;
            for sub in &subs.items {
                self.expand_one(sub, notice, now, &mut report).await?;
            }
            match subs.next_cursor {
                Some(cursor) => page = page.next(cursor),
                None => break,
            }
        }
        tracing::info!(
            notice_id = %notice.id,
            channel_id = %notice.channel_id,
            ready = report.ready.len(),
            deferred = report.deferred.len(),
            skipped = report.skipped.len(),
            duplicates = report.duplicates.len(),
            "expanded notice"
        );
        Ok(report)
    }

    async fn expand_one(
        &self,
        sub: &Subscription,
        notice: &Notice,
        now: u64,
        report: &mut FanOutReport,
    ) -> Result<(), DeliveryError> {
        let deliver_at = match sub.evaluate(notice, now) {
            FilterDecision::Deliver => None,
            FilterDecision::Defer { until } => Some(until),
            FilterDecision::Skip { reason } => {
                tracing::debug!(subscription_id = %sub.id, %reason, "skipped subscription");
                report.skipped.push((sub.id.clone(), reason));
                return Ok(());
            }
        };
        let id = ids::delivery_id(&notice.id, &sub.id);
        let delivery = Delivery::for_notice(id.clone(), sub, notice, deliver_at, now);
        match self.deliveries.insert(&delivery).await {
            Ok(_) => {}
            Err(RepoError::AlreadyExists { .. }) => {
                report.duplicates.push(id);
                return Ok(());
            }
            Err(e) => return Err(e.into()),
        }
        match deliver_at {
            Some(at) if at > now => report.deferred.push((id, at)),
            _ => report.ready.push(id),
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use aws_sdk_dynamodb::operation::put_item::PutItemError;
    use aws_smithy_mocks::{Rule, mock};
    use relay_dynamo::{Table, ToItem};
    use relay_model::{DeliveryStatus, QuietHours, SubscriptionFilter};
    use relay_test_util::clock::{HOUR, at_utc};
    use relay_test_util::dynamo::{client, put_item_recorder, query_page};
    use relay_test_util::fixture::{chat_subscription, email_subscription, notice};
    use relay_test_util::{FIXED_NOW, fixed_clock};

    use super::*;

    fn fan_out(rules: &[&Rule]) -> FanOut {
        let table = Table::new(client(rules), "relay");
        FanOut::new(
            SubscriptionRepo::new(table.clone()),
            DeliveryRepo::new(table),
            fixed_clock,
        )
    }

    fn tenant() -> TenantId {
        relay_test_util::id(relay_test_util::fixture::TENANT)
    }

    #[tokio::test]
    async fn creates_deliveries_for_matching_subscriptions() {
        let deliver = email_subscription();
        let mut paused = chat_subscription();
        paused.pause(FIXED_NOW).unwrap();
        let mut keyword = chat_subscription();
        keyword.filter.keywords = vec!["deploy".into()];
        let subs = query_page(
            vec![deliver.to_item(), paused.to_item(), keyword.to_item()],
            None,
        );
        let (put, puts) = put_item_recorder();
        let n = notice();

        let report = fan_out(&[&subs, &put]).expand(&tenant(), &n).await.unwrap();

        let id = ids::delivery_id(&n.id, &deliver.id);
        assert_eq!(report.ready, vec![id.clone()]);
        assert_eq!(
            report.skipped,
            vec![
                (paused.id, SkipReason::Paused),
                (keyword.id, SkipReason::NoKeywordMatch)
            ]
        );
        let item = puts.only().item;
        assert_eq!(item["id"].as_s().unwrap(), id.as_str());
        assert_eq!(
            item["status"].as_s().unwrap(),
            DeliveryStatus::Pending.as_ref()
        );
        assert_eq!(item["ver"].as_n().unwrap(), "1");
    }

    #[tokio::test]
    async fn defers_during_quiet_hours() {
        let mut sub = email_subscription();
        // 22:00〜24:00（UTC）は静かな時間帯。FIXED_NOW は 22:13。
        sub.filter = SubscriptionFilter {
            quiet_hours: Some(QuietHours::new(22 * 60, 0, 0).unwrap()),
            ..Default::default()
        };
        assert!(FIXED_NOW >= at_utc(22, 0));
        let subs = query_page(vec![sub.to_item()], None);
        let (put, puts) = put_item_recorder();

        let report = fan_out(&[&subs, &put])
            .expand(&tenant(), &notice())
            .await
            .unwrap();

        let [(_, until)] = report.deferred.as_slice() else {
            panic!("{report:?}")
        };
        assert_eq!(*until, at_utc(22, 0) + 2 * HOUR);
        assert!(report.ready.is_empty());
        let item = puts.only().item;
        assert_eq!(item["next_attempt_at"].as_n().unwrap(), &until.to_string());
    }

    #[tokio::test]
    async fn existing_delivery_is_a_duplicate() {
        let sub = email_subscription();
        let subs = query_page(vec![sub.to_item()], None);
        let exists = mock!(aws_sdk_dynamodb::Client::put_item).then_error(|| {
            PutItemError::ConditionalCheckFailedException(
                aws_sdk_dynamodb::types::error::ConditionalCheckFailedException::builder().build(),
            )
        });
        let n = notice();
        let report = fan_out(&[&subs, &exists])
            .expand(&tenant(), &n)
            .await
            .unwrap();
        assert_eq!(report.duplicates, vec![ids::delivery_id(&n.id, &sub.id)]);
        assert_eq!(report.created(), 0);
    }

    #[tokio::test]
    async fn throttled_write_is_retryable() {
        let subs = query_page(vec![email_subscription().to_item()], None);
        // test-util の `throttled` はエラーコードを持たないので、コードつきで作る。
        let put = mock!(aws_sdk_dynamodb::Client::put_item).then_error(|| {
            PutItemError::ProvisionedThroughputExceededException(
                aws_sdk_dynamodb::types::error::ProvisionedThroughputExceededException::builder()
                    .meta(
                        aws_sdk_dynamodb::error::ErrorMetadata::builder()
                            .code("ProvisionedThroughputExceededException")
                            .build(),
                    )
                    .build(),
            )
        });
        let err = fan_out(&[&subs, &put])
            .expand(&tenant(), &notice())
            .await
            .unwrap_err();
        assert!(err.is_retryable(), "{err}");
    }
}
