use std::{fs, path::PathBuf};

use ocean_walker::{WalkFilter, WalkRequest};

struct TempTree(PathBuf);

impl TempTree {
    fn new(case: &str) -> Self {
        let root =
            std::env::temp_dir().join(format!("ocean-walker-limit-{case}-{}", std::process::id()));
        fs::create_dir(&root).expect("create temporary root");
        let tree = Self(root);
        // The walker must pass a filtered directory before reaching any files.
        let nested = tree.0.join("nested");
        fs::create_dir(&nested).expect("create nested directory");
        for i in 0..10 {
            fs::write(nested.join(format!("{i}.txt")), "fixture").expect("write fixture file");
        }
        tree
    }

    fn files(&self) -> WalkRequest {
        WalkRequest::new(&self.0).filter(WalkFilter::files_only())
    }
}

impl Drop for TempTree {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn limit_counts_only_matching_files() {
    let tree = TempTree::new("three");
    let result = tree.files().limit(3).collect().expect("collect files");
    assert_eq!(result.entries.len(), 3);
    assert!(result
        .entries
        .iter()
        .all(|entry| entry.display_path.ends_with(".txt")));
}

#[test]
fn zero_limit_returns_no_entries() {
    let tree = TempTree::new("zero");
    let result = tree.files().limit(0).collect().expect("collect files");
    assert!(result.entries.is_empty());
}

#[test]
fn no_limit_clears_an_earlier_limit() {
    let tree = TempTree::new("reset");
    let result = tree
        .files()
        .limit(3)
        .no_limit()
        .collect()
        .expect("collect files");
    assert_eq!(result.entries.len(), 10);
}

#[test]
fn limit_larger_than_tree_returns_all_files() {
    let tree = TempTree::new("large");
    let result = tree.files().limit(20).collect().expect("collect files");
    assert_eq!(result.entries.len(), 10);
}
