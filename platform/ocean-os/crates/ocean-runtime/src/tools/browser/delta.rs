//! What a browser action changed on the page, in a few short lines. Without it
//! the model only learns that a click was sent, and assumes that it worked.
//!
//! The format is specified in `docs/OCEAN_BROWSER_CONTROL_SURFACE.md` ("Action
//! result delta") so that another browser host can match it.

use serde::Deserialize;

#[cfg(feature = "legacy-chromium")]
const SETTLE_LIMIT: std::time::Duration = std::time::Duration::from_secs(2);
#[cfg(feature = "legacy-chromium")]
const SETTLE_POLL: std::time::Duration = std::time::Duration::from_millis(100);
/// Equal reads in a row that count as settled.
#[cfg(feature = "legacy-chromium")]
const SETTLE_READS: u32 = 3;

const MAX_DELTA_CHARS: usize = 600;
const MAX_FIELD_CHARS: usize = 120;

/// The parts of a page an action is likely to change.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(super) struct PageState {
    url: String,
    title: String,
    focused: Option<Focused>,
    /// Whether the clicked element is still there, for clicks by ref.
    target_present: Option<bool>,
}

/// The element with keyboard focus.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
struct Focused {
    tag: String,
    /// Its name or id; empty when it has neither.
    name: String,
    /// Its input type; empty for other elements.
    kind: String,
    /// `None` for elements that hold no text. For a secret field the page script
    /// sends its length in place of the text, so the text never leaves the page.
    value: Option<String>,
}

/// JS that reads a [`PageState`]. `selector` is the clicked ref, if there is one.
#[cfg(feature = "legacy-chromium")]
fn page_state_js(selector: Option<&str>) -> String {
    use ocean_browser::perception::FIND_ONE_FN;
    let selector = serde_json::Value::from(selector);
    format!(
        r#"(() => {{
  const selector = {selector};
  let el = document.activeElement;
  while (el?.shadowRoot?.activeElement) el = el.shadowRoot.activeElement;
  let focused = null;
  if (el && el !== document.body && el !== document.documentElement) {{
    const kind = el.tagName === 'INPUT' ? el.type : '';
    const secret = kind === 'password'
      || /password|one-time-code|cc-/.test(el.getAttribute('autocomplete') || '');
    const text = 'value' in el ? String(el.value) : el.isContentEditable ? el.innerText : null;
    focused = {{
      tag: el.tagName.toLowerCase(),
      name: el.getAttribute('name') || el.id || '',
      kind,
      value: text === null ? null
        : secret ? `<${{text.length}} chars, hidden>` : text.slice(0, {limit})
    }};
  }}
  let target_present = null;
  if (selector !== null) {{
    const match = ({FIND_ONE_FN})(selector);
    target_present = match !== 0 && match !== -1;
  }}
  return JSON.stringify({{ url: location.href, title: document.title, focused, target_present }});
}})()"#,
        limit = MAX_FIELD_CHARS + 1,
    )
}

/// The page state now, or `None` when it cannot be read (for example while the
/// page is being replaced).
#[cfg(feature = "legacy-chromium")]
pub(super) async fn page_state(
    browser: &ocean_browser::BrowserHandle,
    selector: Option<&str>,
) -> Option<PageState> {
    let json = browser.eval_js(&page_state_js(selector)).await.ok()?;
    serde_json::from_str(&serde_json::from_str::<String>(&json).ok()?).ok()
}

/// Wait until the page stops loading and changing address, for two seconds at
/// most. An action returns before the page has reacted to it.
#[cfg(feature = "legacy-chromium")]
async fn settle(browser: &ocean_browser::BrowserHandle) {
    let _ = tokio::time::timeout(SETTLE_LIMIT, async {
        let (mut last, mut equal) = (None, 0);
        while equal < SETTLE_READS {
            tokio::time::sleep(SETTLE_POLL).await;
            let now = browser
                .eval_js("document.readyState + ' ' + location.href")
                .await
                .ok()
                .filter(|state| state.starts_with("\"complete "));
            equal = match &now {
                Some(_) if now == last => equal + 1,
                Some(_) => 1,
                None => 0,
            };
            last = now;
        }
    })
    .await;
}

/// The result of an action: `done` on the first line, then what it changed.
#[cfg(feature = "legacy-chromium")]
pub(super) async fn result_with_delta(
    browser: &ocean_browser::BrowserHandle,
    selector: Option<&str>,
    before: Option<PageState>,
    done: String,
) -> crate::types::AgentToolResult {
    settle(browser).await;
    let after = page_state(browser, selector).await;
    super::active_result(format!(
        "{done}\n{}",
        render_delta(before.as_ref(), after.as_ref())
    ))
}

/// One line per change. Never fails the action: a page that could not be read
/// is reported as such.
fn render_delta(before: Option<&PageState>, after: Option<&PageState>) -> String {
    let (Some(before), Some(after)) = (before, after) else {
        return "(page state unavailable)".into();
    };
    let mut lines = Vec::new();
    if before.url != after.url {
        lines.push(format!("url: {} → {}", cut(&before.url), cut(&after.url)));
    }
    if before.title != after.title {
        lines.push(format!("title: \"{}\"", cut(&after.title)));
    }
    if before.focused != after.focused {
        lines.push(match &after.focused {
            Some(focused) => describe(focused),
            None => "focused: nothing".into(),
        });
    }
    if before.target_present == Some(true) && after.target_present == Some(false) {
        lines.push("clicked element is gone".into());
    }
    if lines.is_empty() {
        lines.push("no change to the address, title or focus".into());
    }
    let text = lines.join("\n");
    match text.char_indices().nth(MAX_DELTA_CHARS) {
        Some((end, _)) => text[..end].to_string(),
        None => text,
    }
}

fn describe(focused: &Focused) -> String {
    let mut line = format!("focused: {}", focused.tag);
    if !focused.name.is_empty() {
        line.push_str(&format!("#{}", cut(&focused.name)));
    }
    if !focused.kind.is_empty() {
        line.push_str(&format!(" ({})", focused.kind));
    }
    if let Some(value) = &focused.value {
        line.push_str(&format!(" value=\"{}\"", cut(value)));
    }
    line
}

/// At most [`MAX_FIELD_CHARS`] characters, on one line.
fn cut(text: &str) -> String {
    let line = text.replace(['\n', '\r'], " ");
    match line.char_indices().nth(MAX_FIELD_CHARS) {
        Some((end, _)) => format!("{}…", &line[..end]),
        None => line,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page() -> PageState {
        PageState {
            url: "http://site.test/a".into(),
            title: "A".into(),
            focused: None,
            target_present: Some(true),
        }
    }

    fn field(kind: &str, value: &str) -> Option<Focused> {
        Some(Focused {
            tag: "input".into(),
            name: "email".into(),
            kind: kind.into(),
            value: Some(value.into()),
        })
    }

    #[test]
    fn delta_names_only_what_changed() {
        let long = "é".repeat(200);
        let cut_value = format!("focused: input#email (text) value=\"{}…\"", "é".repeat(120));
        for (after, expected) in [
            (page(), "no change to the address, title or focus"),
            (
                PageState {
                    url: "http://site.test/b".into(),
                    ..page()
                },
                "url: http://site.test/a → http://site.test/b",
            ),
            (
                PageState {
                    title: "B\nC".into(),
                    ..page()
                },
                "title: \"B C\"",
            ),
            (
                PageState {
                    focused: field("text", "hi"),
                    ..page()
                },
                "focused: input#email (text) value=\"hi\"",
            ),
            (
                PageState {
                    focused: field("password", "<8 chars, hidden>"),
                    ..page()
                },
                "focused: input#email (password) value=\"<8 chars, hidden>\"",
            ),
            (
                PageState {
                    focused: field("text", &long),
                    ..page()
                },
                &cut_value,
            ),
            (
                PageState {
                    target_present: Some(false),
                    ..page()
                },
                "clicked element is gone",
            ),
        ] {
            assert_eq!(render_delta(Some(&page()), Some(&after)), expected);
        }
    }

    #[test]
    fn delta_is_bounded_and_honest_about_an_unreadable_page() {
        let after = PageState {
            url: "u".repeat(5_000),
            title: "é".repeat(5_000),
            focused: field(&"k".repeat(5_000), "v"),
            target_present: Some(false),
        };
        let delta = render_delta(Some(&page()), Some(&after));
        assert_eq!(delta.chars().count(), MAX_DELTA_CHARS);
        for (before, after) in [(None, Some(&after)), (Some(&after), None), (None, None)] {
            assert_eq!(render_delta(before, after), "(page state unavailable)");
        }
    }

    /// Real Chrome. Run with `--features legacy-chromium -- --ignored`.
    #[cfg(feature = "legacy-chromium")]
    #[tokio::test]
    #[ignore]
    async fn actions_report_what_they_changed_in_a_real_browser() {
        use ocean_browser::{BrowserHandle, LaunchConfig};
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("a.html"),
            "<title>A</title><input id=q><input id=p type=password><a id=go href=b.html>go</a>",
        )
        .unwrap();
        std::fs::write(dir.path().join("b.html"), "<title>B</title>").unwrap();
        let browser = BrowserHandle::launch(LaunchConfig {
            profile_dir: dir.path().join("profile"),
            profile_directory: None,
            extension_dir: None,
            chrome_executable: None,
            headless: true,
            port: 0,
        })
        .await
        .unwrap();
        let url = format!("file://{}/a.html", dir.path().display());
        browser.navigate(&url).await.unwrap();
        let mut seen = Vec::new();
        for (click, text) in [("#q", "hi"), ("#p", "hunter2"), ("#go", "")] {
            let before = page_state(&browser, Some(click)).await;
            browser.click_selector(click).await.unwrap();
            browser.type_text(text).await.unwrap();
            let result = result_with_delta(&browser, Some(click), before, "done".into()).await;
            seen.push(serde_json::to_string(&result.content).unwrap());
        }
        browser.close().await;
        assert!(
            seen[0].contains(r#"focused: input#q (text) value=\"hi\""#),
            "{seen:?}"
        );
        assert!(seen[1].contains("<7 chars, hidden>"), "{seen:?}");
        assert!(!seen.concat().contains("hunter2"), "{seen:?}");
        assert!(
            seen[2].contains("b.html") && seen[2].contains(r#"title: \"B\""#),
            "{seen:?}"
        );
    }
}
