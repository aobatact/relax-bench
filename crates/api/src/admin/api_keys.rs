//! API キー（`/v1/api-keys`）。
//!
//! 生のキーは発行の応答で 1 回だけ返し、保存するのはハッシュと接頭辞だけにする。
//! そのため発行は `Idempotency-Key` に対応しない（送り直しに応えるには、生のキーを残すことになる）。

use lambda_http::http::StatusCode;
use lambda_http::{Body, Response};
use relay_auth::{KEY_RANDOM_BYTES, Operation, QuotaResource, check_quota};
use relay_model::{ApiKeyId, AuditAction, AuditTarget, CreateApiKey};

use super::views::{ApiKeyView, IssuedKeyView};
use super::{Ctx, IDEMPOTENCY_HEADER, path_id};
use crate::header;
use crate::response::{ApiError, json};

type Result<T, E = ApiError> = std::result::Result<T, E>;

pub(super) async fn issue(ctx: &Ctx<'_>) -> Result<Response<Body>> {
    ctx.authorize(Operation::ManageApiKeys)?;
    if header(ctx.req, IDEMPOTENCY_HEADER).is_some() {
        return Err(ApiError::bad_request(
            "idempotency_not_supported",
            "api keys are shown only once, so issuing cannot be replayed",
        ));
    }
    let input: CreateApiKey = ctx.body()?;
    let new = input.validate(ctx.now)?;
    let current = ctx.svc.store.count_active_api_keys(ctx.tenant()).await?;
    check_quota(ctx.principal.plan, QuotaResource::ApiKeys, current, 1)?;

    let mut random = [0u8; KEY_RANDOM_BYTES];
    (ctx.svc.random)(&mut random);
    let (record, key) = ctx.svc.authenticator.issue(
        &random,
        ctx.new_id(),
        ctx.tenant().clone(),
        new,
        ctx.author(),
        ctx.now,
    );
    ctx.svc.tenants.insert_api_key(&record).await?;
    let view = ApiKeyView::new(&record, ctx.now);
    ctx.record(
        ctx.event(AuditAction::ApiKeyCreated, AuditTarget::ApiKey(record.id.clone()))
            .with_created(&view),
    )
    .await;
    let body = IssuedKeyView {
        api_key: view,
        key: key.expose(),
    };
    Ok(json(StatusCode::CREATED, &body))
}

pub(super) async fn revoke(ctx: &Ctx<'_>, raw: &str) -> Result<Response<Body>> {
    let id: ApiKeyId = path_id(raw)?;
    let before = ctx.svc.tenants.get_api_key(ctx.tenant(), &id).await?;
    ctx.authorize_on(Operation::ManageApiKeys, &before.tenant_id)?;
    // 失効済みなら `Conflict`（409）。
    let after = ctx.svc.tenants.revoke_api_key(ctx.tenant(), &id, ctx.now).await?;
    let (before, after) = (ApiKeyView::new(&before, ctx.now), ApiKeyView::new(&after, ctx.now));
    ctx.record(
        ctx.event(AuditAction::ApiKeyRevoked, AuditTarget::ApiKey(id))
            .with_changes(&before, &after),
    )
    .await;
    Ok(json(StatusCode::OK, &after))
}
