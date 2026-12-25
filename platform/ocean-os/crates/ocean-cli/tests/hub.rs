//! `ocean hub key`, as another process finds its keys.

use std::process::{Command, Output};

use ocean_providers::HubKeys;

#[test]
fn a_key_is_printed_once_and_works_until_it_is_removed() {
    let home = tempfile::tempdir().unwrap();
    let ocean = |args: &[&str]| -> Output {
        Command::new(env!("CARGO_BIN_EXE_ocean-rs"))
            .args(["hub", "key"])
            .args(args)
            .env("HOME", home.path())
            .env("OCEAN_CONFIG_DIR", home.path().join("config"))
            .output()
            .unwrap()
    };
    let said = |output: Output| {
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    };
    let made = said(ocean(&["new", "studio"]));
    let mut lines = made.lines();
    let key = lines.find_map(|line| line.strip_prefix("OCEAN_LOGIN_HUB_KEY="));
    let key = key.unwrap();
    let keys = HubKeys::in_config_dir(&home.path().join("config"));
    assert!(keys.accept(key).unwrap());
    assert!(!ocean(&["new", "studio"]).status.success());

    let listed = said(ocean(&["list"]));
    assert!(listed.starts_with("studio, made ") && !listed.contains(key));
    said(ocean(&["remove", "studio"]));
    assert!(!keys.accept(key).unwrap());
    assert!(!ocean(&["remove", "studio"]).status.success());
}
