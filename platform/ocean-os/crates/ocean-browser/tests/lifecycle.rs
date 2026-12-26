//! How a browser starts and ends, with `examples/fake_browser.rs` as Chrome.

#![cfg(all(
    feature = "legacy-chromium",
    any(target_os = "linux", target_os = "macos")
))]

use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use ocean_browser::launch::{attach_running_dir, launch, launch_isolated};
use ocean_browser::{chat_folder, remove_leftovers, BrowserError, BrowserHandle, LaunchConfig};

/// A directory for one test, with a seed that tells the fake browser what to do.
struct Scratch(PathBuf);

impl Scratch {
    fn new(told_to: &str) -> Self {
        static COUNT: AtomicU32 = AtomicU32::new(0);
        let count = COUNT.fetch_add(1, Ordering::Relaxed);
        let name = format!("ocean-lifecycle-{}-{count}", std::process::id());
        let dir = std::env::temp_dir().canonicalize().unwrap().join(name);
        std::fs::create_dir_all(dir.join("seed")).unwrap();
        std::fs::create_dir_all(dir.join("private")).unwrap();
        std::fs::write(dir.join("seed/fake-browser"), told_to).unwrap();
        Self(dir)
    }

    fn seed(&self) -> PathBuf {
        self.0.join("seed")
    }

    /// Where the private profiles are made.
    fn private(&self) -> PathBuf {
        self.0.join("private")
    }

    /// Where the files that chats download are kept.
    fn files(&self) -> PathBuf {
        self.0.join("files")
    }

    fn profiles(&self) -> Vec<PathBuf> {
        inside(&self.private())
    }

    /// Where the browsers write downloads that are not complete.
    fn incoming(&self) -> Vec<PathBuf> {
        inside(&self.files())
    }

    async fn launch(&self) -> Result<BrowserHandle, BrowserError> {
        BrowserHandle::launch_isolated(
            config(Path::new("")),
            Some(self.private()),
            Some(self.seed()),
            Some(chat_folder(&self.files(), "a")),
        )
        .await
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn inside(folder: &Path) -> Vec<PathBuf> {
    let entries = std::fs::read_dir(folder).unwrap();
    entries.map(|entry| entry.unwrap().path()).collect()
}

/// Cargo builds examples before it runs tests, next to them.
fn fake_browser() -> PathBuf {
    let test = std::env::current_exe().unwrap();
    let fake = test
        .ancestors()
        .nth(2)
        .unwrap()
        .join("examples/fake_browser");
    assert!(
        fake.is_file(),
        "run without --test, so that cargo builds {}",
        fake.display()
    );
    fake
}

fn config(profile_dir: &Path) -> LaunchConfig {
    LaunchConfig {
        profile_dir: profile_dir.to_path_buf(),
        profile_directory: None,
        extension_dir: None,
        chrome_executable: Some(fake_browser()),
        headless: true,
        port: 0,
    }
}

/// A browser that runs without Ocean.
struct External(Child);

impl External {
    fn start(profile: &Path) -> Self {
        std::fs::create_dir_all(profile).unwrap();
        let mut command = Command::new(fake_browser());
        command
            .arg(format!("--user-data-dir={}", profile.display()))
            .stderr(Stdio::null());
        Self(command.spawn().unwrap())
    }

    fn is_running(&mut self) -> bool {
        self.0.try_wait().unwrap().is_none()
    }
}

impl Drop for External {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn until<T>(what: &str, mut ready: impl FnMut() -> Option<T>) -> T {
    let started = Instant::now();
    loop {
        if let Some(value) = ready() {
            return value;
        }
        assert!(started.elapsed() < Duration::from_secs(20), "no {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// The process whose number the fake browser wrote into its profile.
fn pid(profile: &Path, file: &str) -> i32 {
    until(file, || {
        let text = std::fs::read_to_string(profile.join(file)).ok()?;
        text.parse().ok()
    })
}

/// Whether a process of this number is there, also one that nobody has reaped.
fn exists(pid: i32) -> bool {
    // SAFETY: signal 0 only asks whether the process exists.
    unsafe { libc::kill(pid, 0) == 0 }
}

#[tokio::test(flavor = "multi_thread")]
async fn cancelled_browser_launch_does_not_orphan_spawned_process() {
    let scratch = Scratch::new("silent stubborn helper");
    let (private, seed, files) = (scratch.private(), scratch.seed(), scratch.files());
    let launch = tokio::spawn(async move {
        let started = launch_isolated(
            &config(Path::new("")),
            Some(&private),
            Some(&seed),
            Some(&files),
        )
        .await;
        started.map(drop)
    });
    let profile = until("private profile", || scratch.profiles().pop());
    let browser = pid(&profile, "browser.pid");
    let helper = pid(&profile, "helper.pid");
    assert!(exists(browser) && exists(helper));

    launch.abort();
    assert!(launch.await.unwrap_err().is_cancelled());
    until("end of both processes and the profile", || {
        (!exists(browser) && !exists(helper) && !profile.exists()).then_some(())
    });
    until("end of its half-written downloads", || {
        scratch.incoming().is_empty().then_some(())
    });
}

#[tokio::test(flavor = "multi_thread")]
async fn every_caller_of_close_waits_until_nothing_is_left() {
    let scratch = Scratch::new("stubborn helper");
    let handle = scratch.launch().await.unwrap();
    let profile = handle.profile_dir().unwrap();
    let (browser, helper) = (pid(&profile, "browser.pid"), pid(&profile, "helper.pid"));
    assert!(handle.is_alive().await && exists(browser) && exists(helper));
    assert_eq!(scratch.incoming().len(), 1);

    let started = Instant::now();
    let close = |handle: BrowserHandle| tokio::spawn(async move { handle.close().await });
    let gave_up = close(handle.clone());
    until("start of closing", || {
        futures::executor::block_on(handle.list_tabs())
            .is_err()
            .then_some(())
    });
    gave_up.abort();
    assert!(gave_up.await.unwrap_err().is_cancelled());
    let (first, second) = (close(handle.clone()), close(handle.clone()));
    first.await.unwrap();
    assert!(!exists(browser) && !profile.exists() && scratch.incoming().is_empty());
    second.await.unwrap();
    until("end of the helper", || (!exists(helper)).then_some(()));
    assert!(
        started.elapsed() >= Duration::from_secs(2),
        "Chrome gets two seconds to quit"
    );

    handle.close().await;
    assert!(!handle.is_alive().await);
    assert!(matches!(
        handle.navigate("about:blank").await,
        Err(BrowserError::Closed)
    ));
    assert!(matches!(
        handle.open_tab("about:blank").await,
        Err(BrowserError::Closed)
    ));
    assert!(matches!(
        handle.start_netcap(10).await,
        Err(BrowserError::Closed)
    ));
    assert_eq!(handle.profile_dir(), Some(profile));
}

#[test]
fn a_browser_dropped_after_its_runtime_still_ends() {
    let scratch = Scratch::new("stubborn helper");
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let handle = runtime.block_on(scratch.launch()).unwrap();
    let profile = handle.profile_dir().unwrap();
    let (browser, helper) = (pid(&profile, "browser.pid"), pid(&profile, "helper.pid"));
    drop(runtime);
    assert!(exists(browser) && exists(helper) && profile.exists());

    let dropped = Instant::now();
    drop(handle);
    assert!(
        dropped.elapsed() < Duration::from_secs(1),
        "dropping does not wait"
    );
    until("end of both processes and the profile", || {
        (!exists(browser) && !exists(helper) && !profile.exists()).then_some(())
    });
}

#[tokio::test]
async fn a_browser_that_ends_at_once_says_why_and_leaves_nothing() {
    let scratch = Scratch::new("broken");
    let error = scratch.launch().await.err().unwrap().to_string();
    assert!(error.contains("this browser is broken"), "{error}");
    assert!(scratch.profiles().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn only_the_browser_of_this_profile_is_attached_to() {
    let scratch = Scratch::new("");
    let profile = scratch.0.join("persistent");
    let mut external = External::start(&profile);
    let port_file = profile.join("DevToolsActivePort");
    let written = until("DevTools port", || std::fs::read_to_string(&port_file).ok());
    let (port, path) = written.split_once('\n').unwrap();
    let url = format!("ws://127.0.0.1:{port}{path}");

    assert!(attach_running_dir(&profile).await.is_some());
    let attached = launch(&config(&profile)).await.unwrap();
    assert_eq!(attached.websocket_address(), url);
    attached.close().await;
    assert!(external.is_running(), "it is not ours to end");

    // The profile's own Chrome has died, and another program has its port now.
    std::fs::write(&port_file, format!("{port}\n/devtools/browser/gone")).unwrap();
    assert!(attach_running_dir(&profile).await.is_none());
    let fresh = launch(&config(&profile)).await.unwrap();
    assert_ne!(fresh.websocket_address(), url);
    let browser = pid(&profile, "browser.pid");
    assert_ne!(browser, external.0.id() as i32);
    fresh.close().await;
    assert!(!exists(browser));
    assert!(external.is_running() && profile.is_dir());
}

#[tokio::test]
async fn a_capture_can_be_stopped_until_another_begins() {
    let scratch = Scratch::new("");
    let browser = scratch.launch().await.unwrap();
    let first = browser.start_netcap(10).await.unwrap();
    let second = browser.start_netcap(10).await.unwrap();
    first.stop().await;
    assert!(browser.captured_requests().await.is_ok());
    second.stop().await;
    assert!(matches!(
        browser.captured_requests().await,
        Err(BrowserError::NoCapture)
    ));

    let third = browser.start_netcap(10).await.unwrap();
    browser.close().await;
    third.stop().await;
}

#[test]
fn only_what_a_dead_ocean_left_is_removed() {
    let scratch = Scratch::new("");
    let root = scratch.private();
    let mut gone = Command::new("true").spawn().unwrap();
    gone.wait().unwrap();
    let of = |pid: u32, rest: &str| root.join(format!("ocean-chrome-{pid}-{rest}"));

    let left = of(gone.id(), "1a-0");
    let mut orphan = External::start(&left);
    pid(&left, "browser.pid");
    let empty = of(gone.id(), "1a-1");
    std::fs::create_dir(&empty).unwrap();

    // Not one of these is a leftover, whatever it looks like.
    let in_use = of(std::os::unix::process::parent_id(), "1a-2");
    let mut running = External::start(&in_use);
    pid(&in_use, "browser.pid");
    let other_name = of(gone.id(), "1a-0-notes");
    let mut on_other_name = External::start(&other_name);
    pid(&other_name, "browser.pid");
    let real_profile = scratch.0.join("real-profile");
    let mut real = External::start(&real_profile);
    pid(&real_profile, "browser.pid");
    let link = of(gone.id(), "1a-3");
    std::os::unix::fs::symlink(&real_profile, &link).unwrap();
    let file = of(gone.id(), "1a-4");
    std::fs::write(&file, "a file").unwrap();
    let mut talks_about_it = Command::new("sh")
        .args(["-c", "sleep 60; true", "sh"])
        .arg(format!("see --user-data-dir={} in the log", left.display()))
        .spawn()
        .map(External)
        .unwrap();

    remove_leftovers(&root);

    assert_eq!(orphan.0.wait().unwrap().signal(), Some(libc::SIGKILL));
    assert!(!left.exists() && !empty.exists());
    assert!(running.is_running() && in_use.is_dir());
    assert!(on_other_name.is_running() && other_name.is_dir());
    assert!(real.is_running() && real_profile.is_dir() && link.is_symlink());
    assert!(file.is_file());
    assert!(talks_about_it.is_running());
}
