use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    },
};

use ocean_walker::{execute_candidates_init, FileCandidate, WalkRequest};

static NEXT_TEMP_TREE: AtomicUsize = AtomicUsize::new(0);

struct TempTree(PathBuf);

impl TempTree {
    fn new() -> Self {
        let sequence = NEXT_TEMP_TREE.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "ocean-walker-execute-candidates-init-{}-{sequence}",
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

#[derive(Clone)]
struct WorkerState {
    log: Arc<Mutex<Vec<String>>>,
}

fn state_from(log: &Arc<Mutex<Vec<String>>>) -> WorkerState {
    WorkerState {
        log: Arc::clone(log),
    }
}

#[test]
fn visits_every_candidate_once_with_init_state() {
    let candidates = candidates();
    let shared_log: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let init_calls = AtomicUsize::new(0);

    execute_candidates_init(
        &candidates,
        || {
            init_calls.fetch_add(1, Ordering::Relaxed);
            state_from(&shared_log)
        },
        |state, candidate| {
            state
                .log
                .lock()
                .expect("worker state log should not be poisoned")
                .push(candidate.display_relative.clone());
            Ok::<_, ()>(())
        },
    )
    .expect("all candidate operations should succeed");

    assert!(init_calls.load(Ordering::Relaxed) >= 1);
    let mut visited = shared_log
        .lock()
        .expect("worker state log should not be poisoned")
        .clone();
    let mut expected: Vec<String> = candidates
        .iter()
        .map(|candidate| candidate.display_relative.clone())
        .collect();
    visited.sort();
    expected.sort();
    assert_eq!(visited, expected);
}

#[test]
fn empty_candidates_succeed_without_calling_operation() {
    let calls = AtomicUsize::new(0);

    execute_candidates_init(
        &[],
        || state_from(&Arc::new(Mutex::new(Vec::new()))),
        |_: &mut WorkerState, _: &FileCandidate| {
            calls.fetch_add(1, Ordering::Relaxed);
            Ok::<_, ()>(())
        },
    )
    .expect("an empty candidate slice should succeed");

    assert_eq!(calls.load(Ordering::Relaxed), 0);
}

#[test]
fn propagates_operation_error() {
    let candidates = candidates();
    let failing_path = candidates[1].display_relative.clone();

    let result: Result<(), String> = execute_candidates_init(
        &candidates,
        || state_from(&Arc::new(Mutex::new(Vec::new()))),
        |_: &mut WorkerState, candidate| {
            if candidate.display_relative == failing_path {
                Err("candidate failed".to_string())
            } else {
                Ok(())
            }
        },
    );

    assert_eq!(result, Err("candidate failed".to_string()));
}
