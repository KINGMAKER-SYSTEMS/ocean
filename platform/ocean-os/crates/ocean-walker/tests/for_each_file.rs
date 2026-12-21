use std::{
    fs,
    path::{Path, PathBuf},
    sync::Mutex,
};

use ocean_walker::{WalkError, WalkRequest};

const FILES: [&str; 3] = ["root.txt", "src/main.rs", "src/nested/data.txt"];
const FAILING_FILE: &str = "src/nested/data.txt";
const OPERATION_ERROR: &str = "fixture operation failed";

struct TempTree(PathBuf);

impl TempTree {
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!(
            "ocean-walker-for-each-file-{name}-{}",
            std::process::id()
        ));
        fs::create_dir(&root).expect("create temporary root");
        let tree = Self(root);
        fs::create_dir_all(tree.0.join("src/nested")).expect("create nested directories");
        fs::create_dir(tree.0.join("empty")).expect("create empty directory");
        for path in FILES {
            fs::write(tree.0.join(path), "fixture").expect("write fixture file");
        }
        tree
    }

    fn assert_visited_files(&self, mut visited: Vec<PathBuf>) {
        visited.sort_unstable();
        let mut expected = FILES.map(|path| self.0.join(path));
        expected.sort_unstable();
        assert_eq!(visited, expected);
    }
}

impl Drop for TempTree {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn fail_on(path: &Path, failing_file: &Path) -> Result<(), &'static str> {
    if path == failing_file {
        Err(OPERATION_ERROR)
    } else {
        Ok(())
    }
}

#[test]
fn for_each_file_visits_only_files_once() {
    let tree = TempTree::new("files");
    let visited = Mutex::new(Vec::new());

    WalkRequest::new(&tree.0)
        .for_each_file(|path| {
            visited.lock().unwrap().push(path.to_path_buf());
            Ok::<(), &str>(())
        })
        .expect("visit files successfully");

    tree.assert_visited_files(visited.into_inner().unwrap());
}

#[test]
fn for_each_file_candidate_visits_only_files_once() {
    let tree = TempTree::new("candidates");
    let visited = Mutex::new(Vec::new());

    WalkRequest::new(&tree.0)
        .for_each_file_candidate(|candidate| {
            visited.lock().unwrap().push(candidate.path.clone());
            Ok::<(), &str>(())
        })
        .expect("visit file candidates successfully");

    tree.assert_visited_files(visited.into_inner().unwrap());
}

#[test]
fn for_each_file_propagates_operation_error() {
    let tree = TempTree::new("file-error");
    let failing_file = tree.0.join(FAILING_FILE);

    let result = WalkRequest::new(&tree.0).for_each_file(|path| fail_on(path, &failing_file));

    assert!(matches!(result, Err(WalkError::Interrupted(message)) if message == OPERATION_ERROR));
}

#[test]
fn for_each_file_candidate_propagates_operation_error() {
    let tree = TempTree::new("candidate-error");
    let failing_file = tree.0.join(FAILING_FILE);

    let result = WalkRequest::new(&tree.0)
        .for_each_file_candidate(|candidate| fail_on(&candidate.path, &failing_file));

    assert!(matches!(result, Err(WalkError::Interrupted(message)) if message == OPERATION_ERROR));
}
