//! 通知の受け付けと一覧（`POST /notices`、`GET /channels/{id}/notices`）。

use lambda_http::http::StatusCode;
use lambda_http::{Body, Request, Response};
use relay_domain::{ChannelId, Cursor, IncomingNotice};
use serde::Serialize;

use crate::response::{error, json};
use crate::{AppState, SIGNATURE_HEADER, body_bytes};

const DEFAULT_LIMIT: i32 = 20;
const MAX_LIMIT: i32 = 100;

#[derive(Serialize)]
struct Accepted {
    id: String,
    forwarded: bool,
}

pub(crate) async fn post_notice(state: &AppState, req: &Request) -> Response<Body> {
    let body = body_bytes(req);
    let Some(sig) = req.headers().get(SIGNATURE_HEADER).and_then(|v| v.to_str().ok()) else {
        return error(StatusCode::UNAUTHORIZED, "missing_signature", SIGNATURE_HEADER);
    };
    if let Err(e) = relay_crypto::verify(&state.secret, body, sig) {
        return error(StatusCode::UNAUTHORIZED, "bad_signature", format!("{e:?}"));
    }
    let incoming: IncomingNotice = match serde_json::from_slice(body) {
        Ok(m) => m,
        Err(e) => return error(StatusCode::BAD_REQUEST, "bad_json", e),
    };
    let now = (state.clock)();
    let notice = match incoming.validate(state.next_id(now), now) {
        Ok(m) => m,
        Err(e) => return error(StatusCode::UNPROCESSABLE_ENTITY, "invalid_notice", e),
    };
    if let Err(e) = state.store.put(&notice).await {
        tracing::error!(error = %e, "failed to store");
        return error(StatusCode::BAD_GATEWAY, "store_failed", e);
    }
    let forwarded = notice.kind.is_forwarded();
    if forwarded && let Err(e) = state.queue.enqueue(&notice).await {
        tracing::error!(error = %e, "failed to enqueue");
        return error(StatusCode::BAD_GATEWAY, "enqueue_failed", e);
    }
    json(
        StatusCode::ACCEPTED,
        &Accepted {
            id: notice.id.to_string(),
            forwarded,
        },
    )
}

#[derive(Debug, PartialEq, Eq)]
pub struct ListQuery {
    pub limit: i32,
    pub cursor: Option<Cursor>,
}

pub fn parse_query(query: &str) -> Result<ListQuery, String> {
    let mut q = ListQuery {
        limit: DEFAULT_LIMIT,
        cursor: None,
    };
    for pair in query.split('&').filter(|p| !p.is_empty()) {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        match k {
            "limit" => {
                let n: i32 = v.parse().map_err(|_| format!("limit must be a number: {v}"))?;
                if !(1..=MAX_LIMIT).contains(&n) {
                    return Err(format!("limit must be in 1..={MAX_LIMIT}: {n}"));
                }
                q.limit = n;
            }
            "cursor" => q.cursor = Some(Cursor::decode(v).map_err(|e| e.to_string())?),
            _ => return Err(format!("unknown parameter: {k}")),
        }
    }
    Ok(q)
}

#[derive(Serialize)]
struct ListBody {
    notices: Vec<relay_domain::Notice>,
    next_cursor: Option<String>,
}

pub(crate) async fn list_notices(state: &AppState, id: &str, query: &str) -> Response<Body> {
    let id = match ChannelId::new(id) {
        Ok(id) => id,
        Err(e) => return error(StatusCode::BAD_REQUEST, "bad_channel_id", e),
    };
    let q = match parse_query(query) {
        Ok(q) => q,
        Err(e) => return error(StatusCode::BAD_REQUEST, "bad_query", e),
    };
    match state.store.list(&id, q.limit, q.cursor.as_ref()).await {
        Ok(page) => json(
            StatusCode::OK,
            &ListBody {
                notices: page.notices,
                next_cursor: page.next.map(|c| c.encode()),
            },
        ),
        Err(e) => error(StatusCode::BAD_GATEWAY, "store_failed", e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use relay_domain::NoticeId;

    #[test]
    fn query_defaults() {
        assert_eq!(
            parse_query("").unwrap(),
            ListQuery {
                limit: DEFAULT_LIMIT,
                cursor: None
            }
        );
    }

    #[test]
    fn query_limit() {
        assert_eq!(parse_query("limit=5").unwrap().limit, 5);
        assert!(parse_query("limit=0").is_err());
        assert!(parse_query("limit=101").is_err());
        assert!(parse_query("limit=x").is_err());
    }

    #[test]
    fn query_cursor() {
        let c = Cursor {
            sent_at: 9,
            notice_id: NoticeId::new("n_9").unwrap(),
        };
        let q = parse_query(&format!("limit=3&cursor={}", c.encode())).unwrap();
        assert_eq!(q.cursor, Some(c));
    }

    #[test]
    fn query_unknown_parameter() {
        assert!(parse_query("order=asc").unwrap_err().contains("order"));
    }
}
