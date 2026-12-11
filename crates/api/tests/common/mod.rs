//! 管理用の API の結合テストに共通の道具。
//!
//! 認証の記録はメモリ（`MemoryAuthStore`）に置き、それ以外の DynamoDB の読み書きは
//! `aws-smithy-mocks` のルールで受ける。

#![allow(dead_code, unused_imports)]

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use aws_sdk_dynamodb::Client;
use aws_sdk_dynamodb::operation::delete_item::DeleteItemOutput;
use aws_sdk_dynamodb::operation::put_item::{PutItemError, PutItemOutput};
use aws_sdk_dynamodb::operation::transact_write_items::{
    TransactWriteItemsInput, TransactWriteItemsOutput,
};
use aws_sdk_dynamodb::operation::update_item::UpdateItemOutput;
use aws_sdk_dynamodb::types::AttributeValue;
use aws_sdk_dynamodb::types::error::ConditionalCheckFailedException;
use aws_smithy_mocks::{MockResponse, Rule, RuleMode, mock, mock_client};
use lambda_http::http::Method;
use lambda_http::{Body, Response};
use relay_api::{AdminServices, AppState, AuthStore, handle};
use relay_auth::{KeyHasher, MemoryAuthStore};
use relay_aws::ForwardQueue;
use relay_model::{Plan, Scope, Tenant, TenantStatus};
use relay_store::NoticeStore;
use relay_test_util::dynamo::Item;
use relay_test_util::fixture::{self, TEST_KEY_PEPPER};
use relay_test_util::{ApiRequest, fixed_clock, id};

pub use relay_test_util::fixture::{CHANNEL, TENANT};
pub use relay_test_util::{FIXED_NOW, assert_error, body_json};

pub const TABLE: &str = "relay";

/// 呼ぶたびに違う値で埋める、決まった順の乱数。
fn counter_random(buf: &mut [u8]) {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let n = NEXT.fetch_add(1, Ordering::Relaxed).to_be_bytes();
    for (i, b) in buf.iter_mut().enumerate() {
        *b = n[i % n.len()].wrapping_add(i as u8);
    }
}

pub fn ddb(rules: &[&Rule]) -> Client {
    mock_client!(aws_sdk_dynamodb, RuleMode::MatchAny, rules)
}

/// [`TENANT`] のテナントを登録し、管理用の API を有効にした状態。
pub struct Harness {
    pub state: AppState,
    pub auth: Arc<MemoryAuthStore>,
}

pub fn harness(rules: &[&Rule]) -> Harness {
    harness_with_plan(Plan::Standard, rules)
}

pub fn harness_with_plan(plan: Plan, rules: &[&Rule]) -> Harness {
    let auth = Arc::new(MemoryAuthStore::default());
    auth.put_tenant(Tenant {
        id: id(TENANT),
        plan,
        ..fixture::tenant()
    });
    let admin = AdminServices::new(ddb(rules), TABLE, KeyHasher::new(TEST_KEY_PEPPER))
        .with_auth_store(AuthStore::Memory(auth.clone()), KeyHasher::new(TEST_KEY_PEPPER))
        .with_random(counter_random);
    Harness {
        state: base_state().with_admin(admin),
        auth,
    }
}

/// 管理用の API を設定しない、既存のエンドポイントだけの状態。
pub fn base_state() -> AppState {
    let sqs = mock_client!(aws_sdk_sqs, RuleMode::MatchAny, &[]);
    AppState::new(
        NoticeStore::new(ddb(&[]), "notices"),
        ForwardQueue::new(sqs, "https://sqs/q.fifo"),
        relay_test_util::TEST_SECRET.to_vec(),
        fixed_clock,
    )
}

impl Harness {
    /// スコープを持つ API キーを登録し、キーの文字列を返す。
    pub fn key(&self, scopes: &[Scope]) -> String {
        let (record, token) = fixture::api_key(scopes);
        self.auth.put_key(record);
        token
    }

    pub fn admin_key(&self) -> String {
        self.key(&[Scope::Admin])
    }

    pub fn suspend_tenant(&self) {
        self.auth.put_tenant(Tenant {
            id: id(TENANT),
            status: TenantStatus::Suspended,
            ..fixture::tenant()
        });
    }

    pub async fn send(&self, req: ApiRequest) -> Response<Body> {
        handle(&self.state, req.build()).await
    }
}

/// `Authorization: Bearer` をつけた、署名のない要求。
pub fn req(method: Method, uri: &str, token: &str) -> ApiRequest {
    ApiRequest::new(method, uri).unsigned().bearer(token)
}

pub fn s(item: &Item, name: &str) -> Option<String> {
    item.get(name).and_then(|v| v.as_s().ok()).cloned()
}

/// トランザクションの書き込みが成功する。
pub fn transact_ok() -> Rule {
    mock!(Client::transact_write_items).then_output(|| TransactWriteItemsOutput::builder().build())
}

/// トランザクションの Put のアイテムを順に並べる。
pub fn transact_puts(input: &TransactWriteItemsInput) -> Vec<Item> {
    input
        .transact_items()
        .iter()
        .filter_map(|i| i.put())
        .map(|p| p.item().clone())
        .collect()
}

/// 1 つのキーを覚える、冪等性のアイテムの擬似的な保存先。
///
/// `IdempotencyStore` の書き込み（押さえる Put、応答を残す Update、手放す Delete）を受け、
/// 条件が偽になるときは本物と同じく、そのときのアイテムを添えて失敗させる。
#[derive(Clone, Default)]
pub struct IdempotencyFake {
    item: Arc<Mutex<Option<Item>>>,
}

fn is_idempotency(pk: Option<&AttributeValue>) -> bool {
    pk.and_then(|v| v.as_s().ok())
        .is_some_and(|s| s.starts_with("IDEMPOTENCY#"))
}

impl IdempotencyFake {
    pub fn stored(&self) -> Option<Item> {
        self.item.lock().unwrap().clone()
    }

    pub fn rules(&self) -> [Rule; 3] {
        let item = self.item.clone();
        let put = mock!(Client::put_item)
            .match_requests(|r| is_idempotency(r.item().and_then(|i| i.get("pk"))))
            .then_compute_response(move |r| {
                let mut stored = item.lock().unwrap();
                match &*stored {
                    Some(old) => MockResponse::Error(PutItemError::ConditionalCheckFailedException(
                        ConditionalCheckFailedException::builder()
                            .set_item(Some(old.clone()))
                            .build(),
                    )),
                    None => {
                        *stored = r.item().cloned();
                        MockResponse::Output(PutItemOutput::builder().build())
                    }
                }
            });
        let item = self.item.clone();
        let update = mock!(Client::update_item)
            .match_requests(|r| is_idempotency(r.key().and_then(|k| k.get("pk"))))
            .then_compute_output(move |r| {
                let values = r.expression_attribute_values().unwrap();
                let mut stored = item.lock().unwrap();
                let stored = stored.as_mut().expect("key was claimed");
                stored.insert("state".into(), values[":completed"].clone());
                stored.insert("response".into(), values[":response"].clone());
                UpdateItemOutput::builder().build()
            });
        let item = self.item.clone();
        let delete = mock!(Client::delete_item)
            .match_requests(|r| is_idempotency(r.key().and_then(|k| k.get("pk"))))
            .then_compute_output(move |_| {
                *item.lock().unwrap() = None;
                DeleteItemOutput::builder().build()
            });
        [put, update, delete]
    }
}
