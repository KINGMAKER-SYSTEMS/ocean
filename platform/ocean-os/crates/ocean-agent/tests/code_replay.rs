//! `ocean-code-replay` on a small repository and jobs made here.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::process::Command;

use serde_json::json;

fn git(folder: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(folder)
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "a")
        .env("GIT_AUTHOR_EMAIL", "a@example.com")
        .env("GIT_COMMITTER_NAME", "a")
        .env("GIT_COMMITTER_EMAIL", "a@example.com")
        .output()
        .unwrap();
    assert!(output.status.success(), "git {args:?}");
    String::from_utf8(output.stdout).unwrap().trim().to_string()
}

/// Every file below `folder` with its content and the time of its last change.
fn state(folder: &Path) -> BTreeMap<String, (Vec<u8>, std::time::SystemTime)> {
    let mut found = BTreeMap::new();
    for entry in folder.read_dir().unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            found.extend(state(&path));
        } else {
            let changed = path.metadata().unwrap().modified().unwrap();
            let content = fs::read(&path).unwrap();
            found.insert(path.display().to_string(), (content, changed));
        }
    }
    found
}

#[test]
fn it_counts_the_packs_that_show_a_changed_file_and_says_nothing_else() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("secretrepo");
    fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    fs::write(repo.join("gate.rs"), "pub fn open_gate() {}\n").unwrap();
    fs::write(repo.join("wall.rs"), "pub fn paint_wall() {}\n").unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "one"]);
    let start = git(&repo, &["rev-parse", "--short", "HEAD"]);
    // Later code must not reach the pack of an earlier job.
    fs::write(repo.join("late.rs"), "pub fn come_late() {}\n").unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "two"]);

    let sessions = dir.path().join("sessions");
    let bucket = sessions.join("-secretbucket");
    fs::create_dir_all(&bucket).unwrap();
    let mut id = 0;
    let mut save = |task: &str, changed: &str, client: &str, commit: &str| {
        id += 1;
        let uuid = format!("00000000-0000-4000-8000-{id:012}");
        let edits = json!({"files": {format!("/gone/worktree/{changed}"): 1}, "folders": []});
        let session = json!({
            "id": uuid, "created_ms": 1, "updated_ms": 1, "model": "m", "provider": "p",
            "messages": [{"role": "user", "content": [{"type": "text", "text": task}]}],
            "workspace_root": "/gone/worktree", "cwd": "/gone/worktree",
            "git_commit": commit, "client_type": client, "edits": edits, "rows_dropped": false,
        });
        fs::write(bucket.join(format!("{uuid}.json")), session.to_string()).unwrap();
    };
    save("Make open_gate faster", "gate.rs", "factory", &start);
    save("Look at `open_gate`", "wall.rs", "factory", &start);
    save("wall.rs needs a colour", "wall.rs", "factory", &start);
    save("Say hello", "wall.rs", "factory", &start);
    save("come_late", "wall.rs", "factory", &start);
    save("open_gate", "new.rs", "factory", &start);
    save("open_gate", "gate.rs", "factory", "deadbeef");
    save("open_gate", "gate.rs", "tui", &start);
    fs::write(bucket.join("broken.json"), "{secretbroken").unwrap();

    let before = (state(&repo), state(&sessions));
    let run = |sessions: &Path, repo: &Path| {
        let output = Command::new(env!("CARGO_BIN_EXE_ocean-code-replay"))
            .arg("--sessions")
            .arg(sessions)
            .arg("--repo")
            .arg(repo)
            .arg("--index")
            .arg(dir.path().join("index"))
            .output()
            .unwrap();
        let [stdout, stderr] =
            [output.stdout, output.stderr].map(|t| String::from_utf8(t).unwrap());
        for private in [
            "secret",
            "gate",
            "wall",
            "come_late",
            "gone",
            "hello",
            "faster",
        ] {
            assert!(!stdout.contains(private), "{private} in {stdout}");
            assert!(!stderr.contains(private), "{private} in {stderr}");
        }
        (output.status.success(), stdout, stderr)
    };
    let (succeeded, stdout, stderr) = run(&sessions, &repo);
    assert!(succeeded, "{stderr}");
    assert_eq!(
        before,
        (state(&repo), state(&sessions)),
        "both are only read"
    );
    let expected = "\
session files: 9, unreadable: 1
factory jobs that changed a file: 7
  first message not stored: 0
  start commit in no repository: 1
  failed: 0
jobs compared: 6
packs: 4
  for a job that only made new files: 1
  for the other jobs: 3
  with a file that the job changed: 2 (66%)
    among the definitions: 1
    among the outlines: 1
    among the tests: 0
    among the related files: 0
  cut short for lack of time: ";
    let (counts, spread) = stdout.split_at(expected.len());
    assert_eq!(counts, expected);
    for times in [
        "milliseconds for a pack: median ",
        "  to find its tests: median ",
    ] {
        assert!(spread.contains(times), "{spread}");
    }
    assert!(spread.ends_with("at least 60%: yes\n"), "{spread}");

    let (succeeded, _, stderr) = run(&sessions, &dir.path().join("secretmissing"));
    assert!(
        !succeeded && stderr.contains("repository 1 does not open"),
        "{stderr}"
    );
    let (succeeded, _, stderr) = run(&dir.path().join("secretmissing"), &repo);
    assert!(!succeeded && stderr.contains("cannot be read"), "{stderr}");
}
