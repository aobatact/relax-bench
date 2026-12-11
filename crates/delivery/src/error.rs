//! 配信の処理のエラー。
//!
//! ワーカーは [`DeliveryError::is_retryable`] で、メッセージを SQS に戻して再処理させるか
//! （バッチの部分的な失敗として返すか）を決める。

use std::fmt;

use relay_dynamo::{ErrorKind, RepoError};
use relay_model::ModelError;
use relay_template::TemplateError;

#[derive(Debug)]
pub enum DeliveryError {
    /// DynamoDB の読み書きに失敗した。
    Repo(RepoError),
    /// 状態遷移の規則に反した。読んだ値が古いなど、処理の前提が崩れている。
    Model(ModelError),
    /// テンプレートを評価できなかった。
    Template(TemplateError),
    /// 通知の保存先を読めなかった。
    NoticeStore(String),
    /// 配信のキュー（SQS）に積めなかった。
    Queue(String),
}

impl DeliveryError {
    /// 時間をおいてやり直せば成功しうるか。
    pub fn is_retryable(&self) -> bool {
        match self {
            Self::Repo(e) => e.kind() == ErrorKind::Unavailable,
            Self::NoticeStore(_) | Self::Queue(_) => true,
            Self::Model(_) | Self::Template(_) => false,
        }
    }

    /// 楽観的ロックの失敗など、ほかのワーカーと競合した。
    pub fn is_conflict(&self) -> bool {
        matches!(self, Self::Repo(e) if e.kind() == ErrorKind::Conflict)
    }
}

impl fmt::Display for DeliveryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Repo(e) => write!(f, "repository error: {e}"),
            Self::Model(e) => write!(f, "invalid delivery state: {e}"),
            Self::Template(e) => write!(f, "template error: {e}"),
            Self::NoticeStore(e) => write!(f, "notice store error: {e}"),
            Self::Queue(e) => write!(f, "queue error: {e}"),
        }
    }
}

impl std::error::Error for DeliveryError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Repo(e) => Some(e),
            Self::Model(e) => Some(e),
            Self::Template(e) => Some(e),
            Self::NoticeStore(_) | Self::Queue(_) => None,
        }
    }
}

impl From<RepoError> for DeliveryError {
    fn from(e: RepoError) -> Self {
        Self::Repo(e)
    }
}

impl From<ModelError> for DeliveryError {
    fn from(e: ModelError) -> Self {
        Self::Model(e)
    }
}

impl From<TemplateError> for DeliveryError {
    fn from(e: TemplateError) -> Self {
        Self::Template(e)
    }
}
