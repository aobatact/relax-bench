//! モックが受けたリクエストの記録。

use std::sync::{Arc, Mutex};

/// 受けたリクエストを順にためる入れ物。クローンしたものは同じ記録を指す。
#[derive(Debug)]
pub struct Recorded<T>(Arc<Mutex<Vec<T>>>);

impl<T> Clone for Recorded<T> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl<T> Default for Recorded<T> {
    fn default() -> Self {
        Self(Arc::new(Mutex::new(Vec::new())))
    }
}

impl<T: Clone> Recorded<T> {
    pub(crate) fn push(&self, v: T) {
        self.0.lock().expect("recorder lock").push(v);
    }

    /// これまでに受けたものの写し。
    pub fn all(&self) -> Vec<T> {
        self.0.lock().expect("recorder lock").clone()
    }

    /// ちょうど 1 件だけ受けていれば、それを返す。
    #[track_caller]
    pub fn only(&self) -> T {
        let mut all = self.all();
        assert_eq!(all.len(), 1, "expected exactly one request");
        all.remove(0)
    }
}
