//! What a new `ocean-daemon` does on a computer that still has the plugin with which
//! helpers were started before.
#![cfg(unix)]

mod fixture_daemon;

use std::fs;

use fixture_daemon::{fixture_root, start_with_settings, Daemon};

async fn agents(daemon: &Daemon) -> Vec<String> {
    let agents = daemon.get("/v1/agents").await.unwrap();
    let agents = agents["agents"].as_array().unwrap();
    let names = agents
        .iter()
        .map(|agent| agent["name"].as_str().unwrap().into());
    names.collect()
}

#[tokio::test]
async fn the_agent_of_the_old_plugin_goes_and_the_results_of_its_helpers_stay() {
    let dir = tempfile::tempdir().unwrap();
    let root = fixture_root(&dir);
    let plugin = root.join("config/plugins/ocean-subagents");
    let worker = root.join("config/agents/ocean-subagent-worker");
    let results = root.join(".local/state/ocean/subagents");
    for folder in [&plugin, &worker, &results] {
        fs::create_dir_all(folder).unwrap();
    }
    // As Ocean came with it until December 2026.
    let agent = r#"description = "Bounded child worker launched by the ocean-subagents plugin"
tools = ["read", "ls", "grep", "glob", "lsp", "web_fetch", "bash", "edit", "write", "hashline_edit"]
"#;
    fs::write(worker.join("agent.toml"), agent).unwrap();
    let changed = plugin.join("ocean-subagents.py");
    fs::write(&changed, "# Mine.").unwrap();
    let results = results.join("runs.json");
    fs::write(&results, "{}").unwrap();

    let mut first = start_with_settings(&root, "").await;
    assert_eq!(
        agents(&first).await,
        ["ocean-subagent-worker", "researcher", "reviewer"]
    );
    first.stop().await;
    let log = fs::read_to_string(root.join("daemon.log")).unwrap();
    assert!(log.contains(changed.to_str().unwrap()), "{log}");

    fs::remove_dir_all(&plugin).unwrap();
    let second = start_with_settings(&root, "").await;
    assert_eq!(agents(&second).await, ["researcher", "reviewer"]);
    assert!(!worker.exists());
    assert_eq!(fs::read_to_string(&results).unwrap(), "{}");
}
