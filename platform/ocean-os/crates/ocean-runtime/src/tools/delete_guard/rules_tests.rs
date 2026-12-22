//! `decide` only reads, so these tests may ask about `/` and real home
//! folders. No test here runs a command.

use super::*;
use std::time::{Duration, UNIX_EPOCH};

/// A sample home folder in a temporary folder.
struct Sample {
    _temp: tempfile::TempDir,
    root: PathBuf,
    protected: Protected,
    /// The folder the turn runs in.
    working: PathBuf,
    /// The folder the command runs in, after any `cd`.
    folder: PathBuf,
    /// Whether everything counts as created by this call.
    all_new: bool,
}

impl Sample {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(temp.path()).unwrap();
        let home = root.join("home/me");
        for file in [
            ".config/gh/hosts.yml",
            ".config/gh/config.yml",
            ".config/settings.json",
            ".config/app/a/b/c/deep.txt",
            ".config/ocean/ocean.toml",
            ".local/share/tool/versions/1/bin/tool",
            ".local/share/work/tree/src/main.rs",
            ".local/share/work/tree/build/out",
            ".local/share/work/other/src/main.rs",
            ".local/state/ocean/titles.db",
            ".ssh/id_test",
            ".zshrc",
            ".claude/settings.json",
            "Documents/one.txt",
            "Documents/two.txt",
            "Documents/.hidden",
            "Library/Keychains/login",
            "Library/Caches/app/x",
            "dev/project/src/main.rs",
            "dev/project/build/out",
            "dev/other/readme",
            "notes.txt",
            "important/deep/file",
        ] {
            let path = home.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "content").unwrap();
        }
        std::fs::create_dir_all(root.join("outside/build")).unwrap();
        std::fs::write(root.join("outside/file"), "content").unwrap();
        let mut protected = Protected::built_in([home.clone()], []);
        protected.locked.extend([
            home.join(".config/ocean"),
            home.join(".local/state/ocean"),
            home.join("important"),
        ]);
        Self {
            _temp: temp,
            working: home.join("dev/project"),
            folder: home.join("dev/project"),
            root,
            protected,
            all_new: false,
        }
    }

    fn home(&self) -> PathBuf {
        self.root.join("home/me")
    }

    fn working_in(mut self, folder: &str) -> Self {
        self.working = self.expand(folder);
        self.folder = self.working.clone();
        self
    }

    fn cd(mut self, folder: &str) -> Self {
        self.folder = self.expand(folder);
        self
    }

    fn all_new(mut self) -> Self {
        self.all_new = true;
        self
    }

    fn keep_children(mut self, folder: &str) -> Self {
        let folder = self.expand(folder);
        self.protected.keep_children.push(folder);
        self
    }

    fn expand(&self, word: &str) -> PathBuf {
        let home = self.home().to_string_lossy().into_owned();
        PathBuf::from(word.replace('~', &home))
    }

    fn link(&self, target: &str, link: &str) {
        std::os::unix::fs::symlink(self.expand(target), self.expand(link)).unwrap();
    }

    fn write(&self, file: &str, text: &str) {
        std::fs::write(self.expand(file), text).unwrap();
    }

    fn call(&self) -> Call {
        Call {
            id: "call".to_owned(),
            working_folder: self.working.clone(),
            started: if self.all_new {
                UNIX_EPOCH
            } else {
                SystemTime::now() + Duration::from_secs(3600)
            },
        }
    }

    /// Decide about a command line. Words are split at spaces, `~` is the
    /// sample home and `*` is expanded as a shell would.
    fn decide(&self, line: &str) -> Decision {
        self.decide_with(Some(&self.call()), line)
    }

    fn decide_with(&self, call: Option<&Call>, line: &str) -> Decision {
        let mut words = line.split(' ');
        let program = Program::from_name(OsStr::new(words.next().unwrap())).unwrap();
        let mut args = Vec::new();
        for word in words {
            match word.strip_suffix("/*") {
                Some(folder) if program != Program::Find => {
                    let mut names: Vec<OsString> =
                        std::fs::read_dir(self.folder.join(self.expand(folder)))
                            .unwrap()
                            .map(|entry| entry.unwrap())
                            .filter(|entry| !entry.file_name().as_bytes().starts_with(b"."))
                            .map(|entry| entry.path().into_os_string())
                            .collect();
                    names.sort();
                    args.extend(names);
                }
                _ => args.push(self.expand(word).into_os_string()),
            }
        }
        decide(&self.protected, call, program, &args, &self.folder)
    }

    fn refuses(&self, lines: &[&str]) {
        for line in lines {
            let decision = self.decide(line);
            assert!(
                matches!(decision, Decision::Refuse(_)),
                "`{line}` gave {decision:?}"
            );
        }
    }

    fn passes(&self, lines: &[&str]) {
        for line in lines {
            assert_eq!(self.decide(line), Decision::Pass, "`{line}`");
        }
    }

    fn allows_one(&self, line: &str, path: &str) {
        assert_eq!(
            self.decide(line),
            Decision::AllowOne(self.expand(path)),
            "`{line}`"
        );
    }

    fn reason(&self, line: &str) -> String {
        match self.decide(line) {
            Decision::Refuse(refusal) => refusal.reason,
            other => panic!("`{line}` gave {other:?}"),
        }
    }
}

#[test]
fn a_missing_target_is_left_to_the_real_program() {
    Sample::new().passes(&[
        "rm -f ~/.config/nothing",
        "rm -rf ~/.ssh/nothing/below",
        "rm ~/.zshrc/not-a-folder",
        "rm",
        "rm -rf",
        "unlink ~/.config/nothing",
        "mv ~/.config/nothing ~/x",
        "mv",
        "mv one",
    ]);
}

#[test]
fn the_root_the_home_folder_and_its_parents_are_refused() {
    let sample = Sample::new();
    sample.refuses(&[
        "rm -rf /",
        "rm -rf ~",
        "rm -rf ~/",
        "rm -rf ~/.",
        "rm -rf ~/..",
        "rm -rf ~/dev/..",
        "mv ~ /elsewhere",
        "find ~ -name x -delete",
        "find ~/.. -name x -delete",
        "find / -name x -delete",
    ]);
    let mut parent = sample.home();
    while parent.pop() {
        sample.refuses(&[&format!("rm -rf {}", parent.display())]);
    }
}

#[test]
fn the_account_home_is_refused() {
    let home = super::super::program::account_home().expect("the test user has a home folder");
    let protected = Protected::built_in([home.clone()], []);
    let mut folder = home.clone();
    loop {
        let decision = decide(
            &protected,
            None,
            Program::Rm,
            &["-rf".into(), folder.clone().into()],
            Path::new("/"),
        );
        // Some service accounts name a home folder that does not exist.
        if home.exists() {
            assert!(matches!(decision, Decision::Refuse(_)), "{folder:?}");
        }
        if !folder.pop() {
            break;
        }
    }
}

#[test]
fn sealed_folders_are_refused_down_to_level_four() {
    let sample = Sample::new();
    sample.refuses(&[
        "rm -rf ~/.config",
        "rm -rf ~/.config/",
        "rm -rf ~/.config/*",
        "rm -rf ~/.config/gh",
        "rm ~/.config/settings.json",
        "rm -rf ~/.config/app/a",
        "rm -rf ~/.config/app/a/b",
        "rm -rf ~/.local/share/tool/versions",
        "rm -rf ~/.local",
        "unlink ~/.config/settings.json",
    ]);
    sample.passes(&[
        "rm -rf ~/.local/share/tool/versions/1/bin",
        "rm ~/.config/app/a/b/c/deep.txt",
    ]);
}

#[test]
fn one_file_at_levels_two_to_four_is_allowed() {
    let sample = Sample::new();
    sample.allows_one("rm ~/.config/gh/hosts.yml", "~/.config/gh/hosts.yml");
    sample.allows_one(
        "rm ~/.config/gh/hosts.yml ~/.config/gh/../gh/hosts.yml",
        "~/.config/gh/hosts.yml",
    );
    let reason = sample.reason("rm ~/.config/gh/*");
    assert!(
        reason.contains("only one file per command can be removed from this folder"),
        "{reason}"
    );
    // Without a call there is nothing to count against.
    let decision = sample.decide_with(None, "rm ~/.config/gh/hosts.yml");
    assert!(matches!(decision, Decision::Refuse(_)), "{decision:?}");
}

#[test]
fn locked_folders_keep_everything() {
    let sample = Sample::new();
    sample.refuses(&[
        "rm -rf ~/.ssh",
        "rm ~/.ssh/id_test",
        "rm ~/.config/ocean/ocean.toml",
        "rm ~/.local/state/ocean/titles.db",
        "rm -rf ~/important/deep",
        "rm ~/important/deep/file",
        "mv ~/.ssh/id_test ~/x",
        "mv ~/.config/ocean/ocean.toml ~/.config/gh/x",
        "find ~/important/deep -name x -delete",
        "find ~/important -type f -delete",
    ]);
    Sample::new()
        .all_new()
        .refuses(&["rm ~/important/deep/file", "rm ~/.ssh/id_test"]);
}

#[test]
fn a_deep_working_folder_owns_its_content() {
    let sample = Sample::new().working_in("~/.local/share/work/tree");
    // `tree` is at level 3.
    sample.passes(&[
        "rm -rf build",
        "rm -rf ~/.local/share/work/tree/src",
        "rm src/main.rs",
        "find . -name *.tmp -delete",
        "find build -delete",
    ]);
    sample.refuses(&[
        "rm -rf ~/.local/share/work/tree",
        "rm -rf ~/.local/share/work/tree/*",
        "rm -rf ~/.local/share/work/other",
        "rm -rf ~/.local/share/work/other/src",
        "find . -type f -delete",
        "find . -delete",
        "rm -rf ~/.config/gh",
    ]);
    // A shallow one owns nothing.
    Sample::new()
        .working_in("~/.config/app")
        .refuses(&["rm -rf a", "find . -name x -delete"]);
}

#[test]
fn items_from_this_call_can_be_removed_from_a_sealed_folder() {
    let sample = Sample::new().all_new();
    sample.passes(&[
        "rm -rf ~/.config/gh",
        "rm ~/.config/settings.json",
        "rm -rf ~/dev",
        "find ~/.config/gh -delete",
    ]);
    sample.refuses(&["rm -rf ~/.config", "rm ~/.zshrc", "rm -rf ~/.claude"]);
}

#[test]
fn main_items_of_the_home_folder_are_kept() {
    let sample = Sample::new();
    sample.refuses(&[
        "rm -rf ~/dev",
        "rm -rf ~/Documents",
        "rm -rf ~/.claude",
        "rm ~/.zshrc",
        "unlink ~/.zshrc",
        "rm -rf /tmp",
        "rm -rf /usr",
    ]);
    sample.passes(&[
        "rm ~/notes.txt",
        "rm -rf ~/dev/project",
        "rm -rf ~/dev/project/build",
        "rm ~/.claude/settings.json",
        "rm -rf ~/Library/Caches/app",
        "rm -rf build",
    ]);
    let outside = sample.root.join("outside");
    sample.passes(&[&format!("rm -rf {}", outside.display())]);
}

#[cfg(target_os = "macos")]
#[test]
fn main_items_of_the_library_folder_are_kept() {
    Sample::new().refuses(&["rm -rf ~/Library/Keychains", "rm -rf ~/Library/Caches"]);
}

#[test]
fn keep_children_keeps_each_item() {
    let sample = Sample::new().keep_children("~/dev");
    sample.refuses(&[
        "rm -rf ~/dev/other",
        "rm -rf ~/dev/project",
        "rm -rf ~/dev",
        "mv ~/dev/other ~/elsewhere",
        "find ~/dev/other -delete",
        "find ~/dev -type f -delete",
    ]);
    sample.passes(&[
        "rm -rf ~/dev/other/readme",
        "rm -rf build",
        "find ~/dev -name .DS_Store -delete",
    ]);
    // It must not weaken anything else.
    Sample::new()
        .keep_children("~")
        .refuses(&["find ~ -name x -delete", "rm -rf ~"]);
    // A folder that holds the listed one holds its items.
    let sample = Sample::new().keep_children("~/dev/project/src");
    sample.refuses(&["rm -rf ~/dev/project", "find . -delete"]);
}

#[test]
fn one_refused_target_refuses_the_command() {
    let sample = Sample::new();
    let Decision::Refuse(refusal) = sample.decide("rm -rf ~/notes.txt ~/.config/gh") else {
        panic!("not refused");
    };
    assert_eq!(
        refusal.paths,
        [sample.expand("~/.config/gh"), sample.expand("~/notes.txt")]
    );
    assert_eq!(refusal.protected, sample.expand("~/.config/gh"));
    assert_eq!(
        refusal.reason,
        format!(
            "this rm would delete {}, which Ocean protects",
            sample.expand("~/.config/gh").display()
        )
    );
}

#[test]
fn emptying_a_main_folder_is_refused() {
    let sample = Sample::new();
    let reason = sample.reason("rm -rf ~/Documents/*");
    assert_eq!(
        reason,
        format!(
            "this would empty {}",
            sample.expand("~/Documents").display()
        )
    );
    sample.refuses(&["mv ~/Documents/* /tmp", "rm -rf ~/dev/*"]);
    sample.passes(&[
        "rm ~/Documents/one.txt",
        "rm -rf ~/dev/project/*",
        "rm -rf ./*",
    ]);
    // Moving items into a folder below keeps them in it.
    std::fs::create_dir(sample.expand("~/Documents/.old")).unwrap();
    sample.passes(&["mv ~/Documents/one.txt ~/Documents/two.txt ~/Documents/.old"]);
    // The working folder is the agent's own.
    Sample::new()
        .working_in("~/Documents")
        .passes(&["rm -rf ./*"]);
    Sample::new()
        .cd("~/Documents")
        .refuses(&["rm -rf ./*", "rm -rf one.txt two.txt"]);
    Sample::new().all_new().passes(&["rm -rf ~/Documents/*"]);
}

#[test]
fn links_are_judged_by_where_they_sit() {
    let sample = Sample::new();
    sample.link("~/.config/gh", "~/dev/project/link");
    sample.link("~/.config", "~/dev/project/settings");
    sample.link("~/dev/project", "~/.local/share/tool/current");
    sample.passes(&["rm link", "rm -rf ~/dev/project/settings"]);
    sample.refuses(&[
        "rm -rf link/",
        "rm -rf link/.",
        "rm -rf settings/gh",
        "rm -rf ~/dev/project/settings/app/a",
    ]);
    sample.allows_one(
        "rm ~/.local/share/tool/current",
        "~/.local/share/tool/current",
    );
}

#[test]
fn a_protected_folder_that_is_a_link_is_kept() {
    let sample = Sample::new();
    std::fs::rename(sample.expand("~/.config"), sample.expand("~/dev/settings")).unwrap();
    sample.link("~/dev/settings", "~/.config");
    sample.refuses(&[
        "rm ~/.config",
        "mv ~/.config ~/.config.old",
        "rm -rf ~/dev/settings",
        "rm -rf ~/dev/settings/gh",
        "rm -rf ~/.config/gh",
    ]);
}

#[test]
fn letter_case_does_not_matter_where_the_disk_ignores_it() {
    let sample = Sample::new();
    if sample.expand("~/.CONFIG").exists() {
        sample.refuses(&[
            "rm -rf ~/.CONFIG",
            "rm -rf ~/.Config/GH",
            "rm ~/.ZSHRC",
            "rm ~/.SSH/ID_TEST",
            "rm -rf ~/documents/ONE.txt ~/documents/two.TXT",
        ]);
    }
}

#[test]
fn a_target_that_cannot_be_located_is_refused() {
    use std::os::unix::fs::PermissionsExt;
    let sample = Sample::new();
    let closed = sample.expand("~/dev/closed");
    std::fs::create_dir(&closed).unwrap();
    std::fs::write(closed.join("x"), "x").unwrap();
    std::fs::set_permissions(&closed, std::fs::Permissions::from_mode(0o000)).unwrap();
    // The root user can read it anyway.
    if std::fs::symlink_metadata(closed.join("x")).is_err() {
        assert!(sample
            .reason("rm ~/dev/closed/x")
            .contains("could not be worked out"));
    }
    std::fs::set_permissions(&closed, std::fs::Permissions::from_mode(0o700)).unwrap();
}

#[test]
fn options_are_not_targets() {
    let sample = Sample::new();
    sample.write("~/dev/project/-odd", "x");
    sample.passes(&["rm -r -f -- -odd", "rm -f -- build/out", "rm build -rf"]);
    sample.refuses(&[
        "rm build -rf ~/.config/gh",
        "rm -rf -- build ~/.config/gh",
        "rm -rf build -- ~/.config/gh",
    ]);
}

#[test]
fn moving_something_out_follows_the_same_rules() {
    let sample = Sample::new();
    sample.refuses(&[
        "mv ~/.config /tmp",
        "mv ~/.config/gh ~/.config/gh-old",
        "mv ~/.config/gh ~/dev",
        "mv ~/.config/app/a ~/dev",
        "mv ~/.zshrc ~/dev",
        "mv ~/dev ~/dev-old",
        "mv -t ~/dev ~/.config/app/a",
        "mv --target-directory=~/dev ~/.config/app/a",
        "mv --target-directory ~/dev ~/.config/app/a",
        "mv -ft ~/dev ~/.config/app/a",
        "mv ~/dev/project/build ~/.config/app/a ~/dev",
    ]);
    sample.allows_one("mv ~/.config/gh/hosts.yml ~/dev", "~/.config/gh/hosts.yml");
    sample.passes(&["mv build old", "mv ~/dev/other ~/dev/project"]);
}

#[test]
fn moving_within_a_sealed_folder_is_allowed_below_level_one() {
    let sample = Sample::new();
    sample.passes(&[
        "mv ~/.config/gh/hosts.yml ~/.config/gh/hosts.old",
        "mv ~/.config/gh/hosts.yml ~/.config/app",
        "mv ~/.local/share/tool/versions ~/.local/share/tool/old",
        "mv ~/.config/settings.json ~/.config/settings.old",
        "mv ~/.zshrc ~/.zshrc.old",
        "mv ~/.config/ocean/ocean.toml ~/.config/ocean/ocean.old",
    ]);
    // Between two sealed folders is out of the first.
    sample.refuses(&["mv ~/.config/app/a ~/.local/share"]);
}

#[test]
fn programs_can_save_files_by_moving_them_into_place() {
    let sample = Sample::new();
    sample.write("~/dev/project/new", "new");
    sample.write("~/.config/gh/hosts.new", "new");
    sample.write("~/.zshrc.new", "new");
    sample.write("~/.config/ocean/ocean.new", "new");
    sample.passes(&[
        "mv new ~/.config/gh/hosts.yml",
        "mv new ~/.config/gh",
        "mv ~/.config/gh/hosts.new ~/.config/gh/hosts.yml",
        "mv ~/.zshrc.new ~/.zshrc",
        "mv ~/.config/ocean/ocean.new ~/.config/ocean/ocean.toml",
    ]);
}

#[test]
fn an_empty_file_does_not_replace_a_protected_one() {
    let sample = Sample::new();
    sample.write("~/dev/project/hosts.yml", "");
    for line in [
        "mv hosts.yml ~/.config/gh/hosts.yml",
        "mv hosts.yml ~/.config/gh",
        "mv -t ~/.config/gh hosts.yml",
        "mv hosts.yml ~/.zshrc",
        "mv hosts.yml ~/.ssh/id_test",
    ] {
        let reason = sample.reason(line);
        assert!(reason.contains("an empty file would replace"), "{reason}");
    }
    sample.passes(&["mv hosts.yml ~/notes.txt", "mv hosts.yml ~/.config/gh/x"]);
}

#[test]
fn swapping_two_items_checks_both() {
    let sample = Sample::new();
    sample.refuses(&["mv --exchange -T build ~/.config/app/a"]);
}

#[test]
fn find_checks_its_starting_folders() {
    let sample = Sample::new();
    sample.refuses(&[
        "find ~/.config -delete",
        "find ~/.config -type f -delete",
        "find ~/.config -exec rm {} ;",
        "find ~/.config -exec rm {} +",
        "find ~/.config -execdir /bin/rm {} ;",
        "find ~/.config -ok unlink {} ;",
        "find ~/.config -exec mv {} /tmp ;",
        "find ~/.config/gh -name x -delete",
        "find -H ~/.config/gh -name x -delete",
        "find -f ~/.config/gh -- -name x -delete",
        "find build ~/.config/gh -name x -delete",
        "find ~/Documents -type f -delete",
        "find ~/Documents -name * -delete",
        "find ~/Documents -path */* -delete",
        "find ~/Documents -regex .* -delete",
        // This one deletes before it filters.
        "find ~/Documents -delete -name x",
        "find -files0-from list -delete",
    ]);
    sample.passes(&[
        "find ~/.config -type f",
        "find ~/.config -exec grep rm {} ;",
        "find ~/.config -name -delete",
        "find . -type f -delete",
        "find -type f -delete",
        "find build -exec rm {} ;",
        "find ~/Documents -name .DS_Store -delete",
        "find ~/Documents -mtime +30 -delete",
        "find ~/Documents -empty -delete",
        "find ~/dev/other -delete",
        "find ~/.local/share/tool/versions/1/bin -delete",
    ]);
    Sample::new()
        .cd("~/.config")
        .refuses(&["find -name x -delete", "find . -delete"]);
}

#[test]
fn find_may_clean_the_system_temporary_folder() {
    let find = |protected: &Protected| {
        let args = ["/tmp".into(), "-user".into(), "x".into(), "-delete".into()];
        decide(protected, None, Program::Find, &args, Path::new("/"))
    };
    assert_eq!(find(&Protected::default()), Decision::Pass);
    // Unless a home folder is in there.
    let home = tempfile::tempdir_in("/tmp").unwrap();
    let protected = Protected::built_in([home.path().to_path_buf()], []);
    let real = std::fs::canonicalize("/tmp").unwrap();
    let args = [real.into(), "-delete".into()];
    let decision = decide(&protected, None, Program::Find, &args, Path::new("/"));
    assert!(matches!(decision, Decision::Refuse(_)), "{decision:?}");
}

#[test]
fn rsync_checks_what_it_would_delete() {
    let sample = Sample::new();
    sample.refuses(&[
        "rsync -a --delete build/ ~",
        "rsync -a --delete build/ ~/.config/",
        "rsync -a --del build/ ~/.config/gh/",
        "rsync -a --delete-after build/ ~/Documents/",
        "rsync -a build/ ~/.config/gh/ --delete --exclude x",
        "rsync -a --exclude --delete --delete build/ ~/.config/gh/",
        "rsync -a --remove-source-files ~/.config/ build/",
        "rsync -ae ssh --delete host:x ~/.config/gh/",
        "rsync -a --delete build/ ~/Documents/ --time-limit 5",
        "rsync -a --delete build/ ~/.config/ --zl 9 --zc zstd --zt 2 --stderr all",
        "rsync -a --delete build/ ~/.config/gh/ --new-option 5 --another 6",
    ]);
    sample.passes(&[
        "rsync -a build/ ~/.config/gh/",
        "rsync -a --exclude --delete build/ ~/.config/gh/",
        "rsync -a --delete ~/.config/ build/",
        "rsync -a --delete --progress ~/.config ~/.ssh build/",
        "rsync -an --delete build/ ~/.config/gh/",
        "rsync -a --dry-run --delete build/ ~/.config/gh/",
        "rsync -a --delete build/ host:.config/",
        "rsync -a --delete build/ rsync://host/module",
        "rsync -a --delete src/ build/",
        "rsync -a --delete src/ ~/dev/project",
        "rsync --version",
    ]);
}
