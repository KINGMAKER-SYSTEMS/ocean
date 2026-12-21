//! Pins the offshore tool suite: size, lifecycle order, unique names, and the
//! `OffshoreToolCtx` cwd binding. Tools are only listed, never executed, so
//! the dummy config below is never dialled (no ssh, no network).

use std::collections::HashSet;
use std::path::PathBuf;

use ocean_runtime::tools::offshore::{offshore_tools, OffshoreConfig, OffshoreToolCtx};

const LIFECYCLE: [&str; 10] = [
    "offshore_health",
    "offshore_workspace",
    "offshore_dispatch",
    "offshore_sessions",
    "offshore_events",
    "offshore_cancel",
    "offshore_ship",
    "offshore_fetch",
    "offshore_clean",
    "offshore_mode",
];

fn dummy_config() -> OffshoreConfig {
    OffshoreConfig {
        remote_url: "http://127.0.0.1:1".to_string(),
        ssh_host: "nobody@invalid.example".to_string(),
        ssh_bin: "/nonexistent/ssh".to_string(),
        remote_root: "offshore-test".to_string(),
        turn_timeout_secs: 1,
    }
}

#[test]
fn suite_has_ten_tools() {
    let tools = offshore_tools(OffshoreToolCtx::from_config(dummy_config()));
    assert_eq!(tools.len(), 10);
}

#[test]
fn suite_names_are_unique() {
    let tools = offshore_tools(OffshoreToolCtx::from_config(dummy_config()));
    let names: HashSet<String> = tools.iter().map(|t| t.name().to_string()).collect();
    assert_eq!(names.len(), tools.len(), "duplicate offshore tool name");
}

#[test]
fn suite_follows_lifecycle_order() {
    let tools = offshore_tools(OffshoreToolCtx::from_config(dummy_config()));
    let names: Vec<String> = tools.iter().map(|t| t.name().to_string()).collect();
    assert_eq!(names, LIFECYCLE);
}

#[test]
fn suite_order_is_independent_of_bound_cwd() {
    let ctx = OffshoreToolCtx::from_config(dummy_config()).with_cwd(PathBuf::from("/tmp/session"));
    let names: Vec<String> = offshore_tools(ctx)
        .iter()
        .map(|t| t.name().to_string())
        .collect();
    assert_eq!(names, LIFECYCLE);
}

#[test]
fn from_config_leaves_cwd_unset_and_with_cwd_binds_it() {
    let ctx = OffshoreToolCtx::from_config(dummy_config());
    assert_eq!(ctx.cwd, None);
    let cwd = PathBuf::from("/tmp/session-cwd");
    let bound = ctx.with_cwd(cwd.clone());
    assert_eq!(bound.cwd, Some(cwd));
    assert_eq!(bound.cfg.remote_root, "offshore-test");
}
