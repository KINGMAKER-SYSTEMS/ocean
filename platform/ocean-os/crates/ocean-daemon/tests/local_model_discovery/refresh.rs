use super::*;
use axum::{routing::get, Json, Router};
use serde_json::json;
use std::sync::atomic::{AtomicBool, Ordering};

#[tokio::test]
async fn refresh_now_replaces_a_fresh_listing() {
    let changed = Arc::new(AtomicBool::new(false));
    let app = Router::new().route(
        "/v1/models",
        get({
            let changed = changed.clone();
            move || async move {
                let id = if changed.load(Ordering::Relaxed) {
                    "replacement"
                } else {
                    "original"
                };
                Json(json!({"data": [{"id": id}]}))
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let sources = [LocalModelSource {
        provider: ProviderId::LlamaCpp,
        base_url: format!("http://{}/v1", listener.local_addr().unwrap()),
        bearer: None,
    }];
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let ttl = Duration::from_secs(3600);
    let mut cache = LocalModelDiscovery::new(ttl, ttl, ttl);
    cache.client = reqwest::Client::builder().no_proxy().build().unwrap();

    assert_eq!(cache.discovered(&sources).await[0].models, ["original"]);
    changed.store(true, Ordering::Relaxed);
    assert_eq!(cache.discovered(&sources).await[0].models, ["original"]);

    cache.refresh_now(&sources[0]).await;

    assert_eq!(cache.discovered(&sources).await[0].models, ["replacement"]);
    server.abort();
}
