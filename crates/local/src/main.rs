//! ローカルで動かすための HTTP サーバー。Lambda のハンドラをそのまま呼ぶ。

use relay_local::serve;

#[tokio::main]
async fn main() {
    let addr = std::env::var("ADDR").unwrap_or_else(|_| "127.0.0.1:8080".into());
    let listener = tokio::net::TcpListener::bind(&addr).await.expect("bind");
    println!("listening on http://{addr}");
    let state = relay_local::state_from_env().await;
    serve(listener, std::sync::Arc::new(state)).await;
}
