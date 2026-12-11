//! 配信先の種類ごとの送り手。
//!
//! 送り手は 1 回の試行の結果を [`AttemptOutcome`] で返す。送れなかったことも結果の 1 つなので、
//! エラーにはしない。再試行するかどうかは、結果をもとに配信のモデルが決める。

use std::sync::Arc;

use relay_model::{AttemptOutcome, Delivery, Destination, DestinationKind};
use relay_template::{RenderedMessage, Target};

use crate::notice::BoxFuture;

/// 送るもの 1 件。
#[derive(Debug, Clone, Copy)]
pub struct Outgoing<'a> {
    pub delivery: &'a Delivery,
    /// 何回目の試行か（1 始まり）。
    pub attempt: u32,
    pub destination: &'a Destination,
    pub message: &'a RenderedMessage,
    /// 送り始めた時刻。`Retry-After` の日時の解釈に使う。
    pub now: u64,
}

/// 1 種類の配信先へ送る。
pub trait Transport: Send + Sync {
    fn send<'a>(&'a self, out: Outgoing<'a>) -> BoxFuture<'a, AttemptOutcome>;
}

/// 配信先の種類から、テンプレートの種類を選ぶ。
pub fn target_for(kind: DestinationKind) -> Target {
    match kind {
        DestinationKind::Webhook => Target::Webhook,
        DestinationKind::Email => Target::Email,
        DestinationKind::Chat => Target::Chat,
    }
}

/// 送り手が扱わない種類の配信先を渡された。設定の誤りなので、再試行しても直らない。
pub(crate) fn misrouted(sender: &str, destination: &Destination) -> AttemptOutcome {
    tracing::error!(sender, destination = %destination.describe(), "misrouted delivery");
    AttemptOutcome::HttpError {
        status: 421,
        retry_after_ms: None,
    }
}

/// 配信先の種類ごとの送り手。
#[derive(Clone)]
pub struct Transports {
    webhook: Arc<dyn Transport>,
    email: Arc<dyn Transport>,
    chat: Arc<dyn Transport>,
}

impl Transports {
    pub fn new(
        webhook: Arc<dyn Transport>,
        email: Arc<dyn Transport>,
        chat: Arc<dyn Transport>,
    ) -> Self {
        Self {
            webhook,
            email,
            chat,
        }
    }

    pub fn get(&self, kind: DestinationKind) -> &dyn Transport {
        match kind {
            DestinationKind::Webhook => self.webhook.as_ref(),
            DestinationKind::Email => self.email.as_ref(),
            DestinationKind::Chat => self.chat.as_ref(),
        }
    }
}
