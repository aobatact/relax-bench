//! 送信者ごとの固定ウィンドウのレート制限。

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RateWindow {
    /// ウィンドウの長さ（ミリ秒）
    pub width_ms: u64,
    /// ウィンドウあたりの上限
    pub limit: u32,
}

impl RateWindow {
    pub const DEFAULT: Self = Self {
        width_ms: 60_000,
        limit: 30,
    };

    /// 時刻が属するウィンドウの開始時刻。
    pub fn window_start(&self, now_ms: u64) -> u64 {
        now_ms - now_ms % self.width_ms
    }

    /// 保存用のキー。
    pub fn key(&self, sender: &crate::UserId, now_ms: u64) -> String {
        format!("rate#{}#{}", sender, self.window_start(now_ms))
    }

    /// すでに `used` 件送っているとき、もう 1 件送れるか。
    pub fn allows(&self, used: u32) -> bool {
        used < self.limit
    }

    /// 次のウィンドウまでの残り時間（ミリ秒）。
    pub fn retry_after_ms(&self, now_ms: u64) -> u64 {
        self.window_start(now_ms) + self.width_ms - now_ms
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::UserId;

    #[test]
    fn window_start_aligns() {
        let w = RateWindow::DEFAULT;
        assert_eq!(w.window_start(0), 0);
        assert_eq!(w.window_start(59_999), 0);
        assert_eq!(w.window_start(60_000), 60_000);
        assert_eq!(w.window_start(125_000), 120_000);
    }

    #[test]
    fn key_includes_sender_and_window() {
        let w = RateWindow::DEFAULT;
        let u = UserId::new("u_bob").unwrap();
        assert_eq!(w.key(&u, 61_000), "rate#u_bob#60000");
    }

    #[test]
    fn allows_up_to_limit() {
        let w = RateWindow { width_ms: 10, limit: 2 };
        assert!(w.allows(0));
        assert!(w.allows(1));
        assert!(!w.allows(2));
    }

    #[test]
    fn retry_after() {
        let w = RateWindow { width_ms: 1000, limit: 1 };
        assert_eq!(w.retry_after_ms(1000), 1000);
        assert_eq!(w.retry_after_ms(1999), 1);
    }
}
