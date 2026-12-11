//! テストでログの出力を取り出すための道具。ほかのクレートのテストからも使う。

use std::io;
use std::sync::{Arc, Mutex};

use serde_json::Value;
use tracing::subscriber::DefaultGuard;
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::layer::SubscriberExt;

use crate::json::JsonLayer;

/// 書き込まれたログを貯めておく `MakeWriter`。複製しても同じバッファを共有する。
#[derive(Clone, Default)]
pub struct CapturedLogs(Arc<Mutex<Vec<u8>>>);

impl CapturedLogs {
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().expect("log buffer poisoned")).into_owned()
    }

    /// 行ごとに JSON としてパースする。JSON でない行があれば panic する。
    pub fn lines(&self) -> Vec<Value> {
        self.text()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("not JSON: {l:?}: {e}")))
            .collect()
    }

    /// `event` フィールドが `name` の行。
    pub fn events(&self, name: &str) -> Vec<Value> {
        self.lines()
            .into_iter()
            .filter(|l| l["event"] == name)
            .collect()
    }
}

pub struct CapturedWriter(Arc<Mutex<Vec<u8>>>);

impl io::Write for CapturedWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0
            .lock()
            .expect("log buffer poisoned")
            .extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl<'a> MakeWriter<'a> for CapturedLogs {
    type Writer = CapturedWriter;

    fn make_writer(&'a self) -> Self::Writer {
        CapturedWriter(self.0.clone())
    }
}

/// `f` の中で出たログを、時刻なしの JSON で取り出す。
pub fn capture<R>(f: impl FnOnce() -> R) -> (R, CapturedLogs) {
    let logs = CapturedLogs::default();
    let subscriber =
        tracing_subscriber::registry().with(JsonLayer::new(logs.clone()).with_timestamp(false));
    let result = tracing::subscriber::with_default(subscriber, f);
    (result, logs)
}

/// 非同期のテスト用。ガードを持っているあいだ、このスレッドのログを取り出す。
pub fn capture_default() -> (DefaultGuard, CapturedLogs) {
    let logs = CapturedLogs::default();
    let subscriber =
        tracing_subscriber::registry().with(JsonLayer::new(logs.clone()).with_timestamp(false));
    (tracing::subscriber::set_default(subscriber), logs)
}
