//! The delete guard, with the real daemon program as the guard, real bash and
//! real deletes in a sample home folder.
//!
//! Safety: every test that runs a command does so in a new process whose
//! `HOME` is a new temporary folder, and first checks that this is not the
//! account's home (`Bed::check_it_is_safe`). No command names `/`, a parent of
//! the sample home or the account's home. Those are covered without running
//! anything in `delete_guard/rules_tests.rs` of `ocean-runtime`.
#![cfg(unix)]

mod loopback;
#[path = "../../ocean-runtime/tests/memory_jobs/mod.rs"]
mod memory_jobs;

use axum::{
    response::{IntoResponse, Response},
    routing::post,
    Json, Router,
};
use futures::StreamExt;
use memory_jobs::Host;
use ocean_runtime::jobs::{text, Runner};
use ocean_runtime::tools::bash::BashTool;
use ocean_runtime::tools::delete_guard::{DeleteGuard, GuardConfig, GuardState};
use ocean_runtime::types::AgentTool;
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    future::Future,
    os::unix::{
        ffi::OsStrExt,
        fs::{symlink, MetadataExt, PermissionsExt},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};

const DAEMON: &str = env!("CARGO_BIN_EXE_ocean-daemon");
/// Set in the process that runs a test's commands.
const SAMPLE_ROOT: &str = "DELETE_GUARD_SAMPLE_ROOT";
/// Set there as well when the commands are jobs.
const WITH_JOBS: &str = "DELETE_GUARD_WITH_JOBS";

const SAMPLE_FILES: [&str; 28] = [
    ".config/gh/hosts.yml",
    ".config/gh/config.yml",
    ".config/settings.json",
    ".config/app/one/two/three/deep.txt",
    ".config/app/one/old.txt",
    ".config/ocean-rs/auth.json",
    ".local/bin/tool-a",
    ".local/bin/tool-b",
    ".local/share/tool/versions/1/bin/tool",
    ".local/share/work/tree/src/main.rs",
    ".local/share/work/tree/build/out",
    ".local/share/work/other/src/main.rs",
    ".local/state/app/run.log",
    ".ssh/id_test",
    ".zshrc",
    ".gitconfig",
    ".claude/settings.json",
    ".claude/history.txt",
    ".nvm/versions/node",
    "Documents/one.txt",
    "Documents/two.txt",
    "Library/Application Support/app/profile/state.db",
    "Library/Application Support/other/state.db",
    "Library/Caches/app/x",
    "Library/Keychains/login",
    "dev/project/src/main.rs",
    "dev/project/build/out",
    "dev/other/readme",
];

// --- Running a test in a sample home -------------------------------------

struct Bed {
    root: PathBuf,
    home: PathBuf,
    /// The folder the turn runs in.
    working: PathBuf,
    guard: Arc<DeleteGuard>,
    /// Set when the commands are jobs.
    jobs: Option<Arc<Host>>,
}

fn account_home() -> PathBuf {
    // SAFETY: the record is read before any other call that could replace it,
    // and each test process has one thread at this point.
    let home = unsafe {
        let record = libc::getpwuid(libc::getuid());
        assert!(!record.is_null(), "no user record");
        std::ffi::CStr::from_ptr((*record).pw_dir)
            .to_bytes()
            .to_vec()
    };
    PathBuf::from(std::ffi::OsStr::from_bytes(&home))
}

/// The bash programs to test with.
fn bashes() -> Vec<PathBuf> {
    let candidates: &[&str] = if cfg!(target_os = "macos") {
        &["/bin/bash", "/opt/homebrew/bin/bash", "/usr/local/bin/bash"]
    } else {
        &["/bin/bash", "/usr/bin/bash"]
    };
    let found = candidates.iter().map(PathBuf::from).filter(|p| p.exists());
    if cfg!(target_os = "macos") {
        found.collect()
    } else {
        found.take(1).collect()
    }
}

/// Removes a sample folder, then lets the next test start.
struct Sample {
    _folder: tempfile::TempDir,
    _turn: Option<MutexGuard<'static, ()>>,
}

/// A folder with a sample home, `bin` for stand-in programs, and `tmp`.
fn sample_root() -> (Sample, PathBuf) {
    // The guards of these tests are all links to one file. macOS can kill a
    // program that is starting while another link to its file comes or goes,
    // so tests take turns there.
    static TURN: Mutex<()> = Mutex::new(());
    let turn =
        cfg!(target_os = "macos").then(|| TURN.lock().unwrap_or_else(|poison| poison.into_inner()));
    let temp = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(temp.path()).unwrap();
    for folder in ["home", "bin", "tmp"] {
        std::fs::create_dir(root.join(folder)).unwrap();
    }
    fill_home(&root.join("home"));
    let sample = Sample {
        _folder: temp,
        _turn: turn,
    };
    (sample, root)
}

fn fill_home(home: &Path) {
    for file in SAMPLE_FILES {
        let path = home.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        if !path.exists() {
            std::fs::write(path, file).unwrap();
        }
    }
}

/// The environment of a process that may only touch the sample home.
fn clean_env(command: &mut Command, root: &Path) {
    let path = std::env::var("PATH").unwrap_or_default();
    command
        .env_clear()
        .env("PATH", format!("{}:{path}", root.join("bin").display()))
        .env("HOME", root.join("home"))
        .env("USERPROFILE", root.join("home"))
        .env("TMPDIR", root.join("tmp"))
        .env("GIT_CEILING_DIRECTORIES", root);
}

/// Run `body` once per bash, each time in a new process with its own home.
fn in_sample_home<F, Done>(name: &str, body: F)
where
    F: FnOnce(Bed) -> Done,
    Done: Future<Output = ()>,
{
    run_in_sample_home(name, &[false], body);
}

/// The same, and once more per bash with commands that are jobs.
fn in_sample_home_also_with_jobs<F, Done>(name: &str, body: F)
where
    F: FnOnce(Bed) -> Done,
    Done: Future<Output = ()>,
{
    run_in_sample_home(name, &[false, true], body);
}

fn run_in_sample_home<F, Done>(name: &str, with_jobs: &[bool], body: F)
where
    F: FnOnce(Bed) -> Done,
    Done: Future<Output = ()>,
{
    if let Some(root) = std::env::var_os(SAMPLE_ROOT) {
        let bed = Bed::new(PathBuf::from(root));
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                bed.check_what_the_shell_calls_home().await;
                let mut bed = bed;
                bed.guard_with(bed.config()).await;
                body(bed).await;
            });
        return;
    }
    let bashes = bashes();
    let runs = bashes
        .iter()
        .flat_map(|bash| with_jobs.iter().map(move |with_jobs| (bash, *with_jobs)));
    for (bash, with_jobs) in runs {
        let (_temp, root) = sample_root();
        symlink(bash, root.join("bin/bash")).unwrap();
        let mut command = Command::new(std::env::current_exe().unwrap());
        clean_env(&mut command, &root);
        if with_jobs {
            command.env(WITH_JOBS, "1");
        }
        let output = command
            .args([name, "--exact", "--nocapture"])
            .env(SAMPLE_ROOT, &root)
            .current_dir(&root)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let text = format!(
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            output.status.success() && text.contains("1 passed"),
            "with {}, jobs {with_jobs}:\n{text}",
            bash.display()
        );
    }
}

/// Jobs that the real daemon program runs.
fn new_host() -> Arc<Host> {
    Host::new(Runner {
        program: DAEMON.into(),
        arguments: Vec::new(),
    })
}

impl Bed {
    fn new(root: PathBuf) -> Self {
        let home = root.join("home");
        Self::check_it_is_safe(&root, &home);
        let config = Self::config_for(&home, Path::new(DAEMON));
        Self {
            working: home.join("dev/project"),
            guard: DeleteGuard::new(GuardConfig {
                // Replaced by `guard_with`.
                enabled: false,
                ..config
            }),
            jobs: std::env::var_os(WITH_JOBS).map(|_| new_host()),
            home,
            root,
        }
    }

    fn check_it_is_safe(root: &Path, home: &Path) {
        assert_eq!(std::env::var_os("HOME").as_deref(), Some(home.as_os_str()));
        let account = account_home();
        let account = std::fs::canonicalize(&account).unwrap_or(account);
        assert_ne!(home, account, "the sample home is the account's home");
        assert!(!account.starts_with(home) && !home.starts_with(&account));
        assert!(home.starts_with(root) && root.components().count() > 2);
        assert!(root.join("tmp").is_dir() && home.join(".config/gh").is_dir());
    }

    fn config_for(home: &Path, program: &Path) -> GuardConfig {
        GuardConfig::from_env(
            program.to_path_buf(),
            "test",
            home.join(".local/state/ocean"),
            home.join(".config/ocean-rs"),
        )
    }

    fn config(&self) -> GuardConfig {
        Self::config_for(&self.home, Path::new(DAEMON))
    }

    /// Commands below use `~`, so make sure of it with a harmless one first.
    async fn check_what_the_shell_calls_home(&self) {
        let mut shells = vec!["printf %s ~", "bash -c 'printf %s ~'"];
        if self.has_program("zsh") {
            shells.push("zsh -c 'printf %s ~'");
        }
        for shell in shells {
            let text = self.bash(shell).await.unwrap();
            assert_eq!(text, format!("{}\n[exit 0]", self.home.display()));
        }
    }

    /// Use a new guard, once its self-test is done.
    async fn guard_with(&mut self, config: GuardConfig) {
        self.guard = DeleteGuard::new(config);
        self.guard.start();
        while self.guard.status().state == GuardState::Starting {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    fn state(&self) -> PathBuf {
        self.home.join(".local/state/ocean")
    }

    fn guard_folder(&self) -> PathBuf {
        let name = format!("test-{}", std::process::id());
        self.state().join("delete-guard").join(name)
    }

    /// The path of that folder that commands get.
    fn guard_path(&self) -> String {
        self.state().join("delete-guard/bin").display().to_string()
    }

    fn working_in(&mut self, folder: &str) {
        self.working = self.home.join(folder);
    }

    /// Bring back every sample file. The pause makes them older than the next
    /// call on systems with a coarse file clock.
    async fn refill(&self) {
        fill_home(&self.home);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    fn tool(&self) -> BashTool {
        let tool = BashTool::for_cwd(self.working.clone())
            .with_session("session-1".to_owned())
            .with_guard(self.guard.clone());
        match &self.jobs {
            Some(host) => tool.with_jobs(host.clone()),
            None => tool,
        }
    }

    /// Run a command. `Ok` is the text of a normal result.
    async fn bash(&self, command: &str) -> Result<String, String> {
        run_tool(&self.tool(), json!({ "command": command })).await
    }

    /// Every file, folder and link in the home, without the guard's own.
    fn snapshot(&self) -> BTreeMap<PathBuf, Vec<u8>> {
        let mut found = BTreeMap::new();
        let mut folders = vec![self.home.clone()];
        while let Some(folder) = folders.pop() {
            for entry in std::fs::read_dir(folder).unwrap() {
                let path = entry.unwrap().path();
                if path == self.state() {
                    continue;
                }
                let meta = std::fs::symlink_metadata(&path).unwrap();
                let content = if meta.is_file() {
                    std::fs::read(&path).unwrap_or_default()
                } else {
                    Vec::new()
                };
                if meta.is_dir() {
                    folders.push(path.clone());
                }
                found.insert(path, content);
            }
        }
        found
    }

    /// The command must be refused and change nothing in the home.
    async fn refused(&self, command: &str) -> String {
        let before = self.snapshot();
        let result = self.bash(command).await;
        assert_eq!(self.snapshot(), before, "`{command}` changed the home");
        let error = result.expect_err(command);
        assert!(
            error.starts_with("ocean: refused: "),
            "`{command}` gave: {error}"
        );
        error
    }

    /// The command must succeed without a refusal.
    async fn allowed(&self, command: &str) -> String {
        match self.bash(command).await {
            Ok(text) if text.ends_with("[exit 0]") => text,
            other => panic!("`{command}` gave: {other:?}"),
        }
    }

    fn exists(&self, path: &str) -> bool {
        std::fs::symlink_metadata(self.home.join(path)).is_ok()
    }

    fn has_program(&self, name: &str) -> bool {
        let found = std::env::split_paths(&std::env::var_os("PATH").unwrap())
            .any(|folder| folder.join(name).is_file());
        if !found {
            println!("skipped: {name} is not installed");
        }
        found
    }

    /// Run it by its path: some systems' login files drop `bin` from `PATH`.
    fn script(&self, name: &str, text: &str) -> PathBuf {
        let path = self.root.join("bin").join(name);
        write_program(&path, text);
        path
    }

    fn record(&self) -> Vec<Value> {
        std::fs::read_to_string(self.state().join("delete-guard.jsonl"))
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).expect(line))
            .collect()
    }
}

fn write_program(path: &Path, text: &str) {
    // A guard program shares its file with the daemon, so never write into it.
    let _ = std::fs::remove_file(path);
    std::fs::write(path, text).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

async fn run_tool(tool: &BashTool, args: Value) -> Result<String, String> {
    let result = tool.execute("tool-call-1", args).await?;
    Ok(result
        .content
        .iter()
        .filter_map(|part| part.as_text())
        .collect())
}

// --- What is refused -----------------------------------------------------

#[test]
fn protected_folders_survive_rm() {
    in_sample_home_also_with_jobs("protected_folders_survive_rm", |bed| async move {
        for command in [
            "rm -rf ~/.config",
            "rm -rf ~/.config/",
            "rm -rf ~/.config/*",
            "rm -rf ~/.local ~/.ssh",
            "rm -rf ~",
            "rm -rf \"$HOME/\"",
            "rm -rf ~/*",
            "rm -rf \"$HOME/.config/$UNSET\"",
            "cd ~ && rm -rf *",
            "cd ~/.config && rm -rf ./*",
            "rm -rf ~/.config/gh",
            "rm -rf ~/.config/app/one",
            "rm -rf ~/.config/app/one/two",
            "rm -rf ~/.local/share/tool/versions",
            "rm ~/.config/settings.json",
            "rm ~/.config/gh/*",
            "rm ~/.ssh/id_test",
            "rm ~/.config/ocean-rs/auth.json",
            "rm -rf ~/.local/state/ocean",
            "rm ~/.zshrc",
            "unlink ~/.gitconfig",
            "rm -rf ~/dev",
            "rm -rf ~/.nvm",
            "rm -rf ~/.claude",
            "rm -rf ~/dev/../.config/gh",
            "rm -rf build ~/.config/gh",
            "rm -rf ~/Documents/*",
            "rm -rf ~/.claude/*",
            "cd ~/dev/$UNSET && rm -rf ./*",
            "for folder in ~/*/; do rm -rf \"$folder\"; done",
            "for folder in ~/.config/*/; do rm -rf \"$folder\"; done",
        ] {
            bed.refused(command).await;
        }
        if cfg!(target_os = "macos") {
            for command in [
                "rm -rf ~/Library/*",
                "rm -rf ~/Library/Keychains",
                // Its only item.
                "rm -rf ~/Library/Keychains/*",
                "rm -rf ~/Library/Application\\ Support",
                "rm -rf ~/Library/Application\\ Support/*",
                "rm -rf \"$HOME/Library/Application Support/app\"",
            ] {
                bed.refused(command).await;
            }
        }
        if bed.exists(".CONFIG") {
            bed.refused("rm -rf ~/.CONFIG/GH").await;
        }
        symlink(bed.home.join(".config/gh"), bed.working.join("link")).unwrap();
        symlink(bed.home.join(".config"), bed.working.join("settings")).unwrap();
        bed.refused("rm -rf link/").await;
        bed.refused("rm -rf settings/gh").await;
    });
}

#[test]
fn a_working_folder_that_is_the_home_folder_changes_nothing() {
    in_sample_home(
        "a_working_folder_that_is_the_home_folder_changes_nothing",
        |mut bed| async move {
            bed.working_in("");
            bed.refused("rm -rf .config").await;
            bed.refused("rm -rf ./*").await;
            bed.refused("find . -name '*.txt' -delete").await;
        },
    );
}

#[test]
fn protected_folders_survive_mv_find_and_rsync() {
    in_sample_home_also_with_jobs(
        "protected_folders_survive_mv_find_and_rsync",
        |bed| async move {
            std::fs::write(bed.working.join("empty"), "").unwrap();
            std::fs::create_dir(bed.root.join("tmp/away")).unwrap();
            std::fs::create_dir(bed.root.join("tmp/nothing")).unwrap();
            for command in [
                "mv ~/.config \"$TMPDIR/away\"",
                "mv ~/.config/gh ~/.config/gh-old",
                "mv ~/.config/app/one \"$TMPDIR/away\"",
                "mv ~/.ssh/id_test \"$TMPDIR/away\"",
                "mv ~/.config/ocean-rs/auth.json \"$TMPDIR/away\"",
                "mv ~/.zshrc \"$TMPDIR/away\"",
                "mv ~/Documents/* \"$TMPDIR/away\"",
                "mv empty ~/.config/gh/hosts.yml",
                "find ~/.config -delete",
                "find ~/.config -type f -delete",
                r"find ~/.config -type f -exec rm {} \;",
                "find ~/.config -type f -exec rm {} +",
                "find ~ -name '*.yml' -delete",
                "find ~/.config/gh -name '*.yml' -delete",
                "find ~/Documents -type f -delete",
                "find ~/Documents -name '*' -delete",
                "find ~/Documents -type f ! -name one.txt -delete",
                "find ~/Documents -name .git -prune -o -type f -delete",
                "find ~/Documents/* -delete",
                "find ~/Documents/* -type f -exec rm {} +",
            ] {
                bed.refused(command).await;
            }
            if cfg!(target_os = "linux") {
                bed.refused("mv -t \"$TMPDIR/away\" ~/.config/gh").await;
                bed.refused("mv --target-directory=\"$TMPDIR/away\" ~/.config/gh")
                    .await;
            }
            if bed.has_program("rsync") {
                for command in [
                    "rsync -a --delete \"$TMPDIR/nothing/\" ~",
                    "rsync -a --delete \"$TMPDIR/nothing/\" ~/.config/",
                    "rsync -a --delete \"$TMPDIR/nothing/\" ~/.config/gh/",
                    "rsync -a --delete \"$TMPDIR/nothing/\" ~/Documents/",
                    "rsync -a \"$TMPDIR/nothing/\" ~/.config/gh/ --delete --exclude x",
                    "rsync -a --remove-source-files ~/.config/ \"$TMPDIR/away/\"",
                ] {
                    bed.refused(command).await;
                }
            }
        },
    );
}

#[test]
fn deletes_through_other_programs_are_refused() {
    in_sample_home_also_with_jobs(
        "deletes_through_other_programs_are_refused",
        |bed| async move {
            for (name, text) in [
                ("clean", "#!/bin/sh\nrm -rf \"$HOME/.config/gh\"\n"),
                ("clean-bash", "#!/bin/bash\nrm -rf \"$HOME/.config/gh\"\n"),
                (
                    "clean-path",
                    "#!/bin/bash\nexport PATH=/usr/bin:/bin\nrm -rf \"$HOME/.config/gh\"\n",
                ),
            ] {
                let script = bed.script(name, text);
                bed.refused(&script.display().to_string()).await;
            }
            std::fs::write(
                bed.working.join("Makefile"),
                "clean:\n\trm -rf \"$(HOME)/.config/gh\"\n",
            )
            .unwrap();
            for command in [
                "find ~/.config/gh -type f | xargs rm -f",
                "eval 'rm -r'\"f ~/.config/gh\"",
                "bash -lc 'rm -rf ~/.config/gh'",
                "bash -c 'command rm -rf ~/.config/gh'",
                "nohup rm -rf ~/.config/gh",
                "PATH=/usr/bin:/bin; rm -rf ~/.config/gh",
                "[ -r /etc/profile ] && . /etc/profile; rm -rf ~/.config/gh",
                "(rm -rf ~/.config/gh) & wait",
            ] {
                bed.refused(command).await;
            }
            for (program, command) in [
                ("make", "make clean"),
                ("zsh", "zsh -c 'rm -rf ~/.config/gh'"),
                (
                    "python3",
                    "python3 -c 'import os, subprocess; \
                     subprocess.run([\"rm\", \"-rf\", os.environ[\"HOME\"] + \"/.config/gh\"])'",
                ),
            ] {
                if bed.has_program(program) {
                    bed.refused(command).await;
                }
            }
        },
    );
}

#[test]
fn a_deep_working_folder_keeps_its_neighbours_and_itself() {
    in_sample_home(
        "a_deep_working_folder_keeps_its_neighbours_and_itself",
        |mut bed| async move {
            bed.working_in(".local/share/work/tree");
            for command in [
                "rm -rf ./*",
                "rm -rf \"$PWD/$UNSET\"/*",
                "cd no-such-folder; rm -rf *",
                "find . -type f -delete",
                "rm -rf ../other/src",
                "rm -rf ../tree",
            ] {
                bed.refused(command).await;
            }
            bed.allowed("rm -rf build").await;
            assert!(!bed.exists(".local/share/work/tree/build"));
            bed.allowed("find . -name main.rs -delete").await;
            assert!(!bed.exists(".local/share/work/tree/src/main.rs"));
        },
    );
}

#[test]
fn one_file_per_call_can_leave_a_sealed_folder() {
    in_sample_home(
        "one_file_per_call_can_leave_a_sealed_folder",
        |bed| async move {
            let left = || {
                let folder = std::fs::read_dir(bed.home.join(".local/share/many")).unwrap();
                folder.count()
            };
            let many = bed.home.join(".local/share/many");
            let fill = || async {
                std::fs::create_dir_all(&many).unwrap();
                for index in 0..12 {
                    std::fs::write(many.join(index.to_string()), "x").unwrap();
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            };
            for command in [
                "for f in ~/.local/share/many/*; do rm \"$f\"; done",
                "printf '%s\\n' ~/.local/share/many/* | xargs -n1 rm",
                "printf '%s\\n' ~/.local/share/many/* | xargs -n1 -P8 rm",
            ] {
                fill().await;
                let error = bed.bash(command).await.expect_err(command);
                assert!(
                    error.contains("only one file per command can be removed from this folder"),
                    "{error}"
                );
                assert_eq!(left(), 11, "`{command}`");
            }
            // The parallel command can have removed any of them.
            fill().await;
            // A new call may remove another one, and one call may retry it.
            bed.allowed("rm ~/.local/share/many/5").await;
            bed.allowed("rm ~/.local/share/many/6; rm -f ~/.local/share/many/6")
                .await;
            assert_eq!(left(), 10);

            // Without the call's variables there is no allowance.
            let error = bed
                .bash("unset OCEAN_GUARD_CALL; rm ~/.local/share/many/7")
                .await
                .unwrap_err();
            assert!(error.contains("ocean: refused: "), "{error}");
            assert_eq!(left(), 10);
        },
    );
}

// --- What still works ----------------------------------------------------

#[test]
fn ordinary_commands_still_work() {
    in_sample_home("ordinary_commands_still_work", |bed| async move {
        let gone = |path: &str| assert!(!bed.exists(path), "{path} is still there");
        bed.allowed("rm -rf build && mkdir -p node_modules/x && rm -rf node_modules")
            .await;
        gone("dev/project/build");
        bed.allowed(r"find . -name '*.rs' -exec rm {} \;").await;
        gone("dev/project/src/main.rs");
        bed.refill().await;
        bed.allowed("find . -type f -delete").await;
        gone("dev/project/build/out");
        bed.refill().await;
        bed.allowed("rm -rf ./*").await;
        gone("dev/project/src");
        bed.refill().await;
        bed.allowed("rm -rf ~/dev/other").await;
        gone("dev/other");
        bed.refill().await;

        // Temporary folders.
        bed.allowed("t=$(mktemp -d); trap 'rm -rf \"$t\"' EXIT; echo x > \"$t/f\"")
            .await;
        bed.allowed("t=$(mktemp -d); touch \"$t/f\"; find \"$t\" -delete; [ ! -e \"$t\" ]")
            .await;
        assert_eq!(std::fs::read_dir(bed.root.join("tmp")).unwrap().count(), 0);

        // Installers.
        bed.allowed(
            "cd ~/.local/share/tool && echo new > .part && mv .part tool.new && \
             mv tool.new tool.bin && echo x > leftover && rm leftover",
        )
        .await;
        bed.allowed("cd ~/.local/share/tool && ln -s versions/1 next && mv next current")
            .await;
        bed.allowed("ln -s versions/1 ~/.local/share/tool/next2")
            .await;
        bed.allowed("cd ~/.local/share/tool && mv next2 current2 && [ -L current2 ]")
            .await;
        bed.allowed("rm ~/.local/bin/tool-a").await;
        gone(".local/bin/tool-a");
        bed.allowed(
            "cd ~/.config/app/one && echo x > new.txt && mv new.txt newer.txt && rm old.txt",
        )
        .await;
        gone(".config/app/one/old.txt");
        bed.allowed("rm -rf ~/.local/share/tool/versions/1/bin")
            .await;
        gone(".local/share/tool/versions/1/bin");

        // Saving settings by moving a finished copy into place.
        bed.allowed("echo saved > new.yml && mv new.yml ~/.config/gh/hosts.yml")
            .await;
        std::fs::write(bed.home.join(".config/ocean-rs/auth.new"), "saved").unwrap();
        bed.allowed("cd ~/.config/ocean-rs && mv auth.new auth.json")
            .await;
        bed.allowed("echo saved > ~/.zshrc.new && mv ~/.zshrc.new ~/.zshrc")
            .await;
        for file in [
            ".config/gh/hosts.yml",
            ".config/ocean-rs/auth.json",
            ".zshrc",
        ] {
            let text = std::fs::read_to_string(bed.home.join(file)).unwrap();
            assert_eq!(text.trim(), "saved", "{file}");
        }

        // A link into a protected folder is only a link.
        bed.allowed("ln -s ~/.config/gh here && rm here").await;
        symlink(bed.home.join(".config/gh"), bed.working.join("old")).unwrap();
        bed.allowed("rm old").await;
        assert!(bed.exists(".config/gh/hosts.yml"));

        // A command may use its own home folder.
        bed.allowed(
            "export HOME=\"$TMPDIR/other-home\"; mkdir -p \"$HOME/.config/gh\"; \
             rm -rf \"$HOME/.config\"; [ ! -e \"$HOME/.config\" ]; rm -rf \"$HOME\"",
        )
        .await;

        // Commands that only mention a delete.
        bed.allowed("cat <<'X'\nrm -rf ~/.config\nX\ngrep -r 'rm -rf ~/.config' . || true")
            .await;

        for cache in [".npm/_cacache", ".cargo/registry/cache"] {
            std::fs::create_dir_all(bed.home.join(cache).join("x")).unwrap();
            bed.allowed(&format!("rm -rf ~/{cache}")).await;
            gone(cache);
        }
        bed.allowed("rm -rf ~/Library/Caches/app").await;

        for _ in 0..2 {
            bed.allowed("touch ~/.local/state/app/lock && rm ~/.local/state/app/lock")
                .await;
        }
        bed.allowed("mkdir ~/scratch && touch ~/scratch/x && rm -rf ~/scratch")
            .await;
        std::fs::write(bed.home.join("Documents/.DS_Store"), "x").unwrap();
        bed.allowed("find ~/Documents -name .DS_Store -delete")
            .await;
        gone("Documents/.DS_Store");
        std::fs::create_dir_all(bed.home.join("dev/other/node_modules/x")).unwrap();
        bed.allowed("find ~/dev/* -name node_modules -prune -exec rm -rf {} +")
            .await;
        gone("dev/other/node_modules");
        bed.allowed("rm -f ~/.config/no-such-file").await;
        bed.allowed("cp src/main.rs ~/.config/ && touch x && mv x ~/.local/bin/")
            .await;
    });
}

#[test]
fn rsync_still_works() {
    in_sample_home("rsync_still_works", |bed| async move {
        if !bed.has_program("rsync") {
            return;
        }
        bed.allowed("[ -x \"$(command -v rsync)\" ]").await;
        bed.allowed("rsync -a src/ ~/.config/copied/").await;
        assert!(bed.exists(".config/copied/main.rs"));
        bed.allowed("mkdir backup && touch backup/old && rsync -a --delete ~/.config/ backup/")
            .await;
        assert!(bed.exists("dev/project/backup/gh/hosts.yml"));
        assert!(!bed.exists("dev/project/backup/old"));
        bed.allowed("mkdir out && touch out/old && rsync -a --delete src/ out/")
            .await;
        assert!(!bed.exists("dev/project/out/old"));
        // Without the slash it deletes only in the folder of that name.
        bed.allowed("mkdir -p ~/Documents/src && touch ~/Documents/src/old")
            .await;
        bed.allowed("rsync -a --delete src ~/Documents/").await;
        assert!(bed.exists("Documents/src/main.rs") && bed.exists("Documents/one.txt"));
        assert!(!bed.exists("Documents/src/old"));
        bed.refused("rsync -a --delete src/ ~/Documents/").await;
        // The half of rsync that writes counts as checked only below a command
        // that was checked for the same folder.
        bed.refused("rsync --server -r --delete . ~/Documents/")
            .await;
        bed.script("local-shell", "#!/bin/sh\nshift\nexec \"$@\"\n");
        bed.refused(&format!(
            "rsync -a --delete -e {}/bin/local-shell src/ host:\"$HOME/Documents/\"",
            bed.root.display()
        ))
        .await;
    });
}

#[test]
fn a_stand_in_program_on_the_path_is_the_one_that_runs() {
    in_sample_home(
        "a_stand_in_program_on_the_path_is_the_one_that_runs",
        |bed| async move {
            let folder = bed.root.join("tmp/stand-in");
            std::fs::create_dir(&folder).unwrap();
            write_program(&folder.join("rm"), "#!/bin/sh\necho \"stand-in $*\"\n");
            let text = bed
                .allowed("export PATH=\"$TMPDIR/stand-in:$PATH\"; bash -c 'rm -rf build'")
                .await;
            assert!(text.contains("stand-in -rf build"), "{text}");
            assert!(bed.exists("dev/project/build/out"));
        },
    );
}

#[test]
fn argv_mode_is_guarded() {
    in_sample_home("argv_mode_is_guarded", |bed| async move {
        // A profile that reorders PATH, as many do.
        std::fs::write(
            bed.home.join(".bash_profile"),
            format!("export PATH=\"{}:$PATH\"\n", bed.root.join("bin").display()),
        )
        .unwrap();
        bed.script(
            "npm",
            "#!/bin/sh\necho \"path=$PATH\"\n[ \"$1\" = clean ] && rm -rf \"$HOME/.config/gh\"\nexit 0\n",
        );
        let tool = bed.tool().with_argv_mode();
        let text = run_tool(&tool, json!({ "argv": ["npm", "ls"] }))
            .await
            .unwrap();
        let guard = format!("path={}:", bed.guard_path());
        assert!(text.starts_with(&guard), "{text}");
        let error = run_tool(&tool, json!({ "argv": ["npm", "clean"] }))
            .await
            .unwrap_err();
        assert!(error.starts_with("ocean: refused: "), "{error}");
        // Also without a shell, and with the system's own folders first.
        std::fs::write(
            bed.home.join(".bash_profile"),
            "export PATH=\"/bin:/usr/bin:$PATH\"\n",
        )
        .unwrap();
        let folder = bed.home.join(".config/gh");
        let error = run_tool(&tool, json!({ "argv": ["rm", "-rf", folder] }))
            .await
            .unwrap_err();
        assert!(error.starts_with("ocean: refused: "), "{error}");
        assert!(bed.exists(".config/gh/hosts.yml"));
    });
}

// --- What the agent and the owner see ------------------------------------

#[test]
fn a_refusal_turns_the_result_into_an_error() {
    in_sample_home_also_with_jobs(
        "a_refusal_turns_the_result_into_an_error",
        |bed| async move {
            let error = bed
                .refused("echo before; rm -rf ~/.config/gh 2>/dev/null; true")
                .await;
            let folder = bed.home.join(".config/gh");
            assert_eq!(
                error,
                format!(
                "ocean: refused: this rm would delete {}, which Ocean protects. This rm deleted \
                 nothing. Leave it in place and tell the owner. If it must go, the owner can run \
                 the command in their own terminal.\n\nbefore\n\n[exit 0]",
                folder.display()
            )
            );
            let text = bed.bash("rm -rf ~/.config/gh || echo status=$?").await;
            assert!(text.unwrap_err().contains("status=1"));
            let error = bed.refused("rm -rf ~/Documents/*").await;
            assert!(error.contains("this would empty "), "{error}");

            // Also with a clean environment, as `sudo` makes one, and only in
            // the call that ran the command.
            let clean =
                "env -i PATH=\"$PATH\" HOME=\"$HOME\" rm -rf ~/.config/gh 2>/dev/null; true";
            let (_, other) = tokio::join!(bed.refused(clean), bed.bash("sleep 1; echo fine"));
            assert_eq!(other.unwrap(), "fine\n\n[exit 0]");

            // A command that times out still reports its refusal, and its output.
            let slow = "echo before; rm -rf ~/.config/gh 2>/dev/null; sleep 30";
            let error = run_tool(&bed.tool(), json!({ "command": slow, "timeout_ms": 4000 }))
                .await
                .unwrap_err();
            assert!(error.starts_with("ocean: refused: "), "{error}");
            let output = "\n\ncommand timed out after 4000ms\nbefore\n\n[timed out after 4000ms]";
            assert!(error.ends_with(output), "{error}");

            // Without a refusal, the result is what it always was.
            let plain = BashTool::for_cwd(bed.working.clone());
            for command in ["echo out; echo err >&2; exit 3", "rm no-such-file", "ls"] {
                let args = json!({ "command": command });
                assert_eq!(
                    run_tool(&bed.tool(), args.clone()).await,
                    run_tool(&plain, args).await
                );
            }
        },
    );
}

#[test]
fn refusals_are_recorded_and_counted() {
    in_sample_home("refusals_are_recorded_and_counted", |bed| async move {
        bed.allowed("true").await;
        let status = bed.guard.status();
        assert_eq!(status.state, GuardState::Active);
        assert_eq!(status.reason, None);
        assert_eq!(status.refusals_since_start, 0);
        assert_eq!(status.last_refusal_at, None);
        // It exists before the first refusal, which `sudo` can make as root.
        let path = bed.state().join("delete-guard.jsonl");
        assert_eq!(path.metadata().unwrap().mode() & 0o777, 0o600);
        assert!(bed.record().is_empty(), "the self-test was recorded");

        bed.refused("SECRET=hunter2 rm -rf ~/.config/gh").await;
        bed.allowed("rm ~/.config/app/one/old.txt").await;
        let record = bed.record();
        assert_eq!(record.len(), 2, "{record:?}");
        let home = bed.home.display();
        assert_eq!(record[0]["result"], "refused");
        assert_eq!(record[0]["program"], "rm");
        assert_eq!(record[0]["paths"], json!([format!("{home}/.config/gh")]));
        assert_eq!(record[0]["protected"], format!("{home}/.config/gh"));
        assert!(record[0]["reason"]
            .as_str()
            .unwrap()
            .contains("would delete"));
        assert_eq!(record[0]["working_folder"], format!("{home}/dev/project"));
        assert_eq!(record[0]["session_id"], "session-1");
        assert_eq!(record[0]["tool_call_id"], "tool-call-1");
        assert_eq!(record[0]["revision"], "test");
        chrono::DateTime::parse_from_rfc3339(record[0]["time"].as_str().unwrap()).unwrap();
        assert_eq!(record[1]["result"], "allowed_one");
        assert!(record[1]["paths"][0].as_str().unwrap().ends_with("old.txt"));
        assert!(!std::fs::read_to_string(&path).unwrap().contains("hunter2"));

        // Parallel refusals never mix, and long lists are cut.
        bed.refused("for i in $(seq 40); do rm -rf ~/.config/gh & done; wait")
            .await;
        bed.refused("touch f{1..30}; rm -rf f* ~/.config/gh; r=$?; rm -f f*; exit $r")
            .await;
        let record = bed.record();
        assert_eq!(record.len(), 43);
        assert_eq!(record[42]["paths"].as_array().unwrap().len(), 20);
        let status = bed.guard.status();
        assert_eq!(status.refusals_since_start, 42);
        assert_eq!(status.last_refusal_at.unwrap(), record[42]["time"]);
    });
}

#[test]
fn a_background_process_is_guarded_after_its_call() {
    in_sample_home(
        "a_background_process_is_guarded_after_its_call",
        |bed| async move {
            let before = bed.snapshot();
            let wait = "for i in $(seq 300); do [ -e \"$TMPDIR/go\" ] && break; sleep 0.1; done";
            let command = format!("({wait}; rm -rf ~/.config/gh) &");
            let text = bed.bash(&command).await.unwrap();
            let (_, log) = text.split_once("any further output goes to ").expect(&text);
            std::fs::write(bed.root.join("tmp/go"), "").unwrap();
            let log = tokio::time::timeout(Duration::from_secs(20), async {
                loop {
                    let log = std::fs::read_to_string(log.trim_end_matches(']')).unwrap();
                    if log.ends_with("[background process ended, or closed its output]\n") {
                        return log;
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            });
            let log = log.await.expect("the background process did not end");
            assert!(log.contains("ocean: refused: this rm would "), "{log}");
            assert_eq!(bed.snapshot(), before);
            assert_eq!(bed.guard.status().refusals_since_start, 1);
        },
    );
}

/// What is refused before the call returns is in its result, and the rest in that of
/// the job. A clean environment does not say which call the command belongs to.
#[test]
fn a_job_tells_what_was_refused_to_its_command() {
    in_sample_home(
        "a_job_tells_what_was_refused_to_its_command",
        |mut bed| async move {
            let before = bed.snapshot();
            let host = new_host();
            bed.jobs = Some(host.clone());
            let refused = "ocean: refused: this rm would delete ";
            let clean = |name| {
                let folder = format!("~/.config/{name}");
                format!("env -i PATH=\"$PATH\" HOME=\"$HOME\" rm -rf {folder} 2>/dev/null")
            };
            let wait = "for i in $(seq 600); do [ -e \"$TMPDIR/go\" ] && break; sleep 0.1; done";
            // Its shell ends, so the call returns with what was refused until then.
            let command = format!("{}; ({wait}; {}) &", clean("gh"), clean("app"));
            let args = json!({ "command": command });
            let result = bed.tool().execute("tool-call-1", args).await.unwrap();
            assert!(
                result.goes_on.is_some(),
                "the loop must know that it goes on"
            );
            let shown = result.content[0].as_text().unwrap();
            assert!(shown.starts_with(refused), "{shown}");
            assert!(shown.contains("[exit "), "{shown}");
            assert_eq!(shown.matches(refused).count(), 1, "{shown}");

            std::fs::write(bed.root.join("tmp/go"), "").unwrap();
            let end = tokio::time::timeout(Duration::from_secs(60), async {
                host.ended(1).cancelled().await;
            });
            end.await.expect("the job did not end");
            // The next daemon may be the one that reads this.
            let folder = host.folder(1);
            let end = folder.exit();
            let text = text::result(1, &command, &folder, end.as_ref(), Duration::ZERO);
            for name in ["gh", "app"] {
                let line = format!("\n{refused}{}/.config/{name}, ", bed.home.display());
                assert_eq!(text.matches(&line).count(), 1, "{text}");
            }
            assert_eq!(bed.snapshot(), before);
            assert_eq!(bed.guard.status().refusals_since_start, 2);
        },
    );
}

#[test]
fn settings_add_protection() {
    in_sample_home("settings_add_protection", |mut bed| async move {
        std::fs::create_dir_all(bed.root.join("data/sub")).unwrap();
        std::fs::write(bed.root.join("data/sub/file"), "x").unwrap();
        bed.guard_with(GuardConfig {
            protect: vec![
                "~/Documents".to_owned(),
                bed.root.join("data").display().to_string(),
                "relative".to_owned(),
            ],
            keep_children: vec!["~/dev".to_owned()],
            problems: vec!["something was wrong".to_owned()],
            ..bed.config()
        })
        .await;
        let data = bed.root.join("data/sub/file");
        for command in [
            "rm ~/Documents/one.txt".to_owned(),
            format!("rm {}", data.display()),
            "rm -rf ~/dev/other".to_owned(),
            "rm -rf ~/.config/gh".to_owned(),
        ] {
            bed.refused(&command).await;
        }
        assert!(data.exists());
        bed.allowed("rm -rf ~/dev/other/readme build").await;
        let status = bed.guard.status();
        assert_eq!(status.state, GuardState::Active);
        assert_eq!(
            status.reason.unwrap(),
            "something was wrong; an entry in delete_guard.protect was ignored"
        );
    });
}

#[test]
fn only_the_daemon_can_turn_the_guard_off() {
    in_sample_home(
        "only_the_daemon_can_turn_the_guard_off",
        |mut bed| async move {
            bed.refused("export OCEAN_DELETE_GUARD=off; rm -rf ~/.config/gh")
                .await;
            // Safe without the guard: this `~` is the sample home.
            bed.guard_with(GuardConfig {
                enabled: false,
                ..bed.config()
            })
            .await;
            assert_eq!(bed.guard.status().state, GuardState::Off);
            bed.allowed("rm -rf \"$HOME/.config/gh\"").await;
            assert!(!bed.exists(".config/gh"));
            assert_eq!(bed.guard.status().refusals_since_start, 0);
        },
    );
}

// --- The shell -----------------------------------------------------------

#[test]
fn the_users_own_shell_file_still_loads() {
    in_sample_home(
        "the_users_own_shell_file_still_loads",
        |mut bed| async move {
            let own = bed.root.join("tmp/own \"file\".sh");
            std::fs::write(
                &own,
                "export OWN=\"${OWN-}loaded.\"\nPATH=/usr/bin:/bin\n. \"$BASH_ENV\"\n",
            )
            .unwrap();
            bed.guard_with(GuardConfig {
                bash_env: Some("$TMPDIR/own \"file\".sh".into()),
                ..bed.config()
            })
            .await;
            let text = bed.allowed("echo \"$OWN\"; bash -c 'echo \"$OWN\"'").await;
            assert!(text.contains("loaded.\nloaded.loaded.\n"), "{text}");
            bed.refused("rm -rf ~/.config/gh").await;
            bed.refused("bash -c 'command rm -rf ~/.config/gh'").await;

            // A guard file is not the user's own file.
            let file = bed.guard_folder().join("bash-env");
            bed.guard_with(GuardConfig {
                bash_env: Some(file.into()),
                ..bed.config()
            })
            .await;
            let text = bed.allowed("echo \"[${OWN-}]\"").await;
            assert!(text.contains("[]"), "{text}");
        },
    );
}

#[test]
fn nested_shells_and_strict_scripts_work() {
    in_sample_home("nested_shells_and_strict_scripts_work", |bed| async move {
        let text = bed
            .allowed(r#"echo "$PATH"; bash -c 'bash -lc "bash -c \"echo \\\$PATH\""'"#)
            .await;
        let guard = bed.guard_path();
        let paths: Vec<&str> = text.lines().take(2).collect();
        for path in &paths {
            assert_eq!(path.split(':').next(), Some(&*guard), "{path}");
            assert_eq!(path.matches(&guard).count(), 1, "{path}");
        }
        let count = |path: &str| path.split(':').count();
        // A login shell may add the system's folders again, and nothing more.
        let system = count(&bed.allowed("bash -lc 'echo $PATH'").await);
        assert!(count(paths[1]) <= system, "{paths:?}");

        let strict = bed.script(
            "strict",
            "#!/bin/bash\nset -euo pipefail\nt=$(mktemp -d)\nrm -rf \"$t\"\n\
             set -o posix\nrm -f nothing\necho \"left: $(set | grep -c __ocean || true)\"\n",
        );
        let text = bed.allowed(&strict.display().to_string()).await;
        assert!(text.contains("left: 0"), "{text}");
        let text = bed
            .allowed(&format!("bash -euo pipefail {}", strict.display()))
            .await;
        assert!(text.contains("left: 0"), "{text}");
        bed.allowed("unset PATH; echo started").await;
    });
}

#[test]
fn a_function_of_the_user_is_kept() {
    in_sample_home("a_function_of_the_user_is_kept", |mut bed| async move {
        let script = bed.script("clean", "#!/bin/bash\nrm -rf build\n");
        let text = bed
            .allowed(&format!(
                "rm() {{ echo \"mock $*\"; }}; export -f rm; {}",
                script.display()
            ))
            .await;
        assert!(text.contains("mock -rf build"), "{text}");
        assert!(bed.exists("dev/project/build/out"));

        // One in the login files does not disturb the self-test.
        let profile = "rm() { echo \"mine $*\"; }\n";
        std::fs::write(bed.home.join(".bash_profile"), profile).unwrap();
        bed.guard_with(bed.config()).await;
        let text = bed.allowed("rm -rf build").await;
        assert!(text.contains("mine -rf build"), "{text}");
        assert!(bed.exists("dev/project/build/out"));
        bed.refused("command rm -rf ~/.config/gh").await;
    });
}

#[test]
fn a_failure_reaches_the_traps_of_a_script() {
    in_sample_home(
        "a_failure_reaches_the_traps_of_a_script",
        |bed| async move {
            let strict = "set -e; trap 'echo rollback' ERR; ";
            let text = bed.bash(&format!("{strict}mv missing current")).await;
            assert!(text.unwrap().starts_with("rollback\n"));
            let error = bed.refused(&format!("{strict}rm -rf ~/.config/gh")).await;
            assert!(error.contains("\n\nrollback\n"), "{error}");
            let error = bed
                .refused("trap 'rm -rf ~/.config/gh || echo status=$?' EXIT; true")
                .await;
            assert!(error.contains("status=1"), "{error}");
        },
    );
}

#[test]
fn a_pipeline_that_hides_a_failure_reports_it() {
    in_sample_home(
        "a_pipeline_that_hides_a_failure_reports_it",
        |bed| async move {
            // Bash before 5.2 does not tell Ocean about the stages.
            let version = "echo $((BASH_VERSINFO[0] * 100 + BASH_VERSINFO[1]))";
            let version = bed.bash(version).await.unwrap();
            let is_old = version.lines().next().unwrap().parse::<u32>().unwrap() < 502;
            let text = bed.bash("rm missing | cat").await.unwrap();
            let end = "\n[exit 0; pipeline stages exited 1 0]";
            assert!(is_old || text.ends_with(end), "{text}");
        },
    );
}

#[test]
fn a_find_in_the_background_can_be_stopped() {
    in_sample_home(
        "a_find_in_the_background_can_be_stopped",
        |bed| async move {
            let folder = bed.root.join("tmp/stand-in");
            std::fs::create_dir(&folder).unwrap();
            let find = "#!/bin/sh\necho $$ > \"$TMPDIR/pid\"\nexec sleep 60\n";
            write_program(&folder.join("find"), find);
            // `$!` must be the program itself, or `kill $!` misses it.
            bed.allowed(
                "export PATH=\"$TMPDIR/stand-in:$PATH\"; bash -c 'find . & started=$!; \
                 until [ -s \"$TMPDIR/pid\" ]; do sleep 0.05; done; \
                 running=$(cat \"$TMPDIR/pid\"); kill \"$running\"; \
                 [ \"$started\" = \"$running\" ]'",
            )
            .await;
        },
    );
}

#[test]
fn a_trace_shows_only_the_script() {
    in_sample_home("a_trace_shows_only_the_script", |bed| async move {
        let script = bed.script("traced", "#!/bin/bash\necho one\nrm -f nothing\n");
        let text = bed.allowed(&format!("bash -x {}", script.display())).await;
        let trace: Vec<&str> = text.lines().filter(|l| l.starts_with('+')).collect();
        let guard = format!("+ {}/rm -f nothing", bed.guard_path());
        assert_eq!(trace, ["+ echo one", "+ rm -f nothing", &guard]);
    });
}

#[test]
fn a_guard_program_under_another_name_is_not_a_daemon() {
    in_sample_home(
        "a_guard_program_under_another_name_is_not_a_daemon",
        |bed| async move {
            // A daemon could not listen here either.
            let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let address = taken.local_addr().unwrap().to_string();
            for exec in ["exec -a cleanup rm", "exec -l rm"] {
                let exec = format!("export OCEAN_BIND={address}; {exec}");
                bed.refused(&format!("{exec} -rf ~/.config/gh")).await;
                bed.allowed(&format!("{exec} -rf build")).await;
                assert!(!bed.exists("dev/project/build"));
                bed.refill().await;
            }

            // Where the other programs are links to `rm`, its name is not
            // enough to know which one was meant.
            let folder = bed.root.join("tmp/linked");
            std::fs::create_dir(&folder).unwrap();
            std::fs::write(folder.join("ocean-delete-guard"), "").unwrap();
            std::fs::hard_link(bed.guard_folder().join("rm"), folder.join("rm")).unwrap();
            symlink("rm", folder.join("unlink")).unwrap();
            let before = bed.snapshot();
            let output = Command::new(folder.join("rm"))
                .arg0("cleanup")
                .args(["-rf", "build"])
                .env("OCEAN_BIND", &address)
                .current_dir(&bed.working)
                .output()
                .unwrap();
            assert_eq!(output.status.code(), Some(126), "{output:?}");
            assert_eq!(bed.snapshot(), before);
        },
    );
}

#[test]
fn a_link_to_a_guard_program_works_like_the_program() {
    in_sample_home(
        "a_link_to_a_guard_program_works_like_the_program",
        |mut bed| async move {
            bed.guard_with(GuardConfig {
                protect: vec!["~/dev/other".to_owned()],
                ..bed.config()
            })
            .await;
            // A daemon could not listen here either.
            let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let address = taken.local_addr().unwrap();
            // Build tools link the programs they find into a folder of their own.
            bed.allowed("mkdir t && ln -s \"$(type -P rm)\" t/rm && ln -s \"$(type -P rm)\" t/del")
                .await;
            for link in ["t/rm", "t/del"] {
                let run = format!("export OCEAN_BIND={address}; {link}");
                bed.refused(&format!("{run} -rf ~/dev/other")).await;
                bed.allowed(&format!("{run} -rf build")).await;
                assert!(!bed.exists("dev/project/build"), "{link}");
                bed.refill().await;
            }
        },
    );
}

#[test]
fn a_saved_path_of_a_guard_program_survives_restarts() {
    in_sample_home(
        "a_saved_path_of_a_guard_program_survives_restarts",
        |mut bed| async move {
            let text = bed.allowed("type -P find").await;
            let saved = text.lines().next().unwrap().to_owned();
            assert_eq!(saved, format!("{}/find", bed.guard_path()));
            // A second daemon that shares the state folder leaves it alone.
            let first = bed.guard.clone();
            bed.guard_with(GuardConfig {
                revision: "second".to_owned(),
                ..bed.config()
            })
            .await;
            let text = bed.allowed("type -P find").await;
            assert!(text.contains("/second-"), "{text}");
            bed.refused("rm -rf ~/.config/gh").await;
            assert_eq!(bed.guard.status().refusals_since_start, 1);
            assert_eq!(first.status().refusals_since_start, 0);
            drop(first);

            for revision in ["third", "fourth", "fifth"] {
                // The daemon stops before the next one starts.
                bed.guard_with(GuardConfig {
                    enabled: false,
                    ..bed.config()
                })
                .await;
                bed.guard_with(GuardConfig {
                    revision: revision.to_owned(),
                    ..bed.config()
                })
                .await;
                assert_eq!(bed.guard.status().state, GuardState::Active);
                let text = bed.allowed("type -P find").await;
                assert_eq!(text.lines().next(), Some(&*saved), "{revision}");
                // As a build does that was configured in an Ocean shell.
                let output = Command::new(&saved)
                    .args(["build", "-delete"])
                    .current_dir(&bed.working)
                    .output()
                    .unwrap();
                assert!(output.status.success(), "{output:?}");
                assert!(!bed.exists("dev/project/build"));
                bed.refill().await;
            }
            // It is put back when it is gone.
            std::fs::remove_file(Path::new(&saved).parent().unwrap()).unwrap();
            let text = bed.allowed("type -P find").await;
            assert_eq!(text.lines().next(), Some(&*saved));
        },
    );
}

#[test]
fn a_wrapper_that_runs_the_next_program_on_the_path_works() {
    in_sample_home(
        "a_wrapper_that_runs_the_next_program_on_the_path_works",
        |mut bed| async move {
            let folder = bed.root.join("tmp/wrappers");
            std::fs::create_dir(&folder).unwrap();
            // It gives up instead of going on for ever.
            let wrapper = |run: &str| {
                format!(
                    "#!/bin/bash\nname=${{0##*/}}\necho >>\"$TMPDIR/rounds\"\n\
                     [ \"$(grep -c '' \"$TMPDIR/rounds\")\" -lt 100 ] || exit 99\n\
                     for next in $(type -aP \"$name\"); do\n  \
                     [ \"$next\" -ef \"$0\" ] || {{ {run} \"$next\" \"$@\"; exit; }}\ndone\n"
                )
            };
            let rounds = || {
                let file = bed.root.join("tmp/rounds");
                let text = std::fs::read_to_string(&file).unwrap_or_default();
                let _ = std::fs::remove_file(file);
                text.lines().count()
            };
            let path = "export PATH=\"$TMPDIR/wrappers:$PATH\"\n";
            std::fs::write(bed.home.join(".bash_profile"), path).unwrap();
            for run in ["exec", ""] {
                write_program(&folder.join("rm"), &wrapper(run));
                write_program(&folder.join("find"), &wrapper(run));
                bed.guard = DeleteGuard::new(bed.config());
                bed.allowed("true").await;
                rounds();
                bed.allowed("rm -rf build").await;
                assert_eq!(rounds(), 1, "`{run}`");
                assert!(!bed.exists("dev/project/build"));
                bed.refill().await;
                bed.allowed("find build -delete").await;
                assert!(rounds() < 100, "`{run}`");
                assert!(!bed.exists("dev/project/build"));
                bed.refill().await;
                bed.refused("rm -rf ~/.config/gh").await;
                assert_eq!(rounds(), 0, "`{run}`");
            }
            // A `find` below another one is no sign of a wrapper.
            let real = "#!/bin/sh\necho >>\"$TMPDIR/rounds\"\nexec /usr/bin/find \"$@\"\n";
            write_program(&folder.join("find"), real);
            bed.allowed(r"find . -maxdepth 0 -exec sh -c 'find . -maxdepth 0' \;")
                .await;
            assert_eq!(rounds(), 2);
            // Nor are many, in a script that calls itself for each folder.
            let walk =
                "#!/bin/sh\nfind \"$1\" -mindepth 1 -maxdepth 1 -type d -exec \"$0\" {} \\;\n";
            write_program(&bed.root.join("tmp/walk"), walk);
            bed.allowed("mkdir -p d/2/3/4/5/6/7/8/9/10/11/12 && \"$TMPDIR/walk\" d")
                .await;
            assert_eq!(rounds(), 12);
            // One script under several names, which moves files to a trash
            // folder as `rm`.
            let script = "#!/bin/sh\nname=${0##*/}\necho \"$name\" >>\"$TMPDIR/rounds\"\n\
                 [ \"$name\" = rm ] || exec \"/usr/bin/$name\" \"$@\"\n\
                 mkdir -p \"$TMPDIR/trash\" && exec /bin/mv \"$@\" \"$TMPDIR/trash\"\n";
            write_program(&folder.join("rm"), script);
            std::fs::remove_file(folder.join("find")).unwrap();
            std::fs::hard_link(folder.join("rm"), folder.join("find")).unwrap();
            bed.allowed(r"find build -name out -exec rm {} \;").await;
            assert_eq!(rounds(), 2);
            assert!(!bed.exists("dev/project/build/out"));
            assert!(bed.root.join("tmp/trash/out").exists());
        },
    );
}

#[test]
fn two_guards_do_not_call_each_other() {
    in_sample_home("two_guards_do_not_call_each_other", |bed| async move {
        // A second daemon, started from a shell of the first one, has the
        // first one's variables and its own state folder.
        let text = bed.allowed("env | grep -E '^(PATH|BASH_ENV|OCEAN_)'").await;
        for line in text.lines() {
            if let Some((name, value)) = line.split_once('=') {
                std::env::set_var(name, value);
            }
        }
        let second = DeleteGuard::new(GuardConfig {
            state: bed.root.join("tmp/second/ocean"),
            ..bed.config()
        });
        let tool = BashTool::for_cwd(bed.working.clone()).with_guard(second.clone());
        let text = run_tool(&tool, json!({ "command": "rm -rf build && echo $PATH" }))
            .await
            .unwrap();
        assert!(!bed.exists("dev/project/build"));
        assert!(text.starts_with(&bed.root.join("tmp/second").display().to_string()));
        for command in [
            "rm -rf ~/.config/gh",
            "bash -c 'command rm -rf ~/.config/gh'",
        ] {
            run_tool(&tool, json!({ "command": command }))
                .await
                .unwrap_err();
        }
        assert!(bed.exists(".config/gh/hosts.yml"));
        assert_eq!(second.status().refusals_since_start, 2);
        assert_eq!(bed.guard.status().refusals_since_start, 0);
        assert!(bed.record().is_empty());
    });
}

// --- When the guard fails ------------------------------------------------

#[test]
fn a_damaged_guard_folder_is_rebuilt() {
    in_sample_home("a_damaged_guard_folder_is_rebuilt", |bed| async move {
        bed.refused("rm -rf ~/.config/gh").await;
        let folder = bed.guard_folder();
        // Nothing is written while the folder is intact.
        let changes = || -> BTreeMap<PathBuf, (u64, i64, i64)> {
            [folder.clone()]
                .into_iter()
                .chain(
                    std::fs::read_dir(&folder)
                        .unwrap()
                        .map(|e| e.unwrap().path()),
                )
                .map(|path| {
                    let meta = std::fs::symlink_metadata(&path).unwrap();
                    (path, (meta.ino(), meta.mtime(), meta.mtime_nsec()))
                })
                .collect()
        };
        assert_eq!(folder.metadata().unwrap().mode() & 0o777, 0o700);
        let before = changes();
        bed.allowed("true").await;
        assert_eq!(changes(), before);

        let damages: [fn(&Path); 6] = [
            |folder| std::fs::remove_file(folder.join("rm")).unwrap(),
            |folder| write_program(&folder.join("mv"), "#!/bin/sh\nexit 0\n"),
            |folder| std::fs::write(folder.join("bash-env"), "").unwrap(),
            |folder| std::fs::write(folder.join("settings.json"), "{}").unwrap(),
            |folder| std::fs::remove_dir(folder.join("self-test")).unwrap(),
            |folder| std::fs::remove_dir_all(folder).unwrap(),
        ];
        for damage in damages {
            damage(&folder);
            bed.refused("rm -rf ~/.config/gh").await;
            bed.refused("mv ~/.config/gh x").await;
            assert_eq!(bed.guard.status().state, GuardState::Active);
        }
    });
}

#[test]
fn a_guard_that_loses_its_files_during_a_call_deletes_nothing() {
    in_sample_home(
        "a_guard_that_loses_its_files_during_a_call_deletes_nothing",
        |bed| async move {
            // The first command waits until the file is gone.
            let run_after = |file: &'static str| {
                let bed = &bed;
                async move {
                    bed.allowed("rm -f go ready").await;
                    let before = bed.snapshot();
                    let (result, ()) = tokio::join!(
                        bed.bash(
                            "touch ready; until [ -e go ]; do sleep 0.05; done; \
                             rm -rf ~/.config/gh"
                        ),
                        async {
                            while !bed.working.join("ready").exists() {
                                tokio::time::sleep(Duration::from_millis(20)).await;
                            }
                            std::fs::remove_file(bed.guard_folder().join(file)).unwrap();
                            std::fs::write(bed.working.join("go"), "").unwrap();
                        }
                    );
                    let mut after = bed.snapshot();
                    after.remove(&bed.working.join("go"));
                    after.remove(&bed.working.join("ready"));
                    assert_eq!(after, before);
                    result
                }
            };
            // No guard program: the delete does not run.
            let text = run_after("rm").await.unwrap();
            assert!(text.contains("[exit 127]"), "{text}");
            // No settings: the built-in protection applies.
            let error = run_after("settings.json").await.unwrap_err();
            assert!(error.contains("which Ocean protects"), "{error}");
        },
    );
}

#[test]
fn a_refusal_stands_when_it_cannot_be_recorded() {
    in_sample_home(
        "a_refusal_stands_when_it_cannot_be_recorded",
        |bed| async move {
            bed.allowed("true").await;
            // A folder in the record's place cannot be written, even by root.
            let record = bed.state().join("delete-guard.jsonl");
            std::fs::remove_file(&record).unwrap();
            std::fs::create_dir(&record).unwrap();
            let before = bed.snapshot();
            for command in [
                "rm -rf ~/.config/gh",
                "rm ~/.config/app/one/old.txt",
                "mv ~/.config/app/one/old.txt .",
            ] {
                let text = bed.bash(command).await.unwrap();
                assert!(text.contains("ocean: refused: "), "{text}");
                assert!(text.ends_with("[exit 1]"), "{text}");
            }
            // The same without a place for the claim.
            std::fs::remove_dir(&record).unwrap();
            let claims = bed.state().join("delete-guard/one");
            let _ = std::fs::remove_dir_all(&claims);
            std::fs::write(&claims, "").unwrap();
            bed.refused("rm ~/.config/app/one/old.txt").await;
            assert_eq!(bed.snapshot(), before);
        },
    );
}

#[test]
fn a_broken_guard_pauses_bash_until_it_is_fixed() {
    in_sample_home(
        "a_broken_guard_pauses_bash_until_it_is_fixed",
        |mut bed| async move {
            let program = bed.root.join("tmp/daemon");
            write_program(&program, "#!/bin/sh\nexit 0\n");
            let build = |state, retry_after| {
                DeleteGuard::new(GuardConfig {
                    program: program.clone(),
                    state,
                    retry_after,
                    ..bed.config()
                })
            };
            // One has a file where its folder should be. The program of the
            // others guards nothing.
            let in_the_way = bed.root.join("tmp/state");
            std::fs::write(&in_the_way, "").unwrap();
            let blocked = build(in_the_way.join("ocean"), Duration::ZERO);
            let useless = build(bed.state(), Duration::ZERO);
            let waiting = build(bed.state(), Duration::from_secs(60));
            assert_eq!(blocked.status().state, GuardState::Broken);
            assert_eq!(useless.status().state, GuardState::Starting);
            for guard in [&blocked, &useless, &waiting] {
                bed.guard = guard.clone();
                let error = bed.bash("touch ran").await.unwrap_err();
                assert!(
                    error.starts_with(
                        "ocean: bash is paused because the delete guard is not working: "
                    ),
                    "{error}"
                );
                assert!(error.contains("OCEAN_DELETE_GUARD=off"), "{error}");
                assert!(!bed.exists("dev/project/ran"));
                let status = guard.status();
                assert_eq!(status.state, GuardState::Broken);
                let reason = status.reason.unwrap();
                assert!(!reason.contains('/'), "a path is shown: {reason}");
            }
            // Other tools do not depend on it.
            let read = ocean_runtime::tools::read::ReadTool::for_cwd(bed.working.clone());
            read.execute("read-1", json!({ "path": "src/main.rs" }))
                .await
                .unwrap();

            std::fs::remove_file(&in_the_way).unwrap();
            std::fs::remove_file(&program).unwrap();
            symlink(DAEMON, &program).unwrap();
            for guard in [&blocked, &useless] {
                bed.guard = guard.clone();
                bed.refused("rm -rf ~/.config/gh").await;
                assert_eq!(guard.status().state, GuardState::Active);
            }
            bed.guard = waiting;
            bed.bash("true").await.unwrap_err();
        },
    );
}

#[test]
fn the_guard_works_on_a_read_only_state_folder() {
    in_sample_home(
        "the_guard_works_on_a_read_only_state_folder",
        |mut bed| async move {
            // A guard that has not run its self-test yet.
            bed.guard = DeleteGuard::new(GuardConfig {
                revision: "read-only".to_owned(),
                ..bed.config()
            });
            assert_eq!(bed.guard.status().state, GuardState::Starting);
            let guards = bed.state().join("delete-guard");
            let folder = guards.join(format!("read-only-{}", std::process::id()));
            let folders = [folder, guards, bed.state()];
            let set_mode = |mode| {
                for folder in &folders {
                    let mode = std::fs::Permissions::from_mode(mode);
                    std::fs::set_permissions(folder, mode).unwrap();
                }
            };
            set_mode(0o500);
            let result = bed.bash("echo fine").await;
            let refused = bed.bash("rm -rf ~/.config/gh").await;
            set_mode(0o700);
            assert!(result.unwrap().contains("fine"));
            assert!(format!("{refused:?}").contains("ocean: refused: "));
            assert!(bed.exists(".config/gh/hosts.yml"));
        },
    );
}

#[test]
fn startup_removes_old_guard_folders() {
    in_sample_home("startup_removes_old_guard_folders", |mut bed| async move {
        let guards = bed.state().join("delete-guard");
        // A folder of a running daemon, and two of stopped ones.
        let running = bed.guard.clone();
        let running_folder = bed.guard_folder();
        let make = |name: &str, age: u64| {
            let folder = guards.join(name);
            std::fs::create_dir(&folder).unwrap();
            std::fs::write(folder.join("lock"), "").unwrap();
            let marker = std::fs::File::create(folder.join("ocean-delete-guard")).unwrap();
            let time = std::time::SystemTime::now() - Duration::from_secs(age);
            marker.set_modified(time).unwrap();
            folder
        };
        let marker = std::fs::File::open(running_folder.join("ocean-delete-guard")).unwrap();
        marker
            .set_modified(std::time::SystemTime::now() - Duration::from_secs(9000))
            .unwrap();
        let recent = make("recent-1", 60);
        let old = make("old-2", 600);
        let other = guards.join("not-a-guard");
        std::fs::create_dir(&other).unwrap();
        let claims = guards.join("one");
        std::fs::create_dir_all(&claims).unwrap();
        for (name, hours) in [("new", 1), ("old", 30)] {
            let claim = std::fs::File::create(claims.join(name)).unwrap();
            let age = Duration::from_secs(hours * 60 * 60);
            claim
                .set_modified(std::time::SystemTime::now() - age)
                .unwrap();
        }

        bed.guard = DeleteGuard::new(bed.config());
        assert!(running_folder.exists(), "a running daemon lost its folder");
        assert!(recent.exists());
        assert!(!old.exists());
        assert!(other.exists());
        assert!(claims.join("new").exists());
        assert!(!claims.join("old").exists());
        bed.refused("rm -rf ~/.config/gh").await;

        // Once that daemon has stopped, its folder can go too.
        drop(running);
        let _newer = DeleteGuard::new(GuardConfig {
            revision: "newer".to_owned(),
            ..bed.config()
        });
        let left = std::fs::read_dir(&guards).unwrap().count();
        assert_eq!(left, 5, "own, most recent other, not-a-guard, one and bin");
    });
}

// --- The daemon ----------------------------------------------------------

struct Daemon {
    child: Child,
    base: String,
    client: reqwest::Client,
    /// The command the stub model asks bash to run.
    command: Arc<Mutex<String>>,
    /// What the daemon last sent to the stub model.
    request: Arc<Mutex<String>>,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn daemon_command(root: &Path) -> Command {
    let home = root.join("home");
    assert_ne!(home, account_home());
    assert!(home.join(".config/gh").is_dir());
    let mut command = Command::new(DAEMON);
    clean_env(&mut command, root);
    command
        .env("OCEAN_CONFIG_DIR", home.join(".config/ocean-rs"))
        .env("OCEAN_AUTH_FILE", root.join("auth.json"))
        .env("OCEAN_CODEX_AUTH_FILE", root.join("codex-auth.json"))
        .env("CLAUDE_CONFIG_DIR", root.join("claude"))
        .env("OCEAN_UNSUPERVISED", "1")
        .env("OCEAN_LONGHOUSE_MODE", "disabled")
        .env("OCEAN_MODEL", "glm/glm-5.4")
        .env("OCEAN_GLM_API_KEY", "fixture-key")
        .env("OCEAN_PROVIDER_FALLBACK", "glm/glm-5.4")
        .env("OCEAN_PROVIDER_ROUND_TIMEOUT_SECS", "30")
        .env("OCEAN_PROVIDER_STALL_SECS", "30")
        .current_dir(root)
        .stdin(Stdio::null());
    command
}

fn model_reply(delta: Value, finish: &str) -> Response {
    let chunk = json!({ "choices": [{ "delta": delta, "finish_reason": finish }] });
    let body = format!("data: {chunk}\n\ndata: [DONE]\n\n");
    ([("Content-Type", "text/event-stream")], body).into_response()
}

impl Daemon {
    async fn start(root: &Path, extra: &[(&str, &str)]) -> Self {
        let command = Arc::new(Mutex::new(String::new()));
        let request = Arc::new(Mutex::new(String::new()));
        let (wanted, seen) = (command.clone(), request.clone());
        let model = Router::new().route(
            "/v1/chat/completions",
            post(move |Json(body): Json<Value>| async move {
                *seen.lock().unwrap() = body.to_string();
                let messages = body["messages"].as_array().unwrap();
                if messages.last().unwrap()["role"] == "tool" {
                    return model_reply(json!({ "content": "Done." }), "stop");
                }
                let args = json!({ "command": *wanted.lock().unwrap() }).to_string();
                let call = json!({
                    "index": 0,
                    "id": "call_1",
                    "type": "function",
                    "function": { "name": "bash", "arguments": args },
                });
                model_reply(json!({ "tool_calls": [call] }), "tool_calls")
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let provider = format!("http://{}/v1", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, model).await.unwrap() });

        let address = loopback::free_address();
        let member = format!("fixture-{}", uuid::Uuid::new_v4());
        let mut process = daemon_command(root);
        process
            .env("OCEAN_GLM_BASE_URL", provider)
            .env("OCEAN_BIND", address.to_string())
            .env("OCEAN_MEMBER_ID", &member)
            .envs(extra.iter().copied());
        let mut daemon = Self {
            child: process.spawn().unwrap(),
            base: format!("http://{address}"),
            client: reqwest::Client::builder()
                .no_proxy()
                .timeout(Duration::from_secs(60))
                .build()
                .unwrap(),
            command,
            request,
        };
        for _ in 0..600 {
            assert!(daemon.child.try_wait().unwrap().is_none(), "daemon exited");
            if let Ok(response) = daemon.client.get(daemon.url("/v1/identity")).send().await {
                let identity: Value = response.json().await.unwrap();
                assert_eq!(identity["member_id"], member, "not the fixture daemon");
                return daemon;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("the daemon did not start");
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base)
    }

    async fn get(&self, path: &str) -> Value {
        let response = self.client.get(self.url(path)).send().await.unwrap();
        response.error_for_status().unwrap().json().await.unwrap()
    }

    async fn post(&self, path: &str, body: Value) -> Value {
        let request = self.client.post(self.url(path)).json(&body);
        let response = request.send().await.unwrap();
        let status = response.status();
        let text = response.text().await.unwrap();
        assert!(status.is_success(), "{path}: {status} {text}");
        serde_json::from_str(&text).unwrap()
    }

    /// The `delete_guard` part of `/health` once the self-test is done.
    async fn guard_health(&self) -> Value {
        for _ in 0..600 {
            let health = self.get("/health").await;
            assert_eq!(health["ok"], true);
            if health["delete_guard"]["state"] != "starting" {
                return health["delete_guard"].clone();
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("the delete guard is still starting");
    }

    /// Have the stub model run `command` with bash, approve it if the daemon
    /// asks, and return the turn's events. Also says whether it asked.
    async fn turn(&self, folder: &Path, command: &str) -> (bool, String) {
        *self.command.lock().unwrap() = command.to_owned();
        let turn = self
            .post(
                "/v1/agent/turns",
                json!({
                    "prompt": "clean up",
                    "cwd": folder,
                    "client_type": "test",
                    "decision_token": "fixture-token",
                }),
            )
            .await;
        let session = turn["session_id"].as_str().unwrap();
        let events = format!("/v1/agent/events?session_id={session}&replay=1");
        let response = self.client.get(self.url(&events)).send().await.unwrap();
        let mut stream = response.error_for_status().unwrap().bytes_stream();
        let mut text = String::new();
        let mut asked = false;
        let finished = tokio::time::timeout(Duration::from_secs(60), async {
            while !text.contains("\"type\":\"turn_finished\"") {
                tokio::select! {
                    chunk = stream.next() => {
                        let chunk = chunk.expect("the events ended early").unwrap();
                        text.push_str(&String::from_utf8_lossy(&chunk));
                    }
                    () = tokio::time::sleep(Duration::from_millis(100)) => {
                        let pending = self.get("/v1/permissions").await;
                        for request in pending["permissions"].as_array().unwrap() {
                            let id = request["permission_id"].as_str().unwrap();
                            asked = true;
                            self.post(
                                &format!("/v1/permissions/{id}/decision"),
                                json!({
                                    "permission_id": id,
                                    "decision": "allow",
                                    "decision_token": "fixture-token",
                                }),
                            )
                            .await;
                        }
                    }
                }
            }
        })
        .await;
        assert!(finished.is_ok(), "the turn did not finish: {text}");
        (asked, text)
    }
}

#[tokio::test]
async fn the_daemon_refuses_in_every_permission_mode() {
    let (_temp, root) = sample_root();
    let home = root.join("home");
    // The guard's settings survive a mistake elsewhere in the file.
    std::fs::write(
        home.join(".config/ocean-rs/ocean.toml"),
        "roles = 5\n[delete_guard]\nprotect = ['~/Documents', 'relative']\n",
    )
    .unwrap();
    let daemon = Daemon::start(&root, &[]).await;
    let folder = home.join("dev/project");
    let hosts = home.join(".config/gh/hosts.yml");

    for (mode, asks) in [("manual", true), ("automatic", true), ("skip_all", false)] {
        let settings = daemon
            .post("/v1/settings/permissions", json!({ "mode": mode }))
            .await;
        assert_eq!(settings["effective"], mode);
        let (asked, events) = daemon
            .turn(&folder, "rm -rf \"$HOME/.config/gh\"; true")
            .await;
        assert!(hosts.exists(), "{mode}: the folder is gone");
        assert_eq!(asked, asks, "{mode}");
        assert!(!events.contains("denied"), "{mode}: {events}");
        let request = daemon.request.lock().unwrap().clone();
        assert!(request.contains("ocean: refused: "), "{mode}: {request}");
    }
    daemon.turn(&folder, "rm \"$HOME/Documents/one.txt\"").await;
    assert!(home.join("Documents/one.txt").exists());
    daemon.turn(&folder, "rm -rf build").await;
    assert!(!folder.join("build").exists());

    let health = daemon.guard_health().await;
    assert_eq!(health["state"], "active");
    assert_eq!(health["refusals_since_start"], 4);
    assert!(health["last_refusal_at"].is_string());
    let reason = health["reason"].as_str().unwrap();
    assert_eq!(
        reason,
        "delete_guard.protect, line 3: must be an absolute or ~/ path"
    );
    assert!(!health.to_string().contains(&*home.to_string_lossy()));
    let record =
        std::fs::read_to_string(home.join(".local/state/ocean/delete-guard.jsonl")).unwrap();
    let first: Value = serde_json::from_str(record.lines().next().unwrap()).unwrap();
    assert_eq!(first["tool_call_id"], "call_1");
    assert!(first["session_id"].is_string());
}

#[tokio::test]
async fn the_daemon_can_start_without_the_guard() {
    let (_temp, root) = sample_root();
    let daemon = Daemon::start(&root, &[("OCEAN_DELETE_GUARD", "off")]).await;
    let health = daemon.guard_health().await;
    assert_eq!(health["state"], "off");
    assert!(!root.join("home/.local/state/ocean/delete-guard").exists());
}

#[test]
fn the_program_under_a_guard_name_is_never_a_daemon() {
    let (_temp, root) = sample_root();
    let config = root.join("home/.config/ocean-rs");
    let stored = || std::fs::read_dir(&config).unwrap().count();
    let before = stored();
    let reservation = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = reservation.local_addr().unwrap().to_string();
    let run = |name: &str, args: &[&str]| {
        daemon_command(&root)
            .env("OCEAN_BIND", &address)
            .env("OCEAN_GUARD_HOME", root.join("home"))
            .arg0(name)
            .args(args)
            .output()
            .unwrap()
    };
    let kept = root.join("home/.config/gh");
    let kept = kept.to_str().unwrap();
    let scrap = root.join("tmp/scrap");
    std::fs::create_dir(&scrap).unwrap();

    // With no guard folder, the built-in protection applies.
    let output = run("rm", &["-rf", kept]);
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr).starts_with("ocean: refused: "));
    let output = run("/anywhere/rm", &["-rf", scrap.to_str().unwrap()]);
    assert!(output.status.success(), "{output:?}");
    assert!(!scrap.exists() && Path::new(kept).exists());
    let output = run("find", &[kept, "--version"]);
    assert!(!String::from_utf8_lossy(&output.stdout).contains("ocean-daemon"));

    let output = run("ocean-daemon", &["--version"]);
    assert!(String::from_utf8_lossy(&output.stdout).starts_with("ocean-daemon "));
    assert_eq!(stored(), before, "a store was opened");
}
