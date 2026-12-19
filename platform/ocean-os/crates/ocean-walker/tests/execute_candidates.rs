use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
};

use ocean_walker::{execute_candidates, FileCandidate, WalkRequest};

static NEXT_TEMP_TREE: AtomicUsize = AtomicUsize::new(0);

struct TempTree(PathBuf);

impl TempTree {
    fn new() -> Self {
        let sequence = NEXT_TEMP_TREE.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "ocean-walker-execute-candidates-{}-{sequence}",
            std::process::id()
        ));
        fs::create_dir(&root).expect("temporary root should be created");
        Self(root)
    }

    fn path(&self) -> &Path {
        &self.0
    }

    fn write(&self, relative: &str) {
        let path = self.0.join(relative);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("parent directory should be created");
        }
        fs::write(path, b"test").expect("test file should be written");
    }
}

impl Drop for TempTree {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn candidates() -> Vec<FileCandidate> {
    let tree = TempTree::new();
    tree.write("first.txt");
    tree.write("nested/second.txt");
    tree.write("nested/third.txt");
    WalkRequest::new(tree.path())
        .hidden(false)
        .collect_file_candidates()
        .expect("file candidates should be collected")
}

#[test]
fn executes_operation_for_every_candidate() {
    let candidates = candidates();
    let calls = AtomicUsize::new(0);

    execute_candidates(&candidates, |_| {
        calls.fetch_add(1, Ordering::Relaxed);
        Ok::<_, ()>(())
    })
    .expect("all candidate operations should succeed");

    assert_eq!(calls.load(Ordering::Relaxed), candidates.len());
}

#[test]
fn empty_candidates_succeed_without_calling_operation() {
    let calls = AtomicUsize::new(0);

    execute_candidates(&[], |_: &FileCandidate| {
        calls.fetch_add(1, Ordering::Relaxed);
        Ok::<_, ()>(())
    })
    .expect("an empty candidate slice should succeed");

    assert_eq!(calls.load(Ordering::Relaxed), 0);
}

#[test]
fn propagates_operation_error() {
    let candidates = candidates();
    let failing_path = candidates[0].display_relative.clone();

    let result = execute_candidates(&candidates, |candidate| {
        if candidate.display_relative == failing_path {
            Err("candidate failed")
        } else {
            Ok(())
        }
    });

    assert_eq!(result, Err("candidate failed"));
}
