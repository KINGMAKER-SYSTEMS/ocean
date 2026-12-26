//! Repository documentation and workspace-index integrity checks.
//! Dependency-free so documentation validation cannot burden production crates.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::ExitCode;

use crate::file_sizes;
use crate::ignored_tests;
use crate::paths::workspace_root;

#[derive(Debug, Default, PartialEq, Eq)]
pub struct CheckStats {
    pub packages: usize,
    pub markdown_files: usize,
    pub local_links: usize,
    pub ignored_tests: usize,
    /// Files with a number in [`file_sizes::LIST`] that can fall, and to what.
    pub shorter_files: Vec<String>,
}

pub fn run(args: &[String]) -> ExitCode {
    let root = workspace_root();
    let sizes_before = match args {
        // A copy of the files alone has no origin/main.
        [] => file_sizes::list_on(&root, "origin/main").or_else(|error| {
            println!(
                "docs-check: {} was not compared with origin/main: {error}",
                file_sizes::LIST
            );
            Ok(String::new())
        }),
        [flag, main] if flag == "--main" => file_sizes::list_on(&root, main),
        _ => Err("expected nothing or --main <commit>".into()),
    };
    let sizes_before = match sizes_before {
        Ok(list) => list,
        Err(error) => {
            eprintln!("docs-check: {error}");
            return ExitCode::FAILURE;
        }
    };
    match check_repo(&root, &sizes_before) {
        Ok(stats) => {
            for file in &stats.shorter_files {
                println!("docs-check: {} can now say: {file}", file_sizes::LIST);
            }
            println!(
                "docs-check: PASS ({} packages, {} active Markdown files, {} local links, {} ignored tests)",
                stats.packages, stats.markdown_files, stats.local_links, stats.ignored_tests
            );
            ExitCode::SUCCESS
        }
        Err(errors) => {
            eprintln!("docs-check: FAILED ({} issue(s))", errors.len());
            for error in errors {
                eprintln!("  - {error}");
            }
            ExitCode::FAILURE
        }
    }
}

/// `sizes_before` is [`file_sizes::LIST`] on the main branch.
pub fn check_repo(root: &Path, sizes_before: &str) -> Result<CheckStats, Vec<String>> {
    let mut errors = Vec::new();
    let cargo = read(&root.join("Cargo.toml"), &mut errors);
    let members = parse_array(&cargo, "members");
    let defaults = parse_array(&cargo, "default-members");
    if members.is_empty() {
        errors.push("Cargo.toml workspace members could not be parsed".into());
    }
    if !workspace_publish_is_disabled(&cargo) {
        errors.push("Cargo.toml [workspace.package] must set publish = false".into());
    }

    let package_names = names_for_member_paths(root, &members, &mut errors);
    check_member_publish(root, &members, &mut errors);
    let index = read(&root.join("crates/AGENTS.md"), &mut errors);
    let indexed_names = parse_index_packages(&index);
    compare_sets(
        "workspace package index",
        &package_names,
        &indexed_names,
        &mut errors,
    );

    let default_names = names_for_member_paths(root, &defaults, &mut errors);
    let non_default_section = section(&index, "## Non-default Members");
    for name in package_names.difference(&default_names) {
        if !non_default_section.contains(&format!("`{name}`")) {
            errors.push(format!(
                "non-default package `{name}` has no rationale in crates/AGENTS.md"
            ));
        }
    }

    if !read(&root.join("AGENTS.md"), &mut errors).contains("crates/AGENTS.md") {
        errors.push("root AGENTS.md does not point to crates/AGENTS.md".into());
    }

    let mut sources = Vec::new();
    collect_files(root, root, "rs", &mut sources, &mut errors);
    let mut ignored = BTreeSet::new();
    for path in &sources {
        let source = read(path, &mut errors);
        let names = ignored_tests::ignored_in(&source).into_iter();
        ignored.extend(names.map(|name| format!("{}::{name}", display(root, path))));
    }
    let list = read(&root.join(ignored_tests::LIST), &mut errors);
    ignored_tests::check(&list, &ignored, &mut errors);

    let list = read(&root.join(file_sizes::LIST), &mut errors);
    let lines_of = |path: &str| {
        let text = fs::read_to_string(root.join(path)).ok()?;
        Some(text.lines().count())
    };
    let shorter_files = file_sizes::check(&list, sizes_before, lines_of, &mut errors);

    let mut markdown = Vec::new();
    collect_files(root, root, "md", &mut markdown, &mut errors);
    markdown.retain(|path| !path.ends_with("events.md"));
    let mut local_links = 0;
    for path in &markdown {
        let text = read(path, &mut errors);
        for target in markdown_targets(&text) {
            if is_external_target(&target) {
                continue;
            }
            if target.contains(".agentarchive") {
                errors.push(format!(
                    "{} links into opt-in .agentarchive: {target}",
                    display(root, path)
                ));
                continue;
            }
            let path_part = target.split('#').next().unwrap_or("");
            if path_part.is_empty() || Path::new(path_part).is_absolute() {
                continue;
            }
            let candidate = normalize(&path.parent().unwrap_or(root).join(path_part));
            if !candidate.starts_with(root) {
                continue;
            }
            local_links += 1;
            if !candidate.exists() {
                errors.push(format!(
                    "{} has broken local link `{target}`",
                    display(root, path)
                ));
            }
        }
    }

    let stats = CheckStats {
        packages: package_names.len(),
        markdown_files: markdown.len(),
        local_links,
        ignored_tests: ignored.len(),
        shorter_files,
    };
    if errors.is_empty() {
        Ok(stats)
    } else {
        Err(errors)
    }
}

fn read(path: &Path, errors: &mut Vec<String>) -> String {
    match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) => {
            errors.push(format!("could not read {}: {error}", path.display()));
            String::new()
        }
    }
}

pub fn parse_array(input: &str, key: &str) -> Vec<String> {
    let mut values = Vec::new();
    let mut active = false;
    for raw in input.lines() {
        let line = raw.split('#').next().unwrap_or("").trim();
        if !active {
            let Some(rest) = line.strip_prefix(key) else {
                continue;
            };
            let rest = rest.trim_start();
            if !rest.starts_with('=') || !rest.contains('[') {
                continue;
            }
            active = true;
        }
        values.extend(quoted_values(line));
        if line.contains(']') {
            break;
        }
    }
    values
}

pub fn quoted_values(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = line;
    while let Some(start) = rest.find('"') {
        rest = &rest[start + 1..];
        let Some(end) = rest.find('"') else { break };
        out.push(rest[..end].to_string());
        rest = &rest[end + 1..];
    }
    out
}

pub fn package_name(manifest: &str) -> Option<String> {
    let mut in_package = false;
    for raw in manifest.lines() {
        let line = raw.split('#').next().unwrap_or("").trim();
        if line == "[package]" {
            in_package = true;
            continue;
        }
        if in_package && line.starts_with('[') {
            return None;
        }
        if in_package && line.starts_with("name") {
            return quoted_values(line).into_iter().next();
        }
    }
    None
}

pub fn toml_section<'a>(manifest: &'a str, heading: &str) -> &'a str {
    let Some(start) = manifest.find(heading) else {
        return "";
    };
    let tail = &manifest[start + heading.len()..];
    let end = tail
        .lines()
        .scan(0usize, |offset, line| {
            let start = *offset;
            *offset += line.len() + 1;
            Some((start, line))
        })
        .find_map(|(offset, line)| line.trim_start().starts_with('[').then_some(offset))
        .unwrap_or(tail.len());
    &tail[..end]
}

fn workspace_publish_is_disabled(manifest: &str) -> bool {
    toml_section(manifest, "[workspace.package]")
        .lines()
        .map(|line| line.split('#').next().unwrap_or("").trim())
        .any(|line| line == "publish = false")
}

fn package_publish_is_safe(manifest: &str) -> bool {
    let package = toml_section(manifest, "[package]");
    package.lines().any(|raw| {
        let compact: String = raw
            .split('#')
            .next()
            .unwrap_or("")
            .chars()
            .filter(|ch| !ch.is_whitespace())
            .collect();
        matches!(
            compact.as_str(),
            "publish=false" | "publish.workspace=true" | "publish={workspace=true}"
        )
    })
}

fn check_member_publish(root: &Path, members: &[String], errors: &mut Vec<String>) {
    for member in members {
        let manifest = root.join(member).join("Cargo.toml");
        let text = read(&manifest, errors);
        if !package_publish_is_safe(&text) {
            errors.push(format!(
                "{} must inherit workspace publish=false or set publish = false",
                display(root, &manifest)
            ));
        }
    }
}

fn names_for_member_paths(
    root: &Path,
    members: &[String],
    errors: &mut Vec<String>,
) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    for member in members {
        let manifest = root.join(member).join("Cargo.toml");
        let text = read(&manifest, errors);
        match package_name(&text) {
            Some(name) => {
                names.insert(name);
            }
            None => errors.push(format!(
                "{} has no [package] name",
                display(root, &manifest)
            )),
        }
    }
    names
}

fn parse_index_packages(index: &str) -> BTreeSet<String> {
    index
        .lines()
        .filter_map(|line| {
            let rest = line.strip_prefix("| `")?;
            let end = rest.find("` |")?;
            Some(rest[..end].to_string())
        })
        .collect()
}

pub fn compare_sets(
    label: &str,
    expected: &BTreeSet<String>,
    actual: &BTreeSet<String>,
    errors: &mut Vec<String>,
) {
    let missing: Vec<_> = expected.difference(actual).cloned().collect();
    let extra: Vec<_> = actual.difference(expected).cloned().collect();
    if !missing.is_empty() {
        errors.push(format!("{label} missing: {}", missing.join(", ")));
    }
    if !extra.is_empty() {
        errors.push(format!("{label} has unknown entries: {}", extra.join(", ")));
    }
}

fn section<'a>(input: &'a str, heading: &str) -> &'a str {
    let Some(start) = input.find(heading) else {
        return "";
    };
    let tail = &input[start + heading.len()..];
    let end = tail.find("\n## ").unwrap_or(tail.len());
    &tail[..end]
}

fn collect_files(
    root: &Path,
    dir: &Path,
    extension: &str,
    out: &mut Vec<PathBuf>,
    errors: &mut Vec<String>,
) {
    let Ok(entries) = fs::read_dir(dir) else {
        errors.push(format!("could not list {}", display(root, dir)));
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            let relative = path.strip_prefix(root).unwrap_or(&path);
            if excluded_dir(relative) {
                continue;
            }
            collect_files(root, &path, extension, out, errors);
        } else if path.extension().is_some_and(|value| value == extension) {
            out.push(path);
        }
    }
}

fn excluded_dir(relative: &Path) -> bool {
    let text = relative.to_string_lossy();
    text == ".git"
        || text == "target"
        || text.starts_with("target/")
        || text == ".pi-subagents"
        || text.starts_with(".pi-subagents/")
        || text == ".claude/worktrees"
        || text.starts_with(".claude/worktrees/")
        || text == ".agentignore"
        || text.starts_with(".agentignore/")
        || text == "docs/.agentarchive"
        || text.starts_with("docs/.agentarchive/")
}

fn markdown_targets(input: &str) -> Vec<String> {
    let inline = input
        .split("](")
        .skip(1)
        .filter_map(|tail| tail.split(')').next())
        .filter_map(link_destination);
    let references = input.lines().filter_map(reference_destination);
    inline.chain(references).collect()
}

fn link_destination(raw: &str) -> Option<String> {
    let raw = raw.trim();
    let target = if let Some(rest) = raw.strip_prefix('<') {
        rest.split('>').next().unwrap_or("")
    } else {
        raw.split_whitespace().next().unwrap_or("")
    };
    (!target.is_empty()).then(|| target.to_string())
}

fn reference_destination(line: &str) -> Option<String> {
    let line = line.trim_start();
    let rest = line.strip_prefix('[')?;
    let (label, destination) = rest.split_once("]:")?;
    // Footnote definitions use the same punctuation but contain prose rather
    // than a link destination.
    if label.starts_with('^') || label.is_empty() {
        return None;
    }
    link_destination(destination)
}

fn is_external_target(target: &str) -> bool {
    target.starts_with("http://")
        || target.starts_with("https://")
        || target.starts_with("mailto:")
        || target.starts_with("obsidian:")
        || target.starts_with('#')
}

fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn display(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoted_values_collects_only_complete_pairs() {
        assert!(quoted_values("members = []").is_empty());
        assert_eq!(quoted_values(r#"name = "alpha""#), ["alpha"]);
        assert_eq!(quoted_values(r#"["a", "b", "c"]"#), ["a", "b", "c"]);
        assert_eq!(quoted_values(r#"["a", "unfinished"#), ["a"]);
    }

    #[test]
    fn toml_section_stops_at_the_next_heading_or_end_of_input() {
        let manifest = "[a]\nx = 1\n[b]\ny = 2\n  [c]\nz = 3";
        assert_eq!(toml_section(manifest, "[missing]"), "");
        assert_eq!(toml_section(manifest, "[a]"), "\nx = 1\n");
        assert_eq!(toml_section(manifest, "[b]"), "\ny = 2\n");
        assert_eq!(toml_section(manifest, "[c]"), "\nz = 3");
    }

    #[test]
    fn link_destination_preserves_bracketed_spaces_and_skips_titles() {
        assert_eq!(link_destination("path").as_deref(), Some("path"));
        assert_eq!(link_destination("<a b.md>").as_deref(), Some("a b.md"));
        assert_eq!(link_destination(r#"path "title""#).as_deref(), Some("path"));
        assert_eq!(link_destination(" \t "), None);
    }

    #[test]
    fn reference_destination_requires_a_nonempty_link_label() {
        assert_eq!(reference_destination("[x]: path").as_deref(), Some("path"));
        assert_eq!(reference_destination("[^1]: note"), None);
        assert_eq!(reference_destination("[]: path"), None);
        assert_eq!(reference_destination("text [x]: path"), None);
    }

    #[test]
    fn is_external_target_distinguishes_schemes_and_anchors_from_paths() {
        for target in [
            "http://example.com",
            "https://example.com",
            "mailto:user@example.com",
            "obsidian://open",
            "#heading",
        ] {
            assert!(is_external_target(target), "{target}");
        }
        assert!(!is_external_target("guide.md"));
        assert!(!is_external_target("../guide.md#heading"));
    }

    #[test]
    fn normalize_collapses_dot_segments_and_ignores_excess_parents() {
        assert_eq!(normalize(Path::new("a/./b/../c")), Path::new("a/c"));
        assert_eq!(normalize(Path::new("a/../../c")), Path::new("c"));
    }

    #[test]
    fn parses_multiline_toml_arrays() {
        let input = r#"
[workspace]
members = [
  "crates/alpha",
  "xtask", # comment
]
default-members = ["crates/alpha"]
"#;
        assert_eq!(parse_array(input, "members"), ["crates/alpha", "xtask"]);
        assert_eq!(parse_array(input, "default-members"), ["crates/alpha"]);
    }

    #[test]
    fn enforces_workspace_and_member_non_publication() {
        let root = r#"
[workspace]
members = ["crates/alpha"]

[workspace.package]
publish = false
rust-version = "1.88"
"#;
        assert!(workspace_publish_is_disabled(root));

        assert!(package_publish_is_safe(
            "[package]\nname = \"alpha\"\npublish.workspace = true\n\n[dependencies]\npublish = \"1\"\n"
        ));
        assert!(package_publish_is_safe(
            "[package]\nname = \"xtask\"\npublish = false\n"
        ));
        assert!(!package_publish_is_safe(
            "[package]\nname = \"unsafe-default\"\n\n[dependencies]\n"
        ));
        assert!(!package_publish_is_safe(
            "[package]\nname = \"unsafe-registry\"\npublish = [\"crates-io\", \"workspace-true\"]\n"
        ));
    }

    #[test]
    fn parses_only_package_index_rows() {
        let input = "| Package | Role |\n| `ocean-core` | Core |\n| prose | text |\n";
        assert_eq!(
            parse_index_packages(input),
            BTreeSet::from(["ocean-core".to_string()])
        );
    }

    #[test]
    fn extracts_inline_and_reference_markdown_targets() {
        let input = "[local](../AGENTS.md) [web](https://example.com) [ref][core]\n\
                     [core]: <../crates/ocean-core/src/lib.rs> \"Core\"\n\
                     [^note]: prose, not a link\n";
        assert_eq!(
            markdown_targets(input),
            [
                "../AGENTS.md",
                "https://example.com",
                "../crates/ocean-core/src/lib.rs",
            ]
        );
    }

    fn sample_repo(tag: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "ocean-docs-check-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock after epoch")
                .as_nanos()
        ));
        fs::create_dir_all(root.join("crates/alpha/src")).expect("create crate");
        fs::create_dir_all(root.join("docs")).expect("create docs");
        fs::write(
            root.join("Cargo.toml"),
            "[workspace]\nmembers = [\"crates/alpha\"]\ndefault-members = [\"crates/alpha\"]\n\n[workspace.package]\npublish = false\n",
        )
        .expect("write workspace");
        fs::write(
            root.join("crates/alpha/Cargo.toml"),
            "[package]\nname = \"alpha\"\nversion = \"0.1.0\"\npublish.workspace = true\n",
        )
        .expect("write package");
        fs::write(
            root.join("crates/AGENTS.md"),
            "| Package | Role |\n|---|---|\n| `alpha` | fixture |\n\n## Non-default Members\n",
        )
        .expect("write index");
        fs::write(
            root.join("AGENTS.md"),
            "See [the package index](crates/AGENTS.md).\n",
        )
        .expect("write root contract");
        fs::write(root.join("docs/guide.md"), "See [root](../AGENTS.md).\n").expect("write guide");
        fs::write(
            root.join("crates/alpha/src/lib.rs"),
            "#[test]\n#[ignore]\nfn on_a_real_screen() {}\n",
        )
        .expect("write source");
        fs::write(
            root.join(ignored_tests::LIST),
            "crates/alpha/src/lib.rs::on_a_real_screen Needs a screen.\n",
        )
        .expect("write ignored tests");
        fs::write(root.join(file_sizes::LIST), "crates/alpha/src/lib.rs 4\n")
            .expect("write file sizes");
        root
    }

    #[test]
    fn repository_check_accepts_consistent_fixture() {
        let root = sample_repo("pass");
        let stats = check_repo(&root, "").expect("consistent fixture should pass");
        assert_eq!(stats.packages, 1);
        assert_eq!(stats.markdown_files, 3);
        assert_eq!(stats.local_links, 2);
        assert_eq!(stats.ignored_tests, 1);
        assert_eq!(stats.shorter_files, ["crates/alpha/src/lib.rs 3"]);
        fs::remove_dir_all(root).expect("remove fixture");
    }

    #[test]
    fn repository_check_reports_what_does_not_fit_the_code() {
        let root = sample_repo("fail");
        fs::write(
            root.join("crates/AGENTS.md"),
            "| Package | Role |\n|---|---|\n| `beta` | stale |\n\n## Non-default Members\n",
        )
        .expect("replace index");
        fs::write(
            root.join("docs/guide.md"),
            "[missing][m] [archive][a]\n[m]: missing.md\n[a]: ../docs/.agentarchive/old.md\n",
        )
        .expect("replace guide");
        fs::write(root.join(ignored_tests::LIST), "").expect("empty the ignored tests");

        fs::write(root.join(file_sizes::LIST), "crates/alpha/src/lib.rs 2\n")
            .expect("allow too few lines");

        let errors = check_repo(&root, "crates/alpha/src/lib.rs 1\n")
            .expect_err("drift must fail")
            .join("\n");
        assert!(errors.contains("workspace package index missing: alpha"));
        assert!(errors.contains("workspace package index has unknown entries: beta"));
        assert!(errors.contains("broken local link `missing.md`"));
        assert!(errors.contains("links into opt-in .agentarchive"));
        assert!(errors
            .contains("docs/ignored-tests.txt missing: crates/alpha/src/lib.rs::on_a_real_screen"));
        assert!(errors.contains("crates/alpha/src/lib.rs has 3 lines and may have 2"));
        assert!(errors.contains("a number may only fall"));
        fs::remove_dir_all(root).expect("remove fixture");
    }
}
