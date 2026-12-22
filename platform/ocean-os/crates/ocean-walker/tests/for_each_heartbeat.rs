use std::{
    convert::Infallible,
    fs,
    path::PathBuf,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Mutex,
    },
};

use ocean_walker::{WalkDecision, WalkError, WalkRequest, WalkStatus};

const FILES: [&str; 3] = ["root.txt", "src/main.rs", "src/nested/data.txt"];

struct TempTree(PathBuf);

impl TempTree {
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!(
            "ocean-walker-for-each-heartbeat-{name}-{}",
            std::process::id()
        ));
        fs::create_dir(&root).expect("create temporary root");
        let tree = Self(root);
        fs::create_dir_all(tree.0.join("src/nested")).expect("create nested directories");
        for path in FILES {
            fs::write(tree.0.join(path), "fixture").expect("write fixture file");
        }
        tree
    }

    fn sorted(&self, mut visited: Vec<PathBuf>) -> Vec<PathBuf> {
        visited.sort_unstable();
        visited
    }

    fn expected_files(&self) -> Vec<PathBuf> {
        self.sorted(FILES.iter().map(|path| self.0.join(path)).collect())
    }
}

impl Drop for TempTree {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn assert_stop(result: Result<impl std::fmt::Debug, WalkError<String>>) {
    match result {
        Err(WalkError::Interrupted(message)) => assert!(message.contains("stop"), "{message}"),
        other => panic!("expected heartbeat interruption, got {other:?}"),
    }
}

#[test]
fn for_each_entry_with_heartbeat_ok_matches_plain_wrapper() {
    let tree = TempTree::new("entry-ok");
    let beats = AtomicUsize::new(0);
    let mut with_heartbeat = Vec::new();
    let status = WalkRequest::new(&tree.0)
        .for_each_entry_with_heartbeat(
            || {
                beats.fetch_add(1, Ordering::SeqCst);
                Ok::<(), Infallible>(())
            },
            |entry| {
                with_heartbeat.push(entry.display_relative_path.to_owned());
                Ok::<_, Infallible>(WalkDecision::Include)
            },
            |_| Ok(WalkDecision::Include),
        )
        .expect("walk with ok heartbeat");
    let mut plain = Vec::new();
    WalkRequest::new(&tree.0)
        .for_each_entry(|entry| {
            plain.push(entry.display_relative_path.to_owned());
            Ok::<_, Infallible>(WalkDecision::Include)
        })
        .expect("walk without heartbeat");

    assert_eq!(status, WalkStatus::Complete);
    assert!(beats.load(Ordering::SeqCst) >= 1);
    with_heartbeat.sort_unstable();
    plain.sort_unstable();
    assert_eq!(with_heartbeat, plain);
    assert!(!plain.is_empty());
}

#[test]
fn for_each_entry_with_heartbeat_error_interrupts() {
    let tree = TempTree::new("entry-err");
    let result = WalkRequest::new(&tree.0).for_each_entry_with_heartbeat(
        || Err::<(), _>("stop".to_owned()),
        |_| Ok(WalkDecision::Include),
        |_| Ok(WalkDecision::Include),
    );

    assert!(matches!(result, Err(WalkError::Interrupted(ref m)) if m == "stop"));
}

#[test]
fn for_each_file_with_heartbeat_ok_matches_plain_wrapper() {
    let tree = TempTree::new("file-ok");
    let beats = AtomicUsize::new(0);
    let visited = Mutex::new(Vec::new());
    WalkRequest::new(&tree.0)
        .for_each_file_with_heartbeat(
            |path| {
                visited.lock().unwrap().push(path.to_path_buf());
                Ok::<(), &str>(())
            },
            || {
                beats.fetch_add(1, Ordering::SeqCst);
                Ok::<(), Infallible>(())
            },
        )
        .expect("visit files with ok heartbeat");

    assert!(beats.load(Ordering::SeqCst) >= 1);
    assert_eq!(
        tree.sorted(visited.into_inner().unwrap()),
        tree.expected_files()
    );
}

#[test]
fn for_each_file_with_heartbeat_error_skips_operation() {
    let tree = TempTree::new("file-err");
    let runs = AtomicUsize::new(0);
    let result = WalkRequest::new(&tree.0).for_each_file_with_heartbeat(
        |_| {
            runs.fetch_add(1, Ordering::SeqCst);
            Ok::<(), &str>(())
        },
        || Err::<(), _>("stop"),
    );

    assert_stop(result);
    assert_eq!(runs.load(Ordering::SeqCst), 0);
}

#[test]
fn for_each_file_candidate_with_heartbeat_ok_matches_plain_wrapper() {
    let tree = TempTree::new("candidate-ok");
    let beats = AtomicUsize::new(0);
    let visited = Mutex::new(Vec::new());
    WalkRequest::new(&tree.0)
        .for_each_file_candidate_with_heartbeat(
            |candidate| {
                visited.lock().unwrap().push(candidate.path.clone());
                Ok::<(), &str>(())
            },
            || {
                beats.fetch_add(1, Ordering::SeqCst);
                Ok::<(), Infallible>(())
            },
        )
        .expect("visit candidates with ok heartbeat");

    assert!(beats.load(Ordering::SeqCst) >= 1);
    assert_eq!(
        tree.sorted(visited.into_inner().unwrap()),
        tree.expected_files()
    );
}

#[test]
fn for_each_file_candidate_with_heartbeat_error_skips_operation() {
    let tree = TempTree::new("candidate-err");
    let runs = AtomicUsize::new(0);
    let result = WalkRequest::new(&tree.0).for_each_file_candidate_with_heartbeat(
        |_| {
            runs.fetch_add(1, Ordering::SeqCst);
            Ok::<(), &str>(())
        },
        || Err::<(), _>("stop"),
    );

    assert_stop(result);
    assert_eq!(runs.load(Ordering::SeqCst), 0);
}
