//! 契約の上限を超えるかの判定。
//!
//! 現在の数は呼び出し側が数えて渡す。数えてから作るまでの間に別の要求が作ることはあるが、
//! 上限は厳密な保証ではなく利用の目安なので、多少の超過は許す。

use std::fmt;

use relay_model::{Plan, PlanLimits};

/// 上限のある資源。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, strum::Display, strum::EnumIter)]
#[strum(serialize_all = "snake_case")]
pub enum QuotaResource {
    Channels,
    /// 1 つのチャンネルの購読。
    SubscriptionsPerChannel,
    ApiKeys,
    /// 1 か月の配信。
    MonthlyDeliveries,
}

impl QuotaResource {
    pub fn limit(self, limits: &PlanLimits) -> u64 {
        match self {
            Self::Channels => limits.max_channels.into(),
            Self::SubscriptionsPerChannel => limits.max_subscriptions_per_channel.into(),
            Self::ApiKeys => limits.max_api_keys.into(),
            Self::MonthlyDeliveries => limits.monthly_deliveries,
        }
    }
}

/// 上限を超える。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuotaExceeded {
    pub plan: Plan,
    pub resource: QuotaResource,
    pub limit: u64,
    pub current: u64,
    pub requested: u64,
}

impl QuotaExceeded {
    pub fn status_code(&self) -> u16 {
        // 配信数は月が替われば戻るので 429、それ以外は契約を変えるまで戻らないので 403。
        match self.resource {
            QuotaResource::MonthlyDeliveries => 429,
            _ => 403,
        }
    }
}

impl fmt::Display for QuotaExceeded {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} quota of the {} plan is {}: {} in use, {} requested",
            self.resource, self.plan, self.limit, self.current, self.requested
        )
    }
}

impl std::error::Error for QuotaExceeded {}

/// `current` 個あるところに `requested` 個を足すと、`plan` の上限を超えるか。
pub fn check_quota(
    plan: Plan,
    resource: QuotaResource,
    current: u64,
    requested: u64,
) -> Result<(), QuotaExceeded> {
    let limit = resource.limit(&plan.limits());
    if current.saturating_add(requested) <= limit {
        Ok(())
    } else {
        Err(QuotaExceeded {
            plan,
            resource,
            limit,
            current,
            requested,
        })
    }
}

#[cfg(test)]
mod tests {
    use strum::IntoEnumIterator;

    use super::*;

    #[test]
    fn allows_up_to_the_limit() {
        use QuotaResource::*;
        assert_eq!(check_quota(Plan::Free, Channels, 4, 1), Ok(()));
        let err = check_quota(Plan::Free, Channels, 5, 1).unwrap_err();
        assert_eq!((err.limit, err.current, err.requested), (5, 5, 1));
        assert_eq!(err.status_code(), 403);
        let msg = "channels quota of the free plan is 5: 5 in use, 1 requested";
        assert_eq!(err.to_string(), msg);
        // まとめて作るときは、作る数をすべて数える。足し算はあふれない。
        assert!(check_quota(Plan::Free, Channels, 3, 3).is_err());
        assert!(check_quota(Plan::Enterprise, ApiKeys, u64::MAX, 1).is_err());
        let monthly = check_quota(Plan::Free, MonthlyDeliveries, 9_999, 2).unwrap_err();
        assert_eq!(monthly.status_code(), 429);
    }

    #[test]
    fn upgrading_plan_raises_every_limit() {
        for r in QuotaResource::iter() {
            let free = r.limit(&Plan::Free.limits());
            let standard = r.limit(&Plan::Standard.limits());
            assert!(free < standard, "{r}");
            assert!(check_quota(Plan::Standard, r, free, 1).is_ok(), "{r}");
        }
    }
}
