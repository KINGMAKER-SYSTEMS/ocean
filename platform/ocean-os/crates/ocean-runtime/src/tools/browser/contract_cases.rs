//! One table of tool calls that every kind of browser answers alike: the shared,
//! the private and the leased one. Needs a real Chrome and a display. Run with
//! `xvfb-run -a cargo test -p ocean-runtime --features legacy-chromium --lib contract_cases -- --ignored`.

use std::io::{BufRead, BufReader, Write};
use std::path::Path;

use serde_json::{json, Value};

use super::remote::mock::{lease_json, MockPool};
use super::*;

/// A tool, its arguments and what its answer says. `FIRST` and `SECOND` stand for
/// the ids of two tabs, of which the second is the active one, `SITE` for the
/// address of the test's pages.
type Case = (&'static str, Value, Result<&'static str, &'static str>);

fn cases() -> Vec<Case> {
    let first = |mut args: Value| {
        args["tab"] = "FIRST".into();
        args
    };
    vec![
        // Every page tool acts on the tab it names, also in the background.
        (
            "browser_navigate",
            first(json!({ "url": "SITE/form" })),
            Ok("title: form"),
        ),
        ("browser_read_page", first(json!({})), Ok("Form words")),
        (
            "browser_click",
            first(json!({ "ref": "#field" })),
            Ok("focused: input#field"),
        ),
        (
            "browser_type",
            first(json!({ "text": "hello" })),
            Ok("value=\"hello\""),
        ),
        (
            "browser_key",
            first(json!({ "key": "Enter" })),
            Ok("title: \"hello\""),
        ),
        (
            "browser_scroll",
            first(json!({ "dy": 200 })),
            Ok("scrolled"),
        ),
        (
            "browser_eval_js",
            first(json!({ "source": "document.title + scrollY" })),
            Ok("\"hello200\""),
        ),
        ("browser_screenshot", first(json!({})), Ok("screenshot: ")),
        ("browser_console", first(json!({})), Ok("[]")),
        ("browser_network", first(json!({})), Ok("[")),
        // Without one it is the active tab, which stayed what it was.
        (
            "browser_eval_js",
            json!({ "source": "document.title", "tab": "" }),
            Ok("\"second\""),
        ),
        ("browser_read_page", json!({}), Ok("Second words")),
        (
            "browser_navigate",
            json!({ "url": "SITE/form", "tab": "none" }),
            Err("no tab none"),
        ),
        // Requests of all tabs.
        (
            "browser_captured_requests",
            json!({}),
            Err("browser_capture_network"),
        ),
        ("browser_capture_network", json!({}), Ok("every tab")),
        ("browser_captured_requests", json!({}), Ok("\"dropped\":0")),
        (
            "browser_navigate",
            first(json!({ "url": "SITE/form?again" })),
            Ok("title: form"),
        ),
        (
            "browser_captured_requests",
            json!({}),
            Ok("\"started_after_load\":[\"SECOND\"]"),
        ),
        // Files.
        (
            "browser_click",
            first(json!({ "ref": "#file" })),
            Ok("clicked #file"),
        ),
        ("browser_downloads", json!({}), Ok("\"completed\"")),
    ]
}

fn serve() -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let site = format!("http://{}", listener.local_addr().unwrap());
    let form = "<title>form</title><p>Form words</p><a id=file href=/file.csv>file</a>
        <input id=field onkeydown=\"if (event.key == 'Enter') document.title = this.value\">
        <div style=height:5000px>";
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            std::thread::spawn(move || {
                let mut head = String::new();
                let mut lines = BufReader::new(stream.try_clone().unwrap());
                while !head.ends_with("\r\n\r\n") {
                    if lines.read_line(&mut head).unwrap_or(0) == 0 {
                        return;
                    }
                }
                let path = head.split_whitespace().nth(1).unwrap_or_default();
                let (headers, body) = match path.split('?').next().unwrap_or_default() {
                    "/form" => ("text/html", form),
                    "/file.csv" => ("text/csv\r\nContent-Disposition: attachment", "a,b\n"),
                    "/second" => ("text/html", "<title>second</title><p>Second words</p>"),
                    _ => ("text/html", "<title>first</title>"),
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: {headers}\r\nConnection: close\r\n\
                     Content-Length: {}\r\n\r\n{body}",
                    body.len()
                );
            });
        }
    });
    site
}

/// In the browser that a person uses too, their tabs are not read without a
/// permission: only by way of a tool that asks for it.
async fn a_person_s_tab_is_left_alone(provider: &BrowserProvider, profile: &Path, site: &str) {
    let tools = provider.tools(&SessionContext::default()).await;
    let port = std::fs::read_to_string(profile.join("DevToolsActivePort")).unwrap();
    let port = port.lines().next().unwrap();
    let new = format!("http://127.0.0.1:{port}/json/new?{site}/form");
    let opened = reqwest::Client::new().put(new).send().await.unwrap();
    let opened: Value = opened.json().await.unwrap();
    let theirs = json!({ "tab": opened["id"] });
    let id = opened["id"].as_str().unwrap();
    let by = Instant::now() + Duration::from_secs(10);
    // Chrome reports the new tab a moment later.
    while !call(&tools, "browser_list_tabs", json!({}))
        .await
        .unwrap()
        .contains(id)
    {
        assert!(Instant::now() < by, "{opened}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    for tool in ["read_page", "screenshot", "console", "network", "scroll"] {
        let refused = call(&tools, &format!("browser_{tool}"), theirs.clone()).await;
        let refused = refused.expect_err(tool);
        assert!(refused.contains("browser_switch_tab"), "{tool}: {refused}");
    }
    let asks = |name: &str| {
        let tool = tools.iter().find(|tool| tool.name() == name);
        tool.unwrap().requires_permission()
    };
    for tool in ["switch_tab", "capture_network", "downloads"] {
        assert!(asks(&format!("browser_{tool}")), "{tool}");
    }
    let switch = json!({ "tab_id": opened["id"] });
    call(&tools, "browser_switch_tab", switch).await.unwrap();
    let read = call(&tools, "browser_read_page", theirs).await.unwrap();
    assert!(read.contains("Form words"), "{read}");
}

/// A profile whose Chrome puts downloads into `downloads`.
fn profile(dir: &Path, downloads: &Path) {
    let preferences = json!({ "download": { "default_directory": downloads } });
    std::fs::create_dir_all(dir.join("Default")).unwrap();
    std::fs::write(dir.join("Default/Preferences"), preferences.to_string()).unwrap();
}

async fn call(tools: &[SharedTool], name: &str, args: Value) -> Result<String, String> {
    let tool = tools.iter().find(|tool| tool.name() == name).expect(name);
    let answer = tool.execute("call", args).await?;
    let text = answer.content.iter().filter_map(|part| part.as_text());
    Ok(text.collect::<Vec<_>>().join("\n"))
}

/// Run the table, and return the download that it ends with and one API answer.
async fn run(kind: &str, provider: &BrowserProvider, site: &str) -> Value {
    let ctx = SessionContext {
        session_id: Some("chat".into()),
        ..SessionContext::default()
    };
    let tools = provider.tools(&ctx).await;
    let url = |path: &str| json!({ "url": format!("{site}/{path}") });
    call(&tools, "browser_navigate", url("first"))
        .await
        .unwrap();
    call(&tools, "browser_open_tab", url("second"))
        .await
        .unwrap();
    let tabs = call(&tools, "browser_list_tabs", json!({})).await.unwrap();
    let tabs: Value = serde_json::from_str(&tabs).unwrap();
    let tab = |path: &str| {
        let mut tabs = tabs["tabs"].as_array().unwrap().iter();
        let tab = tabs.find(|tab| tab["url"] == format!("{site}/{path}"));
        tab.unwrap()["id"].as_str().unwrap().to_string()
    };
    let (first, second) = (tab("first"), tab("second"));
    let filled = |text: &str| {
        text.replace("FIRST", &first)
            .replace("SECOND", &second)
            .replace("SITE", site)
    };

    let mut last = String::new();
    for (tool, args, expected) in cases() {
        let args = serde_json::from_str(&filled(&args.to_string())).unwrap();
        let shown = format!("{kind}: {tool} {args}");
        let answer = tokio::time::timeout(Duration::from_secs(40), call(&tools, tool, args)).await;
        let answer = answer.unwrap_or_else(|_| panic!("{shown} hangs"));
        let (says, text) = match (expected, &answer) {
            (Ok(says), Ok(text)) | (Err(says), Err(text)) => (says, text),
            _ => panic!("{shown}: {answer:?}"),
        };
        assert!(text.contains(&filled(says)), "{shown}: {text}");
        last.clone_from(text);
    }

    // A ref says which tab it is from.
    let args = json!({ "tab": first });
    let read = call(&tools, "browser_read_page", args).await.unwrap();
    let read: Value = serde_json::from_str(&read).unwrap();
    let element = json!({ "ref": read["elements"][0]["ref"] });
    let other_tab = call(&tools, "browser_click", element).await.unwrap_err();
    assert!(other_tab.contains(&first), "{kind}: {other_tab}");

    let captured = call(&tools, "browser_captured_requests", json!({}));
    let captured: Value = serde_json::from_str(&captured.await.unwrap()).unwrap();
    let mut requests = captured["requests"].as_array().unwrap().iter();
    let page = requests.find(|request| request["url"] == format!("{site}/form?again"));
    let page = page.unwrap_or_else(|| panic!("{kind}: {captured}"));
    assert_eq!(page["tab"], first.as_str());
    let id = json!({ "request_id": page["request_id"] });
    let body = call(&tools, "browser_response_body", id).await.unwrap();
    assert!(body.contains("Form words"), "{kind}: {body}");

    let mut list: Value = serde_json::from_str(&last).unwrap();
    list["downloads"][0].take()
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "launches real, visible Chromes"]
async fn every_browser_answers_alike() {
    let site = serve();
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let content = |file: &Value| std::fs::read_to_string(file["path"].as_str().unwrap()).unwrap();

    let private = BrowserProvider::with_config(BrowserProviderConfig {
        files_root: Some(root.join("files")),
        ..BrowserProviderConfig::default()
    });
    let file = run("private", &private, &site).await;
    let path = root.join("files/chat-chat/file.csv");
    assert_eq!(file["path"], path.to_str().unwrap());
    assert_eq!(content(&file), "a,b\n");
    private.shutdown_all().await;

    // A person uses the shared browser too, so files stay where it puts them.
    profile(&root.join("shared"), &root.join("downloads"));
    let shared = BrowserProvider::with_config(BrowserProviderConfig {
        files_root: Some(root.join("files")),
        shared_profile: Some(root.join("shared")),
        ..BrowserProviderConfig::default()
    });
    let file = run("shared", &shared, &site).await;
    let path = root.join("downloads/file.csv");
    assert_eq!(file["path"], path.to_str().unwrap());
    assert_eq!(content(&file), "a,b\n");
    a_person_s_tab_is_left_alone(&shared, &root.join("shared"), &site).await;
    drop(shared);

    profile(&root.join("seed"), &root.join("leased"));
    let config = LaunchConfig {
        profile_dir: PathBuf::new(),
        profile_directory: None,
        extension_dir: None,
        chrome_executable: None,
        headless: false,
        port: 0,
    };
    let computer = BrowserHandle::launch_isolated(config, None, Some(root.join("seed")), None);
    let computer = computer.await.unwrap();
    let url = computer.websocket_address().to_string();
    let pool = MockPool::start(move |_| {
        let mut lease = lease_json(1);
        lease["cdp_ws_url"] = json!(url);
        (201, lease)
    })
    .await;
    let leased = BrowserProvider::with_config(BrowserProviderConfig {
        remote: Some(pool.config()),
        ..BrowserProviderConfig::default()
    });
    let file = run("leased", &leased, &site).await;
    assert_eq!(file["path"], Value::Null);
    assert!(file["problem"]
        .as_str()
        .unwrap()
        .contains("leased computer"));
    leased.shutdown_all().await;
    computer.close().await;
    // Give the shared Chrome, which was only dropped, time to leave its profile.
    tokio::time::sleep(Duration::from_secs(3)).await;
}
