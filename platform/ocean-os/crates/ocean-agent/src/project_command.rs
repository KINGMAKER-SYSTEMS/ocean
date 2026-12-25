//! Bounded, opt-in Markdown prompt imports. No foreign execution semantics.
use std::{collections::BTreeMap, fs, path::Path};

use anyhow::{bail, ensure, Context, Result};
use ocean_agent_sdk::{
    ProjectCommandCatalog, ProjectCommandEntry, ProjectCommandIntent, NATIVE_SLASH_NAMES,
};

use crate::{
    config::{ProjectCompatibility, ProjectSource},
    project_instruction::ProjectInstructions,
    Settings,
};

const MAX_FILES: usize = 128;
const MAX_TEMPLATE: usize = 16 * 1024;
const MAX_ARGUMENTS: usize = 16 * 1024;
const MAX_EXPANSION: usize = 64 * 1024;

pub fn catalog(cwd: &Path, config_dir: &Path) -> Result<ProjectCommandCatalog> {
    let settings = Settings::load(config_dir);
    let mut catalog = load(cwd, &settings.config.project_compatibility)?.0;
    let problems = settings.project_problems().map(ToString::to_string);
    catalog.diagnostics.extend(problems);
    Ok(catalog)
}

/// Reload trust, workspace identity and templates on every invocation. A catalog
/// is not a grant, and a previously valid entry is not an execution capability.
pub fn expand(cwd: &Path, config_dir: &Path, intent: &ProjectCommandIntent) -> Result<String> {
    let grants = Settings::load(config_dir).config.project_compatibility;
    expand_with_grants(cwd, &grants, intent)
}

fn expand_with_grants(
    cwd: &Path,
    grants: &[ProjectCompatibility],
    intent: &ProjectCommandIntent,
) -> Result<String> {
    ensure!(
        intent.arguments.len() <= MAX_ARGUMENTS,
        "project command arguments exceed byte limit"
    );
    let (catalog, bodies, enumeration_incomplete) = load(cwd, grants)?;
    ensure!(
        catalog.root == intent.root,
        "project command workspace changed; refresh catalog"
    );
    ensure!(
        !enumeration_incomplete,
        "project command catalog has an incompletely enumerated source: {}",
        catalog.diagnostics.join("; ")
    );
    let body = bodies.get(&intent.name).with_context(|| {
        format!(
            "project command {} unavailable or untrusted: {}",
            intent.name,
            catalog.diagnostics.join("; ")
        )
    })?;
    // Replacement is literal and single-pass: argument text is never parsed.
    let count = body.matches("$ARGUMENTS").count();
    let size = body
        .len()
        .saturating_sub(count * "$ARGUMENTS".len())
        .saturating_add(count.saturating_mul(intent.arguments.len()));
    ensure!(
        size <= MAX_EXPANSION,
        "project command expansion exceeds byte limit"
    );
    Ok(body.replace("$ARGUMENTS", &intent.arguments))
}

fn load(
    cwd: &Path,
    grants: &[ProjectCompatibility],
) -> Result<(ProjectCommandCatalog, BTreeMap<String, String>, bool)> {
    let project = ProjectInstructions::resolve(cwd, grants)?;
    let mut catalog = ProjectCommandCatalog {
        root: project.root.to_string_lossy().into_owned(),
        ..Default::default()
    };
    let mut incomplete_source = false;
    let mut candidates: BTreeMap<String, Vec<(ProjectCommandEntry, Result<String>)>> =
        BTreeMap::new();
    for (source, relative, label) in [
        (ProjectSource::Claude, ".claude/commands", "Claude"),
        (ProjectSource::Opencode, ".opencode/commands", "OpenCode"),
    ] {
        if !project.sources.contains(&source) {
            continue;
        }
        let dir = project.root.join(relative);
        let parent = dir.parent().unwrap();
        // Inspect the source parent first: metadata on the child follows
        // intermediate symlinks, so a dangling or linked parent could otherwise
        // disguise a failed source as a compatible missing optional directory.
        let parent_meta = match fs::symlink_metadata(parent) {
            Ok(meta) => Some(meta),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => {
                incomplete_source = true;
                catalog
                    .diagnostics
                    .push(format!("{label} {relative}: {error}"));
                continue;
            }
        };
        if let Some(meta) = &parent_meta {
            if !meta.is_dir() || meta.file_type().is_symlink() {
                incomplete_source = true;
                catalog.diagnostics.push(format!(
                    "{label} {relative}: expected unlinked command directory"
                ));
                continue;
            }
        }
        // A missing optional directory is compatible only when both its parent
        // and its absence are established before scanning. Any later NotFound is
        // a partial scan.
        let initial_dir_meta = match fs::symlink_metadata(&dir) {
            Ok(meta) => Some(meta),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => {
                incomplete_source = true;
                catalog
                    .diagnostics
                    .push(format!("{label} {relative}: {error}"));
                continue;
            }
        };
        let Some(initial_dir_meta) = initial_dir_meta else {
            continue;
        };
        let scan = || -> Result<Vec<std::path::PathBuf>> {
            // Do not enumerate linked directories. Actual file reads use the
            // descriptor-anchored, no-follow instruction reader as well.
            // Parent metadata was validated before checking whether the optional
            // child directory exists. Recheck it to detect replacement before scan.
            let current_parent_meta = fs::symlink_metadata(parent)?;
            ensure!(
                current_parent_meta.is_dir() && !current_parent_meta.file_type().is_symlink(),
                "expected unlinked command directory"
            );
            ensure!(
                initial_dir_meta.is_dir() && !initial_dir_meta.file_type().is_symlink(),
                "expected unlinked command directory"
            );
            let mut paths = Vec::new();
            for entry in fs::read_dir(&dir)?.take(MAX_FILES + 1) {
                paths.push(entry?.path());
            }
            ensure!(
                paths.len() <= MAX_FILES,
                "command directory exceeds {MAX_FILES} entries"
            );
            paths.sort();
            Ok(paths)
        };
        let paths = match scan() {
            Ok(paths) => paths,
            Err(error) => {
                incomplete_source = true;
                catalog
                    .diagnostics
                    .push(format!("{label} {relative}: {error:#}"));
                continue;
            }
        };
        for path in paths {
            if path.extension().is_none_or(|ext| ext != "md") {
                continue;
            }
            let origin = format!("{label} {}", path.strip_prefix(&project.root)?.display());
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                catalog
                    .diagnostics
                    .push(format!("{origin}: invalid command name"));
                continue;
            };
            if stem.is_empty()
                || !stem
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
                || stem.len() > 64
            {
                catalog
                    .diagnostics
                    .push(format!("{origin}: invalid command name"));
                continue;
            }
            let name = format!("/{stem}");
            if NATIVE_SLASH_NAMES.contains(&name.as_str()) {
                continue;
            }
            let parsed = (|| {
                let file = project
                    .open(Some(source), &path)?
                    .context("command disappeared")?;
                let (text, truncated) = file.read(MAX_TEMPLATE)?;
                ensure!(!truncated, "template exceeds {MAX_TEMPLATE} bytes");
                parse(&text.replace("\r\n", "\n"))
            })();
            let (description, body) = match parsed {
                Ok((desc, body)) => (desc, Ok(body)),
                Err(error) => (String::new(), Err(error)),
            };
            candidates.entry(name.clone()).or_default().push((
                ProjectCommandEntry {
                    name,
                    source: origin,
                    description,
                },
                body,
            ));
        }
    }
    let mut bodies = BTreeMap::new();
    for (name, entries) in candidates {
        if entries.len() != 1 {
            catalog.diagnostics.push(format!(
                "duplicate project command {name}: {}",
                entries
                    .iter()
                    .map(|(entry, _)| entry.source.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
            continue;
        }
        for (entry, result) in entries {
            match result {
                Ok(body) => {
                    bodies.insert(name.clone(), body);
                    catalog.commands.push(entry);
                }
                Err(error) => catalog
                    .diagnostics
                    .push(format!("{}: {error:#}", entry.source)),
            }
        }
    }
    if incomplete_source {
        // Keep diagnostics visible, but do not advertise entries that invocation
        // must reject because combined source uniqueness is unknown.
        catalog.commands.clear();
        bodies.clear();
    }
    Ok((catalog, bodies, incomplete_source))
}

fn parse(text: &str) -> Result<(String, String)> {
    let (description, body) = if let Some(rest) = text.strip_prefix("---\n") {
        let (metadata, body) = rest
            .split_once("\n---\n")
            .context("unterminated frontmatter")?;
        let mut description = None;
        for line in metadata.lines() {
            let value = line
                .strip_prefix("description:")
                .context("unsupported metadata; only description is allowed")?
                .trim();
            ensure!(
                description.is_none() && !value.is_empty() && value.len() <= 256,
                "invalid description"
            );
            // This is a literal one-line subset, not a YAML interpreter.
            ensure!(
                !value.starts_with(['|', '>', '&', '*', '{', '[', '!']),
                "unsupported description syntax"
            );
            let literal = if value.starts_with(['\'', '"']) {
                let quote = value.chars().next().unwrap();
                value
                    .strip_prefix(quote)
                    .and_then(|v| v.strip_suffix(quote))
                    .context("unclosed description quote")?
            } else {
                value
            };
            ensure!(!literal.is_empty(), "empty description");
            description = Some(literal.to_owned());
        }
        (description.unwrap_or_default(), body)
    } else {
        ensure!(!text.starts_with("---"), "malformed frontmatter");
        (String::new(), text)
    };
    ensure!(!body.trim().is_empty(), "empty template");
    // Refuse foreign shell interpolation and includes rather than silently
    // treating unsupported executable syntax as supported prompt semantics.
    if body.contains("!`") || body.contains("$(") || body.contains('@') || body.contains("${") {
        bail!("unsupported shell expansion or file include syntax");
    }
    let without_arguments = body.replace("$ARGUMENTS", "");
    ensure!(
        !without_arguments.contains('$'),
        "only literal $ARGUMENTS substitution is supported"
    );
    Ok((description, body.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{ProjectCompatibility, ProjectSource};

    #[test]
    fn expand_loads_project_compatibility_from_config_dir() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("project");
        let config_dir = temp.path().join("config");
        fs::create_dir_all(root.join(".git")).unwrap();
        fs::create_dir_all(root.join(".claude/commands")).unwrap();
        fs::create_dir(&config_dir).unwrap();
        fs::write(root.join(".claude/commands/deploy.md"), "deploy $ARGUMENTS").unwrap();
        let root = root.canonicalize().unwrap();
        let grants = vec![ProjectCompatibility {
            root: root.clone(),
            sources: vec![ProjectSource::Claude],
        }];
        grant_claude(&config_dir, &root);
        let intent = ProjectCommandIntent {
            root: root.to_string_lossy().into_owned(),
            name: "/deploy".into(),
            arguments: "production".into(),
        };

        assert_eq!(
            expand(&root, &config_dir, &intent).unwrap(),
            expand_with_grants(&root, &grants, &intent).unwrap()
        );
    }

    fn grant_claude(config_dir: &Path, root: &Path) {
        let grant = format!("[[project_compatibility]]\nroot = {root:?}\nsources = ['claude']\n");
        fs::write(config_dir.join("ocean.toml"), grant).unwrap();
    }

    fn catalog_fixture(temp: &Path) -> (std::path::PathBuf, std::path::PathBuf) {
        let root = temp.join("project");
        let config_dir = temp.join("config");
        fs::create_dir_all(root.join(".git")).unwrap();
        fs::create_dir_all(root.join(".claude/commands")).unwrap();
        fs::create_dir(&config_dir).unwrap();
        fs::write(root.join(".claude/commands/deploy.md"), "deploy $ARGUMENTS").unwrap();
        (root.canonicalize().unwrap(), config_dir)
    }

    #[test]
    fn catalog_lists_commands_for_granted_root() {
        let temp = tempfile::tempdir().unwrap();
        let (root, config_dir) = catalog_fixture(temp.path());
        grant_claude(&config_dir, &root);

        let catalog = catalog(&root, &config_dir).unwrap();

        assert_eq!(catalog.root, root.to_string_lossy());
        let names: Vec<_> = catalog.commands.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["/deploy"]);
        let intent = ProjectCommandIntent {
            root: catalog.root.clone(),
            name: names[0].into(),
            arguments: "production".into(),
        };
        assert_eq!(
            expand(&root, &config_dir, &intent).unwrap(),
            "deploy production"
        );
    }

    #[test]
    fn catalog_lists_nothing_without_grant() {
        let temp = tempfile::tempdir().unwrap();
        let (root, config_dir) = catalog_fixture(temp.path());

        assert!(catalog(&root, &config_dir).unwrap().commands.is_empty());
    }

    #[test]
    fn catalog_says_why_a_broken_config_grants_nothing() {
        let temp = tempfile::tempdir().unwrap();
        let (root, config_dir) = catalog_fixture(temp.path());
        grant_claude(&config_dir, &root);
        let good = fs::read_to_string(config_dir.join("ocean.toml")).unwrap();
        for (text, expected) in [
            (format!("{good}not = [valid"), "ocean.toml"),
            (good.replace("claude", "clod"), "project_compatibility"),
        ] {
            fs::write(config_dir.join("ocean.toml"), text).unwrap();
            let catalog = catalog(&root, &config_dir).unwrap();
            assert!(catalog.commands.is_empty());
            assert!(catalog.diagnostics[0].starts_with(expected));
            let intent = ProjectCommandIntent {
                root: catalog.root,
                name: "/deploy".into(),
                arguments: String::new(),
            };
            assert!(expand(&root, &config_dir, &intent).is_err());
        }
    }

    #[test]
    fn expand_rejects_oversized_arguments() {
        let temp = tempfile::tempdir().unwrap();
        let intent = ProjectCommandIntent {
            root: String::new(),
            name: String::new(),
            arguments: "x".repeat(MAX_ARGUMENTS + 1),
        };

        assert!(expand(temp.path(), temp.path(), &intent).is_err());
    }

    #[test]
    fn incomplete_granted_source_refuses_command_from_other_source() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        fs::create_dir(root.join(".git")).unwrap();
        fs::create_dir_all(root.join(".claude/commands")).unwrap();
        fs::create_dir_all(root.join(".opencode/commands")).unwrap();
        fs::write(root.join(".claude/commands/deploy.md"), "deploy").unwrap();
        for index in 0..=MAX_FILES {
            fs::write(root.join(format!(".opencode/commands/{index}.md")), "x").unwrap();
        }
        let root = root.canonicalize().unwrap();
        let grants = [ProjectCompatibility {
            root: root.clone(),
            sources: vec![ProjectSource::Claude, ProjectSource::Opencode],
        }];
        let intent = ProjectCommandIntent {
            root: root.to_string_lossy().into_owned(),
            name: "/deploy".into(),
            arguments: String::new(),
        };
        let (catalog, bodies, incomplete) = load(&root, &grants).unwrap();
        assert!(incomplete);
        assert!(catalog
            .diagnostics
            .iter()
            .any(|item| item.contains("exceeds 128")));
        assert!(catalog.commands.is_empty());
        assert!(!bodies.contains_key("/deploy"));
        assert!(expand_with_grants(&root, &grants, &intent).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn dangling_granted_source_parent_is_not_a_missing_optional_directory() {
        use std::os::unix::fs::symlink;

        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        fs::create_dir(root.join(".git")).unwrap();
        fs::create_dir_all(root.join(".claude/commands")).unwrap();
        fs::write(root.join(".claude/commands/deploy.md"), "deploy").unwrap();
        symlink(root.join("missing-target"), root.join(".opencode")).unwrap();
        let root = root.canonicalize().unwrap();
        let grants = [ProjectCompatibility {
            root: root.clone(),
            sources: vec![ProjectSource::Claude, ProjectSource::Opencode],
        }];
        let intent = ProjectCommandIntent {
            root: root.to_string_lossy().into_owned(),
            name: "/deploy".into(),
            arguments: String::new(),
        };
        let (catalog, bodies, incomplete) = load(&root, &grants).unwrap();
        assert!(incomplete);
        assert!(catalog.commands.is_empty());
        assert!(bodies.is_empty());
        assert!(expand_with_grants(&root, &grants, &intent).is_err());
    }

    #[test]
    fn incomplete_source_blocks_both_source_orders_but_missing_optional_source_does_not() {
        for (overflow_source, valid_source) in [
            (".opencode/commands", ".claude/commands"),
            (".claude/commands", ".opencode/commands"),
        ] {
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path();
            fs::create_dir(root.join(".git")).unwrap();
            fs::create_dir_all(root.join(".claude/commands")).unwrap();
            fs::create_dir_all(root.join(".opencode/commands")).unwrap();
            fs::write(root.join(valid_source).join("deploy.md"), "deploy").unwrap();
            for index in 0..=MAX_FILES {
                fs::write(root.join(overflow_source).join(format!("{index}.md")), "x").unwrap();
            }
            let root = root.canonicalize().unwrap();
            let grants = [ProjectCompatibility {
                root: root.clone(),
                sources: vec![ProjectSource::Claude, ProjectSource::Opencode],
            }];
            let intent = ProjectCommandIntent {
                root: root.to_string_lossy().into_owned(),
                name: "/deploy".into(),
                arguments: String::new(),
            };
            assert!(expand_with_grants(&root, &grants, &intent).is_err());
        }

        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        fs::create_dir(root.join(".git")).unwrap();
        fs::create_dir_all(root.join(".claude/commands")).unwrap();
        fs::write(root.join(".claude/commands/deploy.md"), "deploy").unwrap();
        let root = root.canonicalize().unwrap();
        let grants = [ProjectCompatibility {
            root: root.clone(),
            sources: vec![ProjectSource::Claude, ProjectSource::Opencode],
        }];
        let intent = ProjectCommandIntent {
            root: root.to_string_lossy().into_owned(),
            name: "/deploy".into(),
            arguments: String::new(),
        };
        assert!(expand_with_grants(&root, &grants, &intent).is_ok());
    }

    #[test]
    fn entry_diagnostics_do_not_block_unrelated_commands() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        fs::create_dir(root.join(".git")).unwrap();
        fs::create_dir_all(root.join(".claude/commands")).unwrap();
        fs::write(root.join(".claude/commands/good.md"), "good").unwrap();
        fs::write(root.join(".claude/commands/Bad.md"), "bad").unwrap();
        let root = root.canonicalize().unwrap();
        let grants = [ProjectCompatibility {
            root: root.clone(),
            sources: vec![ProjectSource::Claude],
        }];
        let intent = ProjectCommandIntent {
            root: root.to_string_lossy().into_owned(),
            name: "/good".into(),
            arguments: String::new(),
        };
        assert!(expand_with_grants(&root, &grants, &intent).is_ok());
    }
}
