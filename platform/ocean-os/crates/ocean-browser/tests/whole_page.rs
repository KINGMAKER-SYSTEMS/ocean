//! Whole pages, their frames and shadow roots, read and clicked in a real Chrome.
//! Ignored by default. Run with:
//! `cargo test -p ocean-browser --features legacy-chromium --test whole_page -- --ignored`.
//!
//! One small server is two sites here, `localhost` and `127.0.0.1`, so Chrome puts
//! the frames of one in the other into a process of their own.

#![cfg(feature = "legacy-chromium")]

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::time::{Duration, Instant};

use ocean_browser::{
    read_budget, BrowserError, BrowserHandle, LaunchConfig, PageRead, ReadRequest,
};

/// A server for these pages, given by path. `OTHER` in a page stands for the
/// address of the other site and `HERE` for that of this one.
fn serve(pages: &[(&str, String)]) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let here = format!("http://localhost:{port}");
    let pages: Vec<_> = pages
        .iter()
        .map(|(path, html)| {
            let html = html.replace("OTHER", &format!("http://127.0.0.1:{port}"));
            (path.to_string(), html.replace("HERE", &here))
        })
        .collect();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let _ = answer(stream, &pages);
        }
    });
    here
}

fn answer(mut stream: TcpStream, pages: &[(String, String)]) -> std::io::Result<()> {
    // A connection that Chrome opens in advance must not hold up the others.
    stream.set_read_timeout(Some(Duration::from_millis(200)))?;
    let mut request = Vec::new();
    while !request.ends_with(b"\r\n\r\n") {
        let mut byte = [0];
        stream.read_exact(&mut byte)?;
        request.push(byte[0]);
    }
    let request = String::from_utf8_lossy(&request);
    let path = request.split_whitespace().nth(1).unwrap_or_default();
    let html = pages.iter().find(|(page, _)| page == path);
    let html = html.map_or("", |(_, html)| html);
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\n\
         Connection: close\r\nContent-Length: {}\r\n\r\n{html}",
        html.len()
    )
}

/// A fresh headless Chrome on a private profile, with `url` open.
async fn open(url: &str) -> BrowserHandle {
    let config = LaunchConfig {
        profile_dir: Default::default(),
        profile_directory: None,
        extension_dir: None,
        chrome_executable: None,
        headless: true,
        port: 0,
    };
    let browser = BrowserHandle::launch_isolated(config, None, None, None)
        .await
        .expect("launch");
    browser.navigate(url).await.expect("navigate");
    browser
}

async fn read(browser: &BrowserHandle, request: ReadRequest<'_>) -> PageRead {
    let budget = read_budget(None);
    browser.read_page(&budget, request).await.unwrap()
}

/// The ref of the one element with this text.
fn ref_of(page: &PageRead, text: &str) -> String {
    let mut matching = page.elements.iter().filter(|element| element.text == text);
    let element = matching
        .next()
        .unwrap_or_else(|| panic!("{text}: {page:?}"));
    assert!(matching.next().is_none(), "{text} is there twice");
    element.r#ref.clone()
}

async fn wait_for_title(browser: &BrowserHandle, title: &str) {
    let mut seen = String::new();
    for _ in 0..100 {
        seen = browser.eval_js("document.title").await.unwrap();
        if seen == format!("\"{title}\"") {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("the title is {seen}, not {title}");
}

#[tokio::test]
#[ignore]
async fn text_and_clicks_reach_every_frame_and_shadow_root() {
    let top = r#"<title>top</title><body style="margin:0"><p>Top text</p>
        <my-box>Light words</my-box>
        <p style="display:none">Not to be seen</p>
        <div style="height:1500px"></div>
        <iframe src="HERE/same" style="border:7px solid;margin-left:40px;width:300px;height:200px"></iframe>
        <iframe src="OTHER/other" style="border:5px solid;margin:30px;width:400px;height:300px"></iframe>
        <iframe src="HERE/hidden" style="display:none"></iframe>
        <iframe src="OTHER/hidden" width="1" height="1"></iframe>
        <iframe sandbox srcdoc="Boxed text"></iframe>
        <script>
          onmessage = (event) => document.title = event.data;
          const box = document.querySelector('my-box').attachShadow({ mode: 'open' });
          box.innerHTML = `<style>p { color: red }</style><p>Shadow text</p>
            <button onclick="document.title = 'shadow'"><slot></slot></button><input placeholder="Inner field">`;
        </script>"#;
    let same = r#"<p>Same text</p><div style="height:900px"></div>
        <button onclick="parent.document.title = 'same'">Same button</button>"#;
    let other = r#"<p>Other text</p><input placeholder="Card number">
        <button onclick="parent.postMessage('other', '*')">Other button</button>
        <div style="height:900px"></div>
        <iframe src="HERE/back" style="border:3px solid;margin-left:20px"></iframe>"#;
    let back =
        r#"<p>Back text</p><button onclick="top.document.title = 'back'">Back button</button>"#;
    let site = serve(&[
        ("/", top.into()),
        ("/same", same.into()),
        ("/other", other.into()),
        ("/back", back.into()),
        ("/hidden", "Hidden words".into()),
    ]);
    let browser = open(&site).await;
    let page = read(&browser, ReadRequest::default()).await;

    // The other site's frame really is in a process of its own.
    let list = browser.websocket_address().replacen("ws://", "http://", 1);
    let list = reqwest::get(format!(
        "{}/json/list",
        list.split("/devtools").next().unwrap()
    ));
    let list = list.await.unwrap().text().await.unwrap();
    assert!(list.contains(r#""type": "iframe""#), "{list}");

    assert!(
        page.text
            .starts_with("Top text\n\nShadow text\nLight words\n"),
        "{:?}",
        page.text
    );
    for text in ["Same text", "Other text", "Back text", "Boxed text"] {
        assert_eq!(page.text.matches(text).count(), 1, "{}", page.text);
    }
    for absent in ["Not to be seen", "Hidden words", "color"] {
        assert!(!page.text.contains(absent), "{}", page.text);
    }
    assert!(page
        .text
        .contains(&format!("[frame 1: {site}/same]\nSame text")));
    let frames = page.frames.unwrap();
    assert_eq!((frames.total, frames.hidden, frames.not_read), (6, 2, 0));
    let on_screen = page.elements.iter().filter(|element| element.on_screen);
    let on_screen: Vec<_> = on_screen.map(|element| element.text.as_str()).collect();
    assert_eq!(on_screen, ["Light words", "Inner field"]);

    for (button, title) in [
        ("Back button", "back"),
        ("Light words", "shadow"),
        ("Same button", "same"),
        ("Other button", "other"),
    ] {
        browser
            .click_selector(&ref_of(&page, button))
            .await
            .unwrap();
        wait_for_title(&browser, title).await;
    }

    browser
        .click_selector(&ref_of(&page, "Card number"))
        .await
        .unwrap();
    browser.type_text("4242").await.unwrap();
    let again = read(&browser, ReadRequest::default()).await;
    let field = again.elements.iter().find(|element| element.text == "4242");
    assert!(field.unwrap().on_screen, "{again:?}");
    let old = browser.click_selector(&ref_of(&page, "Other button")).await;
    assert!(matches!(old, Err(BrowserError::StaleRef)), "{old:?}");
    // The frame shows another page now.
    browser
        .eval_js("document.querySelector('iframe').src = '/back'")
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    let gone = browser.click_selector(&ref_of(&again, "Same button")).await;
    assert!(matches!(gone, Err(BrowserError::StaleRef)), "{gone:?}");
    browser.close().await;
}

#[tokio::test]
#[ignore]
async fn a_long_page_is_read_to_its_end_and_searched() {
    let lines: String = (0..2_500)
        .map(|n| format!("<p>line number {n:05}</p>"))
        .collect();
    let html =
        format!("<title>long</title>{lines}<button onclick=\"document.title='end'\">End</button>");
    let site = serve(&[("/", html), ("/next", "Another page".into())]);
    let browser = open(&site).await;
    let shown = browser.eval_js("document.body.innerText.trim()").await;
    let shown: String = serde_json::from_str(&shown.unwrap()).unwrap();

    let first = read(&browser, ReadRequest::default()).await;
    let whole = first.truncated.as_ref().unwrap().text_chars;
    assert!(whole > 40_000 && whole == shown.chars().count());
    let (mut text, mut next) = (first.text.clone(), first.next.clone());
    while let Some(from) = next {
        let request = ReadRequest {
            from: Some(&from),
            find: None,
        };
        let part = read(&browser, request).await;
        assert!(part.text.chars().count() <= 6_000);
        assert_eq!(part.note, None);
        text += &part.text;
        next = part.next;
    }
    assert_eq!(text, shown);

    let find = ReadRequest {
        from: None,
        find: Some("NUMBER 01234"),
    };
    let found = read(&browser, find).await;
    assert_eq!(found.matches, Some(1));
    assert!(found.text.contains("01233") && found.text.contains("01235"));
    assert!(found.text.len() < 400 && found.next.is_none());

    // The page changes: the old reading goes on, says so, and keeps its refs.
    let first = read(&browser, ReadRequest::default()).await;
    let from = first.next.as_deref();
    browser
        .eval_js("document.querySelectorAll('p')[400].textContent = 'something new'")
        .await
        .unwrap();
    let part = read(&browser, ReadRequest { from, find: None }).await;
    assert!(part.note.unwrap().contains("changed"));
    assert!(part.text.contains("line number 00400") && !part.text.contains("something new"));
    browser
        .click_selector(&ref_of(&first, "End"))
        .await
        .unwrap();
    wait_for_title(&browser, "end").await;

    browser.navigate(&format!("{site}/next")).await.unwrap();
    read(&browser, ReadRequest::default()).await;
    let budget = read_budget(None);
    let over = browser
        .read_page(&budget, ReadRequest { from, find: None })
        .await;
    assert!(matches!(over, Err(BrowserError::ReadingOver)), "{over:?}");
    browser.close().await;
    let closed = browser
        .read_page(&budget, ReadRequest { from, find: None })
        .await;
    assert!(matches!(closed, Err(BrowserError::Closed)), "{closed:?}");
}

#[tokio::test]
#[ignore]
async fn frames_that_were_not_read_are_named() {
    let many: String = (1..=210)
        .map(|n| format!("<iframe srcdoc=\"words of {n}.\"></iframe>"))
        .collect();
    let smileys = "\u{1F600}".repeat(400);
    // Its scripts never stop once it is loaded.
    let stuck = "<script>onload = () => setTimeout(() => { for (;;); }, 100)</script>";
    let site = serve(&[
        ("/many", format!("<button>x{smileys}</button>{many}")),
        (
            "/stuck",
            "Around it <button onclick=\"document.title='clicked'\">Go</button>\
             <iframe src=\"OTHER/loop\"></iframe><iframe src=\"HERE/fine\"></iframe>"
                .into(),
        ),
        ("/loop", stuck.into()),
        ("/fine", "Still read".into()),
    ]);
    let browser = open(&format!("{site}/many")).await;
    let page = read(&browser, ReadRequest::default()).await;
    assert_eq!(page.frames.unwrap().total, 210);
    let words: String = page.elements[0].text.chars().take(2).collect();
    assert_eq!(words, "x\u{1F600}");
    let find = |words| ReadRequest {
        from: None,
        find: Some(words),
    };
    for (words, matches) in [
        ("words of 200.", 1),
        ("words of 201.", 0),
        ("only the first 200 of 210 frames were read", 1),
    ] {
        let page = read(&browser, find(words)).await;
        assert_eq!(page.matches, Some(matches), "{words}");
    }

    browser.navigate(&format!("{site}/stuck")).await.unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    let started = Instant::now();
    let page = read(&browser, ReadRequest::default()).await;
    assert!(started.elapsed() < Duration::from_secs(8));
    assert!(page.text.starts_with("Around it"), "{}", page.text);
    assert!(page.text.contains("Still read"), "{}", page.text);
    assert!(
        page.text
            .contains("/loop: not read: it did not answer in time]"),
        "{}",
        page.text
    );
    let frames = page.frames.unwrap();
    assert_eq!((frames.total, frames.hidden, frames.not_read), (2, 0, 1));
    browser.click_selector(&ref_of(&page, "Go")).await.unwrap();
    wait_for_title(&browser, "clicked").await;
    browser.close().await;
}
