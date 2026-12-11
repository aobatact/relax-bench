//! 通知を購読者へ配信する。
//!
//! - 展開: 届いた通知を、チャンネルの購読ごとの配信にする（[`fanout`]）
//! - 1 件の配信を進める。読む → 送信中にする → 送る → 結果を記録する（[`process`]）
//! - 送る時刻の来た配信をまとめて拾って進める（[`sweep`]）
//! - 配信先の種類ごとの送り手（[`transport`]、[`webhook`]、[`queue`]）
//! - デッドレターになった配信の後始末。監査イベントとデッドレターキュー（[`dead_letter`]）
//! - 配信のもとになった通知の読み直し（[`notice`]）
//!
//! 時刻はすべて UNIX 時刻（ミリ秒）で、`fn() -> u64` の時計から読む。

pub mod dead_letter;
pub mod error;
pub mod fanout;
pub mod ids;
pub mod notice;
pub mod process;
pub mod queue;
pub mod sweep;
pub mod transport;
pub mod webhook;

pub use dead_letter::{DeadLetterQueue, DeadLetterRecord, DeadLetters};
pub use error::DeliveryError;
pub use fanout::{FanOut, FanOutReport};
pub use notice::{BoxFuture, MemoryNotices, NoticeSource, StoreNotices};
pub use process::{ProcessOutcome, Processor};
pub use queue::{ForwardMessage, QueueSender};
pub use sweep::{SweepOptions, SweepOutcome, SweepReport, Sweeper};
pub use transport::{Outgoing, Transport, Transports};
pub use webhook::{SIGNATURE_HEADER, WebhookSender};
