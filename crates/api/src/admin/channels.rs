//! チャンネル（`/v1/channels`）。

use lambda_http::http::StatusCode;
use lambda_http::{Body, Response};
use relay_auth::{Operation, QuotaResource, check_quota};
use relay_model::{
    AuditAction, AuditTarget, Channel, ChannelId, CreateChannel, PageRequest, UpdateChannel,
};

use super::views::PageView;
use super::{Ctx, path_id};
use crate::response::{ApiError, json};

type Result<T, E = ApiError> = std::result::Result<T, E>;

/// パスのチャンネルを読み、`operation` を認可する。
pub(super) async fn load(ctx: &Ctx<'_>, raw: &str, operation: Operation) -> Result<Channel> {
    let id: ChannelId = path_id(raw)?;
    let channel = ctx.svc.channels.get(ctx.tenant(), &id).await?;
    ctx.authorize_on(operation, &channel.tenant_id)?;
    Ok(channel)
}

/// アーカイブしていないチャンネルの数。上限の判定に使う。
async fn count_active(ctx: &Ctx<'_>) -> Result<u64> {
    let mut page = PageRequest::first(PageRequest::MAX_LIMIT);
    let mut count = 0;
    loop {
        let p = ctx.svc.channels.list(ctx.tenant(), &page).await?;
        count += p.items.iter().filter(|c| !c.is_archived()).count() as u64;
        match p.next_cursor {
            Some(cursor) => page = page.next(cursor),
            None => return Ok(count),
        }
    }
}

fn target(channel: &Channel) -> AuditTarget {
    AuditTarget::Channel(channel.id.clone())
}

pub(super) async fn list(ctx: &Ctx<'_>) -> Result<Response<Body>> {
    ctx.authorize(Operation::ReadChannels)?;
    let page = ctx.svc.channels.list(ctx.tenant(), &ctx.page()?).await?;
    Ok(json(StatusCode::OK, &PageView::from_page(page, |c| c)))
}

pub(super) async fn create(ctx: &Ctx<'_>) -> Result<Response<Body>> {
    ctx.authorize(Operation::CreateChannel)?;
    let input: CreateChannel = ctx.body()?;
    let new = input.validate()?;
    let current = count_active(ctx).await?;
    check_quota(ctx.principal.plan, QuotaResource::Channels, current, 1)?;
    let channel = Channel::new(ctx.new_id(), ctx.tenant().clone(), new, ctx.author(), ctx.now);
    let event = ctx
        .event(AuditAction::ChannelCreated, target(&channel))
        .with_created(&channel);
    // 名前の予約と監査イベントは、チャンネルと同じトランザクションで書く。
    ctx.svc.channels.create(&channel, &event).await?;
    Ok(json(StatusCode::CREATED, &channel))
}

pub(super) async fn get(ctx: &Ctx<'_>, raw: &str) -> Result<Response<Body>> {
    let channel = load(ctx, raw, Operation::ReadChannels).await?;
    Ok(json(StatusCode::OK, &channel))
}

pub(super) async fn update(ctx: &Ctx<'_>, raw: &str) -> Result<Response<Body>> {
    let before = load(ctx, raw, Operation::UpdateChannel).await?;
    let input: UpdateChannel = ctx.body()?;
    let changes = input.validate(&before.settings)?;
    let mut after = before.clone();
    if !after.apply(changes, ctx.now)? {
        // 何も変わらなければ書かず、監査イベントも残さない。
        return Ok(json(StatusCode::OK, &after));
    }
    let event = ctx
        .event(AuditAction::ChannelUpdated, target(&after))
        .with_changes(&before, &after);
    ctx.svc.channels.update(&before, &after, &event).await?;
    Ok(json(StatusCode::OK, &after))
}

pub(super) async fn archive(ctx: &Ctx<'_>, raw: &str) -> Result<Response<Body>> {
    let before = load(ctx, raw, Operation::ArchiveChannel).await?;
    let mut after = before.clone();
    after.archive(ctx.now)?;
    let event = ctx
        .event(AuditAction::ChannelArchived, target(&after))
        .with_changes(&before, &after);
    ctx.svc.channels.update(&before, &after, &event).await?;
    Ok(json(StatusCode::OK, &after))
}
