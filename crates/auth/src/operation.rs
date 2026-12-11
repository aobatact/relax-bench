//! API の操作と、それぞれに必要なスコープ。

use relay_model::Scope;
use strum::{Display, EnumIter};

/// 認可の判定の対象になる API の操作。
///
/// 名前（`create_channel` など）はログとエラーの応答に使う。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Display, EnumIter)]
#[strum(serialize_all = "snake_case")]
pub enum Operation {
    PublishNotice,
    ReadNotices,
    ReadChannels,
    CreateChannel,
    UpdateChannel,
    ArchiveChannel,
    ReadSubscriptions,
    CreateSubscription,
    UpdateSubscription,
    DeleteSubscription,
    ReadTemplates,
    CreateTemplate,
    ReviseTemplate,
    ReadDeliveries,
    Redeliver,
    ReadAuditLog,
    ManageApiKeys,
    ManageTenant,
}

impl Operation {
    /// この操作に必要なスコープ。すべてを満たす必要がある。
    pub fn required_scopes(self) -> &'static [Scope] {
        use Scope::*;
        match self {
            Self::PublishNotice => &[NoticesWrite],
            Self::ReadNotices => &[NoticesRead],
            Self::ReadChannels => &[ChannelsRead],
            Self::CreateChannel | Self::UpdateChannel | Self::ArchiveChannel => &[ChannelsWrite],
            Self::ReadSubscriptions => &[SubscriptionsRead],
            Self::CreateSubscription | Self::UpdateSubscription | Self::DeleteSubscription => {
                &[SubscriptionsWrite]
            }
            // テンプレートには読み取り専用のスコープがないので、チャンネルの読み取りで代える。
            Self::ReadTemplates => &[ChannelsRead],
            Self::CreateTemplate | Self::ReviseTemplate => &[TemplatesWrite],
            Self::ReadDeliveries => &[DeliveriesRead],
            // 再送は通知をもう一度送ることになるので、配信の閲覧に加えて通知の書き込みも要る。
            Self::Redeliver => &[DeliveriesRead, NoticesWrite],
            Self::ReadAuditLog => &[AuditRead],
            Self::ManageApiKeys | Self::ManageTenant => &[Admin],
        }
    }

    /// `scopes` で足りないスコープ。足りていれば空。
    pub fn missing_scopes<'a>(
        self,
        scopes: impl IntoIterator<Item = &'a Scope> + Clone,
    ) -> Vec<Scope> {
        self.required_scopes()
            .iter()
            .copied()
            .filter(|&required| !scopes.clone().into_iter().any(|s| s.covers(required)))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use strum::IntoEnumIterator;

    use super::*;

    #[test]
    fn admin_covers_every_operation() {
        let admin = BTreeSet::from([Scope::Admin]);
        for op in Operation::iter() {
            assert!(!op.required_scopes().is_empty(), "{op}");
            assert!(op.missing_scopes(&admin).is_empty(), "{op}");
        }
        assert_eq!(Operation::ReviseTemplate.to_string(), "revise_template");
    }

    /// 操作ごとに、持っているスコープと足りないスコープの組。
    #[test]
    fn missing_scopes_by_operation() {
        use Operation::*;
        use Scope::*;
        let cases: [(Operation, &[Scope], &[Scope]); 6] = [
            // 書き込みのスコープは同じ対象の読み取りを含む。
            (ReadSubscriptions, &[SubscriptionsWrite], &[]),
            (CreateChannel, &[SubscriptionsWrite], &[ChannelsWrite]),
            (ReviseTemplate, &[ChannelsWrite], &[TemplatesWrite]),
            (ReadAuditLog, &[ChannelsWrite, TemplatesWrite], &[AuditRead]),
            (Redeliver, &[DeliveriesRead], &[NoticesWrite]),
            (Redeliver, &[], &[DeliveriesRead, NoticesWrite]),
        ];
        for (op, have, want) in cases {
            let have: BTreeSet<Scope> = have.iter().copied().collect();
            assert_eq!(op.missing_scopes(&have), want, "{op}");
        }
    }
}
