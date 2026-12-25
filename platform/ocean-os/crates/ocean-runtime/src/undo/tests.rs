//! Real Git, in a temporary home with a temporary project.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::Write;
use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime};

use tempfile::TempDir;

use super::*;
use crate::round_listener::RoundListener;

mod in_the_loop;
mod taking_back;

const DAY: Duration = Duration::from_secs(24 * 60 * 60);

/// A home with a project in it, and a store.
struct World {
    home: PathBuf,
    project: PathBuf,
    store: Arc<UndoStore>,
    _folder: TempDir,
}

impl World {
    /// The project has one commit, with `files` in it.
    fn new(files: &[(&str, &str)]) -> Self {
        let folder = tempfile::tempdir().unwrap();
        let home = folder.path().canonicalize().unwrap().join("home");
        let project = home.join("dev/project");
        std::fs::create_dir_all(&project).unwrap();
        // After a commit Git would go on in the background and change `.git`.
        let person = "[user]\nname = Person\nemail = p@localhost\n[maintenance]\nauto = false\n";
        std::fs::write(home.join(".gitconfig"), person).unwrap();
        let world = Self {
            store: open(&home),
            home,
            project,
            _folder: folder,
        };
        world.git(&["init", "-q", "-b", "main"]);
        for (path, text) in files {
            world.write(path, text);
        }
        world.git(&["add", "-A"]);
        world.git(&["commit", "-q", "--allow-empty", "-m", "start"]);
        world
    }

    /// Makes the store run this script as Git.
    fn replace_git(&mut self, text: &str) {
        let git = self.home.join("git");
        script(&git, text);
        Arc::get_mut(&mut self.store).unwrap().program.path = git.into();
    }

    fn write(&self, path: &str, text: impl AsRef<[u8]>) {
        let path = self.project.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    /// Runs Git in the project, as the person whose home this is.
    fn git(&self, args: &[&str]) -> String {
        self.git_in(&self.project, args)
    }

    fn git_in(&self, folder: &Path, args: &[&str]) -> String {
        self.run(Command::new("git").args(args).current_dir(folder))
    }

    fn sh(&self, script: &str) {
        let mut sh = Command::new("sh");
        self.run(sh.args(["-ec", script]).current_dir(&self.project));
    }

    fn run(&self, command: &mut Command) -> String {
        for name in ["GIT_DIR", "GIT_INDEX_FILE", "GIT_WORK_TREE"] {
            command.env_remove(name);
        }
        command.env_remove("XDG_CONFIG_HOME");
        command
            .env("HOME", &self.home)
            .env("GIT_CONFIG_NOSYSTEM", "1");
        let output = command.output().unwrap();
        let errors = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{command:?}: {errors}");
        String::from_utf8(output.stdout).unwrap()
    }

    async fn snapshot(&self) -> Snapshot {
        self.store.snapshot(&self.project).await.unwrap()
    }

    fn turn(&self, chat: Uuid) -> Arc<Recorder> {
        self.store.recorder(chat, Uuid::new_v4(), &self.project, "")
    }

    /// Runs `work` as one call of `chat`. `None` when the store keeps nothing.
    async fn call(&self, chat: Uuid, tool: &str, work: impl FnOnce()) -> Option<RecordedCall> {
        let recorder = self.turn(chat);
        let call = recorder.before(tool, "call").await;
        let call = call.expect("the call is recorded");
        work();
        drop(call);
        self.store.settle().await;
        let calls = self.store.calls(chat).await.unwrap();
        calls.into_iter().find(|call| call.turn == recorder.turn)
    }

    /// Writes a file and reports it, as an edit tool does.
    fn edit(&self, recorder: &Arc<Recorder>, path: &str, text: &str) {
        self.write(path, text);
        recorder.wrote(&self.project.join(path));
    }

    /// The only repository in the store.
    fn repository(&self) -> Repository {
        let mut repositories = self.store.repositories().unwrap();
        assert_eq!(repositories.len(), 1);
        repositories.remove(0)
    }

    /// Everything that the store holds, unpacked.
    async fn stored_bytes(&self) -> Vec<u8> {
        let git = self.repository().git();
        let all = git.args(["cat-file", "--batch-all-objects", "--batch"]);
        all.run().await.unwrap().stdout
    }

    /// Makes a call look `age` old.
    async fn date_back(&self, call: &RecordedCall, age: Duration) {
        let chat = format!("refs/undo/{}/{}", call.session, call.turn);
        let old = call.n - age.as_millis() as u64;
        let repository = &call.repository;
        let end = call.end.as_deref();
        repository
            .set_ref(&format!("{chat}/{old}"), end)
            .await
            .unwrap();
        repository
            .set_ref(&format!("{chat}/{}", call.n), None)
            .await
            .unwrap();
    }
}

fn open(home: &Path) -> Arc<UndoStore> {
    let own = [".config/ocean-rs", "state"].map(|folder| home.join(folder));
    UndoStore::open(&home.join(".local/state/ocean/undo"), home, &own).unwrap()
}

/// Another process writes the script. If this one did, a program that starts in
/// another test could hold the file open and keep it from running.
fn script(path: &Path, text: &str) {
    let mut sh = Command::new("sh")
        .args(["-ec", "cat > \"$0\"; chmod +x \"$0\""])
        .arg(path)
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = sh.stdin.take().unwrap();
    input.write_all(text.as_bytes()).unwrap();
    drop(input);
    assert!(sh.wait().unwrap().success());
}

/// `path` and everything below it: mode, time of the last change, and bytes.
fn everything(path: &Path) -> BTreeMap<PathBuf, (u32, SystemTime, Vec<u8>)> {
    let mut found = BTreeMap::new();
    let meta = path.symlink_metadata().unwrap();
    let bytes = if meta.is_dir() {
        for entry in std::fs::read_dir(path).unwrap() {
            found.extend(everything(&entry.unwrap().path()));
        }
        Vec::new()
    } else if meta.is_symlink() {
        let target = path.read_link().unwrap();
        target.into_os_string().into_encoded_bytes()
    } else {
        std::fs::read(path).unwrap()
    };
    let state = (meta.mode(), meta.modified().unwrap(), bytes);
    found.insert(path.to_path_buf(), state);
    found
}

/// A file as Git stores it: its mode and its bytes.
type Stored = (String, Vec<u8>);

/// The files below `folder`, without its Git data.
fn files(folder: &Path) -> BTreeMap<String, Stored> {
    let mut files = BTreeMap::new();
    let entries = std::fs::read_dir(folder).unwrap();
    let entries = entries.map(|entry| entry.unwrap().path());
    let project = entries.filter(|path| !path.ends_with(".git"));
    for (path, (mode, _, bytes)) in project.flat_map(|path| everything(&path)) {
        let path = path.strip_prefix(folder).unwrap();
        let mode = match mode & 0o170000 {
            0o120000 => "120000",
            0o100000 if mode & 0o100 != 0 => "100755",
            0o100000 => "100644",
            _ => continue,
        };
        let path = path.to_str().unwrap().to_string();
        files.insert(path, (mode.to_string(), bytes));
    }
    files
}

/// The files of a copy.
async fn copied(snapshot: &Snapshot) -> BTreeMap<String, Stored> {
    let empty = snapshot
        .repository
        .git()
        .args(["hash-object", "-t", "tree"]);
    let empty = empty.args(["-w", "/dev/null"]).line().await.unwrap();
    let changes = snapshot.repository.diff(&empty, &snapshot.tree);
    let mut files = BTreeMap::new();
    for change in changes.await.unwrap() {
        let file = stored(&snapshot.repository, &change.after).await.unwrap();
        files.insert(change.path, file);
    }
    files
}

async fn stored(repository: &Repository, file: &Option<FileState>) -> Option<Stored> {
    let file = file.as_ref()?;
    let blob = repository.git().args(["cat-file", "blob", &file.id]);
    Some((file.mode.clone(), blob.run().await.unwrap().stdout))
}

async fn changed(call: &RecordedCall) -> Vec<String> {
    let changes = call.changes().await.unwrap();
    changes.into_iter().map(|change| change.path).collect()
}

/// How many calls the blame rule still knows. Only the last one may stay when
/// nothing runs.
fn calls_in_mind(store: &UndoStore) -> usize {
    let folders = lock(&store.folders);
    folders
        .values()
        .map(|folder| lock(&folder.calls).len())
        .sum()
}

/// The keys whose values are not the same in both.
fn differences<K: Ord + Clone, V: PartialEq>(
    a: &BTreeMap<K, V>,
    b: &BTreeMap<K, V>,
) -> BTreeSet<K> {
    let keys = a.keys().chain(b.keys());
    keys.filter(|key| a.get(key) != b.get(key))
        .cloned()
        .collect()
}

fn left_out(expected: &[(&str, Why)]) -> LeftOut {
    let expected = expected.iter();
    expected
        .map(|(path, why)| (path.to_string(), *why))
        .collect()
}

#[tokio::test]
async fn the_project_stays_as_it_is() {
    let world = World::new(&[
        ("kept.txt", "one\n"),
        ("staged.txt", "one\n"),
        ("changed.txt", "one\n"),
        ("gone.txt", "one\n"),
        (".gitignore", "*.log\n"),
    ]);
    world.git(&["worktree", "add", "-q", "../other"]);
    world.write("staged.txt", "two\n");
    world.write("staged and new.txt", "new\n");
    world.git(&["add", "-A"]);
    world.write("staged.txt", "three\n");
    world.write("changed.txt", "two\n");
    world.write("new.txt", "new\n");
    world.write("ignored.log", "log\n");
    std::fs::remove_file(world.project.join("gone.txt")).unwrap();
    world.git(&["init", "-q", "nested"]);
    let status = || world.git(&["status", "--porcelain=v2", "--branch"]);
    let status_before = status();
    // Git now has a reason to refresh the project's staging area.
    let kept = world.project.join("kept.txt");
    let kept = File::options().write(true).open(kept).unwrap();
    let an_hour_ago = SystemTime::now() - Duration::from_secs(60 * 60);
    kept.set_modified(an_hour_ago).unwrap();
    let projects = world.home.join("dev");
    let before = everything(&projects);

    let snapshot = world.snapshot().await;
    let other = world.store.snapshot(&projects.join("other")).await;
    assert_ne!(other.unwrap().tree, snapshot.tree);
    let chat = Uuid::new_v4();
    assert!(world.call(chat, "bash", || ()).await.is_none());
    let copy = world.home.join("copy");
    world.store.export(&snapshot, &copy).await.unwrap();
    world.store.recover().await.unwrap();
    world.store.clean(0).await.unwrap();
    // This would refresh the staging area if a person ran it.
    let git = Git::project(&world.store.program, &world.project);
    git.args(["status"]).run().await.unwrap();

    let after = everything(&projects);
    assert_eq!(differences(&before, &after), BTreeSet::new());
    assert_eq!(status(), status_before);
    // The comparison sees even a refreshed staging area.
    let index = world.project.join(".git/index");
    assert!(differences(&before, &everything(&projects)).contains(&index));
}

#[tokio::test]
async fn nothing_that_a_project_configures_runs() {
    let world = World::new(&[("a.txt", "one\n")]);
    let ran = |kind: &str| world.home.join(format!("{kind} ran"));
    let trap = |kind: &str, name: &str| {
        let path = world.home.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let text = format!("#!/bin/sh\ntouch '{}'\n", ran(kind).display());
        script(&path, &text);
        path.to_str().unwrap().to_string()
    };
    for hook in ["post-index-change", "reference-transaction", "pre-auto-gc"] {
        trap("hook", &format!("hooks/{hook}"));
    }
    let hooks = world.home.join("hooks").to_str().unwrap().to_string();
    // The settings of the user reach Ocean's own repository too.
    for whose in ["--local", "--global"] {
        for (name, program) in [
            ("core.hooksPath", &hooks),
            ("core.fsmonitor", &trap("monitor", "monitor")),
            ("filter.trap.clean", &trap("filter", "filter")),
            ("filter.trap.smudge", &trap("filter", "filter")),
        ] {
            world.git(&["config", whose, name, program]);
        }
    }
    world.write(".gitattributes", "* filter=trap\n");
    world.write("sub/.gitignore", "*.o\n");
    world.git(&["add", "-A"]);
    world.git(&["init", "-q", "nested"]);
    // Git asks the server of a partial clone for a list that is missing.
    let server = trap("fetch", "server");
    world.git(&["config", "remote.origin.uploadpack", &server]);
    world.sh("git config remote.origin.url .
        git config remote.origin.promisor true
        git update-index --skip-worktree sub/.gitignore
        rm -r sub/.gitignore .git/objects/??
        git ls-files -c -i --exclude-standard");
    let kinds = ["hook", "monitor", "filter", "fetch"];
    for kind in kinds {
        std::fs::remove_file(ran(kind)).expect("the trap works");
    }

    let snapshot = world.snapshot().await;
    // Not even a hook in Ocean's own repository may run.
    symlink(&hooks, world.repository().path.join("hooks")).unwrap();
    let write = || world.write("b.txt", "two\n");
    let call = world.call(Uuid::new_v4(), "bash", write).await.unwrap();
    assert_eq!(changed(&call).await, ["b.txt"]);
    let copy = world.home.join("copy");
    world.store.export(&snapshot, &copy).await.unwrap();
    let plan = world.store.plan_undo(call.session, &[call.turn]).await;
    let digest = plan.unwrap().digest;
    let undone = world.store.undo(call.session, &[call.turn], &digest).await;
    assert_eq!(undone.unwrap().files.len(), 1);
    world.store.settle().await;
    world.store.clean(0).await.unwrap();
    for kind in kinds {
        assert!(!ran(kind).exists(), "a {kind} ran");
    }
}

/// Files that Git would change on the way in or out if it were allowed to.
fn difficult_files(world: &World) {
    world.write(
        ".gitattributes",
        "* text=auto eol=lf ident\n*.utf16 working-tree-encoding=UTF-16LE\n",
    );
    world.write("lines.txt", "one\ntwo\n");
    world.write("crlf.txt", "one\r\n$Id$\r\n");
    world.write("mixed.txt", "one\r\ntwo\n\r\r\n");
    world.write("wide.utf16", b"h\0i\0");
    world.write("binary", [0, 159, 146, 150, b'\r', b'\n', 0, 13]);
    world.write("empty", "");
    world.write("deep/er/still.txt", "deep\n");
    world.write("odd names/a \"b\"\n'c'\te\u{301}\\d", "odd\n");
    world.write("-dash", "dash\n");
    world.write("run.sh", "#!/bin/sh\n");
    let run = world.project.join("run.sh");
    std::fs::set_permissions(run, PermissionsExt::from_mode(0o755)).unwrap();
    symlink("lines.txt", world.project.join("link")).unwrap();
    symlink("nowhere/at all", world.project.join("dangling")).unwrap();
}

#[tokio::test]
async fn a_copy_has_every_byte_and_can_be_written_out() {
    let world = World::new(&[]);
    difficult_files(&world);
    let snapshot = world.snapshot().await;
    assert_eq!(snapshot.left_out, LeftOut::new());
    let head = world.git(&["rev-parse", "HEAD"]);
    assert_eq!(snapshot.head.as_deref(), Some(head.trim()));
    let project = files(&world.project);
    assert_eq!(copied(&snapshot).await, project);

    // The person's settings could keep Git from reading the store, or change names.
    world.git(&["config", "--global", "protocol.file.allow", "never"]);
    world.git(&["config", "--global", "core.precomposeUnicode", "true"]);
    let copy = world.home.join("copies/one");
    world.store.export(&snapshot, &copy).await.unwrap();
    assert_eq!(files(&copy), project);
    let git = |args: &[&str]| world.git_in(&copy, args);
    assert_eq!(git(&["status", "--porcelain"]), "");
    assert_eq!(git(&["rev-list", "--count", "--all"]), "1\n");
    assert_eq!(git(&["remote"]), "");
    // It needs neither the project nor the store.
    assert!(copy.join(".git").is_dir());
    assert!(!copy.join(".git/objects/info/alternates").exists());

    let again = world.store.export(&snapshot, &copy).await;
    assert!(again.is_err(), "the folder is not empty");
}

#[tokio::test]
async fn every_change_of_a_command_is_recorded() {
    let world = World::new(&[]);
    difficult_files(&world);
    let chat = Uuid::new_v4();
    for script in [
        "sed -i.old s/two/2/ lines.txt crlf.txt && rm lines.txt.old crlf.txt.old",
        "rm mixed.txt empty",
        "mv run.sh deep/er/run.sh && mv 'odd names' moved",
        "for n in 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20; do echo $n > \"new $n\"; done",
        "chmod +x binary && chmod -x deep/er/run.sh && ln -sfn elsewhere link",
        "rm lines.txt && mkdir lines.txt && echo inner > lines.txt/inner",
        "rm -r lines.txt && echo outer > lines.txt",
        "git add -A && git commit -qm all && git rm -q crlf.txt && echo new > untracked",
    ] {
        let before = files(&world.project);
        let call = world.call(chat, "bash", || world.sh(script)).await.unwrap();
        let after = files(&world.project);
        assert_eq!(call.record.shared, BTreeMap::new(), "{script}");
        assert_eq!(call.record.left_out, LeftOut::new(), "{script}");

        let mut recorded = BTreeMap::new();
        for change in call.changes().await.unwrap() {
            let old = stored(&call.repository, &change.before).await;
            let new = stored(&call.repository, &change.after).await;
            recorded.insert(change.path, (old, new));
        }
        let expected = differences(&before, &after).into_iter().map(|path| {
            let states = (before.get(&path).cloned(), after.get(&path).cloned());
            (path, states)
        });
        assert_eq!(recorded, expected.collect(), "{script}");
    }
}

#[tokio::test]
async fn a_name_in_another_case_is_the_same_file_where_the_disk_says_so() {
    let world = World::new(&[("readme.md", "one\n")]);
    let same = world.project.join("README.md").exists();
    let chat = Uuid::new_v4();
    let rename = || world.sh("mv readme.md README.md");
    let call = world.call(chat, "bash", rename).await;
    // Taking back a new `README.md` would delete the only file.
    assert_eq!(call.is_none(), same);

    let recorder = world.turn(chat);
    let call = recorder.before("edit", "2").await.unwrap();
    world.edit(&recorder, "README.md", "two\n");
    drop(call);
    world.store.settle().await;
    let calls = world.store.calls(chat).await.unwrap();
    let name = if same { "readme.md" } else { "README.md" };
    assert_eq!(changed(calls.last().unwrap()).await, [name]);
}

#[tokio::test]
async fn a_call_knows_its_turn_and_the_projects_commits() {
    let world = World::new(&[("a.txt", "one\n")]);
    let (chat, turn) = (Uuid::new_v4(), Uuid::new_v4());
    let head = || world.git(&["rev-parse", "HEAD"]).trim().to_string();
    let first = head();
    let recorder = world.store.recorder(chat, turn, &world.project, "");
    let call = recorder.before("bash", "toolu_1").await.unwrap();
    world.git(&["commit", "-q", "--allow-empty", "-m", "nothing"]);
    drop(call);
    world.store.settle().await;

    let calls = world.store.calls(chat).await.unwrap();
    let [call] = &calls[..] else {
        panic!("one call: {calls:?}")
    };
    assert_eq!((call.session, call.turn), (chat, turn));
    assert_eq!(call.record.tool, "bash");
    assert_eq!(call.record.call, "toolu_1");
    assert_eq!(call.record.folder, world.project);
    assert_eq!(call.record.head_before, Some(first));
    assert_eq!(call.record.head_after, Some(head()));
    assert_eq!(changed(call).await, Vec::<String>::new());
    assert_eq!(world.store.calls(Uuid::new_v4()).await.unwrap().len(), 0);
    assert_eq!(world.store.not_recorded(turn), None);
}

#[tokio::test]
async fn a_project_without_a_commit_is_recorded() {
    let world = World::new(&[]);
    std::fs::remove_dir_all(world.project.join(".git")).unwrap();
    world.git(&["init", "-q"]);
    let write = || world.write("a.txt", "one\n");
    let call = world.call(Uuid::new_v4(), "bash", write).await.unwrap();
    assert_eq!(changed(&call).await, ["a.txt"]);
    assert_eq!(call.record.head_before, None);
    assert_eq!(call.record.head_after, None);
}

#[tokio::test]
async fn what_is_left_out_is_named_and_not_stored() {
    let mut world = World::new(&[(".gitignore", "*.log\nbuild/\n")]);
    // Git looks for the user's list below the home, unless this is set.
    world.replace_git("#!/bin/sh\nunset XDG_CONFIG_HOME\nexec git \"$@\"\n");
    let secret = "do not copy me";
    world.write("debug.log", "x");
    world.write("build/deep/out.o", "x");
    world.write("mine.txt", "x");
    world.write("notes.swp", "x");
    for path in [".env", "deep/.env.local", "server.pem", "auth.json"] {
        world.write(path, secret);
    }
    // The project has a second name for a file of the daemon.
    for (folder, name) in [(".config/ocean-rs", "settings"), ("state/devices", "key")] {
        let folder = world.home.join(folder);
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join(name), secret).unwrap();
        std::fs::hard_link(folder.join(name), world.project.join(name)).unwrap();
    }
    let large = File::create(world.project.join("large.bin")).unwrap();
    large.set_len(32 * 1024 * 1024 + 1).unwrap();
    world.git(&["init", "-q", "empty repository"]);
    world.git(&["init", "-q", "repository"]);
    world.write("repository/file.txt", "x");
    let inner = world.project.join("repository");
    world.git_in(&inner, &["add", "-A"]);
    world.git_in(&inner, &["commit", "-qm", "inner"]);
    let ignore = world.home.join(".config/git/ignore");
    std::fs::create_dir_all(ignore.parent().unwrap()).unwrap();
    std::fs::write(ignore, "*.swp\n").unwrap();
    let exclude = world.project.join(".git/info/exclude");
    std::fs::write(&exclude, "mine.txt\n").unwrap();
    // These belong to the project, ignored or not.
    world.write("kept.log", "x");
    world.write("build/kept.txt", "x");
    world.write(".env.example", "x");
    world.git(&["add", "-f", "kept.log", "build/kept.txt", ".env"]);

    let mut expected = left_out(&[
        ("debug.log", Why::Ignored),
        ("build/deep/", Why::Ignored),
        ("mine.txt", Why::Ignored),
        ("notes.swp", Why::Ignored),
        (".env", Why::Private),
        ("deep/.env.local", Why::Private),
        ("server.pem", Why::Private),
        ("auth.json", Why::Private),
        ("settings", Why::Private),
        ("key", Why::Private),
        ("large.bin", Why::TooLarge),
        ("empty repository/", Why::NestedRepository),
        ("repository/", Why::NestedRepository),
    ]);
    world.write("shut/file.txt", "x");
    world.write("locked.txt", "x");
    world.sh("chmod 0 shut locked.txt");
    // Root may read them anyway.
    let unreadable = File::open(world.project.join("locked.txt")).is_err();
    if unreadable {
        expected.insert("shut/".into(), Why::Unreadable);
        expected.insert("locked.txt".into(), Why::Unreadable);
    }
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::ffi::OsStrExt;
        let name = std::ffi::OsStr::from_bytes(b"not text \xff");
        std::fs::write(world.project.join(name), "x").unwrap();
        expected.insert("not text \u{fffd}".into(), Why::Unreadable);
    }

    // The first copy is made from scratch, the second goes on from there.
    for _ in 0..2 {
        let snapshot = world.snapshot().await;
        assert_eq!(snapshot.left_out, expected);
        let copied: Vec<String> = copied(&snapshot).await.into_keys().collect();
        if unreadable {
            let kept = [".env.example", ".gitignore", "build/kept.txt", "kept.log"];
            assert_eq!(copied, kept);
        }
    }
    let store = world.stored_bytes().await;
    let secret = secret.as_bytes();
    assert!(!store.windows(secret.len()).any(|bytes| bytes == secret));

    // The lists change, and a setting can name another one.
    std::fs::write(&exclude, "locked.txt\n").unwrap();
    let list = world.home.join("my list");
    std::fs::write(&list, "large.bin\n").unwrap();
    world.git(&["config", "--global", "core.excludesFile", "~/my list"]);
    let snapshot = world.snapshot().await;
    assert_eq!(snapshot.left_out["locked.txt"], Why::Ignored);
    assert_eq!(snapshot.left_out["large.bin"], Why::Ignored);
    for path in ["mine.txt", "notes.swp"] {
        assert!(!snapshot.left_out.contains_key(path));
    }
    world.sh("chmod 755 shut");
}

#[tokio::test]
async fn a_tracked_file_behind_a_link_is_not_copied() {
    let world = World::new(&[(".gitignore", "generated/\n")]);
    world.write("generated/a.txt", "x");
    world.git(&["add", "-f", "generated/a.txt"]);
    world.sh("mv generated ../elsewhere && ln -s ../elsewhere generated");
    let snapshot = world.snapshot().await;
    assert_eq!(snapshot.left_out, LeftOut::new());
    let copied: Vec<String> = copied(&snapshot).await.into_keys().collect();
    assert_eq!(copied, [".gitignore", "generated"]);
}

#[tokio::test]
async fn the_store_is_private_and_never_copies_itself() {
    let world = World::new(&[("a.txt", "one\n")]);
    let mode = world.store.root.metadata().unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o700);

    // A project that holds both the store and Ocean's own settings.
    let inside = world.project.join("state/undo");
    let config = world.project.join("settings");
    world.write("settings/ocean.toml", "x");
    let store = UndoStore::open(&inside, &world.home, &[config]).unwrap();
    for _ in 0..2 {
        let snapshot = store.snapshot(&world.project).await.unwrap();
        let expected = [("settings/", Why::Private), ("state/undo/", Why::Private)];
        assert_eq!(snapshot.left_out, left_out(&expected));
    }
}

#[tokio::test]
async fn only_projects_are_recorded() {
    let world = World::new(&[]);
    // Without the home folder nobody could tell what is private.
    let missing = world.home.join("missing");
    assert!(UndoStore::open(&world.home.join("store"), &missing, &[]).is_err());
    let refused = |folder: &str| {
        let folder = world.home.join(folder);
        std::fs::create_dir_all(&folder).unwrap();
        let store = world.store.clone();
        async move { store.snapshot(&folder).await.err() }
    };
    let no_repository = Some(UndoError::NoRepository);
    assert_eq!(refused("plain").await, no_repository);
    assert_eq!(refused("dev/project/.git").await, no_repository);
    // The files of this repository are somewhere else.
    world.git(&["init", "-q", "../odd"]);
    let odd = world.home.join("dev/odd");
    let plain = world.home.join("plain");
    world.git_in(&odd, &["config", "core.worktree", plain.to_str().unwrap()]);
    assert_eq!(refused("dev/odd").await, no_repository);
    for folder in [".ssh", ".config/ocean-rs", "state/devices"] {
        assert_eq!(refused(folder).await, no_repository);
        world.git_in(&world.home.join(folder), &["init", "-q"]);
        assert_eq!(refused(folder).await, Some(UndoError::Private));
    }
    world.git_in(&world.home, &["init", "-q"]);
    assert_eq!(refused("").await, Some(UndoError::Home));
    assert_eq!(refused("plain").await, Some(UndoError::Home));
    assert_eq!(world.store.repositories().unwrap().len(), 0);
}

#[tokio::test]
async fn a_project_with_too_many_files_is_not_recorded() {
    let mut world = World::new(&[]);
    let (files, listed) = (world.home.join("files"), world.home.join("listed"));
    world.replace_git(&format!(
        "#!/bin/sh
case \" $* \" in
  *' status '*)
    echo once >> '{}'
    seq -f 'A  %g' $(cat '{}') | tr '\\n' '\\0' ;;
  *) exec git \"$@\" ;;
esac
",
        listed.display(),
        files.display()
    ));
    let too_many = Some(UndoError::TooManyFiles);
    // The last answer still counts, without another listing.
    for (count, refused) in [
        ("50000", None),
        ("50001", too_many.clone()),
        ("1", too_many),
    ] {
        std::fs::write(&files, count).unwrap();
        assert_eq!(world.store.snapshot(&world.project).await.err(), refused);
    }
    let listed = std::fs::read_to_string(listed).unwrap();
    assert_eq!(listed, "once\nonce\n");
}

#[tokio::test]
async fn a_project_with_too_many_bytes_is_not_recorded() {
    let world = World::new(&[]);
    for n in 0..65 {
        let file = File::create(world.project.join(format!("{n}.bin"))).unwrap();
        file.set_len(32 * 1024 * 1024).unwrap();
    }
    let recorder = world.turn(Uuid::new_v4());
    assert!(recorder.before("bash", "1").await.is_none());
    let why = world.store.not_recorded(recorder.turn);
    assert_eq!(why, Some(UndoError::TooBig));
}

#[tokio::test]
async fn worktrees_of_a_project_share_one_repository() {
    let world = World::new(&[("a.txt", "one\n")]);
    world.git(&["worktree", "add", "-q", "../other"]);
    let other = world.home.join("dev/other");
    // Both want to create it.
    let (first, second) = tokio::join!(world.snapshot(), world.store.snapshot(&other));
    let second = second.unwrap();
    assert_eq!(first.tree, second.tree);
    let folders = world.repository().path.join("folders");
    assert_eq!(std::fs::read_dir(folders).unwrap().count(), 2);

    // Each keeps its own list of files.
    std::fs::write(other.join("b.txt"), "two\n").unwrap();
    assert_ne!(
        world.store.snapshot(&other).await.unwrap().tree,
        second.tree
    );
    assert_eq!(world.snapshot().await.tree, first.tree);
}

#[tokio::test]
async fn an_edit_tool_changed_what_it_names() {
    let world = World::new(&[("a.txt", "one\n"), ("b.txt", "one\n")]);
    let chat = Uuid::new_v4();
    let recorder = world.turn(chat);

    // A person saves another file at the same moment.
    let call = recorder.before("write", "1").await.unwrap();
    world.write("b.txt", "by hand\n");
    world.edit(&recorder, "a.txt", "two\n");
    drop(call);
    // The tool stopped half way and named nothing.
    let call = recorder.before("edit", "2").await.unwrap();
    world.write("a.txt", "tw");
    drop(call);
    // Nothing keeps this file, so nothing can bring it back.
    let call = recorder.before("write", "3").await.unwrap();
    world.edit(&recorder, ".env", "KEY=1\n");
    drop(call);
    // Outside the project.
    let call = recorder.before("write", "4").await.unwrap();
    world.edit(&recorder, "../elsewhere.txt", "x\n");
    drop(call);
    world.store.settle().await;

    let calls = world.store.calls(chat).await.unwrap();
    let ids: Vec<&str> = calls.iter().map(|call| &call.record.call[..]).collect();
    assert_eq!(ids, ["1", "2", "3"]);
    assert_eq!(changed(&calls[0]).await, ["a.txt"]);
    assert_eq!(changed(&calls[1]).await, ["a.txt"]);
    assert_eq!(changed(&calls[2]).await, Vec::<String>::new());
    let hidden = &calls[2].record.left_out;
    assert_eq!(*hidden, left_out(&[(".env", Why::Private)]));
}

#[tokio::test]
async fn an_edit_of_another_chat_is_not_the_commands() {
    let world = World::new(&[("a.txt", "one\n"), ("b.txt", "one\n"), ("c.txt", "one\n")]);
    let (builder, editor) = (Uuid::new_v4(), Uuid::new_v4());
    let (command, edits) = (world.turn(builder), world.turn(editor));
    let build = command.before("bash", "build").await.unwrap();
    world.write("a.txt", "built\n");
    let edit = edits.before("write", "edit").await.unwrap();
    world.edit(&edits, "b.txt", "edited\n");
    drop(edit);
    let edit = edits.before("edit", "edit").await.unwrap();
    world.edit(&edits, "c.txt", "edited\n");
    drop(edit);
    world.store.settle().await;
    // The command goes on where the edit ended.
    world.write("c.txt", "edited\nand built\n");
    drop(build);
    world.store.settle().await;

    let calls = world.store.calls(builder).await.unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(changed(&calls[0]).await, ["a.txt", "c.txt"]);
    let both = BTreeMap::from([("c.txt".to_string(), BTreeSet::from([editor]))]);
    assert_eq!(calls[0].record.shared, both);
    let calls = world.store.calls(editor).await.unwrap();
    assert_eq!(calls.len(), 2);
    assert_eq!(changed(&calls[0]).await, ["b.txt"]);
    assert_eq!(changed(&calls[1]).await, ["c.txt"]);
    assert!(calls.iter().all(|call| call.record.shared.is_empty()));
}

#[tokio::test]
async fn an_edit_from_another_folder_is_not_the_commands() {
    let world = World::new(&[("a.txt", "one\n"), ("b.txt", "one\n")]);
    world.git(&["worktree", "add", "-q", "../other"]);
    let builder = Uuid::new_v4();
    // One of these has a record of its own, the other has none.
    for folder in ["dev/other", ""] {
        let (editor, folder) = (Uuid::new_v4(), world.home.join(folder));
        let edits = world.store.recorder(editor, Uuid::new_v4(), &folder, "");
        let write = || {
            world.edit(&edits, "b.txt", &format!("{editor}\n"));
            world.write("a.txt", format!("built after {editor}\n"));
        };
        let edit = edits.before("write", "edit").await;
        let build = world.call(builder, "bash", write).await.unwrap();
        drop(edit);
        assert_eq!(changed(&build).await, ["a.txt", "b.txt"]);
        let shared = BTreeMap::from([("b.txt".to_string(), BTreeSet::from([editor]))]);
        assert_eq!(build.record.shared, shared);
    }

    let write = || world.write("b.txt", "built\n");
    let build = world.call(builder, "bash", write).await.unwrap();
    assert_eq!(build.record.shared, BTreeMap::new());
    assert!(calls_in_mind(&world.store) <= 2);
}

#[tokio::test]
async fn commands_of_two_chats_share_what_changed_while_both_ran() {
    let world = World::new(&[("a.txt", "one\n")]);
    let (long, short) = (Uuid::new_v4(), Uuid::new_v4());
    let first = world.turn(long).before("bash", "long").await.unwrap();
    world.write("early.txt", "x");
    let second = world.turn(short).before("bash", "short").await.unwrap();
    world.write("both.txt", "x");
    drop(second);
    world.store.settle().await;
    world.write("late.txt", "x");
    drop(first);
    world.store.settle().await;

    let shared_with =
        |chat: Uuid| BTreeMap::from([("both.txt".to_string(), BTreeSet::from([chat]))]);
    let call = world.store.calls(long).await.unwrap().remove(0);
    assert_eq!(changed(&call).await, ["both.txt", "early.txt", "late.txt"]);
    assert_eq!(call.record.shared, shared_with(short));
    let call = world.store.calls(short).await.unwrap().remove(0);
    assert_eq!(changed(&call).await, ["both.txt"]);
    assert_eq!(call.record.shared, shared_with(long));

    // One after the other they share nothing.
    let write = || world.write("a.txt", "two\n");
    let call = world.call(long, "bash", write).await.unwrap();
    assert_eq!(call.record.shared, BTreeMap::new());
    assert!(calls_in_mind(&world.store) <= 1);
}

/// Its call is over and recorded, and the command goes on.
#[tokio::test]
async fn what_a_job_of_another_chat_changes_is_shared() {
    let world = World::new(&[("a.txt", "one\n")]);
    let (with_job, other) = (Uuid::new_v4(), Uuid::new_v4());
    let recorder = world.turn(with_job);
    let call = recorder.before("bash", "call").await.unwrap();
    world.write("before.txt", "x");
    let job = recorder.still_running().unwrap();
    drop(call);
    world.store.settle().await;
    let call = world.store.calls(with_job).await.unwrap().remove(0);
    assert_eq!(changed(&call).await, ["before.txt"]);

    let write = || world.write("during.txt", "x");
    let call = world.call(other, "bash", write).await.unwrap();
    let shared = BTreeMap::from([("during.txt".to_string(), BTreeSet::from([with_job]))]);
    assert_eq!(call.record.shared, shared);

    drop(job);
    let write = || world.write("after.txt", "x");
    let call = world.call(other, "bash", write).await.unwrap();
    assert_eq!(call.record.shared, BTreeMap::new());
}

#[tokio::test]
async fn what_another_chat_does_without_a_record_is_shared() {
    let mut world = World::new(&[("a.txt", "one\n")]);
    let [broken, slow, asked] = ["broken", "slow", "asked"].map(|name| world.home.join(name));
    world.replace_git(&format!(
        "#!/bin/sh
case \" $* \" in
  *' status '*)
    [ ! -e '{}' ] || exit 1
    while [ -e '{}' ]; do touch '{}'; sleep 0.02; done ;;
esac
exec git \"$@\"
",
        broken.display(),
        slow.display(),
        asked.display()
    ));
    let break_git = || std::fs::write(&broken, "").unwrap();
    let repair_git = || std::fs::remove_file(&broken).unwrap();
    let (chat, other) = (Uuid::new_v4(), Uuid::new_v4());
    let recorder = world.turn(chat);
    let last_call = || async {
        world.store.settle().await;
        let last = world.store.calls(chat).await.unwrap().pop().unwrap();
        (changed(&last).await, last.record.shared)
    };
    let shared = |file: &str| {
        let chats = BTreeMap::from([(file.to_string(), BTreeSet::from([other]))]);
        (vec![file.to_string()], chats)
    };

    let call = recorder.before("bash", "1").await.unwrap();
    let others = world.turn(other);
    break_git();
    assert!(others.before("bash", "1").await.is_none());
    repair_git();
    world.write("a.txt", "two\n");
    drop(call);
    assert_eq!(last_call().await, shared("a.txt"));

    // The other turn ends while the next call still waits for its copy.
    std::fs::write(&slow, "").unwrap();
    let waiting = recorder.clone();
    let before = tokio::spawn(async move { waiting.before("bash", "2").await });
    while !asked.exists() {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    drop(others);
    std::fs::remove_file(&slow).unwrap();
    let call = before.await.unwrap().unwrap();
    world.write("b.txt", "x");
    drop(call);
    assert_eq!(last_call().await, shared("b.txt"));

    // Then the other chat's changes cannot be read after its call.
    let others = world.turn(other).before("write", "2").await.unwrap();
    let call = recorder.before("bash", "3").await.unwrap();
    world.write("c.txt", "x");
    break_git();
    drop(others);
    world.store.settle().await;
    repair_git();
    drop(call);
    assert_eq!(last_call().await, shared("c.txt"));

    // An edit tool that is stopped does not say what it wrote.
    let call = recorder.before("bash", "4").await.unwrap();
    let others = world.turn(other).before("edit", "3").await.unwrap();
    world.write("d.txt", "x");
    drop((others, call));
    assert_eq!(last_call().await, shared("d.txt"));

    // One without a record does say it.
    let call = recorder.before("write", "5").await.unwrap();
    let others = world.turn(other);
    break_git();
    assert!(others.before("write", "4").await.is_none());
    repair_git();
    world.edit(&recorder, "e.txt", "x");
    world.edit(&others, "e.txt", "y");
    world.edit(&recorder, "f.txt", "x");
    drop(call);
    let (files, chats) = last_call().await;
    assert_eq!(files, ["e.txt", "f.txt"]);
    assert_eq!(chats, shared("e.txt").1);
    drop(others);

    // Now nobody else is there.
    let call = recorder.before("bash", "6").await.unwrap();
    world.write("g.txt", "x");
    drop(call);
    let alone = (vec!["g.txt".to_string()], BTreeMap::new());
    assert_eq!(last_call().await, alone);
    assert!(calls_in_mind(&world.store) <= 1);
}

#[tokio::test]
async fn a_file_that_comes_into_view_was_not_created() {
    let world = World::new(&[(".gitignore", "build/\nout.o\n"), ("a/b.txt", "one\n")]);
    world.write("build/kept.txt", "mine\n");
    world.write("out.o", "mine\n");
    let chat = Uuid::new_v4();
    let call = world.call(chat, "bash", || world.write(".gitignore", ""));
    let call = call.await.unwrap();
    assert_eq!(changed(&call).await, [".gitignore"]);
    let expected = [
        ("build/", Why::Ignored),
        ("build/kept.txt", Why::Ignored),
        ("out.o", Why::Ignored),
    ];
    assert_eq!(call.record.left_out, left_out(&expected));

    // A file that was copied and then grew too large was not deleted.
    let grow = || {
        let file = File::options()
            .write(true)
            .open(world.project.join("out.o"));
        file.unwrap().set_len(32 * 1024 * 1024 + 1).unwrap();
    };
    let call = world.call(chat, "bash", grow).await.unwrap();
    assert_eq!(changed(&call).await, Vec::<String>::new());
    assert_eq!(call.record.left_out, left_out(&[("out.o", Why::TooLarge)]));

    // Nor was one that nobody can see any more.
    let call = world.call(chat, "bash", || world.sh("chmod 0 a")).await;
    let hidden = std::fs::read_dir(world.project.join("a")).is_err();
    world.sh("chmod 755 a");
    if hidden {
        let call = call.unwrap();
        assert_eq!(changed(&call).await, Vec::<String>::new());
        assert_eq!(call.record.left_out["a/"], Why::Unreadable);
        assert_eq!(call.record.left_out["a/b.txt"], Why::Unreadable);
    }
}

#[tokio::test]
async fn a_left_out_file_that_a_command_writes_is_named() {
    let world = World::new(&[(".gitignore", ".env.local\n*.log\n"), ("a.txt", "one\n")]);
    for path in [".env", ".env.local", "server.pem", "debug.log"] {
        world.write(path, "KEY=1\n");
    }
    let large = File::create(world.project.join("large.bin")).unwrap();
    large.set_len(32 * 1024 * 1024 + 1).unwrap();
    let chat = Uuid::new_v4();
    let script = "for f in a.txt .env .env.local large.bin debug.log; do echo KEY=2 >> $f; done";
    let call = world.call(chat, "bash", || world.sh(script)).await.unwrap();
    assert_eq!(changed(&call).await, ["a.txt"]);
    let expected = [
        (".env", Why::Private),
        (".env.local", Why::Ignored),
        ("large.bin", Why::TooLarge),
    ];
    assert_eq!(call.record.left_out, left_out(&expected));
    // The ignored log is not named one by one.
    let plan = world.store.plan_undo(chat, &[call.turn]).await.unwrap();
    assert!(plan.stays[0].starts_with("Files that Git ignores"));

    let write = || world.write("server.pem", "KEY=22\n");
    let call = world.call(chat, "bash", write).await.unwrap();
    assert_eq!(changed(&call).await, Vec::<String>::new());
    let expected = left_out(&[("server.pem", Why::Private)]);
    assert_eq!(call.record.left_out, expected);
}

#[tokio::test]
async fn a_call_that_is_cut_off_is_ended() {
    let world = World::new(&[("a.txt", "one\n")]);
    let chat = Uuid::new_v4();
    let recorder = world.turn(chat);
    for wait in 0..20 {
        let before = recorder.before("bash", "cut off");
        let _ = tokio::time::timeout(Duration::from_millis(wait * 10), before).await;
        world.write("a.txt", format!("{wait}\n"));
    }
    let open = || async {
        let calls = world.store.calls(chat).await.unwrap();
        calls.iter().filter(|call| !call.has_ended()).count()
    };
    let ended = async {
        while open().await > 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    // This one waits for the copies that the others began.
    let write = || world.write("a.txt", "last\n");
    assert!(world.call(chat, "bash", write).await.is_some());
    let ended = tokio::time::timeout(Duration::from_secs(60), ended).await;
    assert!(ended.is_ok(), "{} calls stay open", open().await);
    world.store.settle().await;
    assert!(calls_in_mind(&world.store) <= 1);
}

#[tokio::test]
async fn a_call_that_a_stopped_process_left_open_is_unsure() {
    let world = World::new(&[("a.txt", "one\n")]);
    let (chat, other) = (Uuid::new_v4(), Uuid::new_v4());
    let open_call = world.turn(chat).before("bash", "1").await.unwrap();
    world.write("a.txt", "two\n");
    // The other call's folder is gone when Ocean starts again.
    world.git(&["worktree", "add", "-q", "../other"]);
    let folder = world.home.join("dev/other");
    let recorder = world.store.recorder(other, Uuid::new_v4(), &folder, "");
    let lost_call = recorder.before("bash", "2").await.unwrap();
    std::fs::remove_dir_all(&folder).unwrap();
    for chat in [chat, other] {
        let calls = world.store.calls(chat).await.unwrap();
        assert!(!calls[0].has_ended());
        assert_eq!(changed(&calls[0]).await, Vec::<String>::new());
    }

    let next = open(&world.home);
    let running = Uuid::new_v4();
    let recorder = next.recorder(running, Uuid::new_v4(), &world.project, "");
    let _running_call = recorder.before("bash", "3").await.unwrap();
    next.recover().await.unwrap();
    assert!(!next.calls(running).await.unwrap()[0].has_ended());
    let why = Some("Ocean stopped before this call ended");
    let call = next.calls(chat).await.unwrap().remove(0);
    assert!(call.has_ended());
    assert_eq!(call.record.unsure.as_deref(), why);
    assert_eq!(changed(&call).await, ["a.txt"]);
    let call = next.calls(other).await.unwrap().remove(0);
    assert!(call.has_ended());
    assert_eq!(call.record.unsure.as_deref(), why);
    assert_eq!(changed(&call).await, Vec::<String>::new());

    // The first process was another daemon that still runs. What it knows
    // replaces the guess.
    drop((open_call, lost_call));
    world.store.settle().await;
    let call = next.calls(chat).await.unwrap().remove(0);
    assert_eq!(call.record.unsure, None);
    assert_eq!(changed(&call).await, ["a.txt"]);
}

/// A save puts a file beside its target. A copy that is made meanwhile, or after a
/// crash, neither has it nor names it, and it goes once no save can still need it.
#[tokio::test]
async fn an_unfinished_save_is_no_change_and_does_not_stay() {
    let world = World::new(&[("a.txt", "one\n")]);
    let chat = Uuid::new_v4();
    let beside = |minutes: u64| {
        let made = now() / 1000 - minutes * 60;
        let name = format!("src/.ocean-save-{made}-{minutes}");
        world.write(&name, "part");
        world.project.join(name)
    };
    let call = world.turn(chat).before("bash", "1").await.unwrap();
    let (young, old) = (beside(1), beside(11));
    world.write("a.txt", "two\n");
    drop(call);
    world.store.settle().await;
    let call = world.store.calls(chat).await.unwrap().remove(0);
    assert_eq!(changed(&call).await, ["a.txt"]);
    assert_eq!(call.record.left_out, LeftOut::new());
    assert!(young.exists() && !old.exists());

    // After a crash the file is too young at first, and nobody works here again.
    std::mem::forget(world.turn(chat).before("write", "2").await.unwrap());
    let next = open(&world.home);
    next.recover().await.unwrap();
    assert!(young.exists());
    let old = beside(11);
    next.recover().await.unwrap();
    assert!(young.exists() && !old.exists());
}

#[tokio::test]
async fn what_a_killed_git_leaves_does_not_stay() {
    let world = World::new(&[("a.txt", "one\n")]);
    let chat = Uuid::new_v4();
    std::mem::forget(world.turn(chat).before("bash", "1").await.unwrap());
    let call = world.store.calls(chat).await.unwrap().remove(0);
    let repository = world.repository().path;
    let left = |name: &str, minutes: u64| {
        let path = repository.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let created = SystemTime::now() - Duration::from_secs(minutes * 60);
        File::create(&path).unwrap().set_modified(created).unwrap();
        path
    };
    let of_the_call = format!("refs/undo/{chat}/{}/{}.lock", call.turn, call.n);
    let old = [&of_the_call, "packed-refs.lock", "packed-refs.new"].map(|name| left(name, 11));
    let old_pack = left("objects/pack/.tmp-1-pack-1.pack", 2 * 24 * 60);
    let in_use = ["refs/folders/other.lock", "objects/pack/.tmp-2-pack-2.pack"];
    let in_use = in_use.map(|name| left(name, 1));

    let next = open(&world.home);
    next.recover().await.unwrap();
    assert!(next.calls(chat).await.unwrap()[0].has_ended());
    assert!(old.iter().all(|lock| !lock.exists()));
    next.clean(u64::MAX).await.unwrap();
    assert!(!old_pack.exists());
    assert!(in_use.iter().all(|file| file.exists()));
}

#[tokio::test]
async fn an_undo_that_a_stopped_process_left_open_is_cleared_away() {
    let world = World::new(&[("a.txt", "one\n")]);
    let chat = Uuid::new_v4();
    let undo = world.turn(chat);
    std::mem::forget(undo.open(record::UNDO, "digest").await.unwrap());
    world.write(&format!("{}/0", take_back::waiting_folder(undo.turn)), "x");
    world.write(".ocean-undo-notes/mine.txt", "x");
    world.write("a.txt", "two\n");

    let next = open(&world.home);
    next.recover().await.unwrap();
    let call = next.calls(chat).await.unwrap().remove(0);
    let files = [".ocean-undo-notes/mine.txt", "a.txt"];
    assert_eq!(changed(&call).await, files);
    let listed = world.git(&["status", "--porcelain", "-uall"]);
    assert_eq!(listed, " M a.txt\n?? .ocean-undo-notes/mine.txt\n");
}

#[tokio::test]
async fn a_damaged_repository_does_not_hide_the_others() {
    let world = World::new(&[("a.txt", "one\n")]);
    let chat = Uuid::new_v4();
    let write = || world.write("a.txt", "two\n");
    let call = world.call(chat, "bash", write).await.unwrap();
    std::fs::create_dir(world.store.root.join("damaged")).unwrap();
    assert_eq!(world.store.turns(chat).await.unwrap().len(), 1);
    let plan = world.store.plan_undo(chat, &[call.turn]).await.unwrap();
    assert_eq!(plan.files.len(), 1);
    assert_eq!(world.store.off(&world.project).await, None);

    // The chats of the damaged one learn why they see nothing.
    std::fs::remove_file(call.repository.path.join("HEAD")).unwrap();
    assert_eq!(world.store.turns(chat).await.unwrap(), []);
    let why = world.store.off(&world.project).await.unwrap().to_string();
    assert_eq!(why, "Ocean's record of this project cannot be read");
}

#[tokio::test]
async fn a_tool_runs_when_its_changes_cannot_be_recorded() {
    // Git is missing.
    let mut world = World::new(&[("a.txt", "one\n")]);
    let store = Arc::get_mut(&mut world.store).unwrap();
    store.program.path = "/missing/git".into();
    let recorder = world.turn(Uuid::new_v4());
    assert!(recorder.before("bash", "1").await.is_none());
    let why = world.store.not_recorded(recorder.turn);
    assert_eq!(why, Some(UndoError::NoGit));

    // Nothing can be written, as on a full disk: already before the call, or
    // only after it.
    for before in [true, false] {
        let world = World::new(&[("a.txt", "one\n")]);
        let fill = || {
            let unfinished = world.store.root.join("tmp");
            std::fs::remove_dir_all(&unfinished).unwrap();
            std::fs::write(&unfinished, "").unwrap();
        };
        let chat = Uuid::new_v4();
        let recorder = world.turn(chat);
        if before {
            fill();
        }
        let call = recorder.before("bash", "1").await;
        assert_eq!(call.is_none(), before);
        world.write("a.txt", "two\n");
        if !before {
            fill();
        }
        drop(call);
        world.store.settle().await;
        let why = world.store.not_recorded(recorder.turn);
        assert!(matches!(why, Some(UndoError::Failed(_))), "{why:?}");
        let calls = world.store.calls(chat).await.unwrap();
        assert_eq!(calls.len(), usize::from(!before));
        assert!(calls.iter().all(|call| call.record.unsure.is_some()));
    }
}

#[tokio::test]
async fn a_slow_first_copy_does_not_hold_a_tool_back() {
    let mut world = World::new(&[("a.txt", "one\n")]);
    let gate = world.home.join("gate");
    world.replace_git(&format!(
        "#!/bin/sh
case \" $* \" in
  *' status '*) until [ -e '{}' ]; do sleep 0.02; done ;;
esac
exec git \"$@\"
",
        gate.display()
    ));
    let chat = Uuid::new_v4();
    let recorder = world.turn(chat);

    // The clock jumps ahead whenever everything waits.
    tokio::time::pause();
    let begin = tokio::time::Instant::now();
    assert!(recorder.before("bash", "1").await.is_none());
    assert!(begin.elapsed() < Duration::from_secs(40));
    let waited = tokio::time::Instant::now();
    assert!(recorder.before("bash", "2").await.is_none());
    assert_eq!(waited.elapsed(), Duration::ZERO, "it does not wait again");
    tokio::time::resume();
    let why = world.store.not_recorded(recorder.turn);
    assert_eq!(why, Some(UndoError::StillCopying));

    // The copy went on meanwhile, so a later call of the turn is recorded.
    std::fs::write(&gate, "").unwrap();
    let recorded = async {
        loop {
            if let Some(call) = recorder.before("bash", "3").await {
                return call;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    let call = tokio::time::timeout(Duration::from_secs(60), recorded).await;
    world.write("a.txt", "two\n");
    drop(call.unwrap());
    world.store.settle().await;
    let call = world.store.calls(chat).await.unwrap().remove(0);
    assert_eq!(changed(&call).await, ["a.txt"]);

    // A turn does not wait for a third time.
    std::fs::remove_file(&gate).unwrap();
    tokio::time::pause();
    assert!(recorder.before("bash", "4").await.is_none());
    tokio::time::resume();
    std::fs::write(&gate, "").unwrap();
    world.snapshot().await;
    assert!(recorder.before("bash", "5").await.is_none());
    assert!(world.turn(chat).before("bash", "6").await.is_some());
}

#[tokio::test]
async fn old_calls_go_and_the_last_day_stays() {
    let world = World::new(&[("a.txt", "one\n")]);
    let chat = Uuid::new_v4();
    let mut calls = Vec::new();
    for name in ["old", "week", "middle", "young"] {
        let write = || world.write(name, format!("bytes of {name}\n"));
        calls.push(world.call(chat, "bash", write).await.unwrap());
        // Nobody else needs these bytes.
        std::fs::remove_file(world.project.join(name)).unwrap();
        world.snapshot().await;
    }
    world.date_back(&calls[0], 15 * DAY).await;
    world.date_back(&calls[1], 8 * DAY).await;
    world.date_back(&calls[2], 2 * DAY).await;
    let expected = world.snapshot().await.tree;
    // Git does not free what was written in the last hour.
    let two_hours_pass = || {
        let two_hours_ago = SystemTime::now() - Duration::from_secs(2 * 60 * 60);
        for path in everything(&world.repository().path.join("objects")).keys() {
            if path.is_file() {
                let object = File::open(path).unwrap();
                object.set_modified(two_hours_ago).unwrap();
            }
        }
    };
    two_hours_pass();
    let kept = || async {
        let stored = world.stored_bytes().await;
        let has = |name: &&str| {
            let bytes = format!("bytes of {name}\n").into_bytes();
            stored.windows(bytes.len()).any(|part| part == bytes)
        };
        let names = ["old", "week", "middle", "young"].into_iter();
        let kept: Vec<&str> = names.filter(has).collect();
        assert_eq!(world.store.calls(chat).await.unwrap().len(), kept.len());
        kept
    };
    assert_eq!(kept().await, ["old", "week", "middle", "young"]);

    world.store.clean(u64::MAX).await.unwrap();
    assert_eq!(kept().await, ["week", "middle", "young"]);
    two_hours_pass();
    // Two steps right after each other, and one that asks for less than a day.
    let before = world.store.size().await.unwrap();
    world.store.shorten(7 * DAY).await.unwrap();
    let unused = world.store.shorten(Duration::from_secs(60)).await.unwrap();
    world.store.pack().await.unwrap();
    assert_eq!(kept().await, ["young"]);
    assert!((1..before).contains(&unused), "{unused} of {before}");
    two_hours_pass();
    let size = world.store.clean(0).await.unwrap();
    assert_eq!(kept().await, ["young"]);
    assert_eq!(size, world.store.size().await.unwrap());
    assert!(size > 0);

    // The next copy goes on from the last one.
    assert_eq!(world.snapshot().await.tree, expected);
    let young = world.store.calls(chat).await.unwrap().remove(0);
    assert_eq!(changed(&young).await, ["young"]);
}

#[tokio::test]
async fn a_project_that_is_no_longer_used_goes() {
    let world = World::new(&[("a.txt", "one\n")]);
    world.snapshot().await;
    let repository = world.repository().path;
    let long_ago = SystemTime::now() - 15 * DAY;
    let date_back = |path: &Path| File::open(path).unwrap().set_modified(long_ago).unwrap();
    let unfinished = ["old", "new"].map(|name| world.store.root.join("tmp").join(name));
    for folder in &unfinished {
        std::fs::create_dir(folder).unwrap();
    }
    date_back(&unfinished[0]);
    date_back(&repository.join("HEAD"));
    world.store.clean(u64::MAX).await.unwrap();
    assert!(repository.exists(), "its files were copied just now");
    assert_eq!(unfinished.map(|folder| folder.exists()), [false, true]);

    let folders = std::fs::read_dir(repository.join("folders")).unwrap();
    for folder in folders {
        date_back(&folder.unwrap().path());
    }
    world.store.clean(u64::MAX).await.unwrap();
    assert!(!repository.exists());
    // It comes back when it is needed.
    world.snapshot().await;
    assert!(repository.exists());
}

#[tokio::test]
async fn a_damaged_list_of_files_is_made_anew() {
    let world = World::new(&[("a.txt", "one\n")]);
    let tree = world.snapshot().await.tree;
    let folders = world.repository().path.join("folders");
    let folder = std::fs::read_dir(folders).unwrap().next().unwrap().unwrap();
    std::fs::write(folder.path().join("index"), "damaged").unwrap();
    assert_eq!(world.snapshot().await.tree, tree);
}
