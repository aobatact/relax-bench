//! 入口: 設定の有無、ルーティング、認証、認可、リクエスト ID。

use aws_sdk_dynamodb::Client;
use aws_sdk_dynamodb::operation::get_item::GetItemOutput;
use aws_sdk_dynamodb::operation::query::QueryOutput;
use aws_smithy_mocks::mock;
use crate::common::*;
use lambda_http::http::{Method, StatusCode};
use relay_api::{AdminServices, REQUEST_ID_HEADER, handle};
use relay_auth::KeyHasher;
use relay_dynamo::ToItem;
use relay_model::{Scope, Tenant};
use relay_test_util::fixture::{self, TEST_KEY_PEPPER};
use relay_test_util::{ApiRequest, get, id};

fn list_channels_empty() -> aws_smithy_mocks::Rule {
    mock!(Client::query).then_output(|| QueryOutput::builder().build())
}

#[tokio::test]
async fn admin_api_without_services_is_503_and_old_endpoints_still_work() {
    let state = base_state();
    let resp = handle(&state, req(Method::GET, "/v1/channels", "rk_x").build()).await;
    assert_error(&resp, StatusCode::SERVICE_UNAVAILABLE, "admin_api_disabled");
    assert_eq!(handle(&state, get("/health")).await.status(), StatusCode::OK);
}

#[tokio::test]
async fn unknown_paths_are_404_and_wrong_methods_are_405() {
    let h = harness(&[]);
    let resp = h.send(ApiRequest::new(Method::GET, "/v1/nothing")).await;
    assert_error(&resp, StatusCode::NOT_FOUND, "not_found");
    let resp = h.send(ApiRequest::new(Method::PUT, "/v1/channels/c_ops")).await;
    assert_error(&resp, StatusCode::METHOD_NOT_ALLOWED, "method_not_allowed");
    assert_eq!(resp.headers()["allow"], "GET, PATCH");
    let resp = handle(&h.state, get("/notices")).await;
    assert_eq!(resp.headers()["allow"], "POST");
}

#[tokio::test]
async fn missing_and_malformed_credentials_are_401() {
    let h = harness(&[]);
    let resp = h.send(ApiRequest::new(Method::GET, "/v1/channels")).await;
    assert_error(&resp, StatusCode::UNAUTHORIZED, "missing_credentials");
    let resp = h
        .send(ApiRequest::new(Method::GET, "/v1/channels").header("authorization", "Basic abc"))
        .await;
    assert_error(&resp, StatusCode::UNAUTHORIZED, "invalid_authorization_header");
    let resp = h.send(req(Method::GET, "/v1/channels", "rk_test_1")).await;
    assert_error(&resp, StatusCode::UNAUTHORIZED, "invalid_api_key");
}

#[tokio::test]
async fn unknown_key_with_valid_format_is_401() {
    let h = harness(&[]);
    // 形は正しいが、登録していないキー。
    let (_, token) = fixture::api_key(&[Scope::Admin]);
    let resp = h.send(req(Method::GET, "/v1/channels", &token)).await;
    assert_error(&resp, StatusCode::UNAUTHORIZED, "invalid_api_key");
}

#[tokio::test]
async fn revoked_and_expired_keys_are_rejected() {
    let h = harness(&[]);
    let (mut revoked, token) = fixture::api_key(&[Scope::Admin]);
    revoked.revoke(FIXED_NOW - 1).unwrap();
    h.auth.put_key(revoked);
    let resp = h.send(req(Method::GET, "/v1/channels", &token)).await;
    assert_error(&resp, StatusCode::UNAUTHORIZED, "api_key_revoked");

    let (mut expired, token) = fixture::api_key(&[Scope::Admin]);
    expired.expires_at = Some(FIXED_NOW);
    h.auth.put_key(expired);
    let resp = h.send(req(Method::GET, "/v1/channels", &token)).await;
    assert_error(&resp, StatusCode::UNAUTHORIZED, "api_key_expired");
}

#[tokio::test]
async fn suspended_tenant_is_403() {
    let h = harness(&[]);
    let token = h.admin_key();
    h.suspend_tenant();
    let resp = h.send(req(Method::GET, "/v1/channels", &token)).await;
    assert_error(&resp, StatusCode::FORBIDDEN, "tenant_suspended");
}

#[tokio::test]
async fn lookup_failure_is_503() {
    let h = harness(&[]);
    let token = h.admin_key();
    h.auth.fail_next("timeout");
    let resp = h.send(req(Method::GET, "/v1/channels", &token)).await;
    assert_error(&resp, StatusCode::SERVICE_UNAVAILABLE, "auth_unavailable");
    assert!(!body_json(&resp)["detail"].as_str().unwrap().contains("timeout"));
}

#[tokio::test]
async fn missing_scope_is_403() {
    let query = list_channels_empty();
    let h = harness(&[&query]);
    let token = h.key(&[Scope::DeliveriesRead]);
    let resp = h.send(req(Method::GET, "/v1/channels", &token)).await;
    assert_error(&resp, StatusCode::FORBIDDEN, "forbidden");
    assert!(body_json(&resp)["detail"].as_str().unwrap().contains("channels:read"));
    assert_eq!(query.num_calls(), 0);
    // 書き込みのスコープは読み取りを含む。
    let token = h.key(&[Scope::ChannelsWrite]);
    let resp = h.send(req(Method::GET, "/v1/channels", &token)).await;
    assert_eq!(resp.status(), StatusCode::OK);
}

#[tokio::test]
async fn keys_are_looked_up_in_dynamodb_by_default() {
    let (key, token) = fixture::api_key(&[Scope::ChannelsRead]);
    let tenant = Tenant {
        id: id(TENANT),
        ..fixture::tenant()
    };
    let key_item = key.to_item();
    let by_hash = mock!(Client::query)
        .match_requests(|r| r.index_name() == Some("gsi1"))
        .then_output(move || QueryOutput::builder().items(key_item.clone()).build());
    let channels = list_channels_empty();
    let tenant_item = tenant.to_item();
    let get_tenant = mock!(Client::get_item)
        .then_output(move || GetItemOutput::builder().set_item(Some(tenant_item.clone())).build());
    let client = ddb(&[&by_hash, &channels, &get_tenant]);
    let state = base_state().with_admin(AdminServices::new(client, TABLE, KeyHasher::new(TEST_KEY_PEPPER)));
    let resp = handle(&state, req(Method::GET, "/v1/channels", &token).build()).await;
    assert_eq!(resp.status(), StatusCode::OK, "{}", body_json(&resp));
    assert_eq!((by_hash.num_calls(), get_tenant.num_calls()), (1, 1));
}

#[tokio::test]
async fn responses_carry_the_request_id() {
    let query = list_channels_empty();
    let h = harness(&[&query]);
    let token = h.admin_key();
    let resp = h
        .send(req(Method::GET, "/v1/channels", &token).header(REQUEST_ID_HEADER, "abc-123"))
        .await;
    assert_eq!(resp.headers()[REQUEST_ID_HEADER], "abc-123");
    let resp = handle(&h.state, get("/health")).await;
    assert!(resp.headers()[REQUEST_ID_HEADER].to_str().unwrap().starts_with("req-"));
}
