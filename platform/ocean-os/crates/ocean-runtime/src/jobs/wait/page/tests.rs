use std::sync::{Arc, Mutex};

use serde_json::json;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};

use super::*;
use crate::jobs::wait::tests::parsed;

/// Gives these answers, the last one again and again, and keeps what it was asked.
async fn serve(answers: &[&str]) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let asked = Arc::<Mutex<Vec<String>>>::default();
    let mut answers: Vec<_> = answers.iter().map(|answer| answer.to_string()).collect();
    let requests = asked.clone();
    tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                assert!(socket.read_buf(&mut request).await.unwrap() > 0);
            }
            let request = String::from_utf8(request).unwrap().to_lowercase();
            requests.lock().unwrap().push(request);
            let answer = match answers.len() {
                1 => answers[0].clone(),
                _ => answers.remove(0),
            };
            let _ = socket.write_all(answer.as_bytes()).await;
        }
    });
    (address, asked)
}

fn answer(status: &str, headers: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {status}\r\nconnection: close\r\n{headers}content-length: {}\r\n\r\n{body}",
        body.len()
    )
}

fn page(address: &str, pattern: Option<&str>) -> Page {
    let args = json!({"what": "url", "target": address, "pattern": pattern});
    Page::new(&parsed(args).unwrap()).unwrap()
}

#[tokio::test]
async fn an_address_is_there_once_it_answers_well() {
    let (address, asked) = serve(&[
        &answer("503 Service Unavailable", "set-cookie: a=b\r\n", "not yet"),
        &answer("200 OK", "", "hello"),
    ])
    .await;
    let mut page = page(&address, None);
    assert_eq!(page.look().await, None);
    assert_eq!(page.last(), "The last answer was 503 Service Unavailable.");
    let seen = page.look().await.unwrap();
    assert_eq!(seen.how, "the address answers with 200 OK");
    assert_eq!((seen.is_gone, seen.more.as_str()), (false, ""));
    for request in asked.lock().unwrap().iter() {
        assert!(request.starts_with("get / "), "{request}");
        for secret in ["cookie:", "authorization:"] {
            assert!(!request.contains(secret), "{request}");
        }
    }
}

#[tokio::test]
async fn a_pattern_has_to_match_a_line_of_a_page_that_is_no_error() {
    let (address, _) = serve(&[
        &answer("404 Not Found", "", "no v2.1 here"),
        &answer("200 OK", "", "app\nv2.0\n"),
        &answer("200 OK", "", "app\r\nv2.1\r\n"),
    ])
    .await;
    let mut page = page(&address, Some(r"^v2\.1$"));
    for last in ["404 Not Found", "200 OK"] {
        assert_eq!(page.look().await, None);
        assert_eq!(page.last(), format!("The last answer was {last}."));
    }
    let seen = page.look().await.unwrap();
    assert_eq!(seen.how, "the page has such a line");
    assert_eq!(seen.more, "v2.1");
}

#[tokio::test]
async fn a_server_that_is_not_up_yet_is_waited_for() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("http://{}/", listener.local_addr().unwrap());
    drop(listener);
    let mut page = page(&address, None);
    assert_eq!(page.look().await, None);
    assert!(page.last().starts_with("The last try failed: fetch http"));
}

/// The limits are those of `web_fetch`: ten redirects and 2 MiB.
#[tokio::test]
async fn redirects_and_the_size_have_the_limits_of_web_fetch() {
    let (end, _) = serve(&[&answer("200 OK", "", "moved here")]).await;
    let (start, _) = serve(&[&answer("302 Found", &format!("location: {end}\r\n"), "")]).await;
    let mut moved = page(&start, Some("moved"));
    assert_eq!(moved.look().await.unwrap().more, "moved here");

    let (circle, asked) = serve(&[&answer("302 Found", "location: /again\r\n", "")]).await;
    let mut circle = page(&circle, None);
    assert_eq!(circle.look().await, None);
    assert!(circle.last().starts_with("The last try failed"));
    assert_eq!(asked.lock().unwrap().len(), 11);

    let long = format!("{}\nneedle", "x".repeat(2 * 1024 * 1024));
    let (address, _) = serve(&[&answer("200 OK", "", &long)]).await;
    assert_eq!(page(&address, Some("needle")).look().await, None);
}

#[test]
fn only_an_address_without_a_login_can_be_asked() {
    for target in [
        "https://example.com/health?x=1",
        "http://localhost:3000",
        "http://127.0.0.1:8080/",
    ] {
        let args = json!({"what": "url", "target": target, "pattern": ""});
        let wait = parsed(args).unwrap();
        assert_eq!(wait.target.as_deref(), Some(target));
        assert_eq!(
            (wait.path(), wait.job(), &wait.pattern),
            (None, None, &None)
        );
    }
    for target in [
        "",
        "localhost:3000",
        "example.com",
        "file:///etc/hosts",
        "https://ada@example.com",
        "https://:secret@example.com",
    ] {
        let error = parsed(json!({"what": "url", "target": target})).unwrap_err();
        assert!(error.contains("'target'"), "{target}: {error}");
    }
}
