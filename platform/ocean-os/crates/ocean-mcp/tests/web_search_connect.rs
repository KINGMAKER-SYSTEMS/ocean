use std::{
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};

use axum::{
    http::StatusCode,
    response::{IntoResponse, Redirect, Response},
    Router,
};
use ocean_mcp::{McpProvider, McpServerConfig, McpTransportKind};
use ocean_runtime::capability::{CapabilityProvider, SessionContext};
use tokio::net::TcpListener;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

fn http_config(url: String, enabled: bool) -> McpServerConfig {
    McpServerConfig {
        name: "search-fixture".into(),
        transport: McpTransportKind::Http,
        command: Some(url),
        args: vec![],
        env: vec![],
        timeout_secs: None,
        enabled,
    }
}

async fn serve(
    response: impl Fn() -> Response + Clone + Send + Sync + 'static,
) -> (String, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", listener.local_addr().unwrap());
    let requests = Arc::new(AtomicUsize::new(0));
    let app = Router::new().fallback({
        let requests = requests.clone();
        move || async move {
            requests.fetch_add(1, Ordering::Relaxed);
            response()
        }
    });
    // Each test's Tokio runtime shuts down its fixture servers on exit.
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (url, requests)
}

#[tokio::test]
async fn disabled_server_returns_no_tools_without_sending_a_request() {
    let (url, requests) = serve(|| StatusCode::BAD_REQUEST.into_response()).await;
    let cfg = http_config(url, false);

    let provider = McpProvider::connect_for_web_search(&cfg, |_| None, CONNECT_TIMEOUT)
        .await
        .expect("a disabled server should return an empty provider");

    assert!(provider.tools(&SessionContext::default()).await.is_empty());
    assert_eq!(
        requests.load(Ordering::Relaxed),
        0,
        "disabled endpoint was contacted"
    );
}

#[tokio::test]
async fn cross_origin_redirect_returns_no_tools_without_contacting_target() {
    let (target_url, target_requests) = serve(|| StatusCode::BAD_REQUEST.into_response()).await;
    let (url, source_requests) =
        serve(move || Redirect::temporary(&target_url).into_response()).await;
    let cfg = http_config(url, true);

    let provider = McpProvider::connect_for_web_search(&cfg, |_| None, CONNECT_TIMEOUT)
        .await
        .expect("a refused redirect should return an empty provider");

    assert!(provider.tools(&SessionContext::default()).await.is_empty());
    assert_eq!(
        source_requests.load(Ordering::Relaxed),
        1,
        "the configured endpoint must serve the redirect"
    );
    assert_eq!(
        target_requests.load(Ordering::Relaxed),
        0,
        "the cross-origin redirect must not be followed"
    );
}
