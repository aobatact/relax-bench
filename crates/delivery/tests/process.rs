//! 1 件の配信を進める処理と、期限の来た配信の掃除を、DynamoDB と SQS をモックし、
//! Webhook の受け口を `wiremock` で立てて試す。

use std::sync::Arc;
use std::time::Duration;

use aws_sdk_dynamodb::Client as Ddb;
use aws_sdk_dynamodb::operation::delete_item::DeleteItemOutput;
use aws_sdk_dynamodb::operation::get_item::GetItemOutput;
use aws_sdk_dynamodb::operation::put_item::PutItemError;
use aws_sdk_dynamodb::operation::query::QueryOutput;
use aws_sdk_dynamodb::types::AttributeValue;
use aws_sdk_dynamodb::types::error::ConditionalCheckFailedException;
use aws_smithy_mocks::{Rule, mock};
use relay_delivery::{
    DeadLetterQueue, DeadLetterRecord, DeadLetters, ForwardMessage, MemoryNotices, ProcessOutcome,
    Processor, QueueSender, SweepOptions, SweepOutcome, Sweeper, Transports, WebhookSender,
};
use relay_domain::Notice;
use relay_dynamo::{DeliveryRepo, Key, LockManager, SubscriptionRepo, Table, ToItem};
use relay_model::{AttemptOutcome, Delivery, DeliveryStatus, RetryPolicy, Subscription};
use relay_template::TemplateRegistry;
use relay_test_util::dynamo::{self, Item, PutRequest, put_item_recorder};
use relay_test_util::fixture::{
    TEST_SIGNING_SECRET, delivery, email_subscription, fail_attempts, notice,
};
use relay_test_util::recorded::Recorded;
use relay_test_util::sqs::{self, SentMessage, send_recorder};
use relay_test_util::{FIXED_NOW, Reply, WebhookReceiver, fixed_clock};

const DLQ: &str = "https://sqs/dead-letter";
const EMAIL_QUEUE: &str = "https://sqs/email.fifo";

fn policy(max_attempts: u32) -> RetryPolicy {
    RetryPolicy {
        max_attempts,
        base_delay_ms: 1_000,
        max_delay_ms: 60_000,
    }
}

/// 版つきで保存された配信のアイテム。
fn stored(d: &Delivery, version: u64) -> Item {
    let mut item = d.to_item();
    item.insert("ver".into(), AttributeValue::N(version.to_string()));
    item
}

/// パーティションキーが `pk` の GetItem にだけ `item` を返す。
fn get(pk: String, item: Option<Item>) -> Rule {
    mock!(Ddb::get_item)
        .match_requests(move |r| r.key().and_then(|k| k["pk"].as_s().ok()) == Some(&pk))
        .then_output(move || GetItemOutput::builder().set_item(item.clone()).build())
}

fn get_delivery(d: &Delivery, version: u64) -> Rule {
    get(Key::delivery(&d.id).pk, Some(stored(d, version)))
}

fn get_subscription(s: &Subscription) -> Rule {
    get(
        Key::subscription(&s.tenant_id, &s.channel_id, &s.id).pk,
        Some(s.to_item()),
    )
}

/// 楽観的ロックの失敗。`old` はほかのワーカーが書いた後のアイテム。
fn put_conflict(old: Item) -> Rule {
    mock!(Ddb::put_item).then_error(move || {
        PutItemError::ConditionalCheckFailedException(
            ConditionalCheckFailedException::builder()
                .set_item(Some(old.clone()))
                .build(),
        )
    })
}

/// 送られた配信の状態（PutItem の順）。
fn statuses(puts: &Recorded<PutRequest>) -> Vec<String> {
    puts.all()
        .iter()
        .filter_map(|p| p.item.get("status")?.as_s().ok().cloned())
        .collect()
}

fn last_put(puts: &Recorded<PutRequest>) -> Delivery {
    let put = puts.all().pop().expect("a delivery was saved");
    <Delivery as relay_dynamo::FromItem>::from_item(&put.item).unwrap()
}

struct Harness {
    processor: Arc<Processor>,
    dead_letters: Recorded<SentMessage>,
    queued: Recorded<SentMessage>,
}

fn harness(ddb: &[&Rule], notices: &[Notice], max_attempts: u32) -> Harness {
    let table = Table::new(dynamo::client(ddb), "relay");
    let (dlq_rule, dead_letters) = send_recorder();
    let (email_rule, queued) = send_recorder();
    let webhook =
        WebhookSender::new(Duration::from_secs(5), Duration::from_secs(1), "test").unwrap();
    let email = QueueSender::new(sqs::client(&[&email_rule]), EMAIL_QUEUE, b"k".to_vec());
    let chat = QueueSender::new(
        sqs::client(&[&email_rule]),
        "https://sqs/chat",
        b"k".to_vec(),
    );
    let transports = Transports::new(Arc::new(webhook), Arc::new(email), Arc::new(chat));
    let dlq = DeadLetterQueue::new(sqs::client(&[&dlq_rule]), DLQ);
    let processor = Processor::new(
        DeliveryRepo::new(table.clone()),
        SubscriptionRepo::new(table),
        Arc::new(MemoryNotices::new(notices.iter().cloned())),
        Arc::new(TemplateRegistry::default()),
        transports,
        DeadLetters::none().with_queue(dlq),
        policy(max_attempts),
        fixed_clock,
    );
    Harness {
        processor: Arc::new(processor),
        dead_letters,
        queued,
    }
}

#[tokio::test]
async fn webhook_success_completes_delivery() {
    let hook = WebhookReceiver::start().await;
    let sub = relay_test_util::fixture::subscription(hook.destination());
    let n = notice();
    let d = delivery(&sub, &n);
    let (put, puts) = put_item_recorder();
    let h = harness(
        &[&get_delivery(&d, 3), &get_subscription(&sub), &put],
        std::slice::from_ref(&n),
        3,
    );

    let outcome = h.processor.process(&d.id, "msg-1").await.unwrap();

    assert_eq!(
        outcome,
        ProcessOutcome::Attempted(DeliveryStatus::Succeeded)
    );
    assert_eq!(statuses(&puts), ["sending", "succeeded"]);
    let versions: Vec<_> = puts.all().iter().map(|p| p.item["ver"].clone()).collect();
    assert_eq!(
        versions,
        [AttributeValue::N("4".into()), AttributeValue::N("5".into())]
    );
    let saved = last_put(&puts);
    assert_eq!(saved.attempts.len(), 1);
    assert_eq!(
        saved.attempts[0].outcome,
        AttemptOutcome::Success { status: 200 }
    );

    let [req] = hook.received().await.try_into().unwrap();
    assert_eq!(req.verify(TEST_SIGNING_SECRET.as_bytes()), Ok(()));
    assert_eq!(req.json()["text"], n.text);
    assert_eq!(req.json()["id"], n.id.as_str());
    assert!(h.dead_letters.all().is_empty());
}

#[tokio::test]
async fn server_error_waits_for_retry() {
    let hook = WebhookReceiver::replying(&[Reply::RateLimited(10)], Reply::Status(200)).await;
    let sub = relay_test_util::fixture::subscription(hook.destination());
    let n = notice();
    let d = delivery(&sub, &n);
    let (put, puts) = put_item_recorder();
    let h = harness(
        &[&get_delivery(&d, 1), &get_subscription(&sub), &put],
        &[n],
        3,
    );

    let outcome = h.processor.process(&d.id, "msg-1").await.unwrap();

    assert_eq!(
        outcome,
        ProcessOutcome::Attempted(DeliveryStatus::RetryWaiting)
    );
    let saved = last_put(&puts);
    // Retry-After（10 秒）が既定の待ち時間（1 秒）より長いので、そちらに従う。
    assert_eq!(saved.next_attempt_at, Some(FIXED_NOW + 10_000));
    assert_eq!(saved.last_error.as_deref(), Some("http status 429"));
    assert!(h.dead_letters.all().is_empty());
}

#[tokio::test]
async fn exhausted_retries_go_to_dead_letter() {
    let hook = WebhookReceiver::replying(&[], Reply::Status(503)).await;
    let sub = relay_test_util::fixture::subscription(hook.destination());
    let n = notice();
    let mut d = delivery(&sub, &n);
    fail_attempts(&mut d, 1);
    d.next_attempt_at = Some(FIXED_NOW);
    let (put, puts) = put_item_recorder();
    let h = harness(
        &[&get_delivery(&d, 2), &get_subscription(&sub), &put],
        &[n],
        2,
    );

    let outcome = h.processor.process(&d.id, "msg-1").await.unwrap();

    assert_eq!(
        outcome,
        ProcessOutcome::Attempted(DeliveryStatus::DeadLetter)
    );
    assert_eq!(statuses(&puts), ["sending", "dead_letter"]);
    let record: DeadLetterRecord = serde_json::from_str(&h.dead_letters.only().body).unwrap();
    assert_eq!(record.delivery.id, d.id);
    assert_eq!(record.delivery.attempts.len(), 2);
    assert_eq!(record.reason, "http status 503");
}

#[tokio::test]
async fn email_is_queued_with_subject() {
    let sub = email_subscription();
    let n = notice();
    let d = delivery(&sub, &n);
    let (put, puts) = put_item_recorder();
    let h = harness(
        &[&get_delivery(&d, 1), &get_subscription(&sub), &put],
        std::slice::from_ref(&n),
        3,
    );

    let outcome = h.processor.process(&d.id, "msg-1").await.unwrap();

    assert_eq!(
        outcome,
        ProcessOutcome::Attempted(DeliveryStatus::Succeeded)
    );
    assert_eq!(statuses(&puts), ["sending", "succeeded"]);
    let sent = h.queued.only();
    assert_eq!(sent.queue_url, EMAIL_QUEUE);
    let msg: ForwardMessage = serde_json::from_str(&sent.body).unwrap();
    assert_eq!(msg.destination, sub.destination);
    assert!(msg.subject.is_some_and(|s| !s.contains('\n')));
    assert!(msg.body.contains(&n.text), "{}", msg.body);
}

#[tokio::test]
async fn lost_race_on_begin_is_contended() {
    let hook = WebhookReceiver::start().await;
    let sub = relay_test_util::fixture::subscription(hook.destination());
    let n = notice();
    let d = delivery(&sub, &n);
    // ほかのワーカーが先に送信中にしていた。
    let mut theirs = d.clone();
    theirs.begin_attempt(FIXED_NOW).unwrap();
    let put = put_conflict(stored(&theirs, 2));
    let h = harness(
        &[&get_delivery(&d, 1), &get_subscription(&sub), &put],
        &[n],
        3,
    );

    let outcome = h.processor.process(&d.id, "msg-1").await.unwrap();

    assert_eq!(outcome, ProcessOutcome::Contended);
    assert_eq!(put.num_calls(), 1);
    assert!(hook.received().await.is_empty(), "nothing is sent");
}

#[tokio::test]
async fn finished_and_future_deliveries_are_not_sent() {
    let sub = email_subscription();
    let mut done = delivery(&sub, &notice());
    fail_attempts(&mut done, 6);
    let later = Delivery::for_notice(
        relay_test_util::fresh_id(),
        &sub,
        &notice(),
        Some(FIXED_NOW + 60_000),
        FIXED_NOW,
    );
    let (put, puts) = put_item_recorder();
    let h = harness(
        &[&get_delivery(&done, 9), &get_delivery(&later, 1), &put],
        &[],
        3,
    );

    let first = h.processor.process(&done.id, "msg-1").await.unwrap();
    assert_eq!(
        first,
        ProcessOutcome::AlreadyFinished(DeliveryStatus::DeadLetter)
    );
    let second = h.processor.process(&later.id, "msg-2").await.unwrap();
    assert_eq!(
        second,
        ProcessOutcome::NotDue {
            next_attempt_at: Some(FIXED_NOW + 60_000)
        }
    );
    assert!(puts.all().is_empty());
}

#[tokio::test]
async fn missing_subscription_abandons_delivery() {
    let sub = email_subscription();
    let n = notice();
    let d = delivery(&sub, &n);
    let gone = get(
        Key::subscription(&sub.tenant_id, &sub.channel_id, &sub.id).pk,
        None,
    );
    let (put, puts) = put_item_recorder();
    let h = harness(&[&get_delivery(&d, 1), &gone, &put], &[n], 3);

    let outcome = h.processor.process(&d.id, "msg-1").await.unwrap();

    assert_eq!(
        outcome,
        ProcessOutcome::Abandoned {
            reason: "subscription was deleted".into()
        }
    );
    assert_eq!(statuses(&puts), ["dead_letter"]);
    assert!(h.queued.all().is_empty());
    assert_eq!(h.dead_letters.all().len(), 1);
}

// --- 掃除 ---

/// `status` の期限の来た配信を返す Query。
fn due(status: DeliveryStatus, items: Vec<Item>) -> Rule {
    let partition = format!("DUE#{status}");
    mock!(Ddb::query)
        .match_requests(move |r| {
            r.expression_attribute_values()
                .and_then(|v| v.get(":pk"))
                .and_then(|v| v.as_s().ok())
                == Some(&partition)
        })
        .then_output(move || {
            QueryOutput::builder()
                .set_items(Some(items.clone()))
                .build()
        })
}

fn release_ok() -> Rule {
    mock!(Ddb::delete_item).then_output(|| DeleteItemOutput::builder().build())
}

fn sweeper(h: &Harness, rules: &[&Rule]) -> Sweeper {
    let locks = LockManager::new(Table::new(dynamo::client(rules), "relay"), "worker-a");
    let options = SweepOptions {
        concurrency: 2,
        ..Default::default()
    };
    Sweeper::new(Arc::clone(&h.processor), locks, options)
}

#[tokio::test]
async fn sweep_processes_due_deliveries() {
    let hook = WebhookReceiver::start().await;
    let sub = relay_test_util::fixture::subscription(hook.destination());
    let (n1, n2) = (notice(), notice());
    let mut retrying = delivery(&sub, &n1);
    fail_attempts(&mut retrying, 1);
    retrying.next_attempt_at = Some(FIXED_NOW);
    let deferred = delivery(&sub, &n2);

    let (put, puts) = put_item_recorder();
    let rules = [
        due(DeliveryStatus::RetryWaiting, vec![stored(&retrying, 2)]),
        due(DeliveryStatus::Pending, vec![stored(&deferred, 1)]),
        get_delivery(&retrying, 2),
        get_delivery(&deferred, 1),
        get_subscription(&sub),
        put,
        release_ok(),
    ];
    let refs: Vec<&Rule> = rules.iter().collect();
    let h = harness(&refs, &[n1, n2], 3);

    let outcome = sweeper(&h, &refs).run("schedule").await.unwrap();

    let SweepOutcome::Ran(report) = outcome else {
        panic!("{outcome:?}")
    };
    assert_eq!(report.picked, 2);
    assert_eq!(report.count("succeeded"), 2);
    assert!(report.errors.is_empty());
    assert_eq!(hook.received().await.len(), 2);
    // ロックの取得（1 件）と、配信ごとに 2 回の保存。
    let lock_puts = puts
        .all()
        .iter()
        .filter(|p| p.item["pk"].as_s().unwrap().starts_with("LOCK#"))
        .count();
    assert_eq!(lock_puts, 1);
    assert_eq!(
        statuses(&puts).iter().filter(|s| *s == "succeeded").count(),
        2
    );
    assert_eq!(rules[6].num_calls(), 1, "the lock is released");
}

#[tokio::test]
async fn sweep_skips_when_another_worker_holds_the_lock() {
    let held = dynamo::item([
        ("pk", dynamo::str_attr("LOCK#delivery-sweep")),
        ("owner", dynamo::str_attr("worker-b")),
        ("expires_at", dynamo::num_attr(FIXED_NOW + 1_000)),
    ]);
    let lock = put_conflict(held);
    let query = mock!(Ddb::query).then_output(|| QueryOutput::builder().build());
    let h = harness(&[&query], &[], 3);

    let outcome = sweeper(&h, &[&lock, &query]).run("schedule").await.unwrap();

    let SweepOutcome::Locked { reason } = outcome else {
        panic!("{outcome:?}")
    };
    assert!(reason.contains("worker-b"), "{reason}");
    assert_eq!(query.num_calls(), 0);
}
