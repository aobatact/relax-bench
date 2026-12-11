//! テスト用の ID。
//!
//! 並行に走るテストどうしでも重ならないよう、プロセス全体で 1 つの連番から作る。

use std::sync::atomic::{AtomicU64, Ordering};

use relay_model::ModelId;

static SEQ: AtomicU64 = AtomicU64::new(1);

/// 次の連番。1 から始まり、プロセスの中で重ならない。
pub fn next_seq() -> u64 {
    SEQ.fetch_add(1, Ordering::Relaxed)
}

/// まだ使っていない ID（`t_test-12` など）。
pub fn fresh_id<T: ModelId>() -> T {
    T::from_body(&format!("test-{}", next_seq())).expect("generated test id is valid")
}

/// 文字列から ID を作る。正しくなければ、書き間違いとして panic する。
#[track_caller]
pub fn id<T: ModelId>(raw: &str) -> T {
    raw.parse()
        .unwrap_or_else(|e| panic!("bad test {} {raw:?}: {e}", T::KIND))
}

#[cfg(test)]
mod tests {
    use super::*;
    use relay_model::{ChannelId, DeliveryId, TemplateId, TenantId};

    #[test]
    fn fresh_ids_do_not_collide_and_use_the_prefix() {
        let a: TenantId = fresh_id();
        let b: TenantId = fresh_id();
        assert_ne!(a, b);
        assert!(a.as_str().starts_with("t_test-"));
        assert!(fresh_id::<DeliveryId>().as_str().starts_with("d_"));
        assert!(fresh_id::<TemplateId>().as_str().starts_with("tp_"));
    }

    #[test]
    #[should_panic(expected = "bad test channel id")]
    fn id_panics_on_bad_input() {
        let _: ChannelId = id("ops");
    }
}
