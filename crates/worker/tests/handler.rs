//! ハンドラに SQS のイベントを渡し、DynamoDB と SQS をモックして、展開、配信の実行、
//! バッチの部分的な失敗を確かめる。

use std::sync::Arc;
use std::time::Duration;

use aws_sdk_dynamodb::Client as Ddb;
use aws_sdk_dynamodb::error::ErrorMetadata;
use aws_sdk_dynamodb::operation::get_item::{GetItemError, GetItemOutput};
use aws_sdk_dynamodb::operation::put_item::PutItemError;
use aws_sdk_dynamodb::types::AttributeValue;
use aws_sdk_dynamodb::types::error::{
    ConditionalCheckFailedException, ProvisionedThroughputExceededException,
};
use aws_smithy_mocks::{Rule, mock};
use relay_delivery::{
    DeadLetters, FanOut, MemoryNotices, Processor, QueueSender, SweepOptions, Sweeper, Transports,
    WebhookSender,
};
use relay_domain::Notice;
use relay_dynamo::{DeliveryRepo, Key, LockManager, SubscriptionRepo, Table, ToItem};
use relay_model::{Delivery, RetryPolicy, Subscription};
use relay_template::TemplateRegistry;
use relay_test_util::dynamo::{self, Item, put_item_recorder, query_page};
use relay_test_util::fixture::{TENANT, delivery, email_subscription, notice};
use relay_test_util::recorded::Recorded;
use relay_test_util::sqs::{self, SentMessage, send_recorder};
use relay_test_util::{FIXED_NOW, fixed_clock};
use relay_worker::{
    Handled, SqsEvent, SqsRecord, WorkQueue, Worker, WorkerMessage, event::RecordAttributes,
};

const WORK_QUEUE: &str = "https://sqs/work";

fn record(id: &str, body: String) -> SqsRecord {
    SqsRecord {
        message_id: id.into(),
        body,
        attributes: RecordAttributes::default(),
        event_source_arn: "arn:aws:sqs:ap-northeast-1:000000000000:work".into(),
    }
}

fn run(id: &str, d: &Delivery) -> SqsRecord {
    let msg = WorkerMessage::RunDelivery {
        delivery_id: d.id.clone(),
    };
    record(id, msg.to_body())
}

fn stored(d: &Delivery, version: u64) -> Item {
    let mut item = d.to_item();
    item.insert("ver".into(), AttributeValue::N(version.to_string()));
    item
}

fn get(key: Key, item: Item) -> Rule {
    mock!(Ddb::get_item)
        .match_requests(move |r| r.key().and_then(|k| k["pk"].as_s().ok()) == Some(&key.pk))
        .then_output(move || {
            GetItemOutput::builder()
                .set_item(Some(item.clone()))
                .build()
        })
}

fn get_delivery(d: &Delivery) -> Rule {
    get(Key::delivery(&d.id), stored(d, 1))
}

fn get_subscription(s: &Subscription) -> Rule {
    get(
        Key::subscription(&s.tenant_id, &s.channel_id, &s.id),
        s.to_item(),
    )
}

struct Setup {
    worker: Worker,
    work: Recorded<SentMessage>,
    email: Recorded<SentMessage>,
}

/// メールとチャットを `queue` に積む、配信を進めるもの。
fn processor(table: &Table, queue: aws_sdk_sqs::Client, notices: &[Notice]) -> Processor {
    let webhook = WebhookSender::new(Duration::from_secs(1), Duration::from_secs(1), "t").unwrap();
    let queue = Arc::new(QueueSender::new(queue, "https://sqs/email", b"k".to_vec()));
    Processor::new(
        DeliveryRepo::new(table.clone()),
        SubscriptionRepo::new(table.clone()),
        Arc::new(MemoryNotices::new(notices.iter().cloned())),
        Arc::new(TemplateRegistry::default()),
        Transports::new(Arc::new(webhook), queue.clone(), queue),
        DeadLetters::none(),
        RetryPolicy::default(),
        fixed_clock,
    )
}

fn setup(ddb: &[&Rule], notices: &[Notice]) -> Setup {
    let table = Table::new(dynamo::client(ddb), "relay");
    let (work_rule, work) = send_recorder();
    let (email_rule, email) = send_recorder();
    let processor = processor(&table, sqs::client(&[&email_rule]), notices);
    let fan_out = FanOut::new(
        SubscriptionRepo::new(table.clone()),
        DeliveryRepo::new(table),
        fixed_clock,
    );
    let work_queue = WorkQueue::new(sqs::client(&[&work_rule]), WORK_QUEUE);
    Setup {
        worker: Worker::new(fan_out, Arc::new(processor), work_queue),
        work,
        email,
    }
}

#[tokio::test]
async fn expands_notice_and_queues_deliveries() {
    let sub = email_subscription();
    let n = notice();
    let subs = query_page(vec![sub.to_item()], None);
    let (put, puts) = put_item_recorder();
    let s = setup(&[&subs, &put], &[]);
    let msg = WorkerMessage::ExpandNotice {
        tenant_id: relay_test_util::id(TENANT),
        notice: n.clone(),
    };

    let handled = s
        .worker
        .handle_record(&record("m-1", msg.to_body()))
        .await
        .unwrap();

    assert_eq!(
        handled,
        Handled::Expanded {
            queued: 1,
            deferred: 0
        }
    );
    let saved = puts.only().item;
    let queued = s.work.only();
    assert_eq!(queued.queue_url, WORK_QUEUE);
    let WorkerMessage::RunDelivery { delivery_id } = serde_json::from_str(&queued.body).unwrap()
    else {
        panic!("{}", queued.body)
    };
    assert_eq!(saved["id"].as_s().unwrap(), delivery_id.as_str());
}

#[tokio::test]
async fn batch_reports_only_failed_messages() {
    let sub = email_subscription();
    let n = notice();
    let ok = delivery(&sub, &n);
    let contended = delivery(&sub, &n);
    let mut theirs = contended.clone();
    theirs.begin_attempt(FIXED_NOW).unwrap();
    let throttled_id = relay_test_util::fresh_id();

    let (put, _) = put_item_recorder();
    // `contended` の保存だけが、ほかのワーカーに先を越されて失敗する。
    let conflict_pk = Key::delivery(&contended.id).pk;
    let old = stored(&theirs, 2);
    let conflict = mock!(Ddb::put_item)
        .match_requests(move |r| r.item().and_then(|i| i["pk"].as_s().ok()) == Some(&conflict_pk))
        .then_error(move || {
            PutItemError::ConditionalCheckFailedException(
                ConditionalCheckFailedException::builder()
                    .set_item(Some(old.clone()))
                    .build(),
            )
        });
    let throttled_pk = Key::delivery(&throttled_id).pk;
    let throttled = mock!(Ddb::get_item)
        .match_requests(move |r| r.key().and_then(|k| k["pk"].as_s().ok()) == Some(&throttled_pk))
        .then_error(|| {
            GetItemError::ProvisionedThroughputExceededException(
                ProvisionedThroughputExceededException::builder()
                    .meta(
                        ErrorMetadata::builder()
                            .code("ProvisionedThroughputExceededException")
                            .build(),
                    )
                    .build(),
            )
        });
    let rules = [
        get_delivery(&ok),
        get_delivery(&contended),
        get_subscription(&sub),
        throttled,
        conflict,
        put,
    ];
    let refs: Vec<&Rule> = rules.iter().collect();
    let s = setup(&refs, &[n]);
    let throttled_msg = WorkerMessage::RunDelivery {
        delivery_id: throttled_id,
    };
    let event = SqsEvent {
        records: vec![
            run("m-ok", &ok),
            record("m-bad", "{\"type\":\"unknown\"}".into()),
            run("m-contended", &contended),
            record("m-throttled", throttled_msg.to_body()),
        ],
    };

    let response = s.worker.handle(event).await;

    assert_eq!(response.failed_ids(), ["m-bad", "m-throttled"]);
    assert_eq!(
        s.email.all().len(),
        1,
        "only the uncontended delivery is sent"
    );
}

#[tokio::test]
async fn sweeps_after_the_batch() {
    let (lock, locks) = put_item_recorder();
    let empty = query_page(vec![], None);
    let release = mock!(Ddb::delete_item).then_output(|| {
        aws_sdk_dynamodb::operation::delete_item::DeleteItemOutput::builder().build()
    });
    let rules = [&lock, &empty, &release];
    let s = setup(&rules, &[]);
    let table = Table::new(dynamo::client(&rules), "relay");
    // 期限の来た配信はないので、ロックを取って一覧するだけで終わる。
    let sweeper = Sweeper::new(
        Arc::new(processor(&table, sqs::client(&[]), &[])),
        LockManager::new(table, "worker-a"),
        SweepOptions::default(),
    );
    let worker = s.worker.with_sweeper(sweeper);

    let response = worker.handle(SqsEvent::default()).await;

    assert!(response.batch_item_failures.is_empty());
    assert_eq!(locks.only().item["owner"].as_s().unwrap(), "worker-a");
    assert_eq!(empty.num_calls(), 2, "retry_waiting and pending");
    assert_eq!(release.num_calls(), 1);
}
