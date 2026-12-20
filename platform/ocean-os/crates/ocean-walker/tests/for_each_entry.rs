use std::{convert::Infallible, fs, path::PathBuf};

use ocean_walker::{WalkDecision, WalkError, WalkRequest, WalkStatus};

struct TempTree(PathBuf);

impl TempTree {
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!(
            "ocean-walker-for-each-{name}-{}",
            std::process::id()
        ));
        fs::create_dir(&root).expect("create temporary root");
        let tree = Self(root);
        fs::create_dir_all(tree.0.join("src/nested")).expect("create nested directories");
        for path in ["root.txt", "src/main.rs", "src/nested/data.txt"] {
            fs::write(tree.0.join(path), "fixture").expect("write fixture file");
        }
        tree
    }

    fn request(&self) -> WalkRequest {
        WalkRequest::new(&self.0)
    }
}

impl Drop for TempTree {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn include_visits_every_entry() {
    let tree = TempTree::new("include");
    let mut paths = Vec::new();
    let status = tree
        .request()
        .for_each_entry(|entry| {
            paths.push(entry.display_relative_path.to_owned());
            Ok::<_, Infallible>(WalkDecision::Include)
        })
        .expect("walk all entries");

    assert_eq!(status, WalkStatus::Complete);
    paths.sort_unstable();
    assert_eq!(
        paths,
        [
            "root.txt",
            "src",
            "src/main.rs",
            "src/nested",
            "src/nested/data.txt"
        ]
    );
}

#[test]
fn skip_excludes_one_file_but_keeps_siblings() {
    let tree = TempTree::new("skip");
    let mut paths = Vec::new();
    let mut skipped = 0;
    let status = tree
        .request()
        .for_each_entry(|entry| {
            // The skipped entry reaches the callback but is not kept by it.
            if entry.display_relative_path == "src/main.rs" {
                skipped += 1;
                return Ok::<_, Infallible>(WalkDecision::Skip);
            }
            paths.push(entry.display_relative_path.to_owned());
            Ok(WalkDecision::Include)
        })
        .expect("walk with a skipped file");

    assert_eq!(status, WalkStatus::Complete);
    assert_eq!(skipped, 1);
    paths.sort_unstable();
    assert_eq!(
        paths,
        ["root.txt", "src", "src/nested", "src/nested/data.txt"]
    );
}

#[test]
fn skip_descend_excludes_directory_and_prunes_descendants() {
    let tree = TempTree::new("skip-descend");
    let mut paths = Vec::new();
    let mut pruned = 0;
    let status = tree
        .request()
        .for_each_entry(|entry| {
            if entry.display_relative_path == "src" {
                pruned += 1;
                return Ok::<_, Infallible>(WalkDecision::SkipDescend);
            }
            paths.push(entry.display_relative_path.to_owned());
            Ok(WalkDecision::Include)
        })
        .expect("walk with a pruned directory");

    assert_eq!(status, WalkStatus::Complete);
    assert_eq!(pruned, 1);
    assert_eq!(paths, ["root.txt"]);
}

#[test]
fn stop_ends_traversal_after_one_visit() {
    let tree = TempTree::new("stop");
    let mut visits = 0;
    let status = tree
        .request()
        .for_each_entry(|_| {
            visits += 1;
            Ok::<_, Infallible>(WalkDecision::Stop)
        })
        .expect("stop traversal");

    assert_eq!(status, WalkStatus::Stopped);
    assert_eq!(visits, 1);
}

#[test]
fn closure_error_is_returned() {
    let tree = TempTree::new("error");
    let result = tree.request().for_each_entry(|_| Err("visitor failed"));

    assert!(matches!(
        result,
        Err(WalkError::Interrupted("visitor failed"))
    ));
}
