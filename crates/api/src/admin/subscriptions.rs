//! 購読（`/v1/channels/{id}/subscriptions`）。
//!
//! 応答と監査ログには [`SubscriptionView`] を使い、Webhook の署名用シークレットを出さない。

use lambda_http::http::StatusCode;
use lambda_http::{Body, Response};
use relay_auth::{Operation, QuotaResource, check_quota};
use relay_model::{
    AuditAction, AuditTarget, Channel, ChannelId, CreateSubscription, ErrorCode, Invalid,
    PageRequest, Subscription, SubscriptionId, UpdateSubscription, ValidationErrors,
};
use serde_json::Value;

use super::views::{PageView, SubscriptionView};
use super::{Ctx, channels, path_id};
use crate::response::{ApiError, json, no_content};

type Result<T, E = ApiError> = std::result::Result<T, E>;

async fn load(ctx: &Ctx<'_>, channel: &str, id: &str, operation: Operation) -> Result<Subscription> {
    let channel: ChannelId = path_id(channel)?;
    let id: SubscriptionId = path_id(id)?;
    let sub = ctx.svc.subscriptions.get(ctx.tenant(), &channel, &id).await?;
    ctx.authorize_on(operation, &sub.tenant_id)?;
    Ok(sub)
}

/// チャンネルの購読の数。
async fn count(ctx: &Ctx<'_>, channel: &Channel) -> Result<u64> {
    let mut page = PageRequest::first(PageRequest::MAX_LIMIT);
    let mut count = 0;
    loop {
        let p = ctx
            .svc
            .subscriptions
            .list_by_channel(ctx.tenant(), &channel.id, &page)
            .await?;
        count += p.items.len() as u64;
        match p.next_cursor {
            Some(cursor) => page = page.next(cursor),
            None => return Ok(count),
        }
    }
}

fn target(sub: &Subscription) -> AuditTarget {
    AuditTarget::Subscription(sub.id.clone())
}

/// 本文の `channel_id` はパスのチャンネルで埋める。違う値が書いてあれば検証エラー。
fn with_channel(mut body: Value, channel: &ChannelId) -> Result<CreateSubscription> {
    let Some(obj) = body.as_object_mut() else {
        return Err(ApiError::bad_request("bad_json", "body must be a JSON object"));
    };
    match obj.get("channel_id") {
        None => {
            obj.insert("channel_id".into(), channel.as_str().into());
        }
        Some(v) if v.as_str() == Some(channel.as_str()) => {}
        Some(_) => {
            let invalid = Invalid::new(ErrorCode::Conflict, "must match the channel in the path");
            return Err(ValidationErrors::single("channel_id", invalid).into());
        }
    }
    serde_json::from_value(body).map_err(|e| ApiError::bad_request("bad_json", e))
}

pub(super) async fn list(ctx: &Ctx<'_>, channel: &str) -> Result<Response<Body>> {
    let channel = channels::load(ctx, channel, Operation::ReadSubscriptions).await?;
    let page = ctx
        .svc
        .subscriptions
        .list_by_channel(ctx.tenant(), &channel.id, &ctx.page()?)
        .await?;
    let view = PageView::from_page(page, |s| SubscriptionView::from(&s));
    Ok(json(StatusCode::OK, &view))
}

pub(super) async fn create(ctx: &Ctx<'_>, channel: &str) -> Result<Response<Body>> {
    let channel = channels::load(ctx, channel, Operation::CreateSubscription).await?;
    if channel.is_archived() {
        return Err(ApiError::conflict(
            "channel_archived",
            format!("channel {} is archived", channel.id),
        ));
    }
    let input = with_channel(ctx.body()?, &channel.id)?;
    let new = input.validate()?;
    let current = count(ctx, &channel).await?;
    check_quota(ctx.principal.plan, QuotaResource::SubscriptionsPerChannel, current, 1)?;
    if current >= u64::from(channel.settings.max_subscriptions) {
        return Err(ApiError::conflict(
            "channel_subscription_limit",
            format!(
                "channel {} allows at most {} subscriptions",
                channel.id, channel.settings.max_subscriptions
            ),
        ));
    }
    let sub = Subscription::new(ctx.new_id(), ctx.tenant().clone(), new, ctx.now);
    ctx.svc.subscriptions.create(&sub).await?;
    let view = SubscriptionView::from(&sub);
    ctx.record(
        ctx.event(AuditAction::SubscriptionCreated, target(&sub))
            .with_created(&view),
    )
    .await;
    Ok(json(StatusCode::CREATED, &view))
}

pub(super) async fn get(ctx: &Ctx<'_>, channel: &str, id: &str) -> Result<Response<Body>> {
    let sub = load(ctx, channel, id, Operation::ReadSubscriptions).await?;
    Ok(json(StatusCode::OK, &SubscriptionView::from(&sub)))
}

/// 一時停止の切り替えだけなら、それと分かる操作として残す。
fn update_action(before: &Subscription, after: &Subscription) -> AuditAction {
    let only_pause = before.destination == after.destination && before.filter == after.filter;
    match (only_pause, before.is_paused(), after.is_paused()) {
        (true, false, true) => AuditAction::SubscriptionPaused,
        (true, true, false) => AuditAction::SubscriptionResumed,
        _ => AuditAction::SubscriptionUpdated,
    }
}

pub(super) async fn update(ctx: &Ctx<'_>, channel: &str, id: &str) -> Result<Response<Body>> {
    let before = load(ctx, channel, id, Operation::UpdateSubscription).await?;
    let input: UpdateSubscription = ctx.body()?;
    let changes = input.validate()?;
    let mut after = before.clone();
    if !after.apply(changes, ctx.now) {
        return Ok(json(StatusCode::OK, &SubscriptionView::from(&after)));
    }
    ctx.svc.store.replace_subscription(&before, &after).await?;
    let view = SubscriptionView::from(&after);
    ctx.record(
        ctx.event(update_action(&before, &after), target(&after))
            .with_changes(&SubscriptionView::from(&before), &view),
    )
    .await;
    Ok(json(StatusCode::OK, &view))
}

pub(super) async fn delete(ctx: &Ctx<'_>, channel: &str, id: &str) -> Result<Response<Body>> {
    let sub = load(ctx, channel, id, Operation::DeleteSubscription).await?;
    ctx.svc
        .subscriptions
        .delete(ctx.tenant(), &sub.channel_id, &sub.id)
        .await?;
    ctx.record(ctx.event(AuditAction::SubscriptionDeleted, target(&sub)))
        .await;
    Ok(no_content())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn channel() -> ChannelId {
        ChannelId::new("c_ops").unwrap()
    }

    fn body(extra: Value) -> Value {
        let mut b = json!({
            "subscriber": "u_alice",
            "destination": {"type": "chat", "room": "team/ops"},
        });
        b.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        b
    }

    #[test]
    fn channel_id_comes_from_the_path() {
        let input = with_channel(body(json!({})), &channel()).unwrap();
        assert_eq!(input.channel_id, "c_ops");
        let input = with_channel(body(json!({"channel_id": "c_ops"})), &channel()).unwrap();
        assert_eq!(input.channel_id, "c_ops");
    }

    #[test]
    fn mismatched_channel_id_is_a_field_error() {
        let err = with_channel(body(json!({"channel_id": "c_other"})), &channel()).unwrap_err();
        let ApiError::Validation(e) = err else {
            panic!("unexpected {err:?}")
        };
        assert!(e.has("channel_id", ErrorCode::Conflict));
        assert!(with_channel(json!([1]), &channel()).is_err());
    }

    #[test]
    fn pausing_alone_is_its_own_action() {
        let before = relay_test_util::fixture::chat_subscription();
        let mut after = before.clone();
        after.pause(5).unwrap();
        assert_eq!(update_action(&before, &after), AuditAction::SubscriptionPaused);
        assert_eq!(update_action(&after, &before), AuditAction::SubscriptionResumed);
        after.filter.keywords.push("deploy".into());
        assert_eq!(update_action(&before, &after), AuditAction::SubscriptionUpdated);
    }
}
