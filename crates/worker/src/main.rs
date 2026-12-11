use std::time::{SystemTime, UNIX_EPOCH};

use lambda_http::lambda_runtime::{self, Error, LambdaEvent, service_fn};
use relay_aws::{AwsClients, read_secret};
use relay_config::WorkerConfig;
use relay_worker::{SqsBatchResponse, SqsEvent, WorkerEnv, build};

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock after epoch")
        .as_millis() as u64
}

#[tokio::main]
async fn main() -> Result<(), Error> {
    let config = WorkerConfig::from_env(Vec::<(String, String)>::new())?;
    let directive = config
        .log
        .filter
        .clone()
        .unwrap_or_else(|| config.log.level.as_str().into());
    relay_telemetry::init_lambda("relay-worker", &directive)?;
    let env = WorkerEnv::read(|k| std::env::var(k).ok())
        .map_err(|missing| format!("missing environment variables: {}", missing.join(", ")))?;
    let aws = AwsClients::from_env().await;
    let secret = read_secret(&aws.ssm, config.signing_secret.name()).await?;
    let worker = build(&config, &env, &aws, secret.into_bytes(), now_ms)?;
    let worker = &worker;
    lambda_runtime::run(service_fn(move |event: LambdaEvent<SqsEvent>| async move {
        Ok::<SqsBatchResponse, Error>(worker.handle(event.payload).await)
    }))
    .await
}
