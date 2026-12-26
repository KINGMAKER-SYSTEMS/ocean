use super::*;
use ocean_runtime::reading;
use std::collections::BTreeSet;

/// What a helper never has, because it writes, sends something out, uses the web, changes a
/// machine, starts a program that stays, or needs a person who watches.
const NEVER: &[&str] = &[
    "write",
    "edit",
    "hashline_edit",
    "ast_edit",
    "ast_edit_apply",
    "retain",
    "memory_edit",
    "web_fetch",
    "web_extract",
    "web_search",
    "file_issue",
    "github_read",
    "slack_canvas",
    "jobs",
    "wait_for",
    "lsp",
    "device_action",
    "todo",
    "component_render",
    "component_unmount",
    "component_wait",
    "surface_patch",
];
/// The same for each tool whose name begins so.
const NEVER_ANY: &[&str] = &[
    "browser_",
    "desktop_",
    "phone_",
    "offshore_",
    "longhouse__",
    "room_",
    "agentsworld_",
];

/// The names of all tools that Ocean brings along, with everything switched on.
async fn all_tools() -> BTreeSet<String> {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("ocean.toml"),
        "[browser]\nbackend = \"remote\"\npool_url = \"http://127.0.0.1:9\"\nphones = true\n\
         [offshore]\nremote_url = \"http://127.0.0.1:9\"\nssh_host = \"nowhere\"\n",
    )
    .unwrap();
    let settings = Settings::load(dir.path());
    let council = ocean_longhouse::LonghouseProvider::new(Default::default());
    let plugins = OwnedPlugins::default();
    let built = build_capability_registry(dir.path(), &settings, Some(council), &plugins).await;
    let context = SessionContext {
        cwd: dir.path().into(),
        session_id: Some("s".into()),
        hashline: true,
        structural_edits: true,
        ..SessionContext::default()
    };
    let offered = built.registry.tools_for_session(&context).await;
    let offered = offered.iter().map(|tool| tool.name().to_owned());
    let named = agentdir::builtin_tool_names().into_iter();
    let named = named
        .chain(TURN_GATED_TOOL_NAMES)
        .chain(room_owned_tool_names())
        // It is there only beside a server that searches.
        .chain(["web_search"]);
    offered.chain(named.map(str::to_owned)).collect()
}

/// A new tool belongs either here or in [`reading::TOOLS`]. Until then this fails.
#[tokio::test]
async fn every_tool_is_decided_for_helpers() {
    let all = all_tools().await;
    for name in &all {
        let may = reading::TOOLS.contains(&name.as_str());
        let never = NEVER.contains(&name.as_str())
            || NEVER_ANY.iter().any(|family| name.starts_with(family));
        assert!(may != never, "may a helper use `{name}`?");
    }
    for name in NEVER.iter().chain(reading::TOOLS) {
        assert!(all.contains(*name), "there is no tool `{name}` any more");
    }
    for family in NEVER_ANY {
        let is_there = all.iter().any(|name| name.starts_with(family));
        assert!(is_there, "there is no tool `{family}…` any more");
    }
}

/// An `agent.toml` may list a tool that only other turns offer.
#[tokio::test]
async fn an_agent_may_list_every_tool_that_only_some_turns_offer() {
    let dir = tempfile::tempdir().unwrap();
    let config = provider_config(ProviderId::Fake, ocean_runtime::FAKE_TOOL_MODEL, false);
    let mut runtime = runtime(dir.path().into(), config);
    runtime.set_test_turn_provider(Arc::new(wakes::SaysDone));
    let listed = ["read"].into_iter().chain(TURN_GATED_TOOL_NAMES);
    let listed: Vec<_> = listed.map(str::to_owned).collect();
    for name in [
        "session_send",
        "session_list",
        "session_cancel",
        "recall",
        "retain",
    ] {
        assert!(listed.iter().any(|listed| listed == name), "{name}");
    }
    let control = PromptControl::yolo(false)
        .with_agent_name("lister")
        .with_tool_allowlist(listed.clone())
        .with_strict_tool_allowlist(listed);
    let mut request = prompt_req("go on", None);
    request.cwd = dir.path().display().to_string();
    let answer = runtime.prompt(request, control).await;
    assert!(answer.ok, "{}", answer.stderr);
}
