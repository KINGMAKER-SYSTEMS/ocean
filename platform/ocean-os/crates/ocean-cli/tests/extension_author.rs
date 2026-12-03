use ocean_plugin::{Plugin, PluginManifest, PluginProvider, SubprocessPlugin};
use ocean_runtime::capability::{CapabilityProvider, ProviderHealth, SessionContext};
use serde_json::json;
use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use std::sync::Arc;

fn extension(cwd: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_ocean-rs"))
        .current_dir(cwd)
        .args(["--url", "http://127.0.0.1:0", "extension"])
        .args(args)
        .output()
        .expect("run ocean-rs extension")
}

fn assert_ok(output: Output) {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn assert_failure(output: Output, diagnostic: &str) {
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success(),
        "expected failure containing {diagnostic}"
    );
    assert!(
        stderr.contains(diagnostic),
        "expected {diagnostic}, got {stderr}"
    );
}

#[tokio::test]
async fn generated_plugin_builds_and_uses_the_shipped_permission_gated_adapter() {
    let fixture = tempfile::tempdir().unwrap();
    assert_ok(extension(
        fixture.path(),
        &["init", "echo-pack", "echo project"],
    ));
    let project = fixture.path().join("echo project");
    assert!(!project.join("target").exists());
    assert!(!project.join("ocean-extension.toml").exists());
    assert_failure(
        extension(&project, &["validate"]),
        "build the plugin or correct `entry`",
    );

    let build = Command::new(env!("CARGO"))
        .current_dir(&project)
        .args(["build", "--offline", "--target-dir", "target"])
        .output()
        .expect("build generated plugin");
    assert_ok(build);
    assert_ok(extension(&project, &["validate"]));

    let manifest = PluginManifest::from_path(project.join("plugin.toml")).unwrap();
    let plugin = Arc::new(SubprocessPlugin::launch(&manifest, project).unwrap());
    assert_eq!(plugin.list_tools().await.unwrap(), manifest.plugin_tools());
    assert!(matches!(
        plugin.invoke_tool("echo", json!({"message": 42})).await,
        Err(ocean_plugin::PluginError::Rpc { code: -32602, .. })
    ));
    let provider = PluginProvider::connect(plugin).await;
    assert_eq!(provider.health().await, ProviderHealth::Ready);
    let tools = provider.tools(&SessionContext::default()).await;
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0].name(), "plugin__echo-pack__echo");
    assert!(tools[0].requires_permission());
    let result = tools[0]
        .execute("call-1", json!({ "message": "Hello, Ocean!" }))
        .await
        .unwrap();
    assert_eq!(
        result.content[0].as_text(),
        Some(r#"{"message":"Hello, Ocean!"}"#)
    );
}

#[test]
fn init_refuses_invalid_names_and_existing_destinations() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path();
    assert_failure(
        extension(root, &["init", "../escape", "unused"]),
        "plugin name must start",
    );
    assert!(!root.join("unused").exists());

    let existing = root.join("existing");
    fs::create_dir(&existing).unwrap();
    fs::write(existing.join("plugin.toml"), "author's existing work").unwrap();
    assert_failure(
        extension(root, &["init", "existing"]),
        "choose a new directory",
    );
    assert_eq!(
        fs::read_to_string(existing.join("plugin.toml")).unwrap(),
        "author's existing work"
    );
    assert_eq!(fs::read_dir(&existing).unwrap().count(), 1);

    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&existing, root.join("alias")).unwrap();
        assert_failure(
            extension(root, &["init", "alias"]),
            "choose a new directory",
        );
        assert_eq!(fs::read_dir(existing).unwrap().count(), 1);
    }
}

#[test]
fn validate_reports_manifest_errors_and_distinguishes_service_packages() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path();
    fs::write(root.join("ocean-extension.toml"), "schema_version = 1").unwrap();
    assert_failure(extension(root, &["validate"]), "separately gated lifecycle");

    let manifest = root.join("plugin.toml");
    fs::write(&manifest, "name = 'broken'\nversion = '0.1.0'\n").unwrap();
    let output = extension(root, &["validate"]);
    assert!(String::from_utf8_lossy(&output.stderr).contains("plugin.toml"));
    assert_failure(output, "missing field `entry`");

    let header = "name = 'broken'\nversion = '0.1.0'\nentry = 'missing'\n";
    for (tools, diagnostic) in [
        (
            "[[tool]]\nname = 'echo'\ninput_schema = true\n",
            "`input_schema` must be a JSON Schema object",
        ),
        (
            "[[tool]]\nname = 'echo'\ninput_schema = { type = 'string' }\n",
            "`input_schema.type` must be `object`",
        ),
        (
            "[[tool]]\nname = 'echo'\n[[tool]]\nname = 'echo'\n",
            "duplicate tool name `echo`",
        ),
    ] {
        fs::write(&manifest, format!("{header}{tools}")).unwrap();
        assert_failure(extension(root, &["validate"]), diagnostic);
    }

    // Both pairs would otherwise produce plugin__a___b.
    for (plugin, tool) in [("a_", "b"), ("a", "_b")] {
        fs::write(
            &manifest,
            format!(
                "name = '{plugin}'\nversion = '1'\nentry = 'missing'\n[[tool]]\nname = '{tool}'\n"
            ),
        )
        .unwrap();
        assert_failure(
            extension(root, &["validate"]),
            "single interior underscores",
        );
    }
}

#[cfg(unix)]
#[test]
fn validate_checks_execute_mode_without_launching_the_entry() {
    use std::os::unix::fs::PermissionsExt;

    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path();
    fs::write(
        root.join("plugin.toml"),
        "name = 'echo'\nversion = '1'\nentry = 'run'\n[[tool]]\nname = 'echo'\n",
    )
    .unwrap();
    let entry = root.join("run");
    fs::write(&entry, "#!/bin/sh\ntouch ran\n").unwrap();
    fs::set_permissions(&entry, fs::Permissions::from_mode(0o600)).unwrap();
    assert_failure(
        extension(root, &["validate"]),
        "must have execute permission",
    );
    fs::set_permissions(entry, fs::Permissions::from_mode(0o700)).unwrap();
    assert_ok(extension(root, &["validate"]));
    assert!(!root.join("ran").exists());
}
