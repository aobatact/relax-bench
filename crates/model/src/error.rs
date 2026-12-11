//! モデルの操作のエラー。

use std::fmt;

use relay_domain::DomainError;

use crate::validation::ValidationErrors;

/// モデルの操作が失敗したときのエラー。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelError {
    /// 入力の検証に失敗した。
    Validation(ValidationErrors),
    /// 今の状態からは許されない操作。
    InvalidTransition {
        entity: &'static str,
        from: String,
        to: String,
    },
    /// 状態に関係なく許されない操作（システムのチャンネルのアーカイブなど）。
    NotAllowed {
        entity: &'static str,
        reason: String,
    },
    /// 保存された値などから ID を読めなかった。
    Domain(DomainError),
}

impl ModelError {
    pub(crate) fn transition(
        entity: &'static str,
        from: impl fmt::Display,
        to: impl fmt::Display,
    ) -> Self {
        Self::InvalidTransition {
            entity,
            from: from.to_string(),
            to: to.to_string(),
        }
    }

    pub(crate) fn not_allowed(entity: &'static str, reason: impl Into<String>) -> Self {
        Self::NotAllowed {
            entity,
            reason: reason.into(),
        }
    }

    /// 検証エラーなら、その中身。
    pub fn as_validation(&self) -> Option<&ValidationErrors> {
        match self {
            Self::Validation(e) => Some(e),
            _ => None,
        }
    }
}

impl fmt::Display for ModelError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Validation(e) => write!(f, "{e}"),
            Self::InvalidTransition { entity, from, to } => {
                write!(f, "{entity} cannot change from {from} to {to}")
            }
            Self::NotAllowed { entity, reason } => write!(f, "{entity}: {reason}"),
            Self::Domain(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for ModelError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Validation(e) => Some(e),
            Self::Domain(e) => Some(e),
            _ => None,
        }
    }
}

impl From<ValidationErrors> for ModelError {
    fn from(e: ValidationErrors) -> Self {
        Self::Validation(e)
    }
}

impl From<DomainError> for ModelError {
    fn from(e: DomainError) -> Self {
        Self::Domain(e)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::validation::{ErrorCode, Invalid};

    #[test]
    fn display_transition() {
        let e = ModelError::transition("delivery", "succeeded", "sending");
        assert_eq!(
            e.to_string(),
            "delivery cannot change from succeeded to sending"
        );
    }

    #[test]
    fn validation_is_reachable() {
        let e: ModelError =
            ValidationErrors::single("name", Invalid::new(ErrorCode::Empty, "empty")).into();
        assert!(e.as_validation().unwrap().has("name", ErrorCode::Empty));
        assert!(std::error::Error::source(&e).is_some());
    }
}
