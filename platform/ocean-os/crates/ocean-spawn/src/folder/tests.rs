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

/// The others of the runtime go on, although it has one thread and that one asks.
#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn a_question_on_an_async_thread_holds_up_nobody() {
    let (_root, folder) = folder("spawn-asks");
    let _disk = DeadDisk::with("/spawn-asks");
    let begun = Instant::now();
    let asks = tokio::spawn(async move {
        let first = ask_one(&folder, |_| ());
        let begun = Instant::now();
        assert_eq!(ask_one(&folder, |_| ()), Err(NoAnswer));
        assert!(begun.elapsed() < Duration::from_secs(1), "it is known now");
        first
    });
    while open().questions.is_empty() {
        thread::sleep(Duration::from_millis(1));
    }
    tokio::spawn(async {}).await.unwrap();
    assert!(begun.elapsed() < SHORT_PATIENCE);
    assert_eq!(asks.await.unwrap(), Err(NoAnswer));
}

#[tokio::test(start_paused = true)]
async fn nothing_begins_in_a_folder_that_does_not_answer() {
    let (_root, folder) = folder("spawn-never");
    let disk = DeadDisk::with("/spawn-never");
    let begin = || panic!("it begins");
    assert_eq!(read_in(&folder, begin).await, Err(NoAnswer));
    let begin = |_: &mut Command| panic!("it begins");
    let started: io::Result<()> = start_in(&folder, Command::new("true"), begin).await;
    assert_eq!(started.unwrap_err().to_string(), NoAnswer.to_string());

    drop(disk);
    tokio::time::resume();
    assert!(look_at(&folder).await.is_some());
    assert_eq!(read_in(&folder, || 7).await, Ok(7));
    let mut pwd = Command::new("pwd");
    pwd.stdout(std::process::Stdio::piped());
    let child = start_in(&folder, pwd, Command::spawn).await.unwrap();
    let printed = child.wait_with_output().await.unwrap().stdout;
    let real = folder.canonicalize().unwrap();
    assert_eq!(Path::new(String::from_utf8(printed).unwrap().trim()), real);
}

/// A disk can stop answering in the middle, and a link can lead to another one. Whoever
/// waited may have gone away long before.
#[tokio::test(start_paused = true)]
async fn work_that_never_ends_is_given_up_and_does_not_begin_again() {
    let (_root, folder) = folder("endless");
    let begun = Arc::new(Mutex::new(0));
    let (end, never) = mpsc::channel::<()>();
    let never = Arc::new(Mutex::new(never));
    let work = |file: &'static str| {
        let (begun, never) = (begun.clone(), never.clone());
        read_about(&folder, file, move || {
            *lock(&begun) += 1;
            file != "a link" || lock(&never).recv().is_ok()
        })
    };
    let clock = async {
        while *lock(&begun) == 0 {
            tokio::task::yield_now().await;
        }
        tokio::time::advance(LONGEST).await;
    };
    assert_eq!(tokio::join!(work("a link"), clock).0, Err(NoAnswer));
    assert_eq!(work("a link").await, Err(NoAnswer));
    assert_eq!(*lock(&begun), 1);
    // The folder itself answers, and so do the same work on another file and other work.
    assert_eq!(work("a file").await, Ok(true));
    assert_eq!(read_in(&folder, || 7).await, Ok(7));
    assert_eq!(ask_one(&folder, |_| 7), Ok(7));

    drop(end);
    while !open().questions.values().all(|it| it.folder != folder) {
        tokio::task::yield_now().await;
    }
    assert_eq!(work("a link").await, Ok(false));
}

#[tokio::test]
#[should_panic(expected = "as in the work")]
async fn a_panic_reaches_whoever_waits() {
    let (_root, folder) = folder("panics");
    let _ = read_in(&folder, || panic!("as in the work")).await;
}

#[tokio::test]
async fn what_is_no_folder_is_an_answer_as_well() {
    let (_root, folder) = folder("plain");
    let file = folder.join("file");
    std::fs::write(&file, "").unwrap();
    for named in [file, folder.join("gone"), PathBuf::new()] {
        assert_eq!(look_at(&named).await, None, "{}", named.display());
        assert_eq!(reach(&named).await, Ok(()), "{}", named.display());
    }
}

/// Only the files on a disk that does not answer are left out, for one thread together.
#[test]
fn files_in_one_silent_folder_cost_one_thread() {
    let (_root, folder) = folder("spawn-files");
    let [silent, healthy] = ["silent", "healthy"].map(|name| folder.join(name));
    for folder in [&silent, &healthy] {
        std::fs::create_dir(folder).unwrap();
    }
    let disk = DeadDisk::with("/spawn-files/silent");
    let file = healthy.join("file");
    let files = ["a", "b", "c"].map(|name| silent.join(name));
    let files = files.into_iter().chain([file.clone()]).collect();
    let found = ask_about_files(files, |_| 7);
    assert_eq!(found, HashMap::from([(file, 7)]));
    assert_eq!(disk.looks().0, 1);
}

/// A disk that wakes up says more to whoever has the patience, also when somebody without it
/// has just given up.
#[test]
fn who_waits_longer_is_not_refused_because_somebody_gave_up() {
    let (_root, folder) = folder("spawn-waking");
    let file = folder.join("file");
    let _disk = DeadDisk::waking("/spawn-waking", Duration::from_secs(5));
    assert_eq!(ask_one(&folder, |_| 7), Err(NoAnswer));
    let begun = time::Instant::now();
    assert_eq!(ask_one(&folder, |_| 7), Err(NoAnswer), "at once");
    assert_eq!(ask_about_file(file.clone(), |_| 7), Err(NoAnswer), "too");
    assert!(
        begun.elapsed() < Duration::from_secs(1),
        "{:?}",
        begun.elapsed()
    );
    let found = ask_about_files(vec![file.clone()], |_| 7);
    assert_eq!(found, HashMap::from([(file, 7)]));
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
