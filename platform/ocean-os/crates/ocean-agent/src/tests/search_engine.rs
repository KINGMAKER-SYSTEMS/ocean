use super::*;
use std::ffi::OsStr;

const PROBE_DIR: &str = "OCEAN_AGENT_SEARCH_ENGINE_PROBE_DIR";

#[test]
fn only_native_leaves_the_classic_search_engine() {
    for setting in ["", " ", "classic", "Native", "ripgrep", "1"] {
        assert_eq!(search_engine(setting), SearchEngine::Classic, "{setting}");
    }
    for setting in ["native", " native\n"] {
        assert_eq!(search_engine(setting), SearchEngine::Native, "{setting}");
    }
}

#[tokio::test]
async fn both_registries_follow_the_search_engine_setting_child() {
    let Some(config_dir) = std::env::var_os(PROBE_DIR) else {
        return;
    };
    let expected = std::env::var("OCEAN_SEARCH_ENGINE").unwrap_or("classic".into());
    let runtime = AgentRuntime::with_config_dir(config_dir.into()).unwrap();
    assert_eq!(engine_of_grep(&runtime).await, expected);
    let runtime = runtime.with_extensions(None).await;
    assert_eq!(engine_of_grep(&runtime).await, expected);
}

async fn engine_of_grep(runtime: &AgentRuntime) -> Value {
    let context = SessionContext {
        cwd: runtime.config_dir.clone(),
        session_id: Some("probe".into()),
        ..SessionContext::default()
    };
    let tools = runtime.capabilities.tools_for_session(&context).await;
    let grep = tools.iter().find(|tool| tool.name() == "grep").unwrap();
    let result = grep.execute("probe", serde_json::json!({"pattern": "x"}));
    result.await.unwrap().details["search"]["engine"].clone()
}

#[test]
fn both_registries_follow_the_search_engine_setting() {
    for setting in [None, Some("native")] {
        let fixture = tempfile::tempdir().unwrap();
        let config_dir = fixture.path().join("config");
        std::fs::create_dir(fixture.path().join("home")).unwrap();
        std::fs::create_dir(&config_dir).unwrap();
        let mut settings = vec![(PROBE_DIR, config_dir.as_os_str())];
        settings.extend(setting.map(|engine| ("OCEAN_SEARCH_ENGINE", OsStr::new(engine))));
        run_constructor_probe(
            "tests::search_engine::both_registries_follow_the_search_engine_setting_child",
            fixture.path(),
            &settings,
        );
    }
}
