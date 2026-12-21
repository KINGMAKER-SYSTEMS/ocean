use std::{fs, path::PathBuf};

use ocean_walker::{WalkFilter, WalkRequest};

struct TempTree(PathBuf);

impl TempTree {
    fn new(name: &str) -> Self {
        let root =
            std::env::temp_dir().join(format!("ocean-walker-filter-{name}-{}", std::process::id()));
        fs::create_dir(&root).expect("create temporary root");
        let tree = Self(root);
        for dir in ["src", "empty", "node_modules/pkg"] {
            fs::create_dir_all(tree.0.join(dir)).expect("create fixture directory");
        }
        for (path, bytes) in [
            ("src/small.txt", &b"123"[..]),
            ("src/at-limit.txt", &b"1234"[..]),
            ("large.txt", &b"12345"[..]),
            ("node_modules/pkg/index.js", &b"// package"[..]),
        ] {
            fs::write(tree.0.join(path), bytes).expect("write fixture file");
        }
        tree
    }

    fn paths(&self, filter: WalkFilter) -> Vec<String> {
        let mut paths: Vec<_> = WalkRequest::new(&self.0)
            .filter(filter)
            .collect()
            .expect("collect filtered entries")
            .entries
            .into_iter()
            .map(|entry| entry.display_path)
            .collect();
        paths.sort_unstable();
        paths
    }
}

impl Drop for TempTree {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn dirs_only_yields_only_directories() {
    let tree = TempTree::new("dirs-only");
    assert_eq!(
        tree.paths(WalkFilter::dirs_only()),
        ["empty", "node_modules", "node_modules/pkg", "src"]
    );
}

#[test]
fn max_file_size_keeps_files_at_or_below_the_limit() {
    let tree = TempTree::new("max-size");
    assert_eq!(
        tree.paths(WalkFilter::files_only().max_file_size(4)),
        ["src/at-limit.txt", "src/small.txt"]
    );
}

#[test]
fn node_modules_are_included_only_when_mentioned() {
    let tree = TempTree::new("node-modules");
    assert_eq!(
        tree.paths(WalkFilter::all().node_modules_unless_mentioned(false)),
        [
            "empty",
            "large.txt",
            "src",
            "src/at-limit.txt",
            "src/small.txt"
        ]
    );
    assert_eq!(
        tree.paths(WalkFilter::all().node_modules_unless_mentioned(true)),
        [
            "empty",
            "large.txt",
            "node_modules",
            "node_modules/pkg",
            "node_modules/pkg/index.js",
            "src",
            "src/at-limit.txt",
            "src/small.txt",
        ]
    );
}
