use std::time::{SystemTime, UNIX_EPOCH};

use relay_api::{AppState, handle};
use relay_aws::{AwsClients, ForwardQueue, read_secret};
use relay_store::NoticeStore;
use lambda_http::{Error, service_fn};

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock after epoch")
        .as_millis() as u64
}

fn env(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("{name} is not set"))
}

#[tokio::main]
async fn main() -> Result<(), Error> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .init();
    let aws = AwsClients::from_env().await;
    let secret = read_secret(&aws.ssm, &env("SECRET_PARAMETER")).await?;
    let state = AppState::new(
        NoticeStore::new(aws.dynamodb.clone(), env("TABLE_NAME")),
        ForwardQueue::new(aws.sqs.clone(), env("QUEUE_URL")),
        secret.into_bytes(),
        now_ms,
    );
    let state = &state;
    lambda_http::run(service_fn(move |req| async move {
        Ok::<_, Error>(handle(state, req).await)
    }))
    .await
}
