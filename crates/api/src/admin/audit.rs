//! 監査ログ（`/v1/audit-events`）。新しい順に返す。

use lambda_http::http::StatusCode;
use lambda_http::{Body, Response};
use relay_auth::Operation;
use relay_model::{AuditTarget, ErrorCode, Invalid, ValidationErrors};

use super::Ctx;
use super::views::PageView;
use crate::response::{ApiError, json};

type Result<T, E = ApiError> = std::result::Result<T, E>;

/// パスの対象の種類と ID を読む。種類は [`AuditTarget::kind`] と同じ文字列。
pub(crate) fn parse_target(kind: &str, id: &str) -> Result<AuditTarget, ValidationErrors> {
    let parsed = match kind {
        "tenant" => id.parse().map(AuditTarget::Tenant),
        "api_key" => id.parse().map(AuditTarget::ApiKey),
        "channel" => id.parse().map(AuditTarget::Channel),
        "subscription" => id.parse().map(AuditTarget::Subscription),
        "template" => id.parse().map(AuditTarget::Template),
        "delivery" => id.parse().map(AuditTarget::Delivery),
        _ => {
            let invalid = Invalid::new(ErrorCode::UnknownValue, format!("unknown target type: {kind:?}"));
            return Err(ValidationErrors::single("target_type", invalid));
        }
    };
    parsed.map_err(|e| ValidationErrors::single("target_id", Invalid::from(e)))
}

pub(super) async fn list(ctx: &Ctx<'_>) -> Result<Response<Body>> {
    ctx.authorize(Operation::ReadAuditLog)?;
    let page = ctx.svc.audit.list_by_tenant(ctx.tenant(), &ctx.page()?).await?;
    Ok(json(StatusCode::OK, &PageView::from_page(page, |e| e)))
}

pub(super) async fn list_by_target(ctx: &Ctx<'_>, kind: &str, id: &str) -> Result<Response<Body>> {
    ctx.authorize(Operation::ReadAuditLog)?;
    let target = parse_target(kind, id)?;
    let page = ctx
        .svc
        .audit
        .list_by_target(ctx.tenant(), &target, &ctx.page()?)
        .await?;
    Ok(json(StatusCode::OK, &PageView::from_page(page, |e| e)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn targets_by_kind() {
        let t = parse_target("channel", "c_ops").unwrap();
        assert_eq!((t.kind(), t.id()), ("channel", "c_ops"));
        assert_eq!(parse_target("api_key", "k_1").unwrap().kind(), "api_key");
        let e = parse_target("channel", "s_1").unwrap_err();
        assert!(e.has("target_id", ErrorCode::InvalidFormat));
        let e = parse_target("notice", "n_1").unwrap_err();
        assert!(e.has("target_type", ErrorCode::UnknownValue));
    }
}
