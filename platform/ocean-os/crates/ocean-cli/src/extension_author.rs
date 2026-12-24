use anyhow::{ensure, Context};
use ocean_plugin::PluginManifest;
use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

pub fn init(name: &str, path: Option<PathBuf>) -> anyhow::Result<()> {
    ensure!(
        name.len() <= 64
            && name.starts_with(|c: char| c.is_ascii_lowercase())
            && name.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-'),
        "plugin name must start with a lowercase ASCII letter and contain at most 64 lowercase ASCII letters, digits or hyphens"
    );
    let path = path.unwrap_or_else(|| PathBuf::from(name));
    fs::create_dir(&path).with_context(|| {
        format!(
            "create project directory `{}`; choose a new directory",
            path.display()
        )
    })?;
    fs::create_dir(path.join("src"))
        .with_context(|| format!("create source directory in `{}`", path.display()))?;

    let crate_name = format!("ocean-plugin-{name}");
    let entry = format!("target/debug/{crate_name}{}", std::env::consts::EXE_SUFFIX);
    let cargo = include_str!("extension_template/Cargo.toml.in").replace("@PACKAGE@", &crate_name);
    let manifest = include_str!("extension_template/plugin.toml.in")
        .replace("@NAME@", name)
        .replace("@ENTRY@", &entry);

    for (file, content) in [
        ("Cargo.toml", cargo.as_str()),
        ("src/main.rs", include_str!("extension_template/main.rs")),
        (".gitignore", "/target/\n"),
        ("plugin.toml", manifest.as_str()),
    ] {
        let destination = path.join(file);
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&destination)
            .and_then(|mut file| file.write_all(content.as_bytes()))
            .with_context(|| format!("write `{}`", destination.display()))?;
    }

    println!("Created subprocess tool plugin in `{}`", path.display());
    println!("From that directory, run `cargo build --target-dir target` and `ocean-rs extension validate`.");
    Ok(())
}

pub fn validate(path: &Path) -> anyhow::Result<()> {
    let manifest_path = path.join("plugin.toml");
    let metadata = fs::metadata(&manifest_path).with_context(|| {
        format!(
            "read `{}` (expected a subprocess tool plugin; ocean-extension.toml service packages use a separately gated lifecycle)",
            manifest_path.display()
        )
    })?;
    ensure!(
        metadata.is_file(),
        "`{}` must be a regular file",
        manifest_path.display()
    );
    let manifest = PluginManifest::from_path(&manifest_path)
        .with_context(|| format!("check `{}`", manifest_path.display()))?;
    validate_fields(&manifest).with_context(|| format!("check `{}`", manifest_path.display()))?;

    // Path joining matches the loader for both relative and absolute entries.
    let entry = path.join(&manifest.entry);
    let metadata = fs::metadata(&entry).with_context(|| {
        format!(
            "entry `{}` is unavailable; build the plugin or correct `entry` in `{}`",
            entry.display(),
            manifest_path.display()
        )
    })?;
    ensure!(
        metadata.is_file(),
        "entry `{}` must be a regular file",
        entry.display()
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        ensure!(
            metadata.permissions().mode() & 0o111 != 0,
            "entry `{}` must have execute permission",
            entry.display()
        );
    }

    println!(
        "Valid subprocess plugin manifest and entry for `{}`",
        manifest.name
    );
    Ok(())
}

fn validate_fields(manifest: &PluginManifest) -> anyhow::Result<()> {
    validate_tool_component("plugin `name`", &manifest.name)?;
    ensure!(
        !manifest.version.trim().is_empty(),
        "`version` must be nonempty"
    );
    ensure!(
        !manifest.entry.trim().is_empty(),
        "`entry` must name an executable"
    );
    ensure!(
        !manifest.tools.is_empty(),
        "declare at least one `[[tool]]` entry"
    );
    let mut names = HashSet::new();
    for (index, tool) in manifest.tools.iter().enumerate() {
        validate_tool_component("`name`", &tool.name)
            .with_context(|| format!("tool #{}", index + 1))?;
        ensure!(
            names.insert(&tool.name),
            "duplicate tool name `{}`",
            tool.name
        );
        if let Some(schema) = &tool.input_schema {
            ensure!(
                schema.is_object(),
                "tool `{}` `input_schema` must be a JSON Schema object (use a TOML table)",
                tool.name
            );
            if let Some(kind) = schema.get("type") {
                ensure!(
                    kind == "object",
                    "tool `{}` `input_schema.type` must be `object` for tool arguments",
                    tool.name
                );
            }
        }
    }
    Ok(())
}

fn validate_tool_component(field: &str, name: &str) -> anyhow::Result<()> {
    ensure!(
        !name.is_empty()
            && !name.contains("__")
            && !name.starts_with('_')
            && !name.ends_with('_')
            && name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_'),
        "{field} must be nonempty and use ASCII letters, digits, hyphens or single interior underscores"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ocean_plugin::ToolDecl;
    use serde_json::{json, Value};
    use tempfile::TempDir;

    #[cfg(unix)]
    fn make_executable(path: &Path) {
        use std::os::unix::fs::PermissionsExt;
        let mut permissions = fs::metadata(path).unwrap().permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(path, permissions).unwrap();
    }

    /// `validate` also requires the built entry binary, so stand in for
    /// `cargo build` by creating an executable at the scaffolded entry path.
    fn touch_entry(path: &Path) {
        let manifest = PluginManifest::from_path(&path.join("plugin.toml")).unwrap();
        let entry = path.join(&manifest.entry);
        fs::create_dir_all(entry.parent().unwrap()).unwrap();
        fs::write(&entry, b"#!/bin/sh\n").unwrap();
        #[cfg(unix)]
        make_executable(&entry);
    }

    #[test]
    fn init_scaffolds_expected_files() {
        let dir = TempDir::new().unwrap();
        let root = dir.path().join("demo");
        init("demo", Some(root.clone())).unwrap();

        for file in ["Cargo.toml", "src/main.rs", ".gitignore", "plugin.toml"] {
            assert!(
                root.join(file).is_file(),
                "missing scaffolded file `{file}`"
            );
        }
        let manifest = fs::read_to_string(root.join("plugin.toml")).unwrap();
        assert!(manifest.contains("name = \"demo\""));
        assert!(manifest.contains("ocean-plugin-demo"));
        // The Cargo package name comes from a separate `@PACKAGE@` substitution.
        let cargo = fs::read_to_string(root.join("Cargo.toml")).unwrap();
        assert!(
            cargo.contains("name = \"ocean-plugin-demo\""),
            "Cargo.toml must name the package `ocean-plugin-demo`: {cargo}"
        );
    }

    #[test]
    fn validate_accepts_fresh_scaffold_with_built_entry() {
        let dir = TempDir::new().unwrap();
        let root = dir.path().join("demo");
        init("demo", Some(root.clone())).unwrap();
        touch_entry(&root);
        validate(&root).unwrap();
    }

    #[test]
    fn validate_rejects_missing_manifest() {
        let dir = TempDir::new().unwrap();
        let root = dir.path().join("demo");
        init("demo", Some(root.clone())).unwrap();
        touch_entry(&root);
        fs::remove_file(root.join("plugin.toml")).unwrap();
        let error = validate(&root).unwrap_err();
        assert!(
            error.to_string().contains("plugin.toml"),
            "error must identify the missing manifest, not the entry: {error}"
        );
    }

    #[test]
    fn validate_rejects_corrupt_manifest() {
        let dir = TempDir::new().unwrap();
        let root = dir.path().join("demo");
        init("demo", Some(root.clone())).unwrap();
        touch_entry(&root);
        fs::write(root.join("plugin.toml"), b"not [valid toml").unwrap();
        assert!(validate(&root).is_err());

        // A well-formed manifest with no tools is also rejected. Keep the
        // scaffolded entry path (including the platform exe suffix) so the
        // entry check still passes and the failure is the missing `[[tool]]`.
        let entry = format!(
            "target/debug/ocean-plugin-demo{}",
            std::env::consts::EXE_SUFFIX
        );
        fs::write(
            root.join("plugin.toml"),
            format!("name = \"demo\"\nversion = \"0.1.0\"\nentry = \"{entry}\"\n"),
        )
        .unwrap();
        assert!(validate(&root).is_err());
    }

    #[test]
    fn init_refuses_existing_nonempty_directory() {
        let dir = TempDir::new().unwrap();
        let root = dir.path().join("demo");
        fs::create_dir(&root).unwrap();
        fs::write(root.join("occupied.txt"), b"keep").unwrap();
        assert!(init("demo", Some(root)).is_err());
    }

    #[test]
    fn init_rejects_invalid_names() {
        let dir = TempDir::new().unwrap();
        for name in ["", "Demo", "1demo", "demo_x", "has space"] {
            // Fresh destination per case: if init created the directory before
            // rejecting, an existing-directory error could mask an accepted name.
            let destination = dir.path().join(format!("target-{name}"));
            let error = init(name, Some(destination.clone())).unwrap_err();
            assert!(
                error.to_string().contains("plugin name"),
                "`{name}` must fail name validation: {error}"
            );
            assert!(
                !destination.exists(),
                "init must not create `{}` for invalid name `{name}`",
                destination.display()
            );
        }
    }

    #[test]
    fn validate_tool_component_accepts_component_shaped_names() {
        for name in ["search", "web-fetch", "get_item", "a1"] {
            validate_tool_component("plugin `name`", name)
                .unwrap_or_else(|error| panic!("`{name}` must be accepted: {error}"));
        }
    }

    #[test]
    fn validate_tool_component_rejects_invalid_names_with_field_name() {
        for name in [
            "",
            "a__b",
            "_lead",
            "trail_",
            "has space",
            "dot.name",
            "ünïcode",
        ] {
            let error = validate_tool_component("`name`", name).unwrap_err();
            assert!(
                error.to_string().contains("`name`"),
                "rejecting `{name}` must name the field: {error}"
            );
        }
    }

    fn valid_manifest() -> PluginManifest {
        PluginManifest {
            name: "demo".to_string(),
            version: "0.1.0".to_string(),
            entry: "target/debug/ocean-plugin-demo".to_string(),
            tools: vec![declared_tool("search", None)],
        }
    }

    fn declared_tool(name: &str, input_schema: Option<Value>) -> ToolDecl {
        ToolDecl {
            name: name.to_string(),
            description: Some("demo tool".to_string()),
            input_schema,
            writes_files: true,
        }
    }

    #[test]
    fn validate_fields_accepts_valid_manifest() {
        validate_fields(&valid_manifest())
            .unwrap_or_else(|error| panic!("valid manifest must pass: {error:#}"));
    }

    #[test]
    fn validate_fields_rejects_whitespace_version() {
        let mut manifest = valid_manifest();
        manifest.version = " \t ".to_string();
        let error = validate_fields(&manifest).unwrap_err();
        assert!(
            error.to_string().contains("`version`"),
            "error must name the blank version: {error:#}"
        );
    }

    #[test]
    fn validate_fields_rejects_empty_entry() {
        let mut manifest = valid_manifest();
        manifest.entry = String::new();
        let error = validate_fields(&manifest).unwrap_err();
        assert!(
            error.to_string().contains("`entry`"),
            "error must name the empty entry: {error:#}"
        );
    }

    #[test]
    fn validate_fields_rejects_empty_tools() {
        let mut manifest = valid_manifest();
        manifest.tools.clear();
        let error = validate_fields(&manifest).unwrap_err();
        assert!(
            error.to_string().contains("`[[tool]]`"),
            "error must ask for a `[[tool]]` entry: {error:#}"
        );
    }

    #[test]
    fn validate_fields_rejects_duplicate_tool_names() {
        let mut manifest = valid_manifest();
        manifest.tools.push(declared_tool("search", None));
        let error = validate_fields(&manifest).unwrap_err();
        assert!(
            error.to_string().contains("duplicate tool name `search`"),
            "error must name the duplicated tool: {error:#}"
        );
    }

    #[test]
    fn validate_fields_rejects_non_object_input_schema() {
        let mut manifest = valid_manifest();
        manifest.tools[0].input_schema = Some(json!("just a string"));
        let error = validate_fields(&manifest).unwrap_err();
        assert!(
            error.to_string().contains("must be a JSON Schema object"),
            "error must reject a non-object input_schema: {error:#}"
        );
    }

    #[test]
    fn validate_fields_rejects_non_object_input_schema_type() {
        let mut manifest = valid_manifest();
        manifest.tools[0].input_schema = Some(json!({ "type": "string" }));
        let error = validate_fields(&manifest).unwrap_err();
        assert!(
            error.to_string().contains("`input_schema.type`"),
            "error must reject a non-object input_schema type: {error:#}"
        );
    }

    #[test]
    fn validate_fields_accepts_input_schema_without_type() {
        let mut manifest = valid_manifest();
        manifest.tools[0].input_schema =
            Some(json!({ "properties": { "who": { "type": "string" } } }));
        validate_fields(&manifest)
            .unwrap_or_else(|error| panic!("schema without `type` must pass: {error:#}"));
    }

    #[test]
    fn validate_fields_error_for_invalid_tool_name_names_tool_index() {
        let mut manifest = valid_manifest();
        manifest.tools.push(declared_tool("has space", None));
        let error = validate_fields(&manifest).unwrap_err();
        assert!(
            error.to_string().contains("tool #2"),
            "error must name the offending tool's position: {error:#}"
        );
    }
}
