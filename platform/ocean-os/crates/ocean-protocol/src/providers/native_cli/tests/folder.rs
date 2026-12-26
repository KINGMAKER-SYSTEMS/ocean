//! The disk with the folder of a turn can stop answering before any start of a program.

use ocean_spawn::folder::dead_disk::DeadDisk;

use super::*;

#[tokio::test]
async fn a_program_starts_in_no_folder_that_does_not_answer() {
    let _spawn = SPAWN_LOCK.lock().await;
    let root = tempfile::tempdir().unwrap();
    let cwd = root.path().canonicalize().unwrap().join("native-silent");
    std::fs::create_dir(&cwd).unwrap();
    let options = StreamOptions {
        native_cli_authorized: true,
        native_cli_cwd: Some(cwd.clone()),
        ..Default::default()
    };
    let (model, context) = (
        Model::openai_compat("cursor", "auto", "", 100, 100),
        Context::default(),
    );
    let _disk = DeadDisk::with("/native-silent");
    let refused = stream(&model, &context, &options).await.err().unwrap();
    assert!(refused.to_string().contains("does not answer"), "{refused}");

    // It is asked again right before the start.
    let installed = |_: &str| Ok(("/usr/bin/true".into(), None));
    let events = stream_with_executable(&model, &context, &options, installed).unwrap();
    let last = events.collect::<Vec<_>>().await.pop().unwrap();
    let refused = last.unwrap_err().to_string();
    assert!(refused.contains("does not answer"), "{refused}");
}
