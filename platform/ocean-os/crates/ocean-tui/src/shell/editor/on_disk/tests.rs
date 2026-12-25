use std::time::Duration;

use super::*;

/// A tab on a file with `text`, in a folder of its own.
fn tab(text: &str) -> (tempfile::TempDir, PathBuf, EditorTab, Highlighter) {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("notes.txt");
    fs::write(&path, text).unwrap();
    let hl = Highlighter::new();
    let tab = EditorTab::open(path.clone(), &hl).unwrap();
    (folder, path, tab, hl)
}

fn on_disk(path: &Path) -> String {
    fs::read_to_string(path).unwrap()
}

fn names(folder: &Path) -> Vec<String> {
    let entries = fs::read_dir(folder).unwrap();
    let names = entries.map(|entry| entry.unwrap().file_name().into_string().unwrap());
    names.collect()
}

#[test]
fn a_save_after_a_change_by_somebody_else_writes_nothing() {
    let (folder, path, mut tab, hl) = tab("one\ntwo\n");
    tab.insert_char('X', &hl);
    // The same size and the same time, so that only the text tells.
    let time = fs::metadata(&path).unwrap().modified().unwrap();
    fs::write(&path, "one\nTWO\n").unwrap();
    let file = fs::File::options().write(true).open(&path).unwrap();
    file.set_modified(time).unwrap();

    tab.save();
    assert_eq!(on_disk(&path), "one\nTWO\n");
    assert!(tab.dirty);
    assert!(tab.conflict.as_ref().is_some_and(|asked| !asked.gone()));
    assert_eq!(
        names(folder.path()),
        ["notes.txt"],
        "nothing is left behind"
    );

    // Yes to the text that was there says nothing about a later one.
    fs::write(&path, "three\n").unwrap();
    tab.keep_mine();
    assert_eq!(on_disk(&path), "three\n");
    assert!(tab.dirty && tab.conflict.is_some());
    tab.keep_mine();
    assert_eq!(on_disk(&path), "Xone\ntwo\n");
    assert!(!tab.dirty && tab.conflict.is_none());

    // The file is the tab's own again, so saving asks no more.
    tab.insert_char('Y', &hl);
    tab.save();
    assert_eq!(on_disk(&path), "XYone\ntwo\n");
    assert!(!tab.dirty && !tab.follow_disk(&hl));
}

#[test]
fn somebody_else_may_have_written_the_same() {
    let (_folder, path, mut tab, hl) = tab("one");
    tab.insert_char('X', &hl);
    fs::write(&path, "Xone").unwrap();
    tab.save();
    assert!(!tab.dirty && tab.conflict.is_none());
}

#[test]
fn a_removed_file_is_written_again_only_after_a_yes() {
    let (_folder, path, mut tab, hl) = tab("one");
    fs::remove_file(&path).unwrap();
    assert!(tab.follow_disk(&hl));
    assert_eq!(
        tab.problem.as_deref(),
        Some("This file is gone from the disk.")
    );
    assert_eq!(tab.lines, ["one"]);
    assert!(!tab.follow_disk(&hl), "it is said once");
    tab.save();
    assert!(tab.conflict.as_ref().is_some_and(Conflict::gone));
    assert!(!path.exists());
    tab.keep_mine();
    assert_eq!(on_disk(&path), "one");
}

#[test]
fn a_new_file_is_created_but_not_over_one_that_came_meanwhile() {
    let (folder, _, _, hl) = tab("");
    let new = folder.path().join("new.txt");
    for came_meanwhile in [false, true] {
        let mut tab = EditorTab::open(new.clone(), &hl).unwrap();
        tab.insert_char('X', &hl);
        if came_meanwhile {
            fs::write(&new, "theirs").unwrap();
        }
        tab.save();
        assert_eq!(tab.conflict.is_some(), came_meanwhile);
        assert_eq!(on_disk(&new), if came_meanwhile { "theirs" } else { "X" });
        fs::remove_file(&new).unwrap();
    }
}

#[test]
fn an_unchanged_tab_reloads_and_a_changed_one_does_not() {
    let (_folder, path, mut tab, hl) = tab("one\ntwo\nthree");
    tab.move_cursor(2, 5, 10);
    assert!(!tab.follow_disk(&hl));
    fs::write(&path, "one\nof two").unwrap();
    assert!(tab.follow_disk(&hl));
    assert_eq!(tab.lines, ["one", "of two"]);
    assert_eq!((tab.cursor_row, tab.cursor_col), (1, 5));
    assert_eq!(tab.highlighted.len(), 2);
    assert!(!tab.dirty && !tab.follow_disk(&hl));

    tab.insert_char('X', &hl);
    fs::write(&path, "theirs").unwrap();
    assert!(!tab.follow_disk(&hl));
    assert_eq!(tab.lines, ["one", "of twXo"]);
    tab.save();
    tab.reload(&hl);
    assert_eq!(tab.lines, ["theirs"]);
    assert!(!tab.dirty && tab.conflict.is_none());
}

#[test]
fn a_file_that_is_no_text_any_more_leaves_the_text_and_says_so_once() {
    let (_folder, path, mut tab, hl) = tab("one");
    fs::write(&path, b"\xff\xfe").unwrap();
    assert!(tab.follow_disk(&hl));
    assert_eq!(tab.problem.as_deref(), Some("Not reloaded: it is not text"));
    assert_eq!(tab.lines, ["one"]);
    assert!(!tab.follow_disk(&hl));
    tab.save();
    assert!(tab.conflict.is_some());
    assert_eq!(fs::read(&path).unwrap(), b"\xff\xfe");
}

#[test]
fn both_shows_what_saving_would_change() {
    let (_folder, path, mut tab, hl) = tab("one");
    tab.insert_char('X', &hl);
    fs::write(&path, "two").unwrap();
    tab.save();
    tab.show_both();
    let rows = tab.conflict.as_ref().unwrap().both.as_ref().unwrap();
    let rows = rows.iter().map(|row| {
        let text: String = row.segs.iter().map(|seg| seg.text.as_str()).collect();
        (row.kind, text)
    });
    let rows: Vec<_> = rows.collect();
    use crate::shell::diff::DiffKind::{Add, Del};
    assert!(rows.contains(&(Del, "two".into())), "{rows:?}");
    assert!(rows.contains(&(Add, "Xone".into())), "{rows:?}");
    tab.show_both();
    assert!(tab.conflict.unwrap().both.is_none());
}

#[test]
fn a_large_file_is_compared_in_a_bounded_time() {
    let lines = |word: &str| {
        (0..60_000)
            .map(|n| format!("{word} {n}\n"))
            .collect::<String>()
    };
    let started = std::time::Instant::now();
    assert!(!changed_rows(&lines("one"), &lines("two")).is_empty());
    assert!(started.elapsed() < Duration::from_secs(30));
}

#[cfg(unix)]
mod unix {
    use std::os::unix::{
        ffi::OsStrExt as _,
        fs::{symlink, PermissionsExt as _},
    };

    use super::*;

    fn mode(path: &Path) -> u32 {
        fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn a_save_keeps_the_mode_and_follows_links() {
        let (folder, path, _, hl) = tab("one");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o750)).unwrap();
        let link = folder.path().join("link");
        symlink("notes.txt", &link).unwrap();
        let first = folder.path().join("first");
        symlink(&link, &first).unwrap();

        let mut tab = EditorTab::open(first.clone(), &hl).unwrap();
        tab.insert_char('X', &hl);
        tab.save();
        assert_eq!(tab.problem, None);
        assert_eq!(on_disk(&path), "Xone");
        assert_eq!(mode(&path), 0o750);
        for link in [link, first] {
            assert!(fs::symlink_metadata(link).unwrap().is_symlink());
        }
    }

    #[test]
    fn a_new_file_gets_the_usual_mode_also_behind_a_link() {
        let (folder, _, _, hl) = tab("one");
        let usual = folder.path().join("usual");
        fs::write(&usual, "").unwrap();
        let link = folder.path().join("link");
        symlink("not-there-yet", &link).unwrap();
        let mut tab = EditorTab::open(link, &hl).unwrap();
        tab.insert_char('X', &hl);
        tab.save();
        let new = folder.path().join("not-there-yet");
        assert_eq!(on_disk(&new), "X");
        assert_eq!(mode(&new), mode(&usual));
    }

    #[test]
    fn a_read_only_file_stays_and_the_tab_says_why() {
        let (folder, path, mut tab, hl) = tab("one");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o444)).unwrap();
        tab.insert_char('X', &hl);
        tab.save();
        let problem = tab.problem.clone().unwrap();
        assert!(
            problem.starts_with("Not saved: Permission denied"),
            "{problem}"
        );
        assert!(tab.dirty);
        assert_eq!(on_disk(&path), "one");
        assert_eq!(names(folder.path()), ["notes.txt"]);

        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        tab.save();
        assert_eq!(tab.problem, None);
        assert_eq!(on_disk(&path), "Xone");
    }

    #[test]
    fn a_file_with_two_names_keeps_both() {
        let (folder, path, mut tab, hl) = tab("one");
        let other = folder.path().join("other");
        fs::hard_link(&path, &other).unwrap();
        tab.insert_char('X', &hl);
        fs::write(&other, "theirs").unwrap();
        tab.save();
        assert!(tab.conflict.is_some());
        assert_eq!(on_disk(&other), "theirs");
        tab.keep_mine();
        assert_eq!(on_disk(&other), "Xone");
        assert!(!tab.dirty && !tab.follow_disk(&hl));
    }

    /// Set a label, and say whether this file system has any.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn label(path: &Path, value: &[u8]) -> bool {
        let path = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
        let (name, bytes, length) = (c"user.ocean-test", value.as_ptr().cast(), value.len());
        // SAFETY: the names end with a zero, and the value is as long as is said.
        let result = unsafe {
            #[cfg(target_os = "macos")]
            let result = libc::setxattr(path.as_ptr(), name.as_ptr(), bytes, length, 0, 0);
            #[cfg(target_os = "linux")]
            let result = libc::setxattr(path.as_ptr(), name.as_ptr(), bytes, length, 0);
            result
        };
        result == 0
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn label_of(path: &Path) -> Vec<u8> {
        let path = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
        let mut value = vec![0u8; 64];
        let (name, bytes, length) = (c"user.ocean-test", value.as_mut_ptr().cast(), value.len());
        // SAFETY: the names end with a zero, and the buffer is as long as is said.
        let length = unsafe {
            #[cfg(target_os = "macos")]
            let length = libc::getxattr(path.as_ptr(), name.as_ptr(), bytes, length, 0, 0);
            #[cfg(target_os = "linux")]
            let length = libc::getxattr(path.as_ptr(), name.as_ptr(), bytes, length);
            length
        };
        value.truncate(usize::try_from(length).unwrap_or(0));
        value
    }

    /// Its tags and who else may use it are no part of its text.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn a_save_keeps_the_labels_of_a_file() {
        let (_folder, path, mut tab, hl) = tab("one\n");
        if !label(&path, b"kept") {
            return;
        }
        #[cfg(target_os = "macos")]
        let access = || {
            let mut list = std::process::Command::new("/bin/ls");
            let shown = list.arg("-le").arg(&path).output().unwrap().stdout;
            String::from_utf8(shown).unwrap().contains("allow write")
        };
        #[cfg(target_os = "macos")]
        {
            let mut chmod = std::process::Command::new("/bin/chmod");
            let everybody = ["+a", "everyone allow write"];
            assert!(chmod.args(everybody).arg(&path).status().unwrap().success());
            assert!(access());
        }
        tab.insert_char('X', &hl);
        tab.save();
        assert_eq!(tab.problem, None);
        assert_eq!(on_disk(&path), "Xone\n");
        assert_eq!(label_of(&path), b"kept");
        #[cfg(target_os = "macos")]
        assert!(access());
    }

    /// As with an access list that the folder hands down to every new file.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_label_of_the_same_name_can_say_something_else() {
        let (folder, path, ..) = tab("one\n");
        let new = folder.path().join("new.txt");
        fs::write(&new, "").unwrap();
        if !label(&path, b"kept") {
            return;
        }
        for (value, same) in [(&b"handed down"[..], false), (b"kept", true)] {
            assert!(label(&new, value));
            let taken = takes_labels(&path, &fs::File::open(&new).unwrap());
            assert_eq!(taken.unwrap(), same);
        }
    }

    #[test]
    fn a_file_is_saved_where_the_folder_takes_no_new_one() {
        let (folder, path, mut tab, hl) = tab("one and more");
        let new = folder.path().join("new.txt");
        let mut new_tab = EditorTab::open(new.clone(), &hl).unwrap();
        fs::set_permissions(folder.path(), fs::Permissions::from_mode(0o555)).unwrap();
        tab.set_text("two", &hl);
        tab.save();
        new_tab.insert_char('X', &hl);
        new_tab.save();
        fs::set_permissions(folder.path(), fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(tab.problem, None);
        assert_eq!(on_disk(&path), "two");
        assert!(!tab.dirty && !tab.follow_disk(&hl));
        assert!(new_tab.problem.is_some() && new_tab.dirty && !new.exists());
    }

    /// Writing in place would first empty the file, and then not fit either.
    #[test]
    fn a_full_disk_is_no_reason_to_write_in_place() {
        for (kind, refused) in [
            (io::ErrorKind::PermissionDenied, true),
            (io::ErrorKind::ResourceBusy, true),
            (io::ErrorKind::StorageFull, false),
        ] {
            assert_eq!(takes_no_new_file(&kind.into()), refused, "{kind}");
        }
    }

    #[test]
    fn links_in_a_circle_are_an_error() {
        let folder = tempfile::tempdir().unwrap();
        let link = folder.path().join("a");
        symlink("a", &link).unwrap();
        assert!(behind_links(&link).is_err());
    }
}
