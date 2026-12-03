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
