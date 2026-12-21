use std::{fs, path::PathBuf};

use ocean_walker::{
    Entry, EntryMeta, EntryVisitor, WalkControl, WalkDecision, WalkError, WalkRequest, WalkStatus,
};

struct TempTree(PathBuf);

impl TempTree {
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!(
            "ocean-walker-stream-heartbeat-{name}-{}",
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

struct RecordingVisitor {
    paths: Vec<String>,
}

impl EntryVisitor for RecordingVisitor {
    type Error = String;

    fn visit(&mut self, entry: Entry<'_>) -> Result<WalkControl, Self::Error> {
        self.paths.push(entry.display_relative.to_owned());
        Ok(WalkControl::Continue)
    }
}

fn expected_paths() -> Vec<String> {
    let mut paths = vec![
        "root.txt".to_owned(),
        "src".to_owned(),
        "src/main.rs".to_owned(),
        "src/nested".to_owned(),
        "src/nested/data.txt".to_owned(),
    ];
    paths.sort_unstable();
    paths
}

#[test]
fn stream_with_heartbeat_visits_same_entries_as_stream() {
    let tree = TempTree::new("same-entries");
    let mut plain = RecordingVisitor { paths: Vec::new() };
    tree.request().stream(&mut plain).expect("plain stream");

    let mut streamed = RecordingVisitor { paths: Vec::new() };
    let mut beats = 0;
    let status = tree
        .request()
        .stream_with_heartbeat(&mut streamed, || {
            beats += 1;
            Ok::<(), String>(())
        })
        .expect("heartbeat stream");

    assert_eq!(status, WalkStatus::Complete);
    assert!(beats >= 1, "heartbeat should run at least once");
    plain.paths.sort_unstable();
    streamed.paths.sort_unstable();
    assert_eq!(plain.paths, expected_paths());
    assert_eq!(streamed.paths, plain.paths);
}

#[test]
fn heartbeat_error_interrupts_the_walk() {
    let tree = TempTree::new("heartbeat-error");
    let mut visitor = RecordingVisitor { paths: Vec::new() };
    let result = tree.request().stream_with_heartbeat(&mut visitor, || {
        Err::<(), String>("caller heartbeat cancelled".to_owned())
    });

    assert!(matches!(result, Err(WalkError::Interrupted(_))));
}

#[test]
fn predicate_and_heartbeat_omits_rejected_file_name() {
    let tree = TempTree::new("predicate-reject");
    let mut visitor = RecordingVisitor { paths: Vec::new() };
    let mut beats = 0;
    let status = tree
        .request()
        .stream_with_predicate_and_heartbeat(
            &mut visitor,
            |meta: &EntryMeta<'_>| {
                if meta.display_relative_path == "src/main.rs" {
                    WalkDecision::Skip
                } else {
                    WalkDecision::Include
                }
            },
            || {
                beats += 1;
                Ok::<(), String>(())
            },
        )
        .expect("predicate stream");

    assert_eq!(status, WalkStatus::Complete);
    assert!(beats >= 1, "heartbeat should run at least once");
    visitor.paths.sort_unstable();
    let mut expected = expected_paths();
    expected.retain(|path| path != "src/main.rs");
    assert_eq!(visitor.paths, expected);
}
