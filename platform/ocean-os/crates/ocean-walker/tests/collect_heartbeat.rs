use std::{
    fs,
    path::PathBuf,
    sync::atomic::{AtomicUsize, Ordering},
};

use ocean_walker::{WalkError, WalkRank, WalkRequest};

struct TempTree(PathBuf);

impl TempTree {
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!(
            "ocean-walker-collect-heartbeat-{name}-{}",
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
        WalkRequest::new(&self.0).cache(false)
    }
}

impl Drop for TempTree {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn counting_heartbeat(calls: &AtomicUsize) -> impl Fn() -> Result<(), &'static str> + Sync + '_ {
    move || {
        calls.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }
}

fn assert_stopped<T: std::fmt::Debug>(result: Result<T, WalkError<String>>) {
    let error = result.expect_err("failing heartbeat should abort collection");
    assert!(matches!(error, WalkError::Interrupted(ref message) if message == "stop"));
}

#[test]
fn collect_files_uses_heartbeat() {
    let tree = TempTree::new("files");
    let request = tree.request();
    let calls = AtomicUsize::new(0);

    let actual = request
        .collect_files_with_heartbeat(counting_heartbeat(&calls))
        .expect("collect files with heartbeat");
    assert_eq!(actual, request.collect_files().expect("collect files"));
    assert!(calls.load(Ordering::Relaxed) > 0);
    assert_stopped(request.collect_files_with_heartbeat(|| Err("stop")));
}

#[test]
fn collect_dirs_uses_heartbeat() {
    let tree = TempTree::new("dirs");
    let request = tree.request();
    let calls = AtomicUsize::new(0);

    let actual = request
        .collect_dirs_with_heartbeat(counting_heartbeat(&calls))
        .expect("collect directories with heartbeat");
    assert_eq!(actual, request.collect_dirs().expect("collect directories"));
    assert!(calls.load(Ordering::Relaxed) > 0);
    assert_stopped(request.collect_dirs_with_heartbeat(|| Err("stop")));
}

#[test]
fn collect_file_candidates_uses_heartbeat() {
    let tree = TempTree::new("file-candidates");
    let request = tree.request();
    let calls = AtomicUsize::new(0);

    let actual = request
        .collect_file_candidates_with_heartbeat(counting_heartbeat(&calls))
        .expect("collect file candidates with heartbeat");
    assert_eq!(
        actual,
        request
            .collect_file_candidates()
            .expect("collect file candidates")
    );
    assert!(calls.load(Ordering::Relaxed) > 0);
    assert_stopped(request.collect_file_candidates_with_heartbeat(|| Err("stop")));
}

#[test]
fn collect_ranked_uses_heartbeat() {
    let tree = TempTree::new("ranked");
    let request = tree.request();
    let calls = AtomicUsize::new(0);
    let rank = WalkRank::PathAsc;
    let limit = 2;

    let actual = request
        .collect_ranked_with_heartbeat(rank, limit, counting_heartbeat(&calls))
        .expect("collect ranked entries with heartbeat");
    assert_eq!(
        actual,
        request
            .collect_ranked(rank, limit)
            .expect("collect ranked entries")
    );
    assert!(calls.load(Ordering::Relaxed) > 0);
    assert_stopped(request.collect_ranked_with_heartbeat(rank, limit, || Err("stop")));
}
