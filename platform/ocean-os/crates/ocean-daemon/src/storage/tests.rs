use std::collections::BTreeSet;
use std::os::unix::fs::PermissionsExt;
use std::process::{Command, Stdio};
use std::time::SystemTime;

use ocean_core::{RequestId, SessionId};
use ocean_store::{Job, JobEnd, JobState, SessionMessageState, SessionMessageStore};
use tempfile::TempDir;

use super::*;
use crate::jobs::{tests::this_program, Place};

const FILE: u64 = 1_000_000;
const MINUTE: Duration = Duration::from_secs(60);

/// The name of what Ocean learned of the code of one repository.
const INDEX: &str = "0a1b2c3d0a1b2c3d0a1b2c3d0a1b2c3d0a1b2c3d0a1b2c3d0a1b2c3d0a1b2c3d.db";

/// An Ocean with something of every kind, most of it from ten days ago. The names of
/// what must never go say why.
struct Ocean {
    folder: TempDir,
    keeper: Keeper,
}

fn days(n: u32) -> Duration {
    DAY * n
}

/// Writes a file that looks as if it was written `age` ago.
fn write(path: &Path, content: &[u8], age: Duration) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
    date_back(path, age);
}

fn date_back(path: &Path, age: Duration) {
    let file = fs::File::open(path).unwrap();
    file.set_modified(SystemTime::now() - age).unwrap();
}

impl Ocean {
    fn new(folder: TempDir, limit: u64) -> Self {
        let home = folder.path().canonicalize().unwrap();
        let (config, state) = (home.join("config"), home.join(".local/state/ocean"));
        fs::create_dir_all(&config).unwrap();
        let places = Places::new(&config, &state).unwrap();
        let file = vec![1; FILE as usize];
        for name in [
            "sessions/work/a-chat.json",
            "rooms.db",
            "room-attachments/room/a-room-file",
            "memory.sqlite",
            "skills/a-skill/SKILL.md",
            "artifacts/holiday.jpg",
            "artifacts/chat/not-of-ocean.txt",
        ] {
            write(&config.join(name), &file, days(10));
        }
        write(
            &config.join("artifacts/chat/a1-1.artifact"),
            &file,
            HOUR * 2,
        );

        let code = ocean_store::places::code_indexes(&state);
        write(&code.join(INDEX), &file, days(5));
        write(&code.join("not-an-index.db"), &file, days(10));

        for (number, age) in [
            (1, days(10)),
            (2, days(5)),
            (3, days(2)),
            (4, HOUR * 3),
            (5, HOUR * 2),
        ] {
            let time = (Utc::now() - age).format("%Y-%m-%dT%H-%M-%SZ");
            let copy = places.copies.join(format!("{number:06}-{time}"));
            write(&copy.join(format!("copy-{number}.gz")), &file, age);
        }
        let now = Utc::now().to_rfc3339();
        write(&places.copies.join("last-check"), now.as_bytes(), HOUR);
        write(
            &places.copies.join("2019-07-holiday/photo"),
            &file,
            days(10),
        );

        let messages = SessionMessageStore::open(home.join("messages.db")).unwrap();
        let jobs = ocean_store::places::jobs(&state, &config).unwrap();
        let place = Place {
            root: jobs.clone(),
            runner: this_program(),
        };
        for name in ["job-read", "job-unread", "job-running"] {
            let number = add_job(&messages, name);
            let id = number.1.simple().to_string();
            let folder = jobs.join(format!("{}-{}", number.0, &id[..8]));
            write(&folder.join(name), &file, days(5));
            date_back(&folder, days(5));
        }
        write(&jobs.join("2019-holiday/photo"), &file, days(10));
        date_back(&jobs.join("2019-holiday"), days(10));

        let updater = home.join(PROGRAMS);
        write(&updater.join("ocean-daemon-0a1b"), &file, days(10));
        fs::create_dir(updater.join("update")).unwrap();
        let target = home.join(BUILD).join("src/platform/ocean-os/target");
        // Of everything, this takes the most.
        let build = vec![1; 4 * FILE as usize];
        write(&target.join("release/build-of-the-updater"), &build, DAY);
        let tag = b"Signature: 8a477f597d28d172789f06886806bc55\n# made by cargo";
        write(&target.join("CACHEDIR.TAG"), tag, days(10));
        let not_from_cargo = home.join(BUILD).join("src/apps/ocean-surface/target");
        write(&not_from_cargo.join("not-from-cargo"), &file, days(10));

        let stop = CancellationToken::new();
        let store = Arc::new(Mutex::new(messages));
        let keeper = Keeper {
            places: Arc::new(places),
            home: Some(home),
            limit: Some(limit),
            jobs: Jobs::new(store, Default::default(), Some(place), stop.clone()),
            undo: None,
            stop,
            report: Box::leak(Box::new(Report::new())),
        };
        Self { folder, keeper }
    }

    fn undo_repository(&self) -> PathBuf {
        self.keeper.places.state.join("undo/project.git")
    }

    /// Git in the undo record.
    fn git(&self, arguments: &[&str], input: Stdio) -> String {
        let output = Command::new("git")
            .arg("-C")
            .arg(self.undo_repository())
            .args(arguments)
            .envs(["AUTHOR", "COMMITTER"].map(|who| (format!("GIT_{who}_NAME"), "Ocean")))
            .envs(["AUTHOR", "COMMITTER"].map(|who| (format!("GIT_{who}_EMAIL"), "ocean")))
            .stdin(input)
            .output()
            .unwrap();
        assert!(output.status.success(), "{arguments:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    /// Adds a call to the undo record that wrote so many small files.
    fn record_small_files(&self, files: usize) {
        let began = Utc::now().timestamp_millis();
        let mut call = format!("commit refs/undo/a/b/{began}\ncommitter Ocean <ocean> 0 +0000\n");
        call += "data 2\n{}\n";
        for number in 0..files {
            call += &format!("M 100644 inline {number}\ndata 6\n{number:06}\n");
        }
        let file = self.folder.path().join("call");
        fs::write(&file, call).unwrap();
        let input = fs::File::open(&file).unwrap();
        self.git(&["fast-import", "--quiet"], input.into());
        fs::remove_file(file).unwrap();
    }

    /// Gives it an undo record with calls that wrote so many files of [`FILE`] bytes, so
    /// long ago.
    fn record_undo(&mut self, calls: &[(usize, Duration)]) {
        let folder = self.keeper.places.state.join("undo");
        self.keeper.undo = Some(UndoStore::open(&folder, self.folder.path(), &[]).unwrap());
        let repository = self.undo_repository();
        let git = |arguments: &[&str]| self.git(arguments, Stdio::null());
        fs::create_dir_all(&repository).unwrap();
        git(&["init", "-q", "--bare"]);
        let file = self.folder.path().join("noise");
        for (files, age) in calls {
            git(&["read-tree", "--empty"]);
            for number in 0..*files {
                // Nothing that Git can make smaller.
                let mut noise = vec![0; FILE as usize];
                getrandom::fill(&mut noise).unwrap();
                fs::write(&file, noise).unwrap();
                let blob = git(&["hash-object", "-w", file.to_str().unwrap()]);
                let entry = format!("100644,{blob},{number}");
                git(&["update-index", "--add", "--cacheinfo", &entry]);
            }
            let commit = git(&["commit-tree", "-m", "{}", &git(&["write-tree"])]);
            let began = (Utc::now() - *age).timestamp_millis();
            git(&["update-ref", &format!("refs/undo/a/b/{began}"), &commit]);
        }
        fs::remove_file(file).unwrap();
        for folder in fs::read_dir(repository.join("objects")).unwrap() {
            for object in fs::read_dir(folder.unwrap().path()).unwrap() {
                date_back(&object.unwrap().path(), HOUR * 2);
            }
        }
    }

    fn target(&self) -> PathBuf {
        let build = self.folder.path().join(BUILD);
        build.join("src/platform/ocean-os/target")
    }

    /// The names of all files, without their folders.
    fn files(&self) -> BTreeSet<String> {
        let mut files = BTreeSet::new();
        let mut folders = vec![self.folder.path().to_owned()];
        while let Some(folder) = folders.pop() {
            for entry in fs::read_dir(folder).unwrap() {
                let entry = entry.unwrap();
                if entry.file_type().unwrap().is_dir() {
                    folders.push(entry.path());
                } else {
                    files.insert(entry.file_name().into_string().unwrap());
                }
            }
        }
        files
    }

    /// What a look at the disk deletes.
    async fn deleted(&self) -> Vec<String> {
        let before = self.files();
        self.keeper.look().await;
        before.difference(&self.files()).cloned().collect()
    }

    fn limited(&self) -> u64 {
        let last = self.keeper.report.last.lock().unwrap();
        last.as_ref().unwrap().limited_bytes
    }

    fn is_over(&self) -> bool {
        self.keeper.report.over_the_limit.load(Relaxed)
    }
}

/// A job in the background that `name` says the state of. It began five days ago.
fn add_job(store: &SessionMessageStore, name: &str) -> (i64, RequestId) {
    let at = (Utc::now() - days(5)).timestamp_millis();
    let job = Job {
        number: 0,
        id: RequestId::new_v4(),
        session: SessionId::new_v4(),
        turn: RequestId::new_v4(),
        call: "call".into(),
        message: None,
        device: None,
        command: name.into(),
        folder: "/project".into(),
        state: JobState::Running,
        exit: None,
        started_ms: at,
        finished_ms: None,
        background: true,
        wait: None,
    };
    let number = store.create_job(&job, 64).unwrap().unwrap();
    store.detach_job(job.id).unwrap();
    if name != "job-running" {
        let end = JobEnd {
            state: JobState::Ended,
            exit: Some(0),
            finished_ms: at,
            message_state: SessionMessageState::Done,
            reason: None,
            result: "{}".into(),
        };
        store.finish_job(job.id, &end, at).unwrap();
    }
    if name == "job-read" {
        let turn = RequestId::new_v4();
        store.told_about_jobs(turn, &[job.id], &[], at).unwrap();
        store.answered(job.session, turn).unwrap();
    }
    (number, job.id)
}

fn temporary() -> TempDir {
    tempfile::tempdir().unwrap()
}

#[tokio::test]
async fn the_oldest_goes_first_and_only_until_there_is_room() {
    let mut ocean = Ocean::new(temporary(), u64::MAX);
    assert_eq!(ocean.deleted().await, [""; 0]);
    let all = ocean.limited();

    // What the updater can make again goes before anything else.
    ocean.keeper.limit = Some(all - FILE / 2);
    assert_eq!(
        ocean.deleted().await,
        ["CACHEDIR.TAG", "build-of-the-updater"]
    );
    // The copy of ten days ago is enough.
    ocean.keeper.limit = Some(ocean.limited() - 1);
    assert_eq!(ocean.deleted().await, ["copy-1.gz"]);
    // What is five days old, but not what is two days old.
    ocean.keeper.limit = Some(ocean.limited() - FILE / 2);
    assert_eq!(ocean.deleted().await, [INDEX, "copy-2.gz", "job-read"]);
    assert!(!ocean.is_over());
    assert_eq!(ocean.deleted().await, [""; 0]);
    // A broken `[storage]` is no reason to delete anything.
    ocean.keeper.limit = None;
    assert_eq!(ocean.deleted().await, [""; 0]);
}

#[tokio::test]
async fn what_the_undo_record_can_free_saves_younger_data() {
    let mut ocean = Ocean::new(temporary(), u64::MAX);
    ocean.record_undo(&[(1, days(8)), (6, days(5)), (1, HOUR * 2)]);
    ocean.keeper.look().await;
    // The build, everything from more than three days ago, and no more.
    let too_much = 4 + 2 + 1 + 1 + 7;
    ocean.keeper.limit = Some(ocean.limited() - too_much * FILE + FILE / 2);
    let deleted = ocean.deleted().await;
    let of_others = |name: &&String| !name.starts_with("pack-") && name.contains(['.', '-']);
    let deleted: Vec<_> = deleted.iter().filter(of_others).collect();
    assert_eq!(
        deleted,
        [
            INDEX,
            "CACHEDIR.TAG",
            "build-of-the-updater",
            "copy-1.gz",
            "copy-2.gz",
            "job-read"
        ]
    );
    let undo = ocean.keeper.undo.as_ref().unwrap();
    let left = undo.size().await.unwrap();
    assert!((FILE..2 * FILE).contains(&left), "{left}");
    assert!(!ocean.is_over());
}

/// Git keeps an index beside its packs, which is large when the files are small.
#[tokio::test]
async fn a_packed_undo_record_has_nothing_to_free() {
    let mut ocean = Ocean::new(temporary(), u64::MAX);
    ocean.record_undo(&[(1, HOUR * 2)]);
    ocean.record_small_files(10_000);
    let undo = ocean.keeper.undo.as_ref().unwrap();
    undo.pack().await.unwrap();
    ocean.keeper.look().await;
    ocean.keeper.limit = Some(ocean.limited() - FILE / 2);
    let build = ["CACHEDIR.TAG", "build-of-the-updater"];
    assert_eq!(ocean.deleted().await, build);

    ocean.keeper.limit = Some(ocean.limited() - 1);
    assert_eq!(ocean.deleted().await, ["copy-1.gz"]);
    assert!(!ocean.is_over());
    assert_eq!(ocean.deleted().await, [""; 0]);
}

/// Git needs room to pack, and may have none.
#[tokio::test]
async fn an_undo_record_that_cannot_be_packed_leaves_it_to_the_others() {
    let mut ocean = Ocean::new(temporary(), u64::MAX);
    ocean.record_undo(&[(6, days(8)), (1, HOUR * 2)]);
    ocean.keeper.look().await;
    // The undo record, the build and the oldest copy would be enough, and all others
    // together almost are.
    ocean.keeper.limit = Some(ocean.limited() - 11 * FILE - FILE / 2);
    let settings = ocean.undo_repository().join("config");
    let good = fs::read(&settings).unwrap();
    // Only packing reads this.
    fs::write(
        &settings,
        [&good[..], b"[gc]\naggressiveWindow = none\n"].concat(),
    )
    .unwrap();
    let deleted = ocean.deleted().await;
    assert!(deleted.contains(&"copy-4.gz".to_owned()), "{deleted:?}");
    assert!(ocean.is_over());
    fs::write(&settings, good).unwrap();
    ocean.keeper.look().await;
    assert!(!ocean.is_over());
}

#[tokio::test]
async fn nothing_that_is_protected_goes_however_low_the_limit() {
    let ocean = Ocean::new(temporary(), 1);
    ocean.keeper.look().await;
    let left = ocean.files().into_iter();
    let left: Vec<_> = left
        .filter(|name| !name.starts_with("messages.db"))
        .collect();
    assert_eq!(
        left,
        [
            "SKILL.md",
            "a-chat.json",
            "a-room-file",
            "copy-5.gz",
            "holiday.jpg",
            "job-running",
            "job-unread",
            "last-check",
            "memory.sqlite",
            "not-an-index.db",
            "not-from-cargo",
            "not-of-ocean.txt",
            "ocean-daemon-0a1b",
            "photo",
            "rooms.db",
        ]
    );
    let photos = ["copies", "jobs"].map(|kind| {
        let folder = ocean.keeper.places.state.join(kind);
        let mut own = fs::read_dir(folder).unwrap();
        let mut inside = fs::read_dir(own.next().unwrap().unwrap().path()).unwrap();
        inside.any(|entry| entry.unwrap().path().join("photo").exists())
    });
    assert_eq!(photos, [true, true]);
    assert!(ocean.is_over());
    let problems = ocean.keeper.report.problems();
    assert!(problems.contains(&"storage-limit"), "{problems:?}");
}

#[tokio::test]
async fn nothing_goes_for_a_build_that_an_update_still_uses() {
    let mut ocean = Ocean::new(temporary(), u64::MAX);
    ocean.keeper.look().await;
    let all = ocean.limited();
    let lock = ocean.folder.path().join(PROGRAMS).join("update/.lock");
    fs::create_dir(&lock).unwrap();

    ocean.keeper.limit = Some(all - FILE / 2);
    assert_eq!(ocean.deleted().await, [""; 0]);
    assert!(ocean.is_over());
    // Without the build there is still too much, but the copy of ten days ago is enough.
    ocean.keeper.limit = Some(all - 4 * FILE - FILE / 2);
    assert_eq!(ocean.deleted().await, ["copy-1.gz"]);
    assert!(ocean.is_over());

    fs::remove_dir(&lock).unwrap();
    let build = ["CACHEDIR.TAG", "build-of-the-updater"];
    assert_eq!(ocean.deleted().await, build);
    assert!(!ocean.is_over());
}

#[tokio::test]
async fn nothing_goes_for_a_build_that_cannot_be_deleted() {
    let mut ocean = Ocean::new(temporary(), u64::MAX);
    ocean.keeper.look().await;
    ocean.keeper.limit = Some(ocean.limited() - FILE / 2);
    let update = ocean.folder.path().join(PROGRAMS).join("update");
    let allow = |mode| fs::set_permissions(&update, fs::Permissions::from_mode(mode)).unwrap();
    allow(0o500);
    assert_eq!(ocean.deleted().await, [""; 0]);
    assert!(ocean.is_over());

    allow(0o700);
    let build = ["CACHEDIR.TAG", "build-of-the-updater"];
    assert_eq!(ocean.deleted().await, build);
    assert!(!ocean.is_over());
}

#[test]
fn a_build_is_left_alone_while_an_update_runs() {
    let ocean = Ocean::new(temporary(), 1);
    let home = ocean.folder.path();
    let lock = home.join(PROGRAMS).join("update/.lock");
    fs::create_dir(&lock).unwrap();
    remove_build(home).unwrap();
    assert!(ocean.target().exists());
    fs::remove_dir(&lock).unwrap();

    // One that a stopped daemon had begun to delete.
    let half = home.join(BUILD).join("old-build-daemon/half");
    write(&half, b"", MINUTE);
    remove_build(home).unwrap();
    assert!(!ocean.target().exists() && !half.exists());
    assert!(!lock.exists());

    // It works without an updater, and does not follow a link out of the build.
    let elsewhere = home.join("elsewhere");
    write(
        &elsewhere.join("CACHEDIR.TAG"),
        b"Signature: 8a477f597d28d172789f06886806bc55",
        MINUTE,
    );
    std::os::unix::fs::symlink(&elsewhere, ocean.target()).unwrap();
    fs::remove_dir_all(home.join(PROGRAMS)).unwrap();
    remove_build(home).unwrap();
    assert!(elsewhere.join("CACHEDIR.TAG").exists());
}

#[test]
fn an_update_that_runs_keeps_its_build_and_the_lock() {
    let ocean = Ocean::new(temporary(), 1);
    let home = ocean.folder.path();
    let path = home.join(PROGRAMS).join("update/.lock");
    let (target, old) = (ocean.target(), home.join("old"));
    let lock = || {
        let path = path.clone();
        let mut lock = UpdateLock { path, held: false };
        move_build(&target, &old, &mut lock).unwrap()
    };
    fs::create_dir(&path).unwrap();
    assert!(!lock());
    assert!(target.exists() && path.exists());
    fs::remove_dir(&path).unwrap();
    assert!(lock());
    assert!(old.exists() && !path.exists());
}

#[test]
fn the_files_of_a_build_are_those_in_its_folders() {
    let folder = temporary();
    let build = folder.path().join("build");
    for name in ["CACHEDIR.TAG", "debug/a", "debug/deps/b", "release/c/d/e"] {
        write(&build.join(name), b"x", MINUTE);
    }
    let elsewhere = folder.path().join("elsewhere");
    write(&elsewhere.join("not-from-cargo"), b"x", MINUTE);
    std::os::unix::fs::symlink(&elsewhere, build.join("debug/link")).unwrap();
    let files = FilesBelow::of(&build).unwrap().map(|file| {
        let file = file.unwrap();
        file.file_name().unwrap().to_str().unwrap().to_owned()
    });
    let files: BTreeSet<_> = files.collect();
    assert_eq!(files, ["a", "b", "e", "link"].map(String::from).into());
}

/// A disk of 100 MB with the usual file system, which goes with it.
struct SmallDisk {
    folder: TempDir,
}

impl SmallDisk {
    /// `None` where this test must not mount one: it does so only on the throwaway
    /// machines that test pull requests.
    fn new() -> Option<Self> {
        std::env::var_os("CI")?;
        let disk = Self {
            folder: temporary(),
        };
        let root = disk.root();
        fs::create_dir(&root).unwrap();
        let run = |program: &str, arguments: &[&str], paths: &[&Path]| {
            let mut command = Command::new(program);
            let status = command.args(arguments).args(paths).status();
            status.is_ok_and(|status| status.success())
        };
        let mounted = if cfg!(target_os = "macos") {
            let image = disk.folder.path().join("disk.dmg");
            let create = ["create", "-quiet", "-size", "100m", "-fs", "APFS"];
            let attach = ["attach", "-quiet", "-nobrowse", "-mountpoint"];
            run("hdiutil", &create, &[&image]) && run("hdiutil", &attach, &[&root, &image])
        } else {
            let image = disk.folder.path().join("disk");
            let file = fs::File::create(&image).unwrap();
            file.set_len(100_000_000).unwrap();
            // SAFETY: both always succeed.
            let (user, group) = unsafe { (libc::geteuid(), libc::getegid()) };
            let owner = format!("root_owner={user}:{group}");
            let mount = ["-n", "mount", "-o", "loop"];
            run("mkfs.ext4", &["-q", "-E", &owner], &[&image])
                && run("sudo", &mount, &[&image, &root])
        };
        mounted.then_some(disk)
    }

    fn root(&self) -> PathBuf {
        self.folder.path().join("root")
    }

    /// Leaves no room, not even for an empty folder, and returns the largest file.
    fn fill(&self) -> PathBuf {
        let folder = self.root().join("of-somebody-else");
        fs::create_dir(&folder).unwrap();
        let film = folder.join("film");
        let mut file = fs::File::create(&film).unwrap();
        let full = loop {
            if let Err(error) = io::Write::write_all(&mut file, &[1; 4096]) {
                break error;
            }
        };
        assert_eq!(full.kind(), ErrorKind::StorageFull);
        file.sync_all().unwrap();
        let mut folders = (0..).map(|number| fs::create_dir(folder.join(number.to_string())));
        let full = folders.find_map(Result::err).unwrap();
        assert_eq!(full.kind(), ErrorKind::StorageFull);
        film
    }
}

impl Drop for SmallDisk {
    fn drop(&mut self) {
        // By force, because a database on it can still be open.
        let mut command = if cfg!(target_os = "macos") {
            let mut command = Command::new("hdiutil");
            command.args(["detach", "-quiet", "-force"]);
            command
        } else {
            let mut command = Command::new("sudo");
            command.args(["-n", "umount", "-l"]);
            command
        };
        let _ = command.arg(self.root()).status();
    }
}

#[tokio::test]
async fn on_a_full_disk_the_build_still_goes_before_anything_else() {
    let Some(disk) = SmallDisk::new() else {
        eprintln!("skipped: no small disk can be made here");
        return;
    };
    let mut ocean = Ocean::new(tempfile::tempdir_in(disk.root()).unwrap(), u64::MAX);
    ocean.keeper.look().await;
    ocean.keeper.limit = Some(ocean.limited() - FILE / 2);
    disk.fill();
    let build = ["CACHEDIR.TAG", "build-of-the-updater"];
    assert_eq!(ocean.deleted().await, build);
    assert!(!ocean.is_over());
}

/// An Ocean from npm has no build that could make the first room.
#[tokio::test]
async fn on_a_full_disk_the_oldest_copy_goes_alone_if_that_is_enough() {
    let Some(disk) = SmallDisk::new() else {
        eprintln!("skipped: no small disk can be made here");
        return;
    };
    let mut ocean = Ocean::new(tempfile::tempdir_in(disk.root()).unwrap(), u64::MAX);
    fs::remove_dir_all(ocean.target()).unwrap();
    ocean.keeper.look().await;
    ocean.keeper.limit = Some(ocean.limited() - FILE / 2);
    disk.fill();
    assert_eq!(ocean.deleted().await, ["copy-1.gz"]);
    assert!(!ocean.is_over());
}

#[tokio::test]
async fn a_full_disk_gets_room_again_and_loses_nothing_that_is_protected() {
    let Some(disk) = SmallDisk::new() else {
        eprintln!("skipped: no small disk can be made here");
        return;
    };
    let ocean = Ocean::new(tempfile::tempdir_in(disk.root()).unwrap(), 1);
    let film = disk.fill();
    let size = fs::metadata(&film).unwrap().len();

    let deleted = ocean.deleted().await;
    for name in [
        "build-of-the-updater",
        "copy-4.gz",
        "job-read",
        "a1-1.artifact",
    ] {
        assert!(deleted.contains(&name.to_owned()), "{name}: {deleted:?}");
    }
    let left = ocean.files();
    for name in [
        "a-chat.json",
        "rooms.db",
        "copy-5.gz",
        "job-unread",
        "job-running",
        "photo",
    ] {
        assert!(left.contains(name), "{name}: {left:?}");
    }
    assert_eq!(fs::metadata(&film).unwrap().len(), size);
    let problems = ocean.keeper.report.problems();
    assert_eq!(problems, ["disk-low", "storage-limit"]);
}
