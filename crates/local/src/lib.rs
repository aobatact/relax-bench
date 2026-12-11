//! hyper のリクエストを Lambda のリクエストに変換して、`relay_api::handle` に渡す。

use std::convert::Infallible;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use relay_api::{AppState, handle};
use http_body_util::{BodyExt, Full};
use hyper::body::{Bytes, Incoming};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use lambda_http::Body;
use tokio::net::TcpListener;

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock after epoch")
        .as_millis() as u64
}

pub async fn state_from_env() -> AppState {
    let aws = relay_aws::AwsClients::from_env().await;
    let var = |n: &str, d: &str| std::env::var(n).unwrap_or_else(|_| d.to_string());
    AppState::new(
        relay_store::NoticeStore::new(aws.dynamodb.clone(), var("TABLE_NAME", "notices")),
        relay_aws::ForwardQueue::new(aws.sqs.clone(), var("QUEUE_URL", "http://localhost:9324/q.fifo")),
        var("SECRET", "local-secret").into_bytes(),
        now_ms,
    )
}

/// hyper のリクエストを Lambda のリクエストに変換する。
pub async fn to_lambda(req: hyper::Request<Incoming>) -> Result<lambda_http::Request, hyper::Error> {
    let (parts, body) = req.into_parts();
    let bytes = body.collect().await?.to_bytes();
    let body = if bytes.is_empty() {
        Body::Empty
    } else {
        match String::from_utf8(bytes.to_vec()) {
            Ok(s) => Body::Text(s),
            Err(e) => Body::Binary(e.into_bytes()),
        }
    };
    Ok(lambda_http::Request::from_parts(parts, body))
}

/// Lambda のレスポンスを hyper のレスポンスに変換する。
pub fn from_lambda(resp: lambda_http::Response<Body>) -> hyper::Response<Full<Bytes>> {
    let (parts, body) = resp.into_parts();
    let bytes = match body {
        Body::Empty => Bytes::new(),
        Body::Text(s) => Bytes::from(s),
        Body::Binary(b) => Bytes::from(b),
        _ => Bytes::new(),
    };
    hyper::Response::from_parts(parts, Full::new(bytes))
}

pub async fn serve(listener: TcpListener, state: Arc<AppState>) {
    loop {
        let Ok((stream, _)) = listener.accept().await else {
            continue;
        };
        let state = state.clone();
        tokio::spawn(async move {
            let svc = service_fn(move |req| {
                let state = state.clone();
                async move {
                    let resp = match to_lambda(req).await {
                        Ok(req) => from_lambda(handle(&state, req).await),
                        Err(e) => hyper::Response::builder()
                            .status(400)
                            .body(Full::new(Bytes::from(e.to_string())))
                            .expect("valid response"),
                    };
                    Ok::<_, Infallible>(resp)
                }
            });
            if let Err(e) = http1::Builder::new()
                .serve_connection(TokioIo::new(stream), svc)
                .await
            {
                tracing::debug!(error = %e, "connection closed");
            }
        });
    }
}
