//! A search root that exists but cannot be read. This is the only test in its
//! file, because the limit on open files applies to the whole process.
#![cfg(unix)]

use ocean_search::{search_path, PathOptions, SearchError, SearchOptions};

#[test]
fn a_root_that_cannot_be_read_ends_the_search() {
    let temp = tempfile::TempDir::new().unwrap();
    std::fs::write(temp.path().join("a"), "hit\n").unwrap();
    let options = PathOptions::new(
        temp.path(),
        SearchOptions {
            pattern: "hit".into(),
            ..SearchOptions::default()
        },
    );

    let mut before = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    assert_eq!(
        unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut before) },
        0
    );
    let none = libc::rlimit {
        rlim_cur: 0,
        ..before
    };
    assert_eq!(unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &none) }, 0);
    let result = search_path(&options);
    assert_eq!(unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &before) }, 0);

    let Err(SearchError::Walk(message)) = result else {
        panic!("expected a walk error, got {result:?}")
    };
    assert!(
        message.contains(&temp.path().display().to_string()),
        "{message}"
    );
}
