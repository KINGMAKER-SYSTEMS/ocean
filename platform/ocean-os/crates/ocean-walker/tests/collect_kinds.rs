use std::{fs, path::PathBuf};

use ocean_walker::{invalidate_path, CollectedEntry, WalkRequest};

struct TempTree(PathBuf);

impl TempTree {
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!(
            "ocean-walker-collect-{name}-{}",
            std::process::id()
        ));
        fs::create_dir(&root).expect("create temporary root");
        let tree = Self(root);
        fs::create_dir_all(tree.0.join("src/nested")).expect("create nested directories");
        fs::create_dir(tree.0.join("empty")).expect("create empty directory");
        for path in ["root.txt", "src/main.rs", "src/nested/data.txt"] {
            fs::write(tree.0.join(path), "fixture").expect("write fixture file");
        }
        tree
    }

    fn request(&self) -> WalkRequest {
        WalkRequest::new(&self.0).cache(true)
    }
}

impl Drop for TempTree {
    fn drop(&mut self) {
        invalidate_path(&self.0);
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn sorted_paths(entries: Vec<CollectedEntry>) -> Vec<String> {
    let mut paths: Vec<_> = entries
        .into_iter()
        .map(|entry| entry.display_path)
        .collect();
    paths.sort_unstable();
    paths
}

#[test]
fn collect_files_returns_only_files() {
    let tree = TempTree::new("files");
    let files = tree.request().collect_files().expect("collect files");
    assert_eq!(
        sorted_paths(files),
        ["root.txt", "src/main.rs", "src/nested/data.txt"]
    );
}

#[test]
fn collect_dirs_returns_only_directories() {
    let tree = TempTree::new("dirs");
    let dirs = tree.request().collect_dirs().expect("collect directories");
    assert_eq!(sorted_paths(dirs), ["empty", "src", "src/nested"]);
}
