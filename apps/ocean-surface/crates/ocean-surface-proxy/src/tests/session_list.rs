//! An open sessions panel reads the whole list every two seconds. The browser
//! gets a page of it again only when the page changed.
use super::*;

pub(super) type Page = Arc<Mutex<(StatusCode, &'static str)>>;

/// A daemon that answers every request with the current `page`.
pub(super) async fn daemon(page: Page) -> String {
    let answer = move || {
        let (status, body) = *page.lock().unwrap();
        async move { (status, body) }
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, Router::new().fallback(answer)).await });
    format!("http://{address}")
}

#[tokio::test]
async fn a_page_the_browser_holds_is_not_sent_again() {
    let page: Page = Arc::new(Mutex::new((StatusCode::OK, r#"{"sessions":["a"]}"#)));
    let mut state = auth_test_state();
    let inner = Arc::get_mut(&mut state).unwrap();
    inner.daemon_url = daemon(page.clone()).await;
    inner.basic_auth = None;
    let dist = tempfile::tempdir().unwrap();
    let app = build_app(state, dist.path());
    let read = |held: String| {
        let request = Request::builder()
            .uri("/v1/agent/sessions?limit=1000")
            .header(header::IF_NONE_MATCH, held)
            .body(Body::empty())
            .unwrap();
        let answer = app.clone().oneshot(request);
        async {
            let (head, body) = answer.await.unwrap().into_parts();
            let tag = head.headers.get(header::ETAG);
            let tag = tag.map(|tag| tag.to_str().unwrap().to_owned());
            let body = to_bytes(body, 1024).await.unwrap();
            (head.status, tag, String::from_utf8(body.into()).unwrap())
        }
    };

    let (status, tag, body) = read("\"another page\"".into()).await;
    assert_eq!(
        (status, body.as_str()),
        (StatusCode::OK, r#"{"sessions":["a"]}"#)
    );
    let tag = tag.expect("a page carries its tag");

    // As sent, in a list, and as a CDN rewrites it.
    for held in [tag.clone(), format!("\"x\", {tag}"), format!("W/{tag}")] {
        let answer = read(held).await;
        assert_eq!(
            answer,
            (StatusCode::NOT_MODIFIED, Some(tag.clone()), String::new())
        );
    }

    page.lock().unwrap().1 = r#"{"sessions":["a","b"]}"#;
    let (status, changed, body) = read(tag.clone()).await;
    assert_eq!(
        (status, body.as_str()),
        (StatusCode::OK, r#"{"sessions":["a","b"]}"#)
    );
    assert_ne!(changed, Some(tag.clone()));

    *page.lock().unwrap() = (StatusCode::INTERNAL_SERVER_ERROR, "{}");
    let failed = read(tag).await;
    assert_eq!(
        failed,
        (StatusCode::INTERNAL_SERVER_ERROR, None, "{}".into())
    );
}
