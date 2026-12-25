//! Interference comes exactly between two steps of a save, and what a crash leaves is
//! tried with a process that is killed (`tests/saves.rs`).

use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};
use std::process::Command;

use tempfile::TempDir;

use super::*;
use crate::round_listener::Written;

mod moving;

const OLD: &str = "old text\n";
const NEW: &str = "a new and longer text\n";

struct Project {
    /// Holds the project and what is outside of it.
    around: PathBuf,
    root: PathBuf,
    written: Arc<Written>,
    _folder: TempDir,
}

impl Project {
    /// `src/a.txt`, `src/b.txt` and `src/c.txt` hold [`OLD`].
    fn new() -> Self {
        let folder = tempfile::tempdir().unwrap();
        let around = folder.path().canonicalize().unwrap();
        let root = around.join("project");
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::create_dir(around.join("outside")).unwrap();
        for name in ["a.txt", "b.txt", "c.txt"] {
            std::fs::write(root.join("src").join(name), OLD).unwrap();
            std::fs::write(around.join("outside").join(name), "not yours\n").unwrap();
        }
        Self {
            around,
            root,
            written: Arc::default(),
            _folder: folder,
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root.join("src").join(name)
    }

    fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.path(name)).unwrap()
    }

    fn found(&self, name: &str) -> Found {
        Found {
            shown: name.into(),
            path: self.path(name),
            bytes: std::fs::read(self.path(name)).ok(),
        }
    }

    /// Saves [`NEW`] in all these files. `interfere` runs before each step.
    fn save(
        &self,
        names: &[&str],
        mut interfere: impl FnMut(Step),
    ) -> Result<Vec<String>, SaveError> {
        let files = names.iter().map(|name| (self.found(name), NEW.to_owned()));
        let files: Vec<_> = files.collect();
        self.save_files(&files, &mut interfere)
    }

    fn save_files(
        &self,
        files: &[(Found, String)],
        interfere: &mut dyn FnMut(Step),
    ) -> Result<Vec<String>, SaveError> {
        let progress = ToolProgress::heard_by(vec![self.written.clone()]);
        save(files, None, &progress, &Mutex::new(false), interfere)
    }

    fn reported(&self) -> Vec<PathBuf> {
        std::mem::take(&mut *self.written.0.lock().unwrap())
    }

    /// The names of all files in a folder.
    fn names_in(folder: &Path) -> Vec<String> {
        let names = std::fs::read_dir(folder).unwrap();
        let names = names.map(|entry| entry.unwrap().file_name().into_string().unwrap());
        let mut names: Vec<_> = names.collect();
        names.sort();
        names
    }

    fn assert_no_traces(&self) {
        for folder in [self.root.join("src"), self.around.join("outside")] {
            assert_eq!(Self::names_in(&folder), ["a.txt", "b.txt", "c.txt"]);
        }
    }
}

fn set_mode(path: &Path, mode: u32) {
    std::fs::set_permissions(path, Permissions::from_mode(mode)).unwrap();
}

fn is_root() -> bool {
    // SAFETY: it has no preconditions.
    unsafe { libc::geteuid() == 0 }
}

#[test]
fn all_files_are_saved_and_reported() {
    let project = Project::new();
    let old = std::fs::File::open(project.path("a.txt")).unwrap();
    assert_eq!(project.save(&["a.txt", "b.txt"], |_| {}), Ok(vec![]));
    assert_eq!(project.read("a.txt"), NEW);
    assert_eq!(project.read("b.txt"), NEW);
    assert_eq!(project.read("c.txt"), OLD);
    let saved = ["a.txt", "b.txt"].map(|name| project.path(name));
    assert_eq!(project.reported(), saved);
    // The old file was never written to.
    assert_eq!(std::io::read_to_string(old).unwrap(), OLD);
    project.assert_no_traces();
}

/// Somebody else writes the third file at each step in each way. Their text stays, and
/// the other two files are as before.
#[test]
fn a_change_of_somebody_else_is_never_overwritten() {
    let in_place = |path: &Path| std::fs::write(path, "their text\n").unwrap();
    let as_editors_do = |path: &Path| {
        let new = path.with_extension("tmp");
        std::fs::write(&new, "their text\n").unwrap();
        std::fs::rename(new, path).unwrap();
    };
    let with_as_many_bytes = |path: &Path| std::fs::write(path, "old mess\n").unwrap();
    let ways: [&dyn Fn(&Path); 3] = [&in_place, &as_editors_do, &with_as_many_bytes];
    for way in ways {
        for step in [Step::Check, Step::Rename] {
            let project = Project::new();
            let mut theirs = String::new();
            let saved = project.save(&["a.txt", "b.txt", "c.txt"], |now| {
                if now == step {
                    way(&project.path("c.txt"));
                    theirs = project.read("c.txt");
                }
            });
            assert_eq!(saved, Err(SaveError::Changed("c.txt".into())), "{step:?}");
            assert_ne!(theirs, OLD);
            assert_eq!(project.read("c.txt"), theirs);
            assert_eq!(project.read("a.txt"), OLD);
            assert_eq!(project.read("b.txt"), OLD);
            assert!(project.reported().is_empty());
            project.assert_no_traces();
        }
    }
}

#[test]
fn a_file_that_goes_or_comes_meanwhile_is_a_change() {
    for step in [Step::Check, Step::Rename] {
        let project = Project::new();
        let saved = project.save(&["a.txt", "b.txt"], |now| {
            if now == step {
                std::fs::remove_file(project.path("b.txt")).unwrap();
            }
        });
        assert_eq!(saved, Err(SaveError::Changed("b.txt".into())), "{step:?}");
        assert_eq!(project.read("a.txt"), OLD);
        assert!(!project.path("b.txt").exists());

        let saved = project.save(&["new.txt"], |now| {
            if now == step {
                std::fs::write(project.path("new.txt"), "theirs\n").unwrap();
            }
        });
        assert_eq!(saved, Err(SaveError::Changed("new.txt".into())), "{step:?}");
        assert_eq!(project.read("new.txt"), "theirs\n");
        assert_eq!(
            Project::names_in(&project.root.join("src")),
            ["a.txt", "c.txt", "new.txt"]
        );
    }
}

/// Neither the file nor its folder can be turned into a way out of the project, at no
/// step and also not for a new file.
#[test]
fn a_link_that_is_swapped_in_leads_no_save_out_of_the_project() {
    for step in [Step::Check, Step::Rename] {
        for name in ["a.txt", "new.txt"] {
            let project = Project::new();
            let outside = project.around.join("outside");
            let src = project.root.join("src");
            let saved = project.save(&[name], |now| {
                if now == step {
                    std::fs::rename(&src, project.root.join("moved")).unwrap();
                    symlink(&outside, &src).unwrap();
                }
            });
            assert_eq!(saved, Err(SaveError::Changed(name.into())), "{step:?}");
            assert!(src.is_symlink());
            let moved = project.root.join("moved");
            for folder in [&outside, &moved] {
                assert_eq!(Project::names_in(folder), ["a.txt", "b.txt", "c.txt"]);
            }
            let read = |folder: &Path| std::fs::read_to_string(folder.join("a.txt")).unwrap();
            assert_eq!(read(&outside), "not yours\n");
            assert_eq!(read(&moved), OLD);

            let project = Project::new();
            let outside = project.around.join("outside/a.txt");
            let saved = project.save(&[name], |now| {
                if now == step {
                    let _ = std::fs::remove_file(project.path(name));
                    symlink(&outside, project.path(name)).unwrap();
                }
            });
            assert_eq!(saved, Err(SaveError::Changed(name.into())), "{step:?}");
            assert!(project.path(name).is_symlink());
            assert_eq!(std::fs::read_to_string(outside).unwrap(), "not yours\n");
            assert!(project.reported().is_empty());
        }
    }
}

/// The file and the way to it are found through links, and the links stay.
#[tokio::test]
async fn a_link_stays_a_link() {
    let project = Project::new();
    let to_folder = project.root.join("folder");
    symlink("src", &to_folder).unwrap();
    symlink("a.txt", project.path("link.txt")).unwrap();
    symlink("made/new.txt", project.path("dangling.txt")).unwrap();
    for (link, file) in [
        ("link.txt", "a.txt"),
        // The folder is created too.
        ("dangling.txt", "made/new.txt"),
    ] {
        let path = to_folder.join(link);
        let found = Found::at_or_missing(&path, link).await.unwrap();
        assert_eq!(found.path(), project.path(file));
        let progress = ToolProgress::heard_by(vec![project.written.clone()]);
        let saved = save_all(vec![(found, NEW.into())], &progress).await;
        assert_eq!(saved, Ok(vec![]));
        assert_eq!(project.read(file), NEW);
        assert_eq!(project.reported(), [project.path(file)]);
        assert!(project.path(link).is_symlink());
    }
    assert!(to_folder.is_symlink());
}

#[test]
fn the_new_file_has_what_the_old_one_had() {
    use rustix::fs::{getxattr, setxattr, XattrFlags};
    let name = "user.ocean.test";
    let project = Project::new();
    let path = project.path("a.txt");
    let flags = XattrFlags::empty();
    // Some disks for temporary files keep no attributes.
    let has_attributes = setxattr(&path, name, b"value", flags).is_ok();
    for mode in [0o600, 0o664, 0o751] {
        set_mode(&path, mode);
        let found = project.found("a.txt");
        let files = [(found, format!("{mode:o}\n"))];
        let mut modes = Vec::new();
        let mut look = |_: Step| {
            // Nobody else may read the new text before they could read the old one.
            let folder = std::fs::read_dir(path.parent().unwrap()).unwrap();
            let files = folder.map(|entry| entry.unwrap());
            let beside = files.filter(|entry| is_unfinished(&entry.file_name()));
            modes.extend(beside.map(|entry| entry.metadata().unwrap().mode() & 0o777));
        };
        project.save_files(&files, &mut look).unwrap();
        assert_eq!(modes, [mode, mode]);
        assert_eq!(path.metadata().unwrap().mode() & 0o7777, mode);
        if has_attributes {
            let mut value = [0; 16];
            let length = getxattr(&path, name, &mut value[..]).unwrap();
            assert_eq!(&value[..length], b"value");
        }
    }
    // The right to run as the owner goes, as with any other write.
    set_mode(&path, 0o4755);
    project.save(&["a.txt"], |_| {}).unwrap();
    assert_eq!(path.metadata().unwrap().mode() & 0o7777, 0o755);
}

#[test]
fn a_file_without_the_right_to_write_is_refused() {
    let project = Project::new();
    set_mode(&project.path("b.txt"), 0o444);
    let error = project.save(&["a.txt", "b.txt"], |_| {}).unwrap_err();
    assert_eq!(
        error.to_string(),
        "write b.txt: it is read-only; nothing was written"
    );
    assert_eq!(project.read("a.txt"), OLD);
    project.assert_no_traces();
}

/// A folder can allow to change its files and take no new one. It can also refuse to
/// show its files.
#[test]
fn a_save_needs_no_right_that_the_file_does_not_need() {
    if is_root() {
        return;
    }
    let project = Project::new();
    let src = project.root.join("src");
    let id = |name| project.path(name).metadata().unwrap().ino();
    let before = id("a.txt");
    for (mode, stays_the_same_file) in [(0o555, true), (0o111, true), (0o333, false)] {
        for name in ["a.txt", "b.txt", "c.txt"] {
            std::fs::write(project.path(name), OLD).unwrap();
        }
        set_mode(&src, mode);
        let saved = project.save(&["a.txt", "b.txt"], |_| {});
        // A later file that fails takes the first one back here too.
        let theirs = project.save(&["a.txt", "c.txt"], |step| {
            if step == Step::Rename {
                std::fs::write(project.path("c.txt"), "theirs\n").unwrap();
            }
        });
        set_mode(&src, 0o755);
        assert_eq!(saved, Ok(vec![]), "{mode:o}");
        assert_eq!(theirs, Err(SaveError::Changed("c.txt".into())), "{mode:o}");
        assert_eq!(project.read("a.txt"), NEW, "{mode:o}");
        assert_eq!(id("a.txt") == before, stays_the_same_file, "{mode:o}");
        project.assert_no_traces();
    }
}

/// A disk that is full, tried with a limit for the size of a file. Such a limit holds
/// for the whole process, so this needs one of its own.
#[test]
fn a_write_that_ends_half_way_loses_nothing() {
    const CHILD: &str = "OCEAN_TEST_SAVE_ON_A_FULL_DISK";
    if std::env::var_os(CHILD).is_none() {
        let test = "tools::save::tests::a_write_that_ends_half_way_loses_nothing";
        let child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test, "--nocapture"])
            .env(CHILD, "1")
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&child.stdout);
        assert!(
            child.status.success() && said.contains("1 passed"),
            "{said}"
        );
        return;
    }
    let project = Project::new();
    let old = "old ".repeat(1000);
    std::fs::write(project.path("b.txt"), &old).unwrap();
    // SAFETY: the limit is a plain value, and without the signal a write just fails.
    unsafe {
        let limit = libc::rlimit {
            rlim_cur: 64 * 1024,
            rlim_max: 64 * 1024,
        };
        assert_eq!(libc::setrlimit(libc::RLIMIT_FSIZE, &limit), 0);
        libc::signal(libc::SIGXFSZ, libc::SIG_IGN);
    }
    let too_large = "new ".repeat(64 * 1024);
    // With a file beside it, in place, and as a new file.
    for (mode, name) in [(0o755, "b.txt"), (0o555, "b.txt"), (0o755, "new.txt")] {
        set_mode(&project.root.join("src"), mode);
        let files = [
            (project.found("a.txt"), NEW.to_owned()),
            (project.found(name), too_large.clone()),
        ];
        let error = project.save_files(&files, &mut |_| {}).unwrap_err();
        set_mode(&project.root.join("src"), 0o755);
        let error = error.to_string();
        assert!(error.starts_with(&format!("write {name}: ")), "{error}");
        assert!(error.ends_with("; nothing was written"), "{error}");
        assert_eq!(project.read("a.txt"), OLD);
        assert_eq!(project.read("b.txt"), old);
        assert!(project.reported().is_empty());
        project.assert_no_traces();
    }
}

/// The second try works on the text of somebody else, and makes the edit once.
#[tokio::test(flavor = "multi_thread")]
async fn an_edit_is_tried_again_on_the_text_of_somebody_else() {
    use crate::tools::edit::EditTool;
    use crate::types::AgentTool;
    let project = Project::new();
    let alone = alone_with([&project.found("a.txt")].into_iter());
    let tool = EditTool::for_cwd(project.root.join("src"));
    let args = serde_json::json!({
        "path": "a.txt", "old_string": "old", "new_string": "my old",
    });
    let edit = tokio::spawn(async move { tool.execute("", args).await });
    // The tool has read the file by then and waits for its turn.
    std::thread::sleep(Duration::from_millis(300));
    std::fs::write(project.path("a.txt"), format!("theirs\n{OLD}")).unwrap();
    drop(alone);
    edit.await.unwrap().unwrap();
    assert_eq!(project.read("a.txt"), "theirs\nmy old text\n");
}

#[test]
fn a_file_that_cannot_be_put_back_leaves_its_old_text_and_says_where() {
    if is_root() {
        return;
    }
    let project = Project::new();
    let found = project.found("a.txt");
    let mut place = Place::prepare(&found, NEW).unwrap();
    place.put().unwrap();
    set_mode(&project.root.join("src"), 0o555);
    place.put_back();
    set_mode(&project.root.join("src"), 0o755);
    assert!(place.is_written);
    let left = place.left.clone().unwrap();
    assert!(left.starts_with("a.txt could not be put back: "), "{left}");
    let (_, copy) = left.split_once("; its old text is in ").unwrap();
    assert_eq!(std::fs::read_to_string(copy).unwrap(), OLD);
    std::fs::remove_file(copy).unwrap();
    drop(place);
    assert_eq!(project.read("a.txt"), NEW);
    project.assert_no_traces();
}

/// A later file of the call fails, and meanwhile somebody has gone on from the new text.
#[test]
fn a_file_that_somebody_changed_after_the_save_is_not_put_back() {
    // With a file beside it, as a new file, and in place.
    let mut ways = vec![(0o755, "a.txt"), (0o755, "new.txt")];
    ways.extend((!is_root()).then_some((0o555, "a.txt")));
    for (mode, name) in ways {
        let project = Project::new();
        let src = project.root.join("src");
        set_mode(&src, mode);
        let found = project.found(name);
        let mut place = Place::prepare(&found, NEW).unwrap();
        place.put().unwrap();
        std::fs::write(project.path(name), "theirs\n").unwrap();
        place.put_back();
        let (is_written, left) = (place.is_written, place.left.take().unwrap());
        drop(place);
        set_mode(&src, 0o755);
        assert!(is_written, "{mode:o} {name}");
        let why = format!("{name} could not be put back: somebody else has changed it meanwhile");
        assert!(left.starts_with(&why), "{left}");
        if let Some((_, copy)) = left.split_once("; its old text is in ") {
            assert_eq!(std::fs::read_to_string(copy).unwrap(), OLD);
            std::fs::remove_file(copy).unwrap();
        }
        assert_eq!(project.read(name), "theirs\n");
        let _ = std::fs::remove_file(project.path("new.txt"));
        project.assert_no_traces();
    }
}

/// Some disks cannot exchange two files.
#[test]
fn a_swap_without_an_exchange_keeps_the_old_file_too() {
    let project = Project::new();
    let folder = Folder::open(&project.root.join("src"), false).unwrap();
    let new = folder.write_beside(NEW.as_bytes(), None).unwrap();
    let old = folder.replace(&new, OsStr::new("a.txt")).unwrap();
    assert_eq!(project.read("a.txt"), NEW);
    assert_eq!(project.read(old.to_str().unwrap()), OLD);
    assert!(folder.replace(&new, OsStr::new("a.txt")).is_err());
    folder.remove(&old).unwrap();
    project.assert_no_traces();
}

#[test]
fn the_answer_warns_of_names_generators_and_new_syntax_errors() {
    let project = Project::new();
    let save = |name: &str, old: &str, new: &str| {
        std::fs::write(project.path(name), old).unwrap();
        let files = [(project.found(name), new.to_owned())];
        project.save_files(&files, &mut |_| {}).unwrap()
    };
    assert_eq!(
        save(
            "a.rs",
            "fn a() {}\n",
            "fn a() {}\n\nfn b() {\n    let = 1;\n}\n"
        ),
        ["Warning: a.rs had no syntax error before this edit and has one now, near line 4."]
    );
    let none: [&str; 0] = [];
    assert_eq!(save("a.rs", "fn a( {}\n", "fn b( {}\n"), none);
    assert_eq!(save("a.rs", "fn a( {}\n", "fn a() {}\n"), none);
    assert_eq!(save("a.txt", "fn a() {}\n", "fn a( {}\n"), none);

    let generated = save("b.txt", "// Code by gen. DO NOT EDIT.\n", "x\n");
    assert!(generated[0].contains("b.txt says that it is generated"));
    std::fs::hard_link(project.path("c.txt"), project.root.join("other.txt")).unwrap();
    let linked = save("c.txt", OLD, NEW);
    assert!(linked[0].contains("c.txt has other names"), "{linked:?}");
    assert_eq!(
        std::fs::read_to_string(project.root.join("other.txt")).unwrap(),
        OLD
    );
    assert_eq!((generated.len(), linked.len()), (1, 1));
}

/// A stopped call either leaves everything saved and reported, or changes nothing later.
#[test]
fn a_save_that_has_begun_ends_before_its_call_does() {
    let project = Project::new();
    let files = [(project.found("a.txt"), NEW.to_owned())];
    let call = Call::default();
    let is_over = call.0.clone();
    std::thread::scope(|scope| {
        let mut call = Some(call);
        let progress = ToolProgress::heard_by(vec![project.written.clone()]);
        let saved = save(&files, None, &progress, &is_over, &mut |step| {
            if step == Step::Rename {
                let (call, project) = (call.take(), &project);
                scope.spawn(move || {
                    drop(call);
                    assert_eq!(project.read("a.txt"), NEW);
                    assert_eq!(project.reported(), [project.path("a.txt")]);
                });
                // Time for the thread to drop the call too early.
                std::thread::sleep(Duration::from_millis(50));
            }
        });
        assert_eq!(saved, Ok(vec![]));
    });

    let files = [(project.found("b.txt"), NEW.to_owned())];
    let saved = save(
        &files,
        None,
        &ToolProgress::default(),
        &is_over,
        &mut |_| {},
    );
    let error = saved.unwrap_err().to_string();
    assert_eq!(error, "the call was stopped; nothing was written");
    assert_eq!(project.read("b.txt"), OLD);
    project.assert_no_traces();
}

#[test]
fn what_a_crash_left_goes_with_a_later_save() {
    let project = Project::new();
    let made = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let old = format!(".ocean-save-{}-1", made - 11 * 60);
    let young = format!(".ocean-save-{}-2", made - 60);
    let own = ".ocean-save-me".to_owned();
    for name in [&old, &young, &own] {
        std::fs::write(project.path(name), "part").unwrap();
    }
    project.save(&["a.txt"], |_| {}).unwrap();
    let names = Project::names_in(&project.root.join("src"));
    let mut expected = [&*young, &*own, "a.txt", "b.txt", "c.txt"];
    expected.sort_unstable();
    assert_eq!(names, expected);
}

/// The tools that list files do not show the file of a save that goes on.
#[tokio::test]
async fn the_file_beside_the_target_is_in_no_answer() {
    use crate::tools::{glob_tool::GlobTool, grep::GrepTool, ls::LsTool};
    use crate::types::AgentTool;
    let project = Project::new();
    std::fs::write(project.path(".ocean-save-9999999999-1"), OLD).unwrap();
    let cwd = || project.root.clone();
    let args = serde_json::json!({"path": "src", "pattern": "old text"});
    let every = serde_json::json!({"pattern": "src/*"});
    let answers = [
        LsTool::for_cwd(cwd()).execute("", args.clone()).await,
        GrepTool::for_cwd(cwd()).execute("", args).await,
        GlobTool::for_cwd(cwd()).execute("", every).await,
    ];
    for answer in answers {
        let answer = answer.unwrap();
        let text = answer.content[0].as_text().unwrap();
        assert!(text.contains("a.txt"), "{text}");
        assert!(!text.contains("ocean-save"), "{text}");
    }
}
