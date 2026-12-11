//! リポジトリのエラー。
//!
//! 呼び出し側（API や配信）は [`RepoError::kind`] で HTTP の状態や再試行の判断に対応づける。

use std::fmt;

use aws_sdk_dynamodb::error::{DisplayErrorContext, ProvideErrorMetadata, SdkError};
use aws_sdk_dynamodb::operation::delete_item::DeleteItemError;
use aws_sdk_dynamodb::operation::put_item::PutItemError;
use aws_sdk_dynamodb::operation::transact_write_items::TransactWriteItemsError;
use aws_sdk_dynamodb::operation::update_item::UpdateItemError;
use aws_sdk_dynamodb::types::CancellationReason;
use relay_model::ValidationErrors;

use crate::attr::{AttributeError, Item};

/// エラーの大まかな種類。API の応答の対応は、おおむね括弧の中のとおり。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorKind {
    /// 対象がない（404）。
    NotFound,
    /// 重複や、ほかの更新との競合（409）。
    Conflict,
    /// カーソルなど、呼び出し側の値が正しくない（400）。
    Invalid,
    /// スロットリングや接続の失敗。待てば成功しうる（503）。
    Unavailable,
    /// 保存された値が壊れているなど（500）。
    Internal,
}

#[derive(Debug)]
pub enum RepoError {
    NotFound {
        entity: &'static str,
        id: String,
    },
    /// 同じキーのものがすでにある。
    AlreadyExists {
        entity: &'static str,
        id: String,
    },
    /// 楽観的ロックの失敗や、今の状態では許されない書き込み。
    Conflict {
        entity: &'static str,
        id: String,
        reason: String,
    },
    Invalid(ValidationErrors),
    /// 保存されたアイテムを読めなかった。
    Corrupt {
        entity: &'static str,
        error: AttributeError,
    },
    Unavailable(String),
    Sdk(String),
}

impl RepoError {
    pub fn not_found(entity: &'static str, id: impl fmt::Display) -> Self {
        Self::NotFound {
            entity,
            id: id.to_string(),
        }
    }

    pub fn already_exists(entity: &'static str, id: impl fmt::Display) -> Self {
        Self::AlreadyExists {
            entity,
            id: id.to_string(),
        }
    }

    pub fn conflict(
        entity: &'static str,
        id: impl fmt::Display,
        reason: impl Into<String>,
    ) -> Self {
        Self::Conflict {
            entity,
            id: id.to_string(),
            reason: reason.into(),
        }
    }

    pub fn corrupt(entity: &'static str) -> impl FnOnce(AttributeError) -> Self {
        move |error| Self::Corrupt { entity, error }
    }

    pub fn kind(&self) -> ErrorKind {
        match self {
            Self::NotFound { .. } => ErrorKind::NotFound,
            Self::AlreadyExists { .. } | Self::Conflict { .. } => ErrorKind::Conflict,
            Self::Invalid(_) => ErrorKind::Invalid,
            Self::Unavailable(_) => ErrorKind::Unavailable,
            Self::Corrupt { .. } | Self::Sdk(_) => ErrorKind::Internal,
        }
    }
}

impl fmt::Display for RepoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound { entity, id } => write!(f, "{entity} {id} was not found"),
            Self::AlreadyExists { entity, id } => write!(f, "{entity} {id} already exists"),
            Self::Conflict { entity, id, reason } => {
                write!(f, "{entity} {id} was not written: {reason}")
            }
            Self::Invalid(e) => write!(f, "{e}"),
            Self::Corrupt { entity, error } => write!(f, "stored {entity} is unreadable: {error}"),
            Self::Unavailable(e) => write!(f, "dynamodb is unavailable: {e}"),
            Self::Sdk(e) => write!(f, "dynamodb error: {e}"),
        }
    }
}

impl std::error::Error for RepoError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Invalid(e) => Some(e),
            Self::Corrupt { error, .. } => Some(error),
            _ => None,
        }
    }
}

impl From<ValidationErrors> for RepoError {
    fn from(e: ValidationErrors) -> Self {
        Self::Invalid(e)
    }
}

/// 操作ごとのサービスのエラーから、条件の失敗を取り出す。
pub(crate) trait ServiceError:
    ProvideErrorMetadata + std::error::Error + Send + Sync + 'static
{
    /// `ConditionalCheckFailedException` なら `Some`。中身は、要求していれば失敗時のアイテム。
    fn condition_failed(&self) -> Option<Option<&Item>> {
        None
    }

    /// `TransactionCanceledException` なら、書き込みごとの取り消しの理由。
    fn cancellation_reasons(&self) -> Option<&[CancellationReason]> {
        None
    }
}

macro_rules! conditional_error {
    ($($ty:ident),*) => {$(
        impl ServiceError for $ty {
            fn condition_failed(&self) -> Option<Option<&Item>> {
                match self {
                    Self::ConditionalCheckFailedException(e) => Some(e.item()),
                    _ => None,
                }
            }
        }
    )*};
}

conditional_error!(PutItemError, UpdateItemError, DeleteItemError);

impl ServiceError for TransactWriteItemsError {
    fn cancellation_reasons(&self) -> Option<&[CancellationReason]> {
        match self {
            Self::TransactionCanceledException(e) => Some(e.cancellation_reasons()),
            _ => None,
        }
    }
}

/// トランザクションの取り消しの理由。書き込みの順に、条件が偽だったものは
/// `Some(そのときのアイテム)`（要求していなければ `Some(None)`）、そうでないものは `None`。
pub(crate) type Cancellation = Vec<Option<Option<Item>>>;

const THROTTLING_CODES: [&str; 4] = [
    "ProvisionedThroughputExceededException",
    "ThrottlingException",
    "RequestLimitExceeded",
    "TransactionConflictException",
];

/// 条件の失敗を区別しない SDK のエラーの変換。
pub(crate) fn sdk<E, R>(err: SdkError<E, R>) -> RepoError
where
    E: ProvideErrorMetadata + std::error::Error + Send + Sync + 'static,
    R: fmt::Debug,
{
    let unavailable = matches!(
        err,
        SdkError::TimeoutError(_) | SdkError::DispatchFailure(_)
    ) || err.code().is_some_and(|c| THROTTLING_CODES.contains(&c));
    let message = DisplayErrorContext(&err).to_string();
    if unavailable {
        tracing::warn!(error = %message, "dynamodb is unavailable");
        RepoError::Unavailable(message)
    } else {
        RepoError::Sdk(message)
    }
}

/// 1 件の条件つき書き込みのエラーを変換する。条件が偽なら、失敗時のアイテムを `on_condition` に渡す。
pub(crate) fn conditional<E: ServiceError, R: fmt::Debug>(
    err: SdkError<E, R>,
    on_condition: impl FnOnce(Option<Item>) -> RepoError,
) -> RepoError {
    match err.as_service_error().and_then(|e| e.condition_failed()) {
        Some(item) => on_condition(item.cloned()),
        None => sdk(err),
    }
}

/// トランザクションのエラーを分ける。条件が偽だったことだけで取り消されたなら `Ok`。
pub(crate) fn canceled<E: ServiceError, R: fmt::Debug>(
    err: SdkError<E, R>,
) -> Result<Cancellation, RepoError> {
    let Some(reasons) = err
        .as_service_error()
        .and_then(|e| e.cancellation_reasons())
    else {
        return Err(sdk(err));
    };
    let codes: Vec<_> = reasons.iter().map(|r| r.code()).collect();
    if !codes
        .iter()
        .all(|c| matches!(c, None | Some("None" | "ConditionalCheckFailed")))
    {
        // 同じアイテムへの同時のトランザクションなどで取り消された。やり直せば通りうる。
        return Err(RepoError::Unavailable(format!(
            "transaction canceled: {codes:?}"
        )));
    }
    Ok(reasons
        .iter()
        .map(|r| (r.code() == Some("ConditionalCheckFailed")).then(|| r.item().cloned()))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use aws_sdk_dynamodb::error::ErrorMetadata;
    use aws_sdk_dynamodb::operation::get_item::GetItemError;
    use aws_sdk_dynamodb::types::error::{
        ProvisionedThroughputExceededException, TransactionCanceledException,
    };
    use relay_model::{ErrorCode, Invalid};

    fn service_error<E>(e: E) -> SdkError<E, ()> {
        SdkError::service_error(e, ())
    }

    #[test]
    fn kinds_map_to_responses() {
        let id = "c_1";
        assert_eq!(
            RepoError::not_found("channel", id).kind(),
            ErrorKind::NotFound
        );
        assert_eq!(
            RepoError::already_exists("channel", id).kind(),
            ErrorKind::Conflict
        );
        let invalid = Invalid::new(ErrorCode::InvalidFormat, "bad");
        let invalid = RepoError::from(ValidationErrors::single("cursor", invalid));
        assert_eq!(invalid.kind(), ErrorKind::Invalid);
    }

    #[test]
    fn transaction_cancellation_reports_each_write() {
        let reason = |code: &str| CancellationReason::builder().code(code).build();
        let err = service_error(TransactWriteItemsError::TransactionCanceledException(
            TransactionCanceledException::builder()
                .cancellation_reasons(reason("None"))
                .cancellation_reasons(reason("ConditionalCheckFailed"))
                .build(),
        ));
        assert_eq!(canceled(err).unwrap(), vec![None, Some(None)]);
        // 条件以外の理由（同時のトランザクションとの競合）で取り消されたら、やり直せる失敗にする。
        let err = service_error(TransactWriteItemsError::TransactionCanceledException(
            TransactionCanceledException::builder()
                .cancellation_reasons(reason("TransactionConflict"))
                .build(),
        ));
        assert!(matches!(canceled(err), Err(RepoError::Unavailable(_))));
    }

    #[test]
    fn throttling_is_unavailable() {
        let err = service_error(GetItemError::ProvisionedThroughputExceededException(
            ProvisionedThroughputExceededException::builder()
                .meta(ErrorMetadata::builder().code(THROTTLING_CODES[0]).build())
                .build(),
        ));
        assert!(matches!(sdk(err), RepoError::Unavailable(_)));
    }
}
