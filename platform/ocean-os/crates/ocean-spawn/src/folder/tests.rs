use super::{dead_disk::DeadDisk, *};

/// Its path has a part that no other test uses.
fn folder(part: &str) -> (tempfile::TempDir, PathBuf) {
    let root = tempfile::tempdir().unwrap();
    let folder = root.path().join(part);
    std::fs::create_dir(&folder).unwrap();
    (root, folder)
}

#[tokio::test(start_paused = true)]
async fn everybody_waits_for_one_look_and_only_the_first_for_long() {
    let (_root, folder) = folder("spawn-dead");
    let disk = DeadDisk::with("/spawn-dead");
    let begun = Instant::now();
    let patient = tokio::spawn({
        let folder = folder.clone();
        async move { look_at(&folder).await }
    });
    let first = async { tokio::join!(look_in_time(&folder), look_in_time(&folder)) };
    let clock = async {
        tokio::task::yield_now().await;
        tokio::time::advance(PATIENCE - Duration::from_millis(1)).await;
        tokio::time::advance(Duration::from_millis(1)).await;
    };
    let (answers, ()) = tokio::join!(first, clock);
    assert_eq!(answers, (Err(NoAnswer), Err(NoAnswer)));
    assert_eq!(look_in_time(&folder).await, Err(NoAnswer));
    assert!(begun.elapsed() < PATIENCE + Duration::from_secs(1));
    while disk.looks().0 == 0 {
        tokio::task::yield_now().await;
    }
    assert_eq!(disk.looks().0, 1);

    drop(disk);
    assert_eq!(patient.await.unwrap(), folder.canonicalize().ok());
    assert_eq!(look_in_time(&folder).await, Ok(folder.canonicalize().ok()));
}

#[tokio::test]
async fn what_is_no_folder_is_an_answer_as_well() {
    let (_root, folder) = folder("plain");
    let file = folder.join("file");
    std::fs::write(&file, "").unwrap();
    for named in [file, folder.join("gone"), PathBuf::new()] {
        assert_eq!(look_at(&named).await, None, "{}", named.display());
    }
}

/// The attributes of a folder can come from memory while its disk is gone.
#[cfg(target_os = "linux")]
#[test]
fn the_folder_is_read_and_not_only_its_attributes() {
    use std::os::unix::ffi::OsStrExt as _;
    let (_root, folder) = folder("read");
    let path = std::ffi::CString::new(folder.as_os_str().as_bytes()).unwrap();
    // SAFETY: the calls get a path and a buffer that outlive them.
    unsafe {
        let ear = libc::inotify_init1(libc::IN_NONBLOCK);
        assert!(libc::inotify_add_watch(ear, path.as_ptr(), libc::IN_ACCESS) > 0);
        let mut events = [0u8; 1024];
        let mut is_read = || libc::read(ear, events.as_mut_ptr().cast(), events.len()) > 0;
        assert!(folder.canonicalize().unwrap().is_dir() && !is_read());
        assert!(where_is(&folder).is_some() && is_read());
        libc::close(ear);
    }
}
