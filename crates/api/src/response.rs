//! レスポンスの組み立てと、エラーから HTTP の応答への対応。
//!
//! エラーの本文はどのエンドポイントでも `{"error": <種類>, "detail": <説明>}` の形にする。
//! 検証エラーのときだけ、フィールドごとの詳細を `fields` に足す。
//! 下のクレートのエラー（`RepoError`、`AuthError` など）をステータスと種類に対応づけるのは
//! [`ApiError`] だけが行う。

use lambda_http::http::StatusCode;
use lambda_http::{Body, Response};
use relay_auth::{AuthError, AuthzError, QuotaExceeded};
use relay_dynamo::RepoError;
use relay_model::{FieldError, ModelError, ValidationErrors};
use serde::Serialize;

#[derive(Serialize)]
struct ErrorBody<'a> {
    error: &'a str,
    detail: String,
    #[serde(skip_serializing_if = "<[_]>::is_empty")]
    fields: &'a [FieldError],
}

/// `body` を JSON にしたレスポンス。
pub(crate) fn json<T: Serialize>(status: StatusCode, body: &T) -> Response<Body> {
    Response::builder()
        .status(status)
        .header("content-type", "application/json")
        .body(Body::Text(
            serde_json::to_string(body).expect("serializable"),
        ))
        .expect("valid response")
}

/// エラーの本文のレスポンス。
pub(crate) fn error(status: StatusCode, error: &str, detail: impl ToString) -> Response<Body> {
    json(
        status,
        &ErrorBody {
            error,
            detail: detail.to_string(),
            fields: &[],
        },
    )
}

/// 本文のない 204。
pub(crate) fn no_content() -> Response<Body> {
    Response::builder()
        .status(StatusCode::NO_CONTENT)
        .body(Body::Empty)
        .expect("valid response")
}

/// ハンドラが返すエラー。
#[derive(Debug)]
pub enum ApiError {
    /// 種類とステータスを呼び出し側で決めたもの（不正な JSON など）。
    Status {
        status: StatusCode,
        code: &'static str,
        detail: String,
    },
    /// 入力の検証に失敗した。
    Validation(ValidationErrors),
    Repo(RepoError),
    Auth(AuthError),
    Authz(AuthzError),
    Quota(QuotaExceeded),
    Model(ModelError),
}

impl ApiError {
    pub fn new(status: StatusCode, code: &'static str, detail: impl ToString) -> Self {
        Self::Status {
            status,
            code,
            detail: detail.to_string(),
        }
    }

    pub fn bad_request(code: &'static str, detail: impl ToString) -> Self {
        Self::new(StatusCode::BAD_REQUEST, code, detail)
    }

    pub fn conflict(code: &'static str, detail: impl ToString) -> Self {
        Self::new(StatusCode::CONFLICT, code, detail)
    }

    pub fn status(&self) -> StatusCode {
        let code = match self {
            Self::Status { status, .. } => return *status,
            Self::Validation(_) => 422,
            Self::Repo(e) => match e {
                RepoError::NotFound { .. } => 404,
                RepoError::AlreadyExists { .. } | RepoError::Conflict { .. } => 409,
                // ページングのカーソルなど、クエリの値が正しくない。
                RepoError::Invalid(_) => 400,
                RepoError::Unavailable(_) => 503,
                RepoError::Sdk(_) => 502,
                RepoError::Corrupt { .. } => 500,
            },
            Self::Auth(e) => e.status_code(),
            Self::Authz(e) => e.status_code(),
            Self::Quota(e) => e.status_code(),
            Self::Model(e) => match e {
                ModelError::Validation(_) | ModelError::Domain(_) => 422,
                ModelError::InvalidTransition { .. } | ModelError::NotAllowed { .. } => 409,
            },
        };
        StatusCode::from_u16(code).expect("known status code")
    }

    /// クライアントが機械的に見分けるための種類。
    pub fn code(&self) -> &'static str {
        match self {
            Self::Status { code, .. } => code,
            Self::Validation(_) => "validation_failed",
            Self::Repo(e) => match e {
                RepoError::NotFound { .. } => "not_found",
                RepoError::AlreadyExists { .. } => "already_exists",
                RepoError::Conflict { .. } => "conflict",
                RepoError::Invalid(_) => "bad_query",
                RepoError::Unavailable(_) => "store_unavailable",
                RepoError::Sdk(_) => "store_failed",
                RepoError::Corrupt { .. } => "internal",
            },
            Self::Auth(e) => e.code(),
            Self::Authz(AuthzError::MissingScope { .. }) => "forbidden",
            // 別のテナントのものは、ないものとして扱う。
            Self::Authz(AuthzError::ForeignTenant { .. }) => "not_found",
            Self::Quota(_) => "quota_exceeded",
            Self::Model(e) => match e {
                ModelError::Validation(_) => "validation_failed",
                ModelError::InvalidTransition { .. } => "invalid_transition",
                ModelError::NotAllowed { .. } => "not_allowed",
                ModelError::Domain(_) => "invalid_value",
            },
        }
    }

    /// 応答に出す説明。サーバ側の障害では中身を出さない。
    fn detail(&self) -> String {
        match self {
            Self::Status { detail, .. } => detail.clone(),
            Self::Repo(RepoError::Corrupt { entity, .. }) => format!("stored {entity} is unreadable"),
            Self::Repo(RepoError::Sdk(_) | RepoError::Unavailable(_)) => {
                "the data store did not respond".into()
            }
            Self::Auth(AuthError::Lookup(_)) => "credentials could not be checked".into(),
            Self::Authz(AuthzError::ForeignTenant { .. }) => "resource was not found".into(),
            Self::Validation(e) => e.to_string(),
            Self::Repo(e) => e.to_string(),
            Self::Auth(e) => e.to_string(),
            Self::Authz(e) => e.to_string(),
            Self::Quota(e) => e.to_string(),
            Self::Model(e) => e.to_string(),
        }
    }

    fn fields(&self) -> &[FieldError] {
        match self {
            Self::Validation(e) | Self::Repo(RepoError::Invalid(e)) => e.errors(),
            Self::Model(ModelError::Validation(e)) => e.errors(),
            _ => &[],
        }
    }

    pub fn into_response(self) -> Response<Body> {
        let status = self.status();
        if status.is_server_error() {
            tracing::error!(error = ?self, status = status.as_u16(), "request failed");
        }
        json(
            status,
            &ErrorBody {
                error: self.code(),
                detail: self.detail(),
                fields: self.fields(),
            },
        )
    }
}

macro_rules! from_error {
    ($($ty:ty => $variant:ident),* $(,)?) => {$(
        impl From<$ty> for ApiError {
            fn from(e: $ty) -> Self {
                Self::$variant(e)
            }
        }
    )*};
}

from_error!(
    ValidationErrors => Validation,
    RepoError => Repo,
    AuthError => Auth,
    AuthzError => Authz,
    QuotaExceeded => Quota,
    ModelError => Model,
);

#[cfg(test)]
mod tests {
    use super::*;
    use relay_auth::{Operation, QuotaResource};
    use relay_model::{ErrorCode, Invalid, Plan, TenantId};

    fn body(resp: &Response<Body>) -> serde_json::Value {
        match resp.body() {
            Body::Text(s) => serde_json::from_str(s).unwrap(),
            other => panic!("unexpected body: {other:?}"),
        }
    }

    #[test]
    fn repo_errors_map_to_statuses() {
        let cases = [
            (RepoError::not_found("channel", "c_1"), 404, "not_found"),
            (RepoError::already_exists("channel", "c_1"), 409, "already_exists"),
            (RepoError::conflict("channel", "c_1", "stale"), 409, "conflict"),
            (RepoError::Unavailable("slow".into()), 503, "store_unavailable"),
            (RepoError::Sdk("boom".into()), 502, "store_failed"),
        ];
        for (e, status, code) in cases {
            let e = ApiError::from(e);
            assert_eq!((e.status().as_u16(), e.code()), (status, code));
        }
    }

    #[test]
    fn validation_errors_list_fields() {
        let invalid = Invalid::new(ErrorCode::Empty, "must not be empty");
        let resp = ApiError::from(ValidationErrors::single("name", invalid)).into_response();
        assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);
        let b = body(&resp);
        assert_eq!(b["error"], "validation_failed");
        assert_eq!(b["fields"][0]["field"], "name");
        assert_eq!(b["fields"][0]["code"], "empty");
    }

    #[test]
    fn plain_errors_have_no_fields() {
        let b = body(&error(StatusCode::NOT_FOUND, "not_found", "/x"));
        assert_eq!(b, serde_json::json!({"error": "not_found", "detail": "/x"}));
    }

    #[test]
    fn foreign_tenant_looks_like_not_found() {
        let e = ApiError::from(AuthzError::ForeignTenant {
            operation: Operation::ReadDeliveries,
        });
        assert_eq!((e.status(), e.code()), (StatusCode::NOT_FOUND, "not_found"));
        assert!(!e.detail().contains("tenant"));
    }

    #[test]
    fn quota_and_auth_use_their_own_codes() {
        let quota = relay_auth::check_quota(Plan::Free, QuotaResource::Channels, 5, 1).unwrap_err();
        assert_eq!(ApiError::from(quota).status(), StatusCode::FORBIDDEN);
        let suspended = AuthError::TenantSuspended {
            tenant_id: TenantId::new("t_x").unwrap(),
        };
        let e = ApiError::from(suspended);
        assert_eq!((e.status().as_u16(), e.code()), (403, "tenant_suspended"));
    }

    #[test]
    fn server_errors_hide_details() {
        let e = ApiError::from(RepoError::Sdk("secret table name".into()));
        assert!(!e.detail().contains("secret"));
    }
}
