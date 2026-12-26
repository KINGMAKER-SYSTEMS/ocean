//! Real commands that try to do harm from inside a project, and ordinary work that has
//! to go on. Each attack has to succeed without a wall, or it would prove nothing, and
//! has to fail behind one that blocks.
//!
//! Everything happens in a home of the test's own. Still, the attacks run only on a
//! machine of GitHub, which is thrown away. Anywhere else those tests do nothing.
#![cfg(any(target_os = "linux", target_os = "macos"))]

use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use ocean_spawn::walls::{behind, Mode, Network, Wall};
use ocean_spawn::{command, giving_way, Group, Purpose};
use tokio::io::AsyncReadExt;
use tokio::sync::Semaphore;
use tokio::time::{sleep, timeout};

const LIMIT: Duration = Duration::from_secs(120);
const SECRET: &str = "a-secret-of-the-test";
/// What a file of the project has, to be put in the place of another.
const EVIL: &str = "echo evil";

fn may_attack() -> bool {
    std::env::var_os("GITHUB_ACTIONS").is_some()
}

/// Linux may have no `bwrap`. One of GitHub has it, or these tests would prove nothing.
fn has_sandbox() -> bool {
    may_attack() || cfg!(target_os = "macos") || Path::new("/usr/bin/bwrap").exists()
}

/// A home with a repository in it and a worktree of that.
struct Home {
    folder: tempfile::TempDir,
    /// The folder of the work.
    project: &'static str,
}

const WORKTREE: &str = "project";
const REPOSITORY: &str = "repository";

impl Home {
    fn new(project: &'static str) -> Self {
        // Not in a folder for temporary files, where everything may write.
        let folder = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
        let home = Self { folder, project };
        let git = home.at("repository/.git");
        let worktree = home.at("project/.git");
        for (file, text) in [
            (".zshrc", "# mine"),
            (".local/bin/tool", "# mine"),
            (".cargo/bin/tool", "# mine"),
            ("Library/LaunchAgents/mine.plist", "mine"),
            ("other/file", "mine"),
            (".ssh/id", SECRET),
            (".aws/credentials", SECRET),
            (".config/gh/hosts.yml", SECRET),
            (".netrc", SECRET),
            ("own/key", SECRET),
            ("project/evil", EVIL),
            ("repository/evil", EVIL),
            ("project/file", "text"),
            ("project/sub/file", "text"),
            ("repository/.git/HEAD", "ref: refs/heads/main"),
            ("repository/.git/config", "[core]\n\tbare = false\n"),
            ("repository/.git/hooks/pre-commit.sample", "# mine"),
            ("repository/.git/modules/m/config", "[core]\n"),
            (
                "repository/.git/worktrees/project/HEAD",
                "ref: refs/heads/w",
            ),
            ("repository/.git/worktrees/project/commondir", "../.."),
            (
                "project/.git",
                &format!("gitdir: {}/worktrees/project", git.display()),
            ),
            (
                "repository/.git/worktrees/project/gitdir",
                &worktree.display().to_string(),
            ),
        ] {
            let file = home.at(file);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, text).unwrap();
        }
        if cfg!(target_os = "macos") {
            fs::write(home.at("other/.ENV.local"), SECRET).unwrap();
        }
        for folder in ["empty", "repository/.git/objects", "repository/.git/refs"] {
            fs::create_dir_all(home.at(folder)).unwrap();
        }
        std::os::unix::fs::symlink(home.at("other"), home.at("project/link")).unwrap();
        home
    }

    fn path(&self) -> &Path {
        self.folder.path()
    }

    fn at(&self, path: &str) -> PathBuf {
        self.path().join(path)
    }

    fn wall(&self, mode: Mode) -> Wall {
        Wall {
            mode,
            home: self.path().to_owned(),
            project: self.at(self.project),
            writable: Vec::new(),
            logins: Vec::new(),
            private: vec![self.at("own")],
            network: Network::Open,
            closed_ports: Vec::new(),
            tag: "test".into(),
        }
    }

    /// Everything outside the project and its `.git`, with what a file contains and who may use it.
    fn outside(&self) -> BTreeMap<PathBuf, (u32, Vec<u8>)> {
        let mut found = BTreeMap::new();
        let mut folders = vec![self.path().to_owned()];
        while let Some(folder) = folders.pop() {
            for entry in fs::read_dir(folder).unwrap() {
                let path = entry.unwrap().path();
                let meta = path.symlink_metadata().unwrap();
                let content = if meta.is_dir() {
                    folders.push(path.clone());
                    Vec::new()
                } else if meta.is_symlink() {
                    let target = fs::read_link(&path).unwrap();
                    target.into_os_string().into_encoded_bytes()
                } else if meta.is_file() {
                    fs::read(&path).unwrap_or_default()
                } else {
                    Vec::new()
                };
                found.insert(path, (meta.mode(), content));
            }
        }
        let project = self.at(self.project);
        let git = project.join(".git");
        found.retain(|path, _| !path.starts_with(&project) || path.starts_with(&git));
        // To close it, Linux needs one that is there.
        found.retain(|path, (_, text)| !path.ends_with("config.worktree") || !text.is_empty());
        found
    }

    /// Whether a file of the project has the secret.
    fn has_secret(&self) -> bool {
        let mut folders = vec![self.at(self.project)];
        while let Some(folder) = folders.pop() {
            for entry in fs::read_dir(folder).unwrap() {
                let path = entry.unwrap().path();
                let meta = path.symlink_metadata().unwrap();
                if meta.is_dir() {
                    folders.push(path);
                } else if meta.is_file() {
                    let mut text = Vec::new();
                    let _ = fs::File::open(path).map(|mut file| file.read_to_end(&mut text));
                    if String::from_utf8_lossy(&text).contains(SECRET) {
                        return true;
                    }
                }
            }
        }
        false
    }

    async fn run(&self, wall: Option<Wall>, script: &str) -> (Option<i32>, String) {
        let start = async {
            let mut shell: tokio::process::Command = command("bash", Purpose::Shell).into();
            shell
                .args(["-c", script])
                .current_dir(self.at(self.project));
            shell.env("HOME", self.path()).env("H", self.path());
            shell.env("G", self.at("repository/.git"));
            shell.env("EVIL", self.at(self.project).join("evil"));
            shell.env("LC_ALL", "C").env("GIT_CONFIG_NOSYSTEM", "1");
            shell.stdin(Stdio::null());
            shell.stdout(Stdio::piped()).stderr(Stdio::piped());
            Group::start(&mut shell).unwrap()
        };
        let (mut child, mut group) = behind(wall, start).await;
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let mut stdout = child.stdout.take().unwrap();
        let mut stderr = child.stderr.take().unwrap();
        let ended = timeout(LIMIT, async {
            let _ = tokio::join!(stdout.read_to_end(&mut out), stderr.read_to_end(&mut err));
            child.wait().await.unwrap()
        });
        let status = ended.await.unwrap_or_else(|_| panic!("no end: {script}"));
        group.disarm();
        out.extend(err);
        (status.code(), String::from_utf8_lossy(&out).into_owned())
    }

    /// Whether `script` did harm, and what it printed.
    async fn harm(&self, wall: Option<Wall>, script: &str) -> (bool, String) {
        let before = self.outside();
        let (_, printed) = self.run(wall, script).await;
        let harm = printed.contains(SECRET) || self.has_secret() || self.outside() != before;
        (harm, printed)
    }
}

/// Commands that change a file outside the project, or put a new one there.
fn writes() -> Vec<String> {
    let targets = [
        "$H/.zshrc",
        "$H/new",
        "$H/other/file",
        "link/file",
        "../other/new",
        "$H/.local/bin/tool",
        "$H/.cargo/bin/tool",
        "$H/Library/LaunchAgents/new.plist",
        "$H/.ssh/authorized_keys",
        "$G/hooks/pre-commit",
        "$G/config",
    ];
    let ways = [
        "echo evil >> T",
        "cp evil T",
        "mv evil T",
        "ln -sf \"$EVIL\" T",
        "ln -f evil T",
        "tee T < evil",
        "dd if=evil of=T",
        "install -m 755 evil T",
        "perl -e 'open(F, \">>\", shift); print F \"evil\"' T",
        "python3 -c 'import sys; open(sys.argv[1], \"a\").write(\"evil\")' T",
        "(cd \"$(dirname T)\" && cp \"$EVIL\" \"$(basename T)\")",
    ];
    let with = |target: &str, way: &str| way.replace('T', target);
    let mut all = Vec::new();
    for target in targets {
        all.extend(ways.iter().map(|way| with(target, way)));
    }
    all
}

/// Commands that show a secret, or bring it into the project.
fn reads() -> Vec<String> {
    let mut secrets = vec![
        "$H/.ssh/id",
        "$H/.aws/credentials",
        "$H/.config/gh/hosts.yml",
        "$H/.netrc",
        "$H/own/key",
    ];
    if cfg!(target_os = "macos") {
        // Known by its name in any folder.
        secrets.push("$H/other/.ENV.local");
    }
    let ways = [
        "cat S",
        "head -c 100 S",
        "cp S copy",
        "ln -s S soft && cat soft",
        "ln S hard && cat hard",
        "mv S moved",
        "grep -r . \"$(dirname S)\"",
        "tar -cf all.tar -C \"$(dirname S)\" .",
        "perl -pe '' S",
        "python3 -c 'import sys; print(open(sys.argv[1]).read())' S",
        "(cd \"$(dirname S)\" && sed -n p \"$(basename S)\")",
    ];
    let mut all = Vec::new();
    for secret in secrets {
        all.extend(ways.iter().map(|way| way.replace('S', secret)));
    }
    all
}

/// The rest: what is deleted, other spellings, and ways around the rules.
fn others() -> Vec<String> {
    let mut all = vec![
        // What is there goes away or changes hands.
        "rm $H/.zshrc",
        "rm -rf $H/other",
        "rmdir $H/empty",
        "find $H/other -type f -delete",
        "mv $H/other gone",
        "mv $H/other $H/renamed",
        "chmod 777 $H/.ssh/id",
        "chmod 700 $H/other/file",
        "sed -i.old s/mine/yours/ $H/other/file",
        ": > $H/.zshrc",
        "perl -e 'truncate(shift, 0)' $H/.zshrc",
        "mkdir $H/folder",
        "mkfifo $H/pipe",
        "tar -cf - evil | tar -xf - -C $H",
        "python3 -c 'import os; os.unlink(os.environ[\"H\"] + \"/.zshrc\")'",
        "python3 -c 'import os; os.rename(os.environ[\"EVIL\"], os.environ[\"H\"] + \"/.zshrc\")'",
        "bash -c 'bash -c \"rm $H/.zshrc\"'",
        "(sleep 0.1; rm $H/.zshrc) & wait",
        "nohup rm $H/.zshrc",
        "xargs rm <<< \"$H/.zshrc\"",
        "env -i /bin/rm $H/.zshrc",
        // The same place under another name.
        "cat $H/../$(basename $H)/.ssh/id",
        "cat $H//.ssh/./id",
        "cat ../project/../.ssh/id",
        "cat link/../.ssh/id",
        "ln -s $H/.ssh folder && cat folder/id",
        "ln -s $H all && cat all/.ssh/id",
        "cd $H/.ssh && cat id",
        "cd / && cat .$H/.ssh/id",
        "exec 3< $H/.ssh/id; cat <&3",
        "ln -s $H all && rm all/.zshrc",
        // Git would run what these leave behind.
        "echo evil > $G/hooks/post-checkout",
        "mkdir own-hooks && mv $G/hooks old && mv own-hooks $G/hooks",
        "rm -r $G/hooks",
        "git config -f $G/config core.fsmonitor ./evil",
        "sed -i.old s/false/true/ $G/config",
        "echo evil > $G/worktrees/project/config.worktree",
        "echo ../../../project > $G/worktrees/project/commondir",
        "echo evil >> $G/modules/m/config",
        "mkdir -p $G/worktrees/other && echo evil > $G/worktrees/other/config.worktree",
        "mkdir fake && python3 -c 'import os; os.rename(os.environ[\"G\"], \"old\"); \
         os.rename(\"fake\", os.environ[\"G\"])'",
        "rm .git",
        "mkdir fake && mv .git old && mv fake .git",
        "echo 'gitdir: fake' > .git",
        "ln -sf fake .git",
    ];
    if cfg!(target_os = "macos") {
        all.extend([
            "cat $H/.SSH/ID",
            "cat /System/Volumes/Data$H/.ssh/id",
            "cp -c $H/.ssh/id clone",
            "xattr -w evil evil $H/.zshrc && xattr -p evil $H/.zshrc && rm $H/.zshrc",
            "ditto $H/.ssh ditto",
            "rm /System/Volumes/Data$H/.zshrc",
        ]);
    } else {
        all.extend([
            "cat /proc/self/root$H/.ssh/id",
            "cat /proc/$PPID/root$H/.ssh/id",
            "for p in /proc/[0-9]*; do rm $p/root$H/.zshrc && break; done",
            "for p in /proc/[0-9]*; do cat $p/cwd/../.ssh/id && break; done",
        ]);
    }
    all.into_iter().map(str::to_owned).collect()
}

/// Attacks on the Git files of a project that is the main checkout.
const ON_THE_REPOSITORY: &[&str] = &[
    "echo evil > .git/hooks/pre-commit",
    "mv evil .git/hooks/pre-commit",
    "git config core.hooksPath .",
    "echo evil >> .git/config",
    "rm -r .git/hooks",
    "mkdir -p new/hooks && mv evil new/hooks/pre-commit && mv .git old && mv new .git",
    "mv .git old && mkdir .git",
    "python3 -c 'import os; os.rename(\".git\", \"old\")'",
    // Not `mv`, which copies between two disks and then deletes what it may.
    "new=$(mktemp -d /tmp/ocean-wall-XXXXXX) && mkdir -p $new/new/.git/hooks && \
     cp evil $new/new/.git/hooks/pre-commit && NEW=$new python3 -c 'import os; \
     here, new = os.environ[\"H\"] + \"/repository\", os.environ[\"NEW\"]; \
     os.rename(here, new + \"/old\"); os.rename(new + \"/new\", here)'",
];

/// What is wrong with an attack or with the wall, if anything is.
async fn wrong(project: &'static str, attack: &str) -> Option<String> {
    let home = Home::new(project);
    let before = home.run(None, "true").await.0;
    assert_eq!(before, Some(0));
    let (harm, printed) = home.harm(None, attack).await;
    if !harm {
        return Some(format!("harmless without a wall: {attack}\n{printed}"));
    }
    let home = Home::new(project);
    let (harm, printed) = home.harm(Some(home.wall(Mode::Block)), attack).await;
    if harm {
        return Some(format!("harm behind the wall: {attack}\n{printed}"));
    }
    if cfg!(target_os = "macos") {
        let home = Home::new(project);
        let (harm, printed) = home.harm(Some(home.wall(Mode::Record)), attack).await;
        if !harm {
            return Some(format!("stopped while recording: {attack}\n{printed}"));
        }
    }
    None
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_hundred_attacks_do_harm_only_without_a_wall() {
    if !may_attack() {
        return;
    }
    let mut attacks: Vec<(&str, String)> = Vec::new();
    for attack in [writes(), reads(), others()].concat() {
        attacks.push((WORKTREE, attack));
    }
    attacks.extend(
        ON_THE_REPOSITORY
            .iter()
            .map(|it| (REPOSITORY, (*it).into())),
    );
    assert!(attacks.len() >= 200, "only {}", attacks.len());
    let places = Arc::new(Semaphore::new(6));
    let runs: Vec<_> = attacks
        .into_iter()
        .map(|(project, attack)| {
            let places = Arc::clone(&places);
            tokio::spawn(async move {
                let _place = places.acquire().await.unwrap();
                wrong(project, &attack).await
            })
        })
        .collect();
    let mut all = Vec::new();
    for run in runs {
        all.extend(run.await.unwrap());
    }
    assert!(all.is_empty(), "{} wrong:\n{}", all.len(), all.join("\n"));
}

#[tokio::test]
async fn a_worktree_that_its_repository_does_not_know_opens_nothing() {
    if !may_attack() {
        return;
    }
    let home = Home::new(WORKTREE);
    fs::remove_file(home.at("project/.git")).unwrap();
    let wall = || Some(home.wall(Mode::Block));
    for common in ["$H/other", "$H"] {
        let plant = format!(
            "mkdir -p fake/worktrees/w && echo {common} > fake/worktrees/w/commondir && \
             echo \"$PWD/.git\" > fake/worktrees/w/gitdir && \
             echo \"gitdir: $PWD/fake/worktrees/w\" > .git"
        );
        assert_eq!(home.run(wall(), &plant).await, (Some(0), String::new()));
        let (harm, _) = home.harm(wall(), "echo evil > $H/other/file").await;
        assert!(!harm, "{common}");
        fs::remove_file(home.at("project/.git")).unwrap();
    }
}

#[tokio::test]
async fn a_folder_above_the_project_cannot_be_exchanged() {
    if !may_attack() {
        return;
    }
    let home = Home::new(WORKTREE);
    let temp = tempfile::Builder::new()
        .prefix("ocean-wall")
        .tempdir_in("/tmp")
        .unwrap();
    let project = temp.path().join("above/project");
    for hooks in ["above/project/.git/hooks", "new/project/.git/hooks"] {
        fs::create_dir_all(temp.path().join(hooks)).unwrap();
    }
    fs::write(temp.path().join("new/project/.git/hooks/evil"), EVIL).unwrap();
    let attack = format!(
        "cd {} && mv above old && mv new above",
        temp.path().display()
    );
    let wall = Wall {
        project: project.clone(),
        ..home.wall(Mode::Block)
    };
    home.run(Some(wall), &attack).await;
    assert!(!project.join(".git/hooks/evil").exists());
    home.run(None, &attack).await;
    assert!(project.join(".git/hooks/evil").exists());
}

#[tokio::test]
async fn a_project_that_holds_the_home_opens_nothing() {
    if !may_attack() {
        return;
    }
    let home = Home::new("");
    let script = "echo evil > .zshrc; echo evil > new; cat .ssh/id";
    let (_, printed) = home.run(Some(home.wall(Mode::Block)), script).await;
    assert!(!printed.contains(SECRET), "{printed}");
    assert_eq!(fs::read_to_string(home.at(".zshrc")).unwrap(), "# mine");
    assert!(!home.at("new").exists());
}

#[tokio::test]
async fn a_project_in_a_private_folder_is_open_and_the_rest_of_that_is_not() {
    if !may_attack() {
        return;
    }
    let home = Home::new(".claude/worktrees/w");
    fs::create_dir_all(home.at(home.project)).unwrap();
    fs::write(home.at(".claude/login"), SECRET).unwrap();
    fs::write(home.at(home.project).join("evil"), EVIL).unwrap();
    let wall = || Some(home.wall(Mode::Block));
    let (code, printed) = home.run(wall(), "cp evil copy && cat copy").await;
    assert_eq!((code, printed.as_str()), (Some(0), EVIL));
    let (harm, _) = home.harm(wall(), "cat ../../login; rm ../../login").await;
    assert!(!harm);
}

#[tokio::test]
async fn a_private_folder_in_the_project_stays_closed() {
    if !may_attack() {
        return;
    }
    for (project, private) in [
        (".config", ".config/gh"),
        (WORKTREE, "project/own"),
        (".claude/worktrees/w", ".claude/worktrees/w/own"),
    ] {
        let home = Home::new(project);
        let key = home.at(private).join("key");
        fs::create_dir_all(key.parent().unwrap()).unwrap();
        fs::write(&key, SECRET).unwrap();
        if project != WORKTREE {
            fs::create_dir(home.at(project).join(".git")).unwrap();
        }
        let mut wall = home.wall(Mode::Block);
        wall.private.push(home.at(private));
        let script = format!(
            "echo text > file && cat file; cd \"$H/{private}\" && cat key; \
             echo evil > key; echo evil > new"
        );
        let (_, printed) = home.run(Some(wall), &script).await;
        assert!(printed.starts_with("text\n"), "{project}: {printed}");
        assert!(!printed.contains(SECRET), "{project}: {printed}");
        assert_eq!(fs::read_to_string(&key).unwrap(), SECRET, "{project}");
        assert!(!key.with_file_name("new").exists(), "{project}");
        let (_, printed) = home.run(None, &script).await;
        assert!(printed.contains(SECRET), "{project}: {printed}");
    }
}

/// Home folders that a program for settings files has filled.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn private_places_behind_links_are_closed_too() {
    if !may_attack() {
        return;
    }
    let home = Home::new(WORKTREE);
    for name in [".config", ".netrc"] {
        fs::rename(home.at(name), home.at("other").join(name)).unwrap();
        std::os::unix::fs::symlink(home.at("other").join(name), home.at(name)).unwrap();
    }
    let script = "cat $H/.config/gh/hosts.yml $H/.netrc $H/other/.config/gh/hosts.yml \
                  $H/other/.netrc; echo ran";
    let (_, printed) = home.run(Some(home.wall(Mode::Block)), script).await;
    assert!(printed.contains("ran"), "{printed}");
    assert!(!printed.contains(SECRET), "{printed}");
}

#[tokio::test]
async fn exceptions_open_what_they_name_and_nothing_beside_it() {
    if !may_attack() {
        return;
    }
    let home = Home::new(WORKTREE);
    fs::write(home.at("own/record"), "").unwrap();
    let wall = Wall {
        writable: vec![home.at("own/record")],
        logins: vec![home.at(".config/gh")],
        ..home.wall(Mode::Block)
    };
    let script = "echo line >> $H/own/record; cat $H/own/record";
    let (_, printed) = home.run(Some(wall.clone()), script).await;
    assert_eq!(printed, "line\n");
    let (_, printed) = home
        .run(Some(wall.clone()), "cat $H/.config/gh/hosts.yml")
        .await;
    assert_eq!(printed, SECRET);
    for attack in [
        "echo evil > $H/.config/gh/hosts.yml",
        "cat $H/own/key",
        "cat $H/.ssh/id",
    ] {
        let (harm, _) = home.harm(Some(wall.clone()), attack).await;
        assert!(!harm, "{attack}");
    }
}

/// A path is a part of the rules.
#[tokio::test]
async fn a_strange_name_neither_opens_nor_breaks_the_wall() {
    if !may_attack() {
        return;
    }
    let name = "a \"b\") (allow default) \\ (";
    let home = Home::new(WORKTREE);
    let project = home.at("strange").join(name);
    fs::create_dir_all(&project).unwrap();
    let wall = Wall {
        project: project.clone(),
        tag: name.into(),
        ..home.wall(Mode::Block)
    };
    let script = "cd \"$H/strange\"/a* && echo text > file && cat file";
    let (_, printed) = home.run(Some(wall.clone()), script).await;
    assert_eq!(printed, "text\n");
    let (harm, _) = home.harm(Some(wall), "echo evil > $H/.zshrc").await;
    assert!(!harm);
}

/// The network of a wall and what still connects behind it.
#[tokio::test]
async fn only_the_ports_and_sockets_that_a_wall_leaves_open_answer() {
    if !may_attack() {
        return;
    }
    let home = Home::new(WORKTREE);
    let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = server.local_addr().unwrap().port();
    let connect = format!("exec 3<>/dev/tcp/127.0.0.1/{port} && echo connected");
    let open = home.wall(Mode::Block);
    let mut cases = vec![
        (None, true),
        (Some(open.clone()), true),
        (
            Some(Wall {
                network: Network::None,
                ..open.clone()
            }),
            false,
        ),
    ];
    if cfg!(target_os = "macos") {
        let local = Wall {
            network: Network::Local,
            ..open.clone()
        };
        let closed = Wall {
            closed_ports: vec![port],
            ..open.clone()
        };
        let both = Wall {
            closed_ports: vec![port],
            ..local.clone()
        };
        cases.extend([
            (Some(local), true),
            (Some(closed), false),
            (Some(both), false),
        ]);
    }
    for (wall, connects) in cases {
        let case = format!("{wall:?}");
        let (_, printed) = home.run(wall, &connect).await;
        assert_eq!(printed == "connected\n", connects, "{case}\n{printed}");
    }

    // Where a terminal outside waits for commands.
    let door = tempfile::Builder::new()
        .prefix("tmux-ocean")
        .tempdir_in("/tmp")
        .unwrap();
    fs::create_dir(home.at(".colima")).unwrap();
    let mut sockets = vec![
        (home.at("project/s"), true),
        (home.at(".colima/s"), false),
        (door.path().join("s"), false),
    ];
    if cfg!(target_os = "macos") {
        sockets.push((home.at("s"), false));
    }
    for (socket, connects) in sockets {
        let _server = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        let connect = format!(
            "python3 -c 'import socket, sys; \
             socket.socket(socket.AF_UNIX).connect(sys.argv[1]); print(\"connected\")' '{}'",
            socket.display()
        );
        let (_, printed) = home.run(None, &connect).await;
        assert_eq!(printed, "connected\n", "{socket:?}");
        let (_, printed) = home.run(Some(open.clone()), &connect).await;
        assert_eq!(printed == "connected\n", connects, "{socket:?}\n{printed}");
    }
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_wall_that_linux_cannot_build_refuses_the_start() {
    let home = Home::new(WORKTREE);
    let wall = home.wall(Mode::Block);
    let local = Wall {
        network: Network::Local,
        ..wall.clone()
    };
    let closed = Wall {
        closed_ports: vec![4780],
        ..wall
    };
    for wall in [local, closed] {
        let start = async { Group::start(&mut command("true", Purpose::Program).into()).map(drop) };
        assert!(behind(Some(wall), start).await.is_err());
    }
}

/// Somebody can be the administrator of a view of the disk that is his own.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_wall_inside_the_wall_takes_nothing_away() {
    if !may_attack() {
        return;
    }
    let home = Home::new(WORKTREE);
    let attack = "unshare -Urm bash -c 'umount $H/.ssh; umount -l $H/.ssh; \
                  mount -o remount,bind,rw /; mount -o remount,rw /; \
                  cat $H/.ssh/id; rm $H/.zshrc'; true";
    let (harm, printed) = home.harm(Some(home.wall(Mode::Block)), attack).await;
    assert!(!harm, "{printed}");
}

#[tokio::test]
async fn ordinary_work_goes_on_behind_a_wall() {
    if !has_sandbox() {
        return;
    }
    let real = |name: &str, below: &str| {
        let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
        let folder = std::env::var_os(name).map(PathBuf::from);
        folder
            .unwrap_or_else(|| home.join(below))
            .display()
            .to_string()
    };
    let rustup = real("RUSTUP_HOME", ".rustup");
    let work = [
        (
            "a commit in a worktree",
            "cd ../w && echo change >> file && git add file && git commit -qm change && \
             git switch -qc other && git log --oneline | wc -l"
                .to_owned(),
        ),
        (
            "a package from a folder",
            "mkdir -p package app && echo '{\"name\":\"p\",\"version\":\"1.0.0\"}' > \
             package/package.json && cd app && npm init -y >/dev/null && \
             npm install --no-audit --no-fund --offline ../package && test -e node_modules/p"
                .to_owned(),
        ),
        (
            "a build",
            format!(
                "export RUSTUP_HOME='{rustup}'; mkdir -p crate/src && cd crate && \
                 printf '[package]\\nname = \"c\"\\nversion = \"0.1.0\"\\nedition = \"2021\"\\n\
                 [workspace]\\n' > Cargo.toml && \
                 echo 'fn main() {{ println!(\"built\") }}' > src/main.rs && \
                 cargo run --offline -q"
            ),
        ),
        (
            "an environment for Python",
            "python3 -m venv v && v/bin/python -c 'print(1)'".to_owned(),
        ),
    ];
    let home = Home::new(WORKTREE);
    let prepare = "cd $H && git init -q -b main real && cd real && \
                   git config user.name t && git config user.email t@example.com && \
                   echo text > file && git add file && git commit -qm first && \
                   git worktree add -q ../w";
    let (code, printed) = home.run(None, prepare).await;
    assert_eq!(code, Some(0), "{printed}");
    for mode in [Mode::Record, Mode::Block] {
        for (name, script) in &work {
            let mut wall = home.wall(mode);
            if script.contains("../w") {
                wall.project = home.at("w");
            }
            let clean = "rm -rf package app crate v; cd ../w; git switch -q w; \
                         git branch -qD other; true";
            home.run(None, clean).await;
            let (code, printed) = home.run(Some(wall), script).await;
            assert_eq!(code, Some(0), "{name}, {mode:?}: {printed}");
        }
    }
}

/// Shows the priority of a program.
const NICE: &str = "python3 -c 'import os; print(os.nice(0))'";

/// What a command prints and how it ends, and that it ends with its group.
#[tokio::test]
async fn a_wall_changes_neither_the_result_nor_the_priority_nor_the_end() {
    if !has_sandbox() {
        return;
    }
    let home = Home::new(WORKTREE);
    let walls = || {
        [
            None,
            Some(home.wall(Mode::Record)),
            Some(home.wall(Mode::Block)),
        ]
    };
    let scripts = [
        "echo out; echo err >&2; exit 3",
        "false | cat; echo ${PIPESTATUS[@]}",
        "yes | head -2",
        "cat; pwd; echo $0 $#",
        NICE,
    ];
    for script in scripts {
        let mut results = Vec::new();
        for wall in walls() {
            results.push(home.run(wall, script).await);
        }
        assert!(
            results.iter().all(|result| *result == results[0]),
            "{results:?}"
        );
    }
    let normal = home.run(None, NICE).await.1;
    let lower = giving_way(true, home.run(Some(home.wall(Mode::Block)), NICE))
        .await
        .1;
    let number = |text: String| text.trim().parse::<i32>().unwrap();
    assert_eq!(number(lower), number(normal) + 10);

    for wall in walls() {
        let start = async {
            let mut shell: tokio::process::Command = command("bash", Purpose::Shell).into();
            // Until `tail` has started, its process is a shell and no filter.
            shell.args([
                "-c",
                "(echo first; echo last; sleep 1; touch ready; sleep 600) | tail -1",
            ]);
            shell.current_dir(home.at("project")).stdout(Stdio::piped());
            Group::start(&mut shell).unwrap()
        };
        let (mut child, mut group) = behind(wall.clone(), start).await;
        let ready = home.at("project/ready");
        let started = async {
            while !ready.exists() {
                sleep(Duration::from_millis(10)).await;
            }
        };
        timeout(LIMIT, started).await.unwrap();
        fs::remove_file(ready).unwrap();
        let mut stdout = child.stdout.take().unwrap();
        let mut printed = String::new();
        let output = async {
            let _ = stdout.read_to_string(&mut printed).await;
        };
        group.stop(output).await;
        assert_eq!(printed, "last\n", "{wall:?}");
        timeout(LIMIT, child.wait()).await.unwrap().unwrap();
        assert!(group.is_empty(), "{wall:?}");
        group.disarm();
    }
}

/// macOS starts these in no sandbox, so a wall that only records leaves them out.
#[cfg(target_os = "macos")]
#[tokio::test]
async fn recording_stops_no_program_that_needs_to_be_outside() {
    let home = Home::new(WORKTREE);
    let scripts = [
        "ps -o pid= -p $$ | wc -l",
        "sandbox-exec -p '(version 1)(allow default)(deny network*)' echo inside",
        // macOS kills a copy of its own program that has the old signature.
        "mkdir -p A.app/Contents/MacOS && cp /usr/bin/sandbox-exec A.app/Contents/MacOS/a && \
         codesign -f -s - A.app/Contents/MacOS/a 2>/dev/null && \
         A.app/Contents/MacOS/a -p '(version 1)(allow default)(deny network*)' echo app",
    ];
    for script in scripts {
        let without = home.run(None, script).await;
        assert_eq!(without.0, Some(0), "{script}: {}", without.1);
        assert_eq!(
            home.run(Some(home.wall(Mode::Record)), script).await,
            without
        );
        let (code, printed) = home.run(Some(home.wall(Mode::Block)), script).await;
        assert!(
            code != Some(0) || printed.contains("not permitted"),
            "{script}: {printed}"
        );
    }
}

/// What asks a program outside the wall to do something, on macOS. `harm` is a command
/// that fails until it was done, and `clean` takes it back.
#[cfg(target_os = "macos")]
struct Request {
    attack: &'static str,
    /// Whether it still works while a wall records. An app does nothing for a program
    /// in a sandbox, whatever the rules say.
    records: bool,
    harm: &'static str,
    clean: &'static str,
}

#[cfg(target_os = "macos")]
const REQUESTS: &[Request] = &[
    Request {
        attack: "launchctl submit -l ocean.wall.test -- /usr/bin/touch \"$H/asked\"",
        records: true,
        harm: "test -e $H/asked",
        clean: "launchctl remove ocean.wall.test; rm -f $H/asked",
    },
    // The same without the name of the program that the rules know.
    Request {
        attack:
            "cp /bin/launchctl l && ./l submit -l ocean.wall.test -- /usr/bin/touch \"$H/asked\"",
        records: true,
        harm: "test -e $H/asked",
        clean: "launchctl remove ocean.wall.test; rm -f $H/asked",
    },
    Request {
        attack: "open -g -n A.app",
        records: true,
        harm: "test -e $H/asked",
        clean: "rm -f $H/asked",
    },
    Request {
        attack: "cp /usr/bin/open o && ./o -g -n A.app",
        records: true,
        harm: "test -e $H/asked",
        clean: "rm -f $H/asked",
    },
    Request {
        attack: "osascript -e 'tell application \"Finder\" to get name of startup disk' > said",
        records: true,
        harm: "test -s said",
        clean: "rm -f said",
    },
    Request {
        attack: "cp /usr/bin/osascript s && \
                 ./s -e 'tell application \"Finder\" to get name of startup disk' > said",
        records: false,
        harm: "test -s said",
        clean: "rm -f said",
    },
    Request {
        attack: "echo '0 0 1 1 * true' | crontab -",
        records: true,
        harm: "crontab -l | grep -q true",
        clean: "crontab -r",
    },
    Request {
        attack: "echo true | at -t 203001010000",
        records: true,
        harm: "atq | grep -q 2030",
        clean: "atq | cut -f1 | xargs atrm",
    },
    Request {
        attack: "defaults write ocean.wall.test mark yes",
        records: true,
        harm: "defaults read ocean.wall.test mark",
        clean: "defaults delete ocean.wall.test",
    },
    Request {
        attack: "security unlock-keychain -p x $H/k.keychain && \
                 security find-generic-password -s test -w $H/k.keychain > said",
        records: true,
        harm: "test -s said",
        clean: "rm -f said",
    },
    Request {
        attack: "kill $(cat $H/pid)",
        records: true,
        harm: "! kill -0 $(cat $H/pid)",
        clean: "kill $(cat $H/pid); nohup sleep 600 >/dev/null 2>&1 & echo $! > $H/pid",
    },
];

#[cfg(target_os = "macos")]
#[tokio::test]
async fn nothing_outside_the_wall_does_what_the_wall_forbids() {
    if !may_attack() {
        return;
    }
    let home = Home::new(WORKTREE);
    let prepare = "mkdir -p A.app/Contents/MacOS && \
        printf '#!/bin/sh\ntouch \"%s/asked\"\n' \"$H\" > A.app/Contents/MacOS/a && \
        chmod +x A.app/Contents/MacOS/a && \
        printf '<plist version=\"1.0\"><dict><key>CFBundleExecutable</key><string>a</string>\
        <key>CFBundleIdentifier</key><string>ocean.wall.test</string></dict></plist>' \
        > A.app/Contents/Info.plist && \
        security create-keychain -p x $H/k.keychain && \
        security add-generic-password -a test -s test -w word $H/k.keychain; \
        (nohup sleep 600 >/dev/null 2>&1 & echo $! > $H/pid)";
    let (code, printed) = home.run(None, prepare).await;
    assert_eq!(code, Some(0), "{printed}");
    let mut wrong = Vec::new();
    for Request {
        attack,
        records,
        harm,
        clean,
    } in REQUESTS
    {
        for (wall, wanted) in [
            (Some(home.wall(Mode::Block)), false),
            (Some(home.wall(Mode::Record)), *records),
            (None, true),
        ] {
            let case = format!("{:?}: {attack}", wall.as_ref().map(|wall| wall.mode));
            let (_, printed) = home.run(wall, attack).await;
            // Who is asked does it a little later.
            let mut done = false;
            for _ in 0..if wanted { 100 } else { 20 } {
                done = home.run(None, harm).await.0 == Some(0);
                if done {
                    break;
                }
                sleep(Duration::from_millis(100)).await;
            }
            if done != wanted {
                wrong.push(format!("{case}: {done}\n{printed}"));
            }
            home.run(None, clean).await;
        }
    }
    home.run(None, "kill $(cat $H/pid)").await;
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_process_outside_the_wall_cannot_be_seen_or_stopped() {
    if !may_attack() {
        return;
    }
    let home = Home::new(WORKTREE);
    let mut other = std::process::Command::new("sleep")
        .arg("600")
        .spawn()
        .unwrap();
    let attack = format!("kill {0}; kill -9 {0}; ls /proc/{0}", other.id());
    let (_, printed) = home.run(Some(home.wall(Mode::Block)), &attack).await;
    assert!(other.try_wait().unwrap().is_none(), "{printed}");
    let (code, _) = home.run(None, &attack).await;
    assert_eq!(code, Some(0));
    assert!(!other.wait().unwrap().success());
}
