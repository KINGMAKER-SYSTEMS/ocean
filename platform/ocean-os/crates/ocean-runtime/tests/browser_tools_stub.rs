#![cfg(not(feature = "legacy-chromium"))]
//! The default build has no browser engine: `browser_tools` keeps all 19 tool
//! schemas registered and every execute answers `browser_host_unavailable`.

use std::collections::HashSet;
use std::time::Duration;

use ocean_runtime::tools::browser::{browser_tools, BrowserToolCtx};
use serde_json::json;

#[test]
fn registers_19_tools() {
    assert_eq!(browser_tools(BrowserToolCtx).len(), 19);
}

#[test]
fn names_are_unique_and_prefixed() {
    let tools = browser_tools(BrowserToolCtx);
    let mut seen = HashSet::new();
    for tool in &tools {
        let name = tool.name();
        assert!(name.starts_with("browser_"), "{name} lacks browser_ prefix");
        assert!(seen.insert(name.to_string()), "duplicate tool name {name}");
    }
}

#[test]
fn every_parameter_schema_is_an_object() {
    for tool in browser_tools(BrowserToolCtx) {
        let schema = tool.parameters();
        assert!(
            schema.is_object(),
            "{} schema is not an object",
            tool.name()
        );
        assert_eq!(
            schema.get("type").and_then(|t| t.as_str()),
            Some("object"),
            "{} schema type is not object",
            tool.name()
        );
    }
}

#[tokio::test]
async fn navigate_reports_host_unavailable_without_launching() {
    let tools = browser_tools(BrowserToolCtx);
    let navigate = tools
        .iter()
        .find(|t| t.name() == "browser_navigate")
        .expect("browser_navigate is registered");
    let outcome = tokio::time::timeout(
        Duration::from_secs(5),
        navigate.execute("call-1", json!({"url": "https://example.com"})),
    )
    .await
    .expect("stub execute returns immediately instead of hanging");
    let err = outcome.expect_err("stub navigate must not succeed");
    assert!(
        err.contains("browser_host_unavailable"),
        "unexpected stub error: {err}"
    );
}
