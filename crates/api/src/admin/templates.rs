//! テンプレート（`/v1/templates`）。版を重ねて改訂し、古い版も残す。

use std::collections::BTreeMap;

use lambda_http::http::StatusCode;
use lambda_http::{Body, Response};
use relay_auth::Operation;
use relay_domain::{IncomingNotice, Notice, NoticeId};
use relay_model::{
    AuditAction, AuditTarget, CreateTemplate, DestinationKind, Invalid, ReviseTemplate, Template,
    TemplateId, ValidationErrors,
};
use relay_template::{
    ChannelInfo, Context, MessageTemplate, RenderOptions, RenderedMessage, Target, TemplateError,
    TemplateSource,
};
use serde::{Deserialize, Serialize};

use super::views::{PageView, TemplateView};
use super::{Ctx, path_id};
use crate::response::{ApiError, json};

type Result<T, E = ApiError> = std::result::Result<T, E>;

async fn load_latest(ctx: &Ctx<'_>, raw: &str, operation: Operation) -> Result<Template> {
    let id: TemplateId = path_id(raw)?;
    let template = ctx.svc.templates.latest(ctx.tenant(), &id).await?;
    ctx.authorize_on(operation, &template.tenant_id)?;
    Ok(template)
}

fn target(template: &Template) -> AuditTarget {
    AuditTarget::Template(template.id.clone())
}

pub(super) async fn create(ctx: &Ctx<'_>) -> Result<Response<Body>> {
    ctx.authorize(Operation::CreateTemplate)?;
    let input: CreateTemplate = ctx.body()?;
    let new = input.validate()?;
    let template = Template::create(ctx.new_id(), ctx.tenant().clone(), new, ctx.author(), ctx.now);
    ctx.svc.templates.insert(&template).await?;
    ctx.record(
        ctx.event(AuditAction::TemplateCreated, target(&template))
            .with_created(&template),
    )
    .await;
    Ok(json(StatusCode::CREATED, &TemplateView::from(&template)))
}

pub(super) async fn latest(ctx: &Ctx<'_>, raw: &str) -> Result<Response<Body>> {
    let template = load_latest(ctx, raw, Operation::ReadTemplates).await?;
    Ok(json(StatusCode::OK, &TemplateView::from(&template)))
}

pub(super) async fn versions(ctx: &Ctx<'_>, raw: &str) -> Result<Response<Body>> {
    ctx.authorize(Operation::ReadTemplates)?;
    let id: TemplateId = path_id(raw)?;
    let request = ctx.page()?;
    let page = ctx.svc.templates.list_versions(ctx.tenant(), &id, &request).await?;
    // 最初のページが空なら、そのテンプレートはない。
    if page.items.is_empty() && request.cursor.is_none() {
        return Err(relay_dynamo::RepoError::not_found("template", &id).into());
    }
    let view = PageView {
        items: page.items.iter().map(TemplateView::from).collect(),
        next_cursor: page.next_cursor,
    };
    Ok(json(StatusCode::OK, &view))
}

pub(super) async fn revise(ctx: &Ctx<'_>, raw: &str) -> Result<Response<Body>> {
    let current = load_latest(ctx, raw, Operation::ReviseTemplate).await?;
    let input: ReviseTemplate = ctx.body()?;
    let content = input.validate(&current)?;
    if content == current.content {
        return Err(ApiError::conflict(
            "unchanged",
            "the new version must differ from the latest version",
        ));
    }
    let next = current.revise(content, ctx.author(), ctx.now);
    // 同時に改訂されて同じ版の番号が先に書かれていれば、`Conflict`（409）になる。
    ctx.svc.templates.insert(&next).await?;
    ctx.record(
        ctx.event(AuditAction::TemplateRevised, target(&next))
            .with_changes(&current, &next),
    )
    .await;
    Ok(json(StatusCode::CREATED, &TemplateView::from(&next)))
}

/// プレビューの入力。`notice` はチャンネルを含めて `POST /notices` と同じ形。
#[derive(Debug, Deserialize)]
struct PreviewRequest {
    notice: IncomingNotice,
    #[serde(default)]
    utc_offset_minutes: i32,
    #[serde(default)]
    labels: BTreeMap<String, String>,
}

#[derive(Debug, Serialize)]
struct PreviewView<'a> {
    template_id: &'a TemplateId,
    version: u32,
    notice: &'a Notice,
    rendered: RenderedMessage,
    /// 同じ通知を、今のレジストリ（既定かチャンネルごとの上書き）で整えた結果。比べるために返す。
    current: Option<RenderedMessage>,
}

fn target_of(kind: DestinationKind) -> Target {
    match kind {
        DestinationKind::Webhook => Target::Webhook,
        DestinationKind::Email => Target::Email,
        DestinationKind::Chat => Target::Chat,
    }
}

fn render_failed(e: TemplateError) -> ApiError {
    let pos = e.position();
    ApiError::new(
        StatusCode::UNPROCESSABLE_ENTITY,
        "render_failed",
        format!("line {} column {}: {e}", pos.line, pos.column),
    )
}

/// 保存したテンプレートを通知で整える。
///
/// モデルの変数（`sender` など）を `relay-template` の文脈に足してから評価する。
/// 未定義の変数はエラーにして、配信の前に気づけるようにする。
pub(crate) fn render(
    template: &Template,
    notice: &Notice,
    channel: &ChannelInfo,
) -> Result<RenderedMessage, TemplateError> {
    let source = TemplateSource {
        subject: template.content.subject.clone(),
        body: template.content.body.clone(),
    };
    let message = MessageTemplate::parse(&source, channel.target)?;
    let mut ctx = Context::for_notice(notice, channel);
    ctx.insert_value("sender", notice.sender.as_str().into());
    message.render(&ctx, &RenderOptions::default())
}

pub(super) async fn preview(ctx: &Ctx<'_>, raw: &str) -> Result<Response<Body>> {
    let template = load_latest(ctx, raw, Operation::ReadTemplates).await?;
    let input: PreviewRequest = ctx.body()?;
    let id = NoticeId::new("n_preview").expect("valid notice id");
    let notice = input
        .notice
        .validate(id, ctx.now)
        .map_err(|e| ValidationErrors::single("notice", Invalid::from(e)))?;
    let channel = ctx.svc.channels.get(ctx.tenant(), &notice.channel_id).await?;
    let info = ChannelInfo {
        name: channel.name.to_string(),
        utc_offset_minutes: input.utc_offset_minutes,
        labels: input.labels,
        ..ChannelInfo::new(channel.id.clone(), target_of(template.destination_kind))
    };
    let rendered = render(&template, &notice, &info).map_err(render_failed)?;
    let current = ctx.svc.registry.render_notice(&notice, &info).ok();
    let view = PreviewView {
        template_id: &template.id,
        version: template.version,
        notice: &notice,
        rendered,
        current,
    };
    Ok(json(StatusCode::OK, &view))
}

#[cfg(test)]
mod tests {
    use super::*;
    use relay_test_util::fixture;

    fn info(kind: DestinationKind) -> ChannelInfo {
        ChannelInfo {
            name: "ops".into(),
            ..ChannelInfo::new(relay_test_util::id(fixture::CHANNEL), target_of(kind))
        }
    }

    #[test]
    fn renders_model_variables() {
        let t = fixture::template(DestinationKind::Email);
        let notice = fixture::notice_with(relay_domain::NoticeKind::Text, "disk <full>");
        let out = render(&t, &notice, &info(DestinationKind::Email)).unwrap();
        assert_eq!(out.subject.as_deref(), Some("[ops] new notice"));
        assert_eq!(out.body, "u_alice: disk &lt;full&gt;");
    }

    #[test]
    fn escapes_for_the_destination() {
        let t = fixture::template(DestinationKind::Webhook);
        let notice = fixture::notice_with(relay_domain::NoticeKind::Text, "say \"hi\"");
        let out = render(&t, &notice, &info(DestinationKind::Webhook)).unwrap();
        assert_eq!(out.body, r#"u_alice: say \"hi\""#);
    }

    #[test]
    fn syntax_errors_report_the_position() {
        let mut t = fixture::template(DestinationKind::Chat);
        t.content.body = "{% if notice.text %}open".into();
        let err = render(&t, &fixture::notice(), &info(DestinationKind::Chat)).unwrap_err();
        let resp = render_failed(err).into_response();
        assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);
    }
}
