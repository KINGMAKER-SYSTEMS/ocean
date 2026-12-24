//! Downloads and network answers in a real Chrome. Ignored by default. Run with:
//! `cargo test -p ocean-browser --features legacy-chromium --test files_and_responses -- --ignored`.

#![cfg(feature = "legacy-chromium")]

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use ocean_browser::{
    chat_folder, Body, BrowserError, BrowserHandle, CapturedRequest, CapturedRequests, Download,
    DownloadState, LaunchConfig, RequestState,
};

const HTML: &str = "Content-Type: text/html";
const FILE: &str = "Content-Type: text/csv\r\nContent-Disposition: attachment";
const PATIENCE: Duration = Duration::from_secs(20);

/// Answers each path with headers and parts, half a second apart. Without parts
/// the answer starts and never ends. `localhost` and `127.0.0.1` are two sites.
fn serve(answers: Vec<(&'static str, &'static str, Vec<String>)>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let answers = answers.clone();
            std::thread::spawn(move || answer(stream, port, &answers));
        }
    });
    format!("http://localhost:{port}")
}

fn answer(
    mut stream: TcpStream,
    port: u16,
    answers: &[(&str, &str, Vec<String>)],
) -> std::io::Result<()> {
    let mut request = Vec::new();
    while !request.ends_with(b"\r\n\r\n") {
        let mut byte = [0];
        stream.read_exact(&mut byte)?;
        request.push(byte[0]);
    }
    let request = String::from_utf8_lossy(&request);
    let path = request.split_whitespace().nth(1).unwrap_or_default();
    let path = path.split('?').next().unwrap_or_default();
    let Some((_, headers, parts)) = answers.iter().find(|(known, ..)| *known == path) else {
        return write!(stream, "HTTP/1.1 404 No\r\nContent-Length: 0\r\n\r\n");
    };
    let other = format!("http://127.0.0.1:{port}");
    let parts: Vec<_> = parts
        .iter()
        .map(|part| part.replace("OTHER", &other))
        .collect();
    let size = match parts.is_empty() {
        true => 1_000_000,
        false => parts.iter().map(String::len).sum(),
    };
    write!(
        stream,
        "HTTP/1.1 200 OK\r\n{headers}\r\nAccess-Control-Allow-Origin: *\r\n\
         Connection: close\r\nContent-Length: {size}\r\n\r\n"
    )?;
    if parts.is_empty() {
        write!(stream, "a start")?;
        std::thread::sleep(Duration::from_secs(60));
    }
    for (n, part) in parts.iter().enumerate() {
        if n > 0 {
            std::thread::sleep(Duration::from_millis(500));
        }
        stream.write_all(part.as_bytes())?;
    }
    Ok(())
}

struct Files(PathBuf);

impl Files {
    fn new(name: &str) -> Self {
        let name = format!("ocean-files-{name}-{}", std::process::id());
        let root = std::env::temp_dir().canonicalize().unwrap().join(name);
        let _ = std::fs::remove_dir_all(&root);
        Self(root)
    }

    async fn open(&self, chat: &str, url: &str) -> BrowserHandle {
        let config = LaunchConfig {
            profile_dir: Default::default(),
            profile_directory: None,
            extension_dir: None,
            chrome_executable: None,
            headless: true,
            port: 0,
        };
        let files = Some(chat_folder(&self.0, chat));
        let browser = BrowserHandle::launch_isolated(config, None, None, files)
            .await
            .expect("launch");
        browser.navigate(url).await.expect("navigate");
        browser
    }

    fn names(&self) -> Vec<String> {
        let entries = std::fs::read_dir(&self.0).unwrap();
        entries
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect()
    }
}

impl Drop for Files {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Click a link and wait until the browser has this many downloads.
async fn download(browser: &BrowserHandle, link: &str, count: usize) -> Download {
    browser.click_selector(link).await.unwrap();
    let started = Instant::now();
    loop {
        let list = browser.download_list(PATIENCE).await.unwrap();
        if list.downloads.len() == count {
            return list.downloads[count - 1].clone();
        }
        assert!(started.elapsed() < PATIENCE, "{list:?}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn a_download_is_there_by_path_for_its_own_chat_only() {
    let page =
        "<title>links</title><script>document.cookie = 'chat=' + location.hash.slice(1)</script>
        <a id=file href=/report.csv>file</a> <a id=endless href=/endless.csv>endless</a>";
    let site = serve(vec![
        ("/", HTML, vec![page.into()]),
        // Longer than one look: the list waits for it.
        (
            "/report.csv",
            FILE,
            vec!["a,b\n".into(), "1,2\n".into(), "3,4\n".into()],
        ),
        ("/endless.csv", FILE, vec![]),
    ]);
    let files = Files::new("downloads");
    let a = files.open("a", &format!("{site}/#a")).await;
    let b = files.open("b", &format!("{site}/#b")).await;

    let first = download(&a, "#file", 1).await;
    assert_eq!(first.state, DownloadState::Completed, "{first:?}");
    assert_eq!(
        (first.name.as_str(), first.received_bytes),
        ("report.csv", 12)
    );
    let folder = chat_folder(&files.0, "a");
    assert_eq!(first.path, Some(folder.join("report.csv")));
    let content = |path: &Path| std::fs::read_to_string(path).unwrap();
    assert_eq!(content(&folder.join("report.csv")), "a,b\n1,2\n3,4\n");
    let second = download(&a, "#file", 2).await;
    assert_eq!(second.path, Some(folder.join("report (1).csv")));

    // An agent may want them in its workspace.
    let workspace = files.0.join("workspace");
    let relative = a.set_download_dir(Some(Path::new("here"))).await;
    assert!(
        matches!(relative, Err(BrowserError::DownloadDir(_))),
        "{relative:?}"
    );
    let chosen = a.set_download_dir(Some(&workspace)).await.unwrap();
    assert_eq!(chosen.as_ref(), Some(&workspace));
    let third = download(&a, "#file", 3).await;
    assert_eq!(third.path, Some(workspace.join("report.csv")));
    std::fs::remove_file(workspace.join("report.csv")).unwrap();
    let list = a.download_list(PATIENCE).await.unwrap();
    assert_eq!(list.folder, Some(workspace));
    assert_eq!(list.downloads[2].path, None);
    assert!(list.downloads[2]
        .problem
        .as_ref()
        .unwrap()
        .contains("no longer"));

    // The other chat has neither the files nor the cookie.
    assert!(b
        .download_list(PATIENCE)
        .await
        .unwrap()
        .downloads
        .is_empty());
    assert_eq!(a.eval_js("document.cookie").await.unwrap(), "\"chat=a\"");
    assert_eq!(b.eval_js("document.cookie").await.unwrap(), "\"chat=b\"");

    // One that is still running goes with its browser; complete files stay.
    a.click_selector("#endless").await.unwrap();
    let started = Instant::now();
    while a
        .download_list(Duration::ZERO)
        .await
        .unwrap()
        .downloads
        .len()
        < 4
    {
        assert!(started.elapsed() < PATIENCE);
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let list = a.download_list(Duration::from_millis(100)).await.unwrap();
    assert_eq!(list.downloads[3].state, DownloadState::InProgress);
    let waiting = tokio::spawn({
        let a = a.clone();
        async move { a.download_list(PATIENCE).await }
    });
    tokio::time::sleep(Duration::from_millis(100)).await;
    a.close().await;
    let ended = waiting.await.unwrap();
    assert!(matches!(ended, Err(BrowserError::Closed)), "{ended:?}");
    b.close().await;
    let mut names = files.names();
    names.sort();
    assert_eq!(names, ["chat-a", "workspace"]);
    assert_eq!(std::fs::read_dir(folder).unwrap().count(), 2);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn a_chat_with_no_room_left_gets_no_more_files() {
    let page = "<a id=file href=/report.csv>file</a> <a id=endless href=/endless.csv>endless</a>";
    let site = serve(vec![
        ("/", HTML, vec![page.into()]),
        ("/report.csv", FILE, vec!["a,b\n".into()]),
        ("/endless.csv", FILE, vec![]),
    ]);
    let files = Files::new("room");
    let browser = files.open("a", &site).await;
    let folder = chat_folder(&files.0, "a");
    std::fs::create_dir_all(&folder).unwrap();
    let full = std::fs::File::create(folder.join("full")).unwrap();
    full.set_len(499_999_998).unwrap();
    for (n, link) in ["#file", "#endless"].into_iter().enumerate() {
        let refused = download(&browser, link, n + 1).await;
        assert_eq!(refused.state, DownloadState::Failed, "{refused:?}");
        assert!(refused.problem.unwrap().contains("500 MB"));
    }
    full.set_len(0).unwrap();
    let stored = download(&browser, "#file", 3).await;
    assert_eq!(stored.state, DownloadState::Completed, "{stored:?}");
    assert_eq!(std::fs::read_dir(folder).unwrap().count(), 2);
    browser.close().await;
}

/// A page with a request that never ends, and so has a frame of its own process,
/// one of another process, and one within that.
fn restless_site() -> String {
    let page = |name: &str, frames: &str| {
        let never = format!("<title>{name}</title><script>fetch('/endless?{name}')</script>");
        vec![never + frames]
    };
    let near = "<iframe id=near src=/near></iframe><iframe id=far src=OTHER/far></iframe>";
    serve(vec![
        ("/restless", HTML, page("top", near)),
        ("/near", HTML, page("near", "")),
        ("/far", HTML, page("far", "<iframe src=/deep></iframe>")),
        ("/deep", HTML, page("deep", "")),
        ("/next", HTML, vec!["<title>next</title>".into()]),
        ("/endless", HTML, vec![]),
    ])
}

const RESTLESS: [&str; 4] = ["top", "near", "far", "deep"];

/// Wait until the page that came next is there with its text.
async fn wait_for_next(browser: &BrowserHandle) {
    let started = Instant::now();
    loop {
        let captured = browser.captured_requests().await.unwrap();
        if find(&captured, "/next").body == Some(Body::Kept) {
            return;
        }
        assert!(started.elapsed() < PATIENCE, "{captured:#?}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Wait until these requests are listed and only `running` of them still load.
async fn wait_for_running(browser: &BrowserHandle, running: &[&str]) -> CapturedRequests {
    let started = Instant::now();
    loop {
        let captured = browser.captured_requests().await.unwrap();
        let state = |name: &&str| {
            let mut rows = captured.requests.iter();
            let row = rows.find(|row| row.url.ends_with(&format!("/endless?{name}")));
            row.map(|row| row.state == RequestState::Loading)
        };
        let expected = |name: &&str| Some(running.contains(name));
        if RESTLESS.iter().all(|name| state(name) == expected(name)) {
            return captured;
        }
        assert!(started.elapsed() < PATIENCE, "{running:?}: {captured:#?}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn what_a_page_leaves_behind_is_not_loading_for_ever() {
    let site = restless_site();
    let other = site.replace("localhost", "127.0.0.1");
    let files = Files::new("left");
    // A fresh browser each time: what is left keeps its connections, and Chrome
    // opens only six to one server.
    let fresh = |chat: String| {
        let (files, site) = (&files, &site);
        async move {
            let browser = files.open(&chat, &format!("{site}/next")).await;
            browser.start_netcap(200).await.unwrap();
            let page = format!("{site}/restless");
            browser.navigate(&page).await.unwrap();
            wait_for_running(&browser, &RESTLESS).await;
            browser
        }
    };
    // The same site stays in its process, the other one does not.
    for (n, next) in [&site, &other].into_iter().enumerate() {
        let browser = fresh(format!("page-{n}")).await;
        browser.navigate(&format!("{next}/next")).await.unwrap();
        let captured = wait_for_running(&browser, &[]).await;
        let left = find(&captured, "/endless?top");
        assert_eq!(left.error.as_deref(), Some("the page moved on"));
        let refused = browser.response_body(&left.request_id).await.unwrap_err();
        assert!(refused.to_string().contains("moved on"), "{refused}");
        wait_for_next(&browser).await;
        browser.close().await;
    }

    let near = ("near", ["top", "far", "deep"].as_slice());
    for (frame, running) in [near, ("far", &["top", "near"])] {
        let browser = fresh(format!("{frame}-removed")).await;
        let remove = format!("document.getElementById('{frame}').remove()");
        browser.eval_js(&remove).await.unwrap();
        wait_for_running(&browser, running).await;
        browser.close().await;
        // The frame's next page is one of either site.
        for (n, next) in [&site, &other].into_iter().enumerate() {
            let browser = fresh(format!("{frame}-{n}")).await;
            let show = format!("document.getElementById('{frame}').src = '{next}/next'");
            browser.eval_js(&show).await.unwrap();
            wait_for_running(&browser, running).await;
            wait_for_next(&browser).await;
            browser.close().await;
        }
    }
}

fn find<'a>(captured: &'a CapturedRequests, path: &str) -> &'a CapturedRequest {
    let mut matching = captured
        .requests
        .iter()
        .filter(|row| row.url.ends_with(path));
    let row = matching
        .next()
        .unwrap_or_else(|| panic!("{path}: {captured:?}"));
    assert!(
        matching.next().is_none(),
        "{path} is there twice: {captured:?}"
    );
    row
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn answers_of_every_tab_are_kept_when_the_page_has_moved_on() {
    const JSON: &str = "Content-Type: application/json\r\nSet-Cookie: key=hidden-value";
    let app = "<title>app</title><button onclick=\"window.open('/popup')\">popup</button><iframe src=OTHER/frame></iframe><script>
        document.cookie = 'mine=hidden-value';
        const image = fetch('/image').then(answer => answer.blob());
        const large = fetch('/large').then(answer => answer.text());
        const data = fetch('/data', { headers: { 'X-Key': 'hidden-value' } }).then(answer => answer.json());
        Promise.all([image, large, data]).then(() => setTimeout(() => location = '/next', 2000));
        </script>";
    let fetching = |path: &str| vec![format!("<script>fetch('{path}')</script>")];
    let site = serve(vec![
        ("/before", HTML, vec!["<title>before</title>".into()]),
        ("/app", HTML, vec![app.into()]),
        ("/next", HTML, vec!["<title>next</title>".into()]),
        ("/popup", HTML, fetching("/popup-data")),
        ("/frame", HTML, fetching("/frame-data")),
        (
            "/data",
            JSON,
            vec!["{\"name\":".into(), "\"caf\u{e9}\"}".into()],
        ),
        ("/popup-data", JSON, vec!["[1]".into()]),
        ("/frame-data", JSON, vec!["[2]".into()]),
        ("/image", "Content-Type: image/png", vec!["png".into()]),
        (
            "/large",
            "Content-Type: text/plain",
            vec!["x".repeat(1_000_001)],
        ),
        ("/endless", JSON, vec![]),
    ]);
    let files = Files::new("answers");
    let browser = files.open("a", &format!("{site}/before")).await;
    let early = browser.captured_requests().await;
    assert!(matches!(early, Err(BrowserError::NoCapture)), "{early:?}");

    browser.start_netcap(200).await.unwrap();
    let tab = browser.list_tabs().await.unwrap().active_tab.unwrap();
    let captured = browser.captured_requests().await.unwrap();
    assert_eq!(captured.started_after_load, std::slice::from_ref(&tab));
    assert!(captured.requests.is_empty() && captured.dropped == 0);

    browser.navigate(&format!("{site}/app")).await.unwrap();
    browser.click_selector("button").await.unwrap();
    let started = Instant::now();
    let captured = loop {
        let captured = browser.captured_requests().await.unwrap();
        let done = |path| {
            let mut rows = captured.requests.iter();
            rows.any(|row| row.url.ends_with(path) && row.state != RequestState::Loading)
        };
        if ["/next", "/popup-data", "/frame-data"]
            .into_iter()
            .all(done)
        {
            break captured;
        }
        assert!(started.elapsed() < PATIENCE, "{captured:?}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    assert_eq!(browser.eval_js("document.title").await.unwrap(), "\"next\"");
    assert!(captured.started_after_load.is_empty(), "{captured:?}");

    let data = find(&captured, "/data");
    assert_eq!(
        (&data.tab, data.method.as_str(), data.status, data.bytes),
        (&tab, "GET", Some(200), 16)
    );
    for (path, text) in [
        ("/data", "{\"name\":\"caf\u{e9}\"}"),
        ("/popup-data", "[1]"),
        ("/frame-data", "[2]"),
        ("/next", "<title>next</title>"),
    ] {
        let row = find(&captured, path);
        assert_eq!(row.body, Some(Body::Kept), "{row:?}");
        assert_eq!(browser.response_body(&row.request_id).await.unwrap(), text);
    }
    assert_eq!(find(&captured, "/frame-data").tab, tab);
    assert_ne!(find(&captured, "/popup-data").tab, tab);
    for (path, body) in [("/image", Body::NotText), ("/large", Body::TooLarge)] {
        let row = find(&captured, path);
        assert!(row.body == Some(body) && row.bytes > 0, "{row:?}");
        let refused = browser.response_body(&row.request_id).await;
        assert!(
            matches!(refused, Err(BrowserError::NoBody(_))),
            "{refused:?}"
        );
    }
    let shown = serde_json::to_string(&captured).unwrap();
    assert!(!shown.contains("hidden-value"), "{shown}");

    // A tab that is closed while something loads, and one that opens later.
    let later = browser.open_tab(&format!("{site}/next")).await.unwrap();
    browser.eval_js("void fetch('/endless')").await.unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    browser.close_tab(&later).await.unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    let captured = browser.captured_requests().await.unwrap();
    let endless = find(&captured, "/endless");
    assert_eq!(
        (&endless.tab, endless.state),
        (&later, RequestState::Failed)
    );

    let old = find(&captured, "/data").request_id.clone();
    browser.start_netcap(200).await.unwrap();
    let gone = browser.response_body(&old).await;
    assert!(matches!(gone, Err(BrowserError::NoBody(_))), "{gone:?}");
    browser.close().await;
    let closed = browser.start_netcap(200).await;
    assert!(matches!(closed, Err(BrowserError::Closed)), "{closed:?}");
}
