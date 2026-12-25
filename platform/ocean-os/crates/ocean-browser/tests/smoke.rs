//! Real-Chrome smoke test. Ignored by default (needs a Chrome binary + display
//! or headless). Run with: `cargo test -p ocean-browser --features legacy-chromium --test smoke -- --ignored`.

#![cfg(feature = "legacy-chromium")]

use ocean_browser::{
    read_budget, BrowserError, BrowserHandle, LaunchConfig, PageRead, ReadRequest,
};

#[tokio::test]
#[ignore]
async fn navigate_and_screenshot() {
    let cfg = LaunchConfig {
        profile_dir: std::env::temp_dir().join("ocean-test-profile"),
        profile_directory: None,
        extension_dir: None,
        chrome_executable: None,
        headless: true,
        port: 0,
    };
    let h = BrowserHandle::launch(cfg).await.expect("launch");
    let title = h.navigate("https://example.com").await.expect("nav");
    assert!(title.to_lowercase().contains("example"));
    let shot = h.screenshot(false, 256 * 1024).await.expect("shot");
    assert!(shot.data.len() > 100);
}

async fn read(h: &BrowserHandle, context_window: Option<u32>) -> PageRead {
    let budget = read_budget(context_window);
    h.read_page(&budget, ReadRequest::default()).await.unwrap()
}

#[tokio::test]
#[ignore]
async fn read_page_finds_link() {
    // A page of our own: example.com no longer has a link.
    let html = "<p>An example.</p><a href='#more'>More</a>";
    let h = open("link", html).await;
    let page = read(&h, None).await;
    assert!(page.text.to_lowercase().contains("example"));
    assert!(page
        .elements
        .iter()
        .any(|e| e.role == "a" || e.role == "link"));
}

/// A page written to a temp directory, open in a fresh headless Chrome. No
/// network is used.
async fn open(name: &str, html: &str) -> BrowserHandle {
    let dir = std::env::temp_dir().join(format!("ocean-smoke-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("page.html"), html).unwrap();
    let h = BrowserHandle::launch(LaunchConfig {
        profile_dir: dir.join("profile"),
        profile_directory: None,
        extension_dir: None,
        chrome_executable: None,
        headless: true,
        port: 0,
    })
    .await
    .expect("launch");
    h.navigate(&format!("file://{}", dir.join("page.html").display()))
        .await
        .expect("nav");
    h
}

#[tokio::test]
#[ignore]
async fn a_ref_clicks_its_own_element_or_nothing() {
    let card = |n| {
        format!("<main><section><div class=card><p><button class=b onclick=\"document.title='{n}'\">Buy</button></p></div></section></main>")
    };
    let html = format!(
        "<title>none</title><article>{}</article><article>{}</article><input type=password value=hunter2>",
        card(1),
        card(2)
    );
    let h = open("refs", &html).await;
    let page = read(&h, None).await;
    assert_eq!(page.elements.len(), 3);
    assert_ne!(page.elements[0].r#ref, page.elements[1].r#ref);
    assert_eq!(page.elements[2].text, "", "a password is not read out");
    assert!(page.truncated.is_none());

    h.click_selector(&page.elements[1].r#ref).await.unwrap();
    assert_eq!(h.eval_js("document.title").await.unwrap(), "\"2\"");

    // Read again: the first read's refs are over, even with the page unchanged.
    let again = read(&h, None).await;
    let old = h.click_selector(&page.elements[0].r#ref).await;
    assert!(matches!(old, Err(BrowserError::StaleRef)), "{old:?}");
    // Redraw the page: the new refs are over too.
    h.eval_js(
        "document.body.innerHTML = document.body.innerHTML.replaceAll('data-ocean-ref', 'data-x')",
    )
    .await
    .unwrap();
    let redrawn = h.click_selector(&again.elements[0].r#ref).await;
    assert!(
        matches!(redrawn, Err(BrowserError::StaleRef)),
        "{redrawn:?}"
    );
    let several = h.click_selector("button").await;
    assert!(
        matches!(several, Err(BrowserError::AmbiguousRef(_, 2))),
        "{several:?}"
    );
    let invalid = h.click_selector("button[").await;
    assert!(
        matches!(invalid, Err(BrowserError::ElementNotFound(_))),
        "{invalid:?}"
    );
    assert_eq!(
        h.eval_js("document.title").await.unwrap(),
        "\"2\"",
        "nothing was clicked"
    );
    h.close().await;
}

#[tokio::test]
#[ignore]
async fn a_small_model_gets_a_shorter_read_that_says_so() {
    let html = format!(
        "{}<p>{}</p>",
        "<a href=x>link</a> ".repeat(60),
        "word ".repeat(2_000)
    );
    let h = open("budget", &html).await;
    let small = read(&h, Some(8_192)).await;
    assert_eq!(small.elements.len(), 40);
    assert_eq!(small.text.chars().count(), 1_500);
    let truncated = small.truncated.unwrap();
    assert_eq!(truncated.elements, 60);
    assert!(truncated.text_chars > 10_000);
    h.close().await;
}

#[tokio::test]
#[ignore]
async fn a_screenshot_fits_and_shows_the_scrolled_view() {
    // Red, then blue below the fold.
    let h = open(
        "shot",
        "<body style=margin:0><div style=height:3000px;background:red></div><div style=height:3000px;background:blue></div>",
    )
    .await;
    h.scroll_by(0.0, 4_000.0).await.unwrap();
    let shot = h.screenshot(false, 256 * 1024).await.unwrap();
    assert!(shot.width <= 1280 && shot.data.len() <= 256 * 1024);
    assert_eq!(f64::from(shot.width), shot.css_width.min(1280.0));
    // Let the browser decode its own picture: the middle must be blue.
    h.eval_js(&format!(
        "(() => {{ const i = new Image(); i.onload = () => {{ const c = document.createElement('canvas').getContext('2d'); c.drawImage(i, -i.width / 2, -i.height / 2); document.title = [i.width, i.height, ...c.getImageData(0, 0, 1, 1).data.slice(0, 3).map(v => v > 127 ? 1 : 0)].join(); }}; i.src = 'data:image/jpeg;base64,{}'; }})()",
        shot.data
    ))
    .await
    .unwrap();
    let expected = format!("\"{},{},0,0,1\"", shot.width, shot.height);
    for _ in 0..50 {
        if h.eval_js("document.title").await.unwrap() == expected {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert_eq!(h.eval_js("document.title").await.unwrap(), expected);

    let full = h.screenshot(true, 256 * 1024).await.unwrap();
    assert_eq!(full.css_height, 6_000.0);
    assert_eq!(full.height, 2_560);
    let refused = h.screenshot(false, 10).await;
    assert!(
        matches!(refused, Err(BrowserError::ScreenshotTooLarge(_))),
        "{refused:?}"
    );
    h.close().await;
}

#[tokio::test]
#[ignore]
async fn a_key_press_never_types_its_name() {
    let h = open("keys", "<input id=f value=abc>").await;
    h.eval_js("document.getElementById('f').focus()")
        .await
        .unwrap();
    let value = "document.getElementById('f').value";
    for unknown in ["Foo", "Ctrl+Foo"] {
        let refused = h.press_key(unknown).await;
        assert!(
            matches!(refused, Err(BrowserError::InvalidKey(_))),
            "{refused:?}"
        );
    }
    assert_eq!(h.eval_js(value).await.unwrap(), "\"abc\"");
    let all = if cfg!(target_os = "macos") {
        "cmd+a"
    } else {
        "ctrl+a"
    };
    h.press_key(all).await.unwrap();
    h.press_key("backspace").await.unwrap();
    assert_eq!(h.eval_js(value).await.unwrap(), "\"\"");
    h.type_text("caf\u{e9}").await.unwrap();
    h.press_key("Shift+1").await.unwrap();
    assert_eq!(h.eval_js(value).await.unwrap(), "\"caf\u{e9}!\"");
    h.close().await;
}

#[tokio::test]
#[ignore]
async fn a_closed_browser_forgets_what_it_captured() {
    let root = std::env::temp_dir().join(format!("ocean-smoke-closed-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("page.html"), "<p>captured").unwrap();
    let h = BrowserHandle::launch_isolated(
        LaunchConfig {
            profile_dir: Default::default(),
            profile_directory: None,
            extension_dir: None,
            chrome_executable: None,
            headless: true,
            port: 0,
        },
        Some(root.clone()),
        None,
        None,
    )
    .await
    .expect("launch");
    let profile = h.profile_dir().unwrap();
    // A second client recognises a real Chrome by its profile.
    assert!(ocean_browser::launch::attach_running_dir(&profile)
        .await
        .is_some());
    h.start_netcap(10).await.unwrap();
    h.navigate(&format!("file://{}", root.join("page.html").display()))
        .await
        .unwrap();
    assert_eq!(h.captured_requests().await.unwrap().requests.len(), 1);

    let other = h.clone();
    futures::join!(h.close(), other.close());
    assert!(!profile.exists());
    assert!(matches!(
        h.captured_requests().await,
        Err(BrowserError::NoCapture)
    ));
    assert!(matches!(
        h.start_netcap(10).await,
        Err(BrowserError::Closed)
    ));
    assert!(matches!(
        h.download_list(Default::default()).await,
        Err(BrowserError::Closed)
    ));
    std::fs::remove_dir_all(root).unwrap();
}

/// What a daemon that was killed leaves: a Chrome on a private profile.
#[cfg(target_os = "linux")]
#[tokio::test]
#[ignore]
async fn the_next_ocean_ends_the_chrome_of_a_killed_one() {
    use std::os::unix::process::ExitStatusExt;
    use std::process::{Command, Stdio};

    let root = std::env::temp_dir().join(format!("ocean-smoke-left-{}", std::process::id()));
    let mut gone = Command::new("true").spawn().unwrap();
    gone.wait().unwrap();
    let profile = root.join(format!("ocean-chrome-{}-1a-0", gone.id()));
    std::fs::create_dir_all(&profile).unwrap();
    let cfg = LaunchConfig {
        profile_dir: profile.clone(),
        profile_directory: None,
        extension_dir: None,
        chrome_executable: None,
        headless: true,
        port: 0,
    };
    let chrome = chromiumoxide::detection::default_executable(Default::default()).unwrap();
    let mut chrome = Command::new(chrome)
        .args(cfg.to_args())
        .arg("--no-sandbox")
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    for _ in 0..200 {
        if profile.join("DevToolsActivePort").exists() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(chrome.try_wait().unwrap().is_none());

    ocean_browser::remove_leftovers(&root);

    assert!(!profile.exists());
    assert_eq!(chrome.wait().unwrap().signal(), Some(libc::SIGKILL));
    let name = profile.to_string_lossy().into_owned();
    let still_there = || {
        let processes = std::fs::read_dir("/proc").unwrap().flatten();
        processes
            .filter_map(|process| std::fs::read(process.path().join("cmdline")).ok())
            .any(|line| String::from_utf8_lossy(&line).contains(&name))
    };
    for _ in 0..100 {
        if !still_there() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(!still_there(), "a helper of Chrome is left");
    std::fs::remove_dir_all(root).unwrap();
}
