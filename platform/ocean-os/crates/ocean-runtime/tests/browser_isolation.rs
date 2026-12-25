//! Headless per-session Chrome isolation and cleanup.
//!
//! Offline: pages are `data:` URLs, so the test never dials the network.
//! Requires a local Chrome/Chromium binary (the same auto-detect the provider
//! uses) and the `legacy-chromium` feature.

#![cfg(feature = "legacy-chromium")]

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use ocean_runtime::capability::{CapabilityProvider, SessionContext};
use ocean_runtime::tools::browser::{BrowserProvider, BrowserProviderConfig};

fn session(id: &str) -> SessionContext {
    SessionContext {
        session_id: Some(id.to_string()),
        cwd: std::env::temp_dir(),
        ..SessionContext::default()
    }
}

fn tool<'a>(tools: &'a [ocean_runtime::SharedTool], name: &str) -> &'a ocean_runtime::SharedTool {
    tools.iter().find(|tool| tool.name() == name).expect(name)
}

fn result_text(result: &ocean_runtime::AgentToolResult) -> String {
    result
        .content
        .iter()
        .filter_map(|part| part.as_text())
        .collect::<Vec<_>>()
        .join("\n")
}

/// Chrome processes whose command line names this profile directory.
fn chrome_pids(profile: &Path) -> Vec<i32> {
    let needle = profile.to_string_lossy().into_owned();
    let mut pids = Vec::new();
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return pids;
    };
    for entry in entries.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<i32>().ok())
        else {
            continue;
        };
        let cmdline = std::fs::read(entry.path().join("cmdline")).unwrap_or_default();
        let text = String::from_utf8_lossy(&cmdline);
        if text.contains(&needle) {
            pids.push(pid);
        }
    }
    pids
}

async fn wait_until(mut ready: impl FnMut() -> bool) -> bool {
    for _ in 0..40 {
        if ready() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    false
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrent_sessions_isolate_tabs_and_close_removes_chrome() {
    let cfg = BrowserProviderConfig::default();
    assert!(
        !cfg.headful,
        "the default config runs headless, with no visible window"
    );
    // This host (and the factory runners) disable unprivileged user
    // namespaces, so Chrome refuses to start unless the sandbox is off.
    // The flag is read by the launcher; headful stays at the default.
    // Chrome's singleton socket also rejects the long factory TMPDIR
    // (Unix socket paths are capped near 108 bytes), so profiles and
    // TMPDIR sit in a short directory for this test only.
    std::env::set_var("OCEAN_BROWSER_NO_SANDBOX", "1");
    let scratch = std::path::PathBuf::from("/tmp/o1998-8d4187");
    let profiles = scratch.join("p");
    std::fs::create_dir_all(&profiles).expect("short chrome scratch");
    std::env::set_var("TMPDIR", &scratch);
    std::env::set_var("HOME", &scratch);
    std::env::set_var("XDG_CONFIG_HOME", &scratch);
    std::env::set_var("XDG_CACHE_HOME", &scratch);

    let provider = Arc::new(BrowserProvider::with_config(BrowserProviderConfig {
        temp_root: Some(profiles.clone()),
        ..cfg
    }));

    let alpha = "AlphaTitle1998";
    let beta = "BetaTitle1998";
    let url = |title: &str| format!("data:text/html,<title>{title}</title><p>{title}</p>");

    let tools_a = provider.tools(&session("session-a")).await;
    let tools_b = provider.tools(&session("session-b")).await;
    let nav_a = tool(&tools_a, "browser_navigate");
    let nav_b = tool(&tools_b, "browser_navigate");
    let list_a = tool(&tools_a, "browser_list_tabs");
    let list_b = tool(&tools_b, "browser_list_tabs");

    let (got_a, got_b) = tokio::join!(
        nav_a.execute("nav-a", serde_json::json!({ "url": url(alpha) })),
        nav_b.execute("nav-b", serde_json::json!({ "url": url(beta) })),
    );
    let text_a = result_text(&got_a.expect("session-a navigates"));
    let text_b = result_text(&got_b.expect("session-b navigates"));
    assert!(
        text_a.contains(alpha) && !text_a.contains(beta),
        "session-a title: {text_a}"
    );
    assert!(
        text_b.contains(beta) && !text_b.contains(alpha),
        "session-b title: {text_b}"
    );

    let (tabs_a, tabs_b) = tokio::join!(
        list_a.execute("list-a", serde_json::json!({})),
        list_b.execute("list-b", serde_json::json!({})),
    );
    let listed_a = result_text(&tabs_a.expect("session-a tabs"));
    let listed_b = result_text(&tabs_b.expect("session-b tabs"));
    assert!(
        listed_a.contains(alpha) && !listed_a.contains(beta),
        "session-a must see only its own tab: {listed_a}"
    );
    assert!(
        listed_b.contains(beta) && !listed_b.contains(alpha),
        "session-b must see only its own tab: {listed_b}"
    );

    let read_a = tool(&tools_a, "browser_read_page")
        .execute("read-a", serde_json::json!({ "find": alpha, "from": "" }))
        .await;
    let read_a = result_text(&read_a.expect("session-a reads its page"));
    assert!(
        read_a.contains(r#""matches":1"#) && read_a.contains(alpha),
        "session-a finds its own words: {read_a}"
    );

    let profile = provider
        .session_profile_dir("session-a")
        .await
        .expect("session-a temp profile");
    assert!(profile.is_dir(), "profile exists while Chrome is running");
    assert!(
        profile.starts_with(&profiles),
        "profile stays under the provider temp root"
    );
    assert!(
        !chrome_pids(&profile).is_empty(),
        "Chrome is running for session-a's profile"
    );
    let running = std::fs::read_dir("/proc")
        .into_iter()
        .flatten()
        .flatten()
        .any(|entry| {
            let Ok(pid) = entry.file_name().to_str().unwrap_or("").parse::<i32>() else {
                return false;
            };
            let cmdline = std::fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
            let text = String::from_utf8_lossy(&cmdline);
            text.contains(&*profile.to_string_lossy()) && text.contains("headless")
        });
    assert!(
        running,
        "default config launches Chrome headless (no visible window)"
    );

    assert!(provider.close_session("session-a").await);
    assert!(
        wait_until(|| !profile.exists() && chrome_pids(&profile).is_empty()).await,
        "close_session removes the temp profile and leaves no Chrome for it"
    );
    assert!(
        provider.session_profile_dir("session-b").await.is_some(),
        "closing session-a leaves session-b's browser"
    );

    provider.shutdown_all().await;
    assert!(provider.session_profile_dir("session-b").await.is_none());
    let _ = std::fs::remove_dir_all(&scratch);
}
