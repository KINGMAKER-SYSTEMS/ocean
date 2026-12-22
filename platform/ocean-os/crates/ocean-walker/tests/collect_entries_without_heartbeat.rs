use std::{fs, path::PathBuf};

use ocean_walker::{collect_entries_without_heartbeat, FileType, WalkBackend, WalkOptions};

struct TempTree(PathBuf);

impl TempTree {
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!(
            "ocean-walker-no-heartbeat-{name}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("sub")).expect("create subdirectory");
        for path in ["b.txt", "a.txt", "sub/inner.txt", ".hidden"] {
            fs::write(root.join(path), "fixture").expect("write fixture file");
        }
        Self(root)
    }
}

impl Drop for TempTree {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn paths(options: WalkOptions, tree: &TempTree) -> Vec<String> {
    collect_entries_without_heartbeat(&tree.0, options)
        .expect("collect entries")
        .entries
        .into_iter()
        .map(|entry| entry.display_path)
        .collect()
}

#[test]
fn fresh_backend_with_zero_cache_age() {
    let tree = TempTree::new("fresh");
    let collected = collect_entries_without_heartbeat(&tree.0, WalkOptions::default())
        .expect("collect entries");
    assert_eq!(collected.backend, WalkBackend::Fresh);
    assert_eq!(collected.cache_age_ms, 0);
}

#[test]
fn entries_are_relative_kinded_and_sorted() {
    let tree = TempTree::new("sorted");
    let collected = collect_entries_without_heartbeat(&tree.0, WalkOptions::default())
        .expect("collect entries");
    let listed: Vec<_> = collected
        .entries
        .iter()
        .map(|entry| entry.display_path.as_str())
        .collect();
    assert_eq!(
        listed,
        [".hidden", "a.txt", "b.txt", "sub", "sub/inner.txt"]
    );
    let sub = collected
        .entries
        .iter()
        .find(|entry| entry.display_path == "sub")
        .expect("sub entry");
    assert_eq!(sub.file_type, FileType::Dir);
    let a = collected
        .entries
        .iter()
        .find(|entry| entry.display_path == "a.txt")
        .expect("a.txt entry");
    assert_eq!(a.file_type, FileType::File);
}

#[test]
fn root_is_emitted_only_when_requested() {
    let tree = TempTree::new("root");
    let without_root = paths(WalkOptions::default(), &tree);
    assert_eq!(without_root.len(), 5);
    let options = WalkOptions {
        emit_root: true,
        min_depth: 0,
        ..WalkOptions::default()
    };
    let with_root = paths(options, &tree);
    assert_eq!(with_root.len(), 6);
    assert!(with_root[0].is_empty(), "root sorts first: {with_root:?}");
}

#[test]
fn hidden_entries_follow_include_hidden() {
    let tree = TempTree::new("hidden");
    assert!(paths(WalkOptions::default(), &tree).contains(&".hidden".to_owned()));
    let options = WalkOptions {
        include_hidden: false,
        ..WalkOptions::default()
    };
    assert_eq!(
        paths(options, &tree),
        ["a.txt", "b.txt", "sub", "sub/inner.txt"]
    );
}

#[test]
fn missing_root_returns_error() {
    let tree = TempTree::new("missing");
    let missing = tree.0.join("does-not-exist");
    assert!(collect_entries_without_heartbeat(&missing, WalkOptions::default()).is_err());
}
