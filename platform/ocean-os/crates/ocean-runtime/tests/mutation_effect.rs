//! Direct tests for `types::mutation_effect` and `types::forward_mutations`.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use ocean_runtime::types::{
    forward_mutations, mutation_effect, MutationSink, SharedMutationSink, ToolSideEffect,
};

#[derive(Default)]
struct RecordingSink {
    recorded: Mutex<Vec<ToolSideEffect>>,
}

#[async_trait]
impl MutationSink for RecordingSink {
    fn record(&self, mutation: &ToolSideEffect) {
        self.recorded.lock().unwrap().push(mutation.clone());
    }
    async fn drain(&self) -> Option<String> {
        None
    }
}

fn bound_sink() -> (Arc<RecordingSink>, SharedMutationSink) {
    let sink = Arc::new(RecordingSink::default());
    let shared: SharedMutationSink = sink.clone();
    (sink, shared)
}

fn file_mutation(effect: &ToolSideEffect) -> (&Path, u64) {
    match effect {
        ToolSideEffect::FileMutation { path, mutation_id } => (path.as_path(), *mutation_id),
        other => panic!("expected FileMutation, got {other:?}"),
    }
}

#[test]
fn mutation_effect_is_none_without_sink() {
    assert!(mutation_effect(None, Path::new("/tmp/a.rs")).is_none());
}

#[test]
fn mutation_effect_builds_file_mutation_with_distinct_ids() {
    let (_, shared) = bound_sink();
    let first = mutation_effect(Some(&shared), Path::new("/tmp/a.rs")).expect("effect");
    let second = mutation_effect(Some(&shared), Path::new("/tmp/a.rs")).expect("effect");
    let (first_path, first_id) = file_mutation(&first);
    let (second_path, second_id) = file_mutation(&second);
    assert_eq!(first_path, Path::new("/tmp/a.rs"));
    assert_eq!(second_path, Path::new("/tmp/a.rs"));
    assert_ne!(first_id, second_id);
}

#[test]
fn forward_mutations_without_sink_records_nothing() {
    let (sink, _) = bound_sink();
    let effects = [ToolSideEffect::FileMutation {
        path: PathBuf::from("/tmp/a.rs"),
        mutation_id: 1,
    }];
    forward_mutations(None, &effects);
    assert!(sink.recorded.lock().unwrap().is_empty());
}

#[test]
fn forward_mutations_records_only_file_mutations_in_order() {
    let (sink, shared) = bound_sink();
    let effects = [
        ToolSideEffect::FileMutation {
            path: PathBuf::from("/tmp/a.rs"),
            mutation_id: 10,
        },
        ToolSideEffect::Unmount { id: "x".into() },
        ToolSideEffect::FileMutation {
            path: PathBuf::from("/tmp/b.rs"),
            mutation_id: 11,
        },
    ];
    forward_mutations(Some(&shared), &effects);
    let recorded = sink.recorded.lock().unwrap();
    let seen: Vec<_> = recorded.iter().map(file_mutation).collect();
    assert_eq!(
        seen,
        vec![(Path::new("/tmp/a.rs"), 10), (Path::new("/tmp/b.rs"), 11)]
    );
}
