//! 配信（`/v1/deliveries`）。
//!
//! 配信のキーはテナントを含まないので、読んでから持ち主のテナントを確かめる。

use lambda_http::http::StatusCode;
use lambda_http::{Body, Response};
use relay_auth::Operation;
use relay_dynamo::Versioned;
use relay_model::{AuditAction, AuditTarget, Delivery, DeliveryId};

use super::views::DeliveryView;
use super::{Ctx, path_id};
use crate::response::{ApiError, json};

type Result<T, E = ApiError> = std::result::Result<T, E>;

async fn load(ctx: &Ctx<'_>, raw: &str, operation: Operation) -> Result<Versioned<Delivery>> {
    let id: DeliveryId = path_id(raw)?;
    let delivery = ctx.svc.deliveries.get(&id).await?;
    // 別のテナントの配信なら、存在を知らせないよう 404 にする。
    ctx.authorize_on(operation, &delivery.value.tenant_id)?;
    Ok(delivery)
}

fn view(d: &Versioned<Delivery>) -> DeliveryView<'_> {
    DeliveryView {
        delivery: &d.value,
        version: d.version,
    }
}

pub(super) async fn get(ctx: &Ctx<'_>, raw: &str) -> Result<Response<Body>> {
    let delivery = load(ctx, raw, Operation::ReadDeliveries).await?;
    Ok(json(StatusCode::OK, &view(&delivery)))
}

/// デッドレターの配信を送信待ちに戻す。ワーカーが次の巡回で拾って送る。
pub(super) async fn redrive(ctx: &Ctx<'_>, raw: &str) -> Result<Response<Body>> {
    let read = load(ctx, raw, Operation::Redeliver).await?;
    let mut updated = read.value.clone();
    // デッドレター以外からは遷移できず、409（invalid_transition）になる。
    updated.redrive(ctx.now)?;
    let saved = ctx.svc.deliveries.save(&read, &updated).await?;
    ctx.record(
        ctx.event(
            AuditAction::DeliveryRedriven,
            AuditTarget::Delivery(saved.value.id.clone()),
        )
        .with_changes(&read.value, &saved.value),
    )
    .await;
    Ok(json(StatusCode::ACCEPTED, &view(&saved)))
}
