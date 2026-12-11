//! パスとメソッドからエンドポイントを決める。
//!
//! すべてのエンドポイントを [`ROUTES`] の表に並べ、ここだけで対応を決める。
//! パスに合うものがなければ 404、パスには合うがメソッドが違えば 405（許すメソッドつき）にする。

use lambda_http::http::Method;
use relay_auth::Operation;

/// API のエンドポイント。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Endpoint {
    Health,
    PostNotice,
    ListNotices,
    ListChannels,
    CreateChannel,
    GetChannel,
    UpdateChannel,
    ArchiveChannel,
    ListSubscriptions,
    CreateSubscription,
    GetSubscription,
    UpdateSubscription,
    DeleteSubscription,
    CreateTemplate,
    GetTemplate,
    ListTemplateVersions,
    ReviseTemplate,
    PreviewTemplate,
    GetDelivery,
    RedriveDelivery,
    ListAuditEvents,
    ListTargetAuditEvents,
    CreateApiKey,
    RevokeApiKey,
}

impl Endpoint {
    /// 管理用の API（`/v1/...`）の操作なら、その認可の単位。
    pub fn operation(self) -> Option<Operation> {
        use Endpoint::*;
        Some(match self {
            Health | PostNotice | ListNotices => return None,
            ListChannels | GetChannel => Operation::ReadChannels,
            CreateChannel => Operation::CreateChannel,
            UpdateChannel => Operation::UpdateChannel,
            ArchiveChannel => Operation::ArchiveChannel,
            ListSubscriptions | GetSubscription => Operation::ReadSubscriptions,
            CreateSubscription => Operation::CreateSubscription,
            UpdateSubscription => Operation::UpdateSubscription,
            DeleteSubscription => Operation::DeleteSubscription,
            GetTemplate | ListTemplateVersions | PreviewTemplate => Operation::ReadTemplates,
            CreateTemplate => Operation::CreateTemplate,
            ReviseTemplate => Operation::ReviseTemplate,
            GetDelivery => Operation::ReadDeliveries,
            RedriveDelivery => Operation::Redeliver,
            ListAuditEvents | ListTargetAuditEvents => Operation::ReadAuditLog,
            CreateApiKey | RevokeApiKey => Operation::ManageApiKeys,
        })
    }
}

/// パスの型。`{}` はどんな 1 つのセグメントにも合い、その値を引数として取り出す。
pub const ROUTES: &[(Method, &str, Endpoint)] = &[
    (Method::GET, "/health", Endpoint::Health),
    (Method::POST, "/notices", Endpoint::PostNotice),
    (Method::GET, "/channels/{}/notices", Endpoint::ListNotices),
    (Method::GET, "/v1/channels", Endpoint::ListChannels),
    (Method::POST, "/v1/channels", Endpoint::CreateChannel),
    (Method::GET, "/v1/channels/{}", Endpoint::GetChannel),
    (Method::PATCH, "/v1/channels/{}", Endpoint::UpdateChannel),
    (Method::POST, "/v1/channels/{}/archive", Endpoint::ArchiveChannel),
    (Method::GET, "/v1/channels/{}/subscriptions", Endpoint::ListSubscriptions),
    (Method::POST, "/v1/channels/{}/subscriptions", Endpoint::CreateSubscription),
    (Method::GET, "/v1/channels/{}/subscriptions/{}", Endpoint::GetSubscription),
    (Method::PATCH, "/v1/channels/{}/subscriptions/{}", Endpoint::UpdateSubscription),
    (Method::DELETE, "/v1/channels/{}/subscriptions/{}", Endpoint::DeleteSubscription),
    (Method::POST, "/v1/templates", Endpoint::CreateTemplate),
    (Method::GET, "/v1/templates/{}", Endpoint::GetTemplate),
    (Method::GET, "/v1/templates/{}/versions", Endpoint::ListTemplateVersions),
    (Method::POST, "/v1/templates/{}/versions", Endpoint::ReviseTemplate),
    (Method::POST, "/v1/templates/{}/preview", Endpoint::PreviewTemplate),
    (Method::GET, "/v1/deliveries/{}", Endpoint::GetDelivery),
    (Method::POST, "/v1/deliveries/{}/redrive", Endpoint::RedriveDelivery),
    (Method::GET, "/v1/audit-events", Endpoint::ListAuditEvents),
    (Method::GET, "/v1/audit-events/{}/{}", Endpoint::ListTargetAuditEvents),
    (Method::POST, "/v1/api-keys", Endpoint::CreateApiKey),
    (Method::POST, "/v1/api-keys/{}/revoke", Endpoint::RevokeApiKey),
];

/// パスに合ったエンドポイントと、`{}` に当たったセグメント。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Matched<'a> {
    pub endpoint: Endpoint,
    pub params: Vec<&'a str>,
}

impl<'a> Matched<'a> {
    /// `i` 番目の引数。表とハンドラの対応が崩れていなければ必ずある。
    pub fn param(&self, i: usize) -> &'a str {
        self.params[i]
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RouteError {
    NotFound,
    /// パスはあるが、メソッドが違う。許すメソッドを持つ。
    MethodNotAllowed(Vec<Method>),
}

fn match_pattern<'a>(pattern: &str, segments: &[&'a str]) -> Option<Vec<&'a str>> {
    let parts: Vec<&str> = pattern.split('/').filter(|s| !s.is_empty()).collect();
    if parts.len() != segments.len() {
        return None;
    }
    let mut params = Vec::new();
    for (part, seg) in parts.iter().zip(segments) {
        match *part {
            "{}" => params.push(*seg),
            literal if literal == *seg => {}
            _ => return None,
        }
    }
    Some(params)
}

/// `path` は末尾の `/` があってもよい。クエリ文字列は含めない。
pub fn route<'a>(method: &Method, path: &'a str) -> Result<Matched<'a>, RouteError> {
    let segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    let mut allowed = Vec::new();
    for (m, pattern, endpoint) in ROUTES {
        let Some(params) = match_pattern(pattern, &segments) else {
            continue;
        };
        if m == method {
            return Ok(Matched {
                endpoint: *endpoint,
                params,
            });
        }
        allowed.push(m.clone());
    }
    if allowed.is_empty() {
        Err(RouteError::NotFound)
    } else {
        Err(RouteError::MethodNotAllowed(allowed))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn captures_parameters() {
        let m = route(&Method::PATCH, "/v1/channels/c_ops/subscriptions/s_1/").unwrap();
        assert_eq!(m.endpoint, Endpoint::UpdateSubscription);
        assert_eq!(m.params, ["c_ops", "s_1"]);
        let m = route(&Method::GET, "/channels/ops/notices").unwrap();
        assert_eq!((m.endpoint, m.param(0)), (Endpoint::ListNotices, "ops"));
    }

    #[test]
    fn distinguishes_404_and_405() {
        assert_eq!(route(&Method::GET, "/nope"), Err(RouteError::NotFound));
        assert_eq!(route(&Method::GET, "/v1/channels/c_1/x"), Err(RouteError::NotFound));
        assert_eq!(
            route(&Method::DELETE, "/v1/channels/c_1"),
            Err(RouteError::MethodNotAllowed(vec![Method::GET, Method::PATCH]))
        );
        assert_eq!(
            route(&Method::GET, "/notices"),
            Err(RouteError::MethodNotAllowed(vec![Method::POST]))
        );
    }

    #[test]
    fn every_route_is_reachable_and_admin_routes_need_an_operation() {
        for (method, pattern, endpoint) in ROUTES {
            let path = pattern.replace("{}", "x_1");
            assert_eq!(route(method, &path).unwrap().endpoint, *endpoint, "{pattern}");
            assert_eq!(
                pattern.starts_with("/v1/"),
                endpoint.operation().is_some(),
                "{pattern}"
            );
        }
    }
}
