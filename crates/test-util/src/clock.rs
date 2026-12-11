//! テスト用の時計。時刻はすべて UNIX 時刻（ミリ秒）。
//!
//! - [`fixed_clock`] は、いつも [`FIXED_NOW`] を返す `fn() -> u64`
//! - [`ThreadClock`] は、スレッドローカルの時刻を読む `fn() -> u64`。`AppState::clock` のような関数
//!   ポインタに渡しつつ、テストの中から時刻を進めたいときに使う
//! - [`GlobalClock`] は、プロセス全体で 1 つの時刻を読む `fn() -> u64`。マルチスレッドのランタイムで
//!   別のスレッドから時計を読むときに使う。使っている間はほかのテストを待たせる

use std::cell::Cell;
use std::marker::PhantomData;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};

/// テストの基準の時刻（2023-11-14T22:13:20Z）。
pub const FIXED_NOW: u64 = 1_700_000_000_000;

pub const SECOND: u64 = 1_000;
pub const MINUTE: u64 = 60 * SECOND;
pub const HOUR: u64 = 60 * MINUTE;
pub const DAY: u64 = 24 * HOUR;

/// いつも [`FIXED_NOW`] を返す。
pub fn fixed_clock() -> u64 {
    FIXED_NOW
}

/// [`FIXED_NOW`] と同じ日（UTC）の `hour:minute`。静かな時間帯のテストなどで使う。
pub fn at_utc(hour: u64, minute: u64) -> u64 {
    assert!(hour < 24 && minute < 60, "invalid time {hour}:{minute}");
    FIXED_NOW - FIXED_NOW % DAY + hour * HOUR + minute * MINUTE
}

thread_local! {
    static THREAD_NOW: Cell<Option<u64>> = const { Cell::new(None) };
}

/// スレッドローカルの時計。入れたスレッドで [`ThreadClock::now_fn`] を呼ぶと、この時刻になる。
///
/// `#[tokio::test]` の既定のランタイムは今のスレッドだけで動くので、ハンドラの中で読んでも同じ
/// 時刻になる。手放すと時刻は消え、同じスレッドで次に走るテストに残らない。
#[derive(Debug)]
pub struct ThreadClock {
    // スレッドローカルの時刻を指すので、ほかのスレッドへ渡せないようにする。
    _not_send: PhantomData<*const ()>,
}

impl ThreadClock {
    /// 今のスレッドの時刻を `start` にする。すでに入っていれば panic する。
    pub fn install(start: u64) -> Self {
        THREAD_NOW.with(|c| {
            assert!(c.get().is_none(), "a ThreadClock is already installed");
            c.set(Some(start));
        });
        Self {
            _not_send: PhantomData,
        }
    }

    /// スレッドローカルの時刻を読む関数。時計が入っていないスレッドで呼ばれたら panic する。
    pub fn now_fn() -> fn() -> u64 {
        fn read() -> u64 {
            let now = THREAD_NOW.with(Cell::get);
            now.expect("ThreadClock is not installed on this thread")
        }
        read
    }

    pub fn now(&self) -> u64 {
        Self::now_fn()()
    }

    pub fn advance(&self, ms: u64) -> u64 {
        let t = self.now() + ms;
        THREAD_NOW.with(|c| c.set(Some(t)));
        t
    }
}

impl Drop for ThreadClock {
    fn drop(&mut self) {
        THREAD_NOW.with(|c| c.set(None));
    }
}

static GLOBAL_NOW: AtomicU64 = AtomicU64::new(FIXED_NOW);
static GLOBAL_LOCK: Mutex<()> = Mutex::new(());

/// プロセス全体で 1 つの時計。[`GlobalClock::lock`] で手に入れている間だけ使う。
///
/// 並行に走るテストが同じ時刻を書き換えないよう、ロックで 1 つずつにする。
pub struct GlobalClock {
    _guard: MutexGuard<'static, ()>,
}

impl GlobalClock {
    /// ロックを取って時刻を `start` にする。ほかのテストが使っていれば待つ。
    pub fn lock(start: u64) -> Self {
        // 前のテストが panic してロックが壊れていても、時刻は入れ直すので使ってよい。
        let guard = GLOBAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        GLOBAL_NOW.store(start, Ordering::SeqCst);
        Self { _guard: guard }
    }

    /// 全体の時刻を読む関数。どのスレッドから呼んでもよい。
    pub fn now_fn() -> fn() -> u64 {
        fn read() -> u64 {
            GLOBAL_NOW.load(Ordering::SeqCst)
        }
        read
    }

    pub fn advance(&self, ms: u64) -> u64 {
        GLOBAL_NOW.fetch_add(ms, Ordering::SeqCst) + ms
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thread_clock_works_as_fn_pointer_and_is_per_thread() {
        let clock = ThreadClock::install(1_000);
        let f: fn() -> u64 = ThreadClock::now_fn();
        clock.advance(SECOND);
        assert_eq!(f(), 2_000);
        let other = std::thread::spawn(|| THREAD_NOW.with(Cell::get));
        assert_eq!(other.join().unwrap(), None);
        drop(clock);
        assert_eq!(ThreadClock::install(3).now(), 3);
    }

    #[test]
    #[should_panic(expected = "not installed")]
    fn thread_clock_panics_without_install() {
        ThreadClock::now_fn()();
    }

    #[test]
    fn global_clock_is_visible_from_other_threads() {
        let clock = GlobalClock::lock(FIXED_NOW);
        clock.advance(HOUR);
        let seen = std::thread::spawn(|| GlobalClock::now_fn()());
        assert_eq!(seen.join().unwrap(), FIXED_NOW + HOUR);
        assert_eq!(at_utc(22, 13) + 20 * SECOND, FIXED_NOW);
    }
}
