//! 入力から決まる ID。
//!
//! SQS のメッセージは 2 回以上届くことがある。同じ通知と購読からはいつも同じ配信の ID を作り、
//! 2 回目の書き込みを「すでにある」として弾けるようにする。

use relay_model::{AuditEventId, DeliveryId, ModelId, NoticeId, SubscriptionId};
use sha2::{Digest, Sha256};

/// ID の本体に使うハッシュの桁数（16 進）。
const DIGEST_CHARS: usize = 24;

fn derive<T: ModelId>(parts: &[&str]) -> T {
    let mut hasher = Sha256::new();
    for p in parts {
        hasher.update(p.as_bytes());
        // 区切りを入れて、("ab", "c") と ("a", "bc") を区別する。
        hasher.update([0u8]);
    }
    let hex: String = hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    T::from_body(&hex[..DIGEST_CHARS]).expect("hex digest is a valid id body")
}

/// 通知 `notice` を購読 `subscription` へ届ける配信の ID。
pub fn delivery_id(notice: &NoticeId, subscription: &SubscriptionId) -> DeliveryId {
    derive(&["delivery", notice.as_str(), subscription.as_str()])
}

/// 配信がデッドレターになったことを記録する監査イベントの ID。再処理のたびに別の ID になるよう、
/// 試行の回数も入れる。
pub fn dead_letter_event_id(delivery: &DeliveryId, attempts: usize) -> AuditEventId {
    derive(&["dead_letter", delivery.as_str(), &attempts.to_string()])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn derived_ids_are_stable_and_distinct() {
        let n: NoticeId = "n_1".parse().unwrap();
        let (s1, s2): (SubscriptionId, SubscriptionId) =
            ("s_1".parse().unwrap(), "s_2".parse().unwrap());
        let a = delivery_id(&n, &s1);
        assert_eq!(a, delivery_id(&n, &s1));
        assert_ne!(a, delivery_id(&n, &s2));
        assert!(a.as_str().starts_with("d_"));
        assert_eq!(a.body().len(), DIGEST_CHARS);
        assert_ne!(dead_letter_event_id(&a, 1), dead_letter_event_id(&a, 2));
    }
}
