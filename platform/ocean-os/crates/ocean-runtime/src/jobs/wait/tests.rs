use std::io::Write;

use serde_json::json;

use super::*;

pub(super) fn parsed(args: Value) -> Result<Wait, String> {
    let cwd = if cfg!(windows) { "C:/work" } else { "/work" };
    Wait::parse(&args, Path::new(cwd))
}

fn line(target: &Path, pattern: &str) -> Watch {
    let args = json!({"what": "line", "target": target, "pattern": pattern});
    Watch::new(parsed(args).unwrap(), None, Vec::new()).unwrap()
}

fn append(path: &Path, text: &str) {
    let mut file = File::options()
        .append(true)
        .create(true)
        .open(path)
        .unwrap();
    file.write_all(text.as_bytes()).unwrap();
}

fn found(watch: &mut Watch) -> Option<String> {
    watch.look().unwrap().map(|seen| {
        assert!(!seen.is_gone, "{seen:?}");
        seen.more
    })
}

#[test]
fn a_call_is_read_and_says_what_it_waits_for() {
    for (args, words) in [
        (json!({"what": "job", "target": 12}), "wait_for job 12"),
        (
            json!({"what": "job", "target": "job 12", "pattern": "x"}),
            "wait_for job 12",
        ),
        (
            json!({"what": "line", "target": "12", "pattern": "^ready"}),
            "wait_for line \"^ready\" in job 12",
        ),
        (
            json!({"what": "time", "target": "x", "limit_secs": 90}),
            "wait_for 1 min 30 s",
        ),
        (
            json!({"what": "url", "target": "http://a.test/", "pattern": "^v2"}),
            "wait_for \"^v2\" at http://a.test/",
        ),
        (
            json!({"what": "url", "target": "http://a.test/"}),
            "wait_for http://a.test/",
        ),
        // A commit can have a number for a name too, and is no job and no file.
        (
            json!({"what": "checks", "target": 1234567, "pattern": ".*"}),
            "wait_for checks of 1234567",
        ),
    ] {
        assert_eq!(parsed(args).unwrap().words(), words);
    }
    let file = parsed(json!({"what": "file", "target": "out/done", "pattern": ""})).unwrap();
    assert!(file.path().unwrap().ends_with("work/out/done"));
    assert_eq!((&file.pattern, file.limit()), (&None, DEFAULT_LIMIT));
    // A file can have a number for a name.
    let file = parsed(json!({"what": "line", "target": "./12", "pattern": "x"})).unwrap();
    assert_eq!(file.job(), None);
    let commit = parsed(json!({"what": "checks", "target": "1234567"})).unwrap();
    assert_eq!((commit.job(), commit.path()), (None, None));
    assert_eq!(parsed(json!({"what": "checks"})).unwrap().target, None);

    for (args, problem) in [
        (json!({"what": "moon"}), "'what'"),
        (json!({"what": "url"}), "'target'"),
        (json!({"what": "time"}), "'limit_secs'"),
        (
            json!({"what": "time", "limit_secs": 604_801}),
            "1 to 604800",
        ),
        (json!({"what": "time", "limit_secs": 0}), "1 to 604800"),
        (json!({"what": "job", "target": "make"}), "'target'"),
        (json!({"what": "line", "target": "log"}), "'pattern'"),
        (json!({"what": "file"}), "'target'"),
    ] {
        let error = parsed(args).unwrap_err();
        assert!(error.contains(problem), "{error}");
    }
    let args = json!({"what": "line", "target": "log", "pattern": "("});
    let error = Watch::new(parsed(args).unwrap(), None, Vec::new()).err();
    assert!(error.unwrap().starts_with("'pattern'"));
}

#[test]
fn a_line_from_before_the_call_counts_and_so_does_a_later_one() {
    let temp = tempfile::tempdir().unwrap();
    let log = temp.path().join("log");
    append(&log, "starting\r\nready on 3000\r\n");
    assert_eq!(
        found(&mut line(&log, "^ready on \\d+$")).as_deref(),
        Some("ready on 3000")
    );

    let mut watch = line(&log, "stopped");
    assert_eq!(found(&mut watch), None);
    append(&log, "is stop");
    assert_eq!(found(&mut watch), None);
    // The rest of a line comes later, and it has no end yet.
    append(&log, "ped now?");
    assert_eq!(found(&mut watch).as_deref(), Some("is stopped now?"));
}

#[test]
fn only_the_end_of_a_long_file_from_before_the_call_is_searched() {
    let temp = tempfile::tempdir().unwrap();
    let log = temp.path().join("log");
    append(&log, "old needle\n");
    append(&log, &"filler\n".repeat(BEFORE_BYTES as usize / 7 + 1));
    let mut watch = line(&log, "needle");
    assert_eq!(found(&mut watch), None);
    // More than one look reads at once, in one line without an end.
    append(&log, &"x".repeat(3 * CHUNK_BYTES));
    assert_eq!(found(&mut watch), None);
    append(&log, "needle");
    let shown = found(&mut watch).unwrap();
    assert_eq!(shown.len(), SHOWN_LINE_BYTES);
}

/// A look that has read enough lets the next one go on.
#[test]
fn a_look_has_an_end_however_long_the_file_is() {
    let temp = tempfile::tempdir().unwrap();
    let log = temp.path().join("log");
    append(&log, "");
    let mut watch = line(&log, "needle");
    assert_eq!(found(&mut watch), None);
    let file = File::options().write(true).open(&log).unwrap();
    file.set_len(((LOOK_CHUNKS + 1) * CHUNK_BYTES) as u64)
        .unwrap();
    append(&log, "\nneedle\n");
    assert!(!watch.is_behind());
    assert_eq!(found(&mut watch), None);
    assert!(watch.is_behind());
    assert_eq!(found(&mut watch).as_deref(), Some("needle"));
}

#[test]
fn a_log_that_begins_anew_is_searched_from_its_start() {
    let temp = tempfile::tempdir().unwrap();
    let log = temp.path().join("log");
    let mut watch = line(&log, "ready");
    assert_eq!(found(&mut watch), None, "it is not there yet");
    append(&log, "a first line that is long\n");
    assert_eq!(found(&mut watch), None);
    std::fs::write(&log, "ready\n").unwrap();
    assert_eq!(found(&mut watch).as_deref(), Some("ready"));

    // Another daemon goes on where the first one was.
    append(&log, "a second line\n");
    let mut watch = line(&log, "ready$|third");
    watch.searched = vec![Searched {
        to: Some(6),
        known: Some(hash(b"ready\n")),
        is_behind: false,
    }];
    assert_eq!(found(&mut watch), None);
    let saved = serde_json::to_string(watch.searched()).unwrap();
    append(&log, "a third line\n");
    let mut watch = line(&log, "ready$|third");
    watch.searched = serde_json::from_str(&saved).unwrap();
    assert_eq!(found(&mut watch).as_deref(), Some("a third line"));
}

/// It stays the same file for the system, whatever its new length is.
#[test]
fn a_file_that_is_written_anew_in_its_place_is_searched_from_its_start() {
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("file");
    for (before, after, pattern) in [
        ("pending\n", "success\n", "success"),
        ("pending", "success", "success"),
        (
            "starting\nerror: port in use\n",
            "starting\nready on 3000\nlistening for requests\n",
            "^ready",
        ),
        // The last lines are the same.
        ("state: runs\nend\n", "state: done\nend\n", "done"),
    ] {
        std::fs::write(&file, before).unwrap();
        let mut watch = line(&file, pattern);
        assert_eq!(found(&mut watch), None);
        assert_eq!(found(&mut watch), None);
        let saved = serde_json::to_string(watch.searched()).unwrap();
        std::fs::write(&file, after).unwrap();
        assert!(found(&mut watch).is_some(), "{before:?}");
        // Also when that happened while no daemon ran.
        let mut watch = line(&file, pattern);
        watch.searched = serde_json::from_str(&saved).unwrap();
        assert!(found(&mut watch).is_some(), "{before:?}");
    }

    // A long one, of which only the end is compared.
    let filler = "filler\n".repeat(3 * KNOWN_BYTES as usize / 7);
    std::fs::write(&file, format!("{filler}end\n")).unwrap();
    let mut watch = line(&file, "ready");
    assert_eq!(found(&mut watch), None);
    append(&file, "more\n");
    assert_eq!(found(&mut watch), None);
    std::fs::write(&file, format!("ready\n{filler}{filler}")).unwrap();
    assert_eq!(found(&mut watch).as_deref(), Some("ready"));
}

#[test]
fn a_file_that_is_gone_ends_the_wait_unless_it_comes_back() {
    let temp = tempfile::tempdir().unwrap();
    let log = temp.path().join("log");
    let mut watch = line(&log, "ready");
    // It was never there.
    assert!((0..2 * GONE_AFTER).all(|_| watch.look() == Ok(None)));
    append(&log, "x\n");
    assert_eq!(found(&mut watch), None);
    std::fs::remove_file(&log).unwrap();
    assert!((1..GONE_AFTER).all(|_| watch.look() == Ok(None)));
    append(&log, "y\n");
    assert_eq!(found(&mut watch), None);
    std::fs::remove_file(&log).unwrap();
    assert!((1..GONE_AFTER).all(|_| watch.look() == Ok(None)));
    assert!(watch.look().unwrap().unwrap().is_gone);

    let error = line(temp.path(), "x").look().unwrap_err();
    assert!(error.contains("this is no file"), "{error}");
}

#[test]
fn a_file_is_there_or_has_changed_since_an_answer() {
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("done");
    let watch = |pattern: Option<&str>| {
        let args = json!({"what": "file", "target": file, "pattern": pattern});
        Watch::new(parsed(args).unwrap(), None, Vec::new()).unwrap()
    };
    let mut first = watch(None);
    assert!((0..2 * GONE_AFTER).all(|_| first.look() == Ok(None)));
    append(&file, "12");
    let seen = first.look().unwrap().unwrap();
    assert_eq!(seen.how, "the file is there");
    assert!(seen.more.starts_with("It has 2 bytes"), "{}", seen.more);
    let version = seen.more.rsplit(' ').next().unwrap().trim_end_matches('.');

    let mut filled_in = watch(Some(".*"));
    assert_eq!(filled_in.look().unwrap().unwrap().how, "the file is there");
    let mut next = watch(Some(version));
    assert_eq!(next.look(), Ok(None));
    append(&file, "3");
    let changed = next.look().unwrap().unwrap();
    assert_eq!(changed.how, "the file has changed");
    assert!(!changed.more.contains(version));
    std::fs::remove_file(&file).unwrap();
    assert!((1..GONE_AFTER).all(|_| next.look() == Ok(None)));
    assert!(next.look().unwrap().unwrap().is_gone);
}

#[cfg(unix)]
#[test]
fn both_streams_of_a_job_are_searched() {
    use crate::jobs::folder::Writer;

    let temp = tempfile::tempdir().unwrap();
    let folder = Folder::at(temp.path().join("1"));
    folder.create().unwrap();
    let args = json!({"what": "line", "target": 1, "pattern": "ready"});
    let wait = parsed(args).unwrap();
    let mut watch = Watch::new(wait, Some(folder.clone()), Vec::new()).unwrap();
    assert_eq!(found(&mut watch), None);
    Writer::new(&folder, Stream::Out).write(b"compiling\n");
    assert_eq!(found(&mut watch), None);
    Writer::new(&folder, Stream::Err).write(b"ready\n");
    assert_eq!(found(&mut watch).as_deref(), Some("ready"));
}

/// Nothing opens a pipe: that would wait for whoever writes into it.
#[cfg(unix)]
#[test]
fn a_pipe_is_no_file() {
    let temp = tempfile::tempdir().unwrap();
    let pipe = temp.path().join("pipe");
    let name = std::ffi::CString::new(pipe.to_str().unwrap()).unwrap();
    // SAFETY: the call reads one string that ends with a zero byte.
    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
    let error = line(&pipe, "x").look().unwrap_err();
    assert!(error.contains("this is no file"), "{error}");
}
