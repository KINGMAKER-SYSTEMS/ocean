//! `agents lint` and `agents install` as a person runs them, from any folder.
#![cfg(unix)]

use std::fs;
use std::process::Command;

#[test]
fn it_checks_the_agents_that_the_daemon_uses() {
    let home = tempfile::tempdir().unwrap();
    let agents = home.path().join(".config/ocean-rs/agents");
    let lint = |elsewhere: Option<&str>| {
        let mut lint = Command::new(env!("CARGO_BIN_EXE_ocean-rs"));
        lint.args(["agents", "lint"]).current_dir(home.path());
        lint.env_clear().env("HOME", home.path());
        lint.envs(elsewhere.map(|folder| ("OCEAN_AGENTS_DIR", folder)));
        let output = lint.output().unwrap();
        let text = [output.stdout, output.stderr].concat();
        (output.status.success(), String::from_utf8(text).unwrap())
    };
    let folder = agents.display();
    let none = format!("[ocean agents lint] no agent folders in {folder}\n");
    assert_eq!(lint(None), (true, none));

    fs::create_dir_all(agents.join("scout")).unwrap();
    fs::write(agents.join("scout/instructions.md"), "Look around.").unwrap();
    assert_eq!(lint(None), (true, "scout: ok\n".into()));

    fs::create_dir_all(home.path().join("mine/broken")).unwrap();
    fs::write(home.path().join("mine/broken/agent.toml"), "model = ").unwrap();
    let (passes, text) = lint(Some("mine"));
    assert!(!passes && text.contains("broken"), "{text}");
}

#[test]
fn it_brings_back_what_somebody_has_deleted() {
    let home = tempfile::tempdir().unwrap();
    let agents = home.path().join(".config/ocean-rs/agents");
    let run = |command: &str| {
        let mut ocean = Command::new(env!("CARGO_BIN_EXE_ocean-rs"));
        ocean.args(["agents", command]).current_dir(home.path());
        let output = ocean.env_clear().env("HOME", home.path()).output().unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    };
    let text = run("install");
    assert_eq!(text.matches(": installed in ").count(), 2, "{text}");
    assert_eq!(run("lint"), "researcher: ok\nreviewer: ok\n");

    fs::remove_dir_all(agents.join("researcher")).unwrap();
    fs::write(agents.join("reviewer/instructions.md"), "Mine.").unwrap();
    let text = run("install");
    assert!(text.contains("researcher: installed in "), "{text}");
    assert!(text.contains("reviewer: left as it is"), "{text}");
    let mine = fs::read_to_string(agents.join("reviewer/instructions.md"));
    assert_eq!(mine.unwrap(), "Mine.");
}
