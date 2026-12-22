use std::{
    fs,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use ocean_walker::{resolve_search_path, WalkError};

struct TempRoot(PathBuf);

impl TempRoot {
    fn new(name: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock is after the unix epoch")
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "ocean-walker-resolve-{name}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&root).expect("create temp root");
        Self(root)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn into_invalid_data(err: WalkError<String>) -> (PathBuf, String) {
    match err {
        WalkError::InvalidData { path, message } => (path, message),
        WalkError::Interrupted(detail) => {
            panic!("expected WalkError::InvalidData, got Interrupted({detail})")
        }
    }
}

#[test]
fn absolute_existing_directory_resolves_to_its_canonical_path() {
    let root = TempRoot::new("absolute");
    let dir = root.path().join("songs");
    fs::create_dir_all(&dir).expect("create search dir");

    let resolved = resolve_search_path(dir.to_str().expect("utf-8 temp path"))
        .expect("existing directory resolves");

    assert_eq!(resolved, fs::canonicalize(&dir).expect("canonicalize dir"));
    assert!(resolved.is_absolute());
}

#[test]
fn missing_path_is_reported_as_not_found() {
    let root = TempRoot::new("missing");
    let missing = root.path().join("does-not-exist");

    let err = resolve_search_path(missing.to_str().expect("utf-8 temp path"))
        .expect_err("missing path must fail");
    let (path, message) = into_invalid_data(err);

    assert_eq!(path, missing);
    assert!(
        message.starts_with("Path not found"),
        "unexpected message: {message}"
    );
}

#[test]
fn regular_file_is_rejected_as_search_path() {
    let root = TempRoot::new("file");
    let file = root.path().join("notes.txt");
    fs::write(&file, b"not a directory").expect("write file");

    let err = resolve_search_path(file.to_str().expect("utf-8 temp path"))
        .expect_err("regular file must be rejected");
    let (path, message) = into_invalid_data(err);

    assert_eq!(path, file);
    assert_eq!(message, "Search path must be a directory");
}

#[test]
fn dot_resolves_to_canonical_current_dir() {
    let expected = fs::canonicalize(std::env::current_dir().expect("current dir"))
        .expect("canonicalize current dir");

    let resolved = resolve_search_path(".").expect("'.' resolves against cwd");

    assert_eq!(resolved, expected);
    assert!(resolved.is_absolute());
}
