//! What the installed version of a native CLI can do, read from its own `--version`
//! and `--help`. Both start no turn and need no account.
//!
//! [`native_cli_abilities`] never waits: it returns what is known and lets a thread
//! ask the program. A program that hangs is stopped at the deadline of that thread.

use std::{
    collections::{BTreeSet, HashMap},
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock, PoisonError},
    thread,
    time::{Duration, Instant, SystemTime},
};

use crate::native_cli::{bounded_cli_output, STATUS_DEADLINE, STATUS_OUTPUT_LIMIT};

/// A changed file is asked at once. An unchanged one is asked again after this
/// time, because it can be a wrapper around a program that updates itself: the
/// `agy` of Homebrew is one. A program that gave no answer rests as long.
const STANDS_FOR: Duration = Duration::from_secs(10 * 60);

/// Whether the help of the installed version names what these need.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct NativeAbilities {
    pub version: Option<String>,
    /// Go on with a conversation of its own.
    pub resume: bool,
    /// Stop after a number of steps.
    pub step_limit: bool,
    pub effort: bool,
    /// Use MCP servers.
    pub tool_server: bool,
    /// Read one message after another in one run.
    pub many_messages: bool,
    /// Let another program answer before it acts (Agent Client Protocol).
    pub asks_first: bool,
    /// The options, with their dashes, and the commands in the help.
    #[serde(skip)]
    names: BTreeSet<String>,
}

impl NativeAbilities {
    /// `None` when `help` lists no option: then it is not a help that Ocean can read.
    pub fn from_help(version: Option<String>, help: &str) -> Option<Self> {
        let names = names_in(help);
        if !names.iter().any(|name| name.starts_with("--")) {
            return None;
        }
        let named = |name| names.contains(name);
        Some(Self {
            version,
            resume: named("--resume") || named("--conversation"),
            step_limit: named("--max-turns"),
            effort: named("--effort"),
            tool_server: named("mcp"),
            many_messages: named("--input-format"),
            asks_first: named("acp"),
            names,
        })
    }

    /// Whether the help lists `option`, such as `--resume`.
    pub fn names(&self, option: &str) -> bool {
        self.names.contains(option)
    }
}

/// The options and commands that a help lists, with their aliases. One that only a
/// description mentions does not count.
fn names_in(help: &str) -> BTreeSet<String> {
    // Descriptions on a line of their own are indented further than any entry.
    const DEEPEST_ENTRY: usize = 8;
    let mut names = BTreeSet::new();
    let mut in_commands = false;
    for line in help.lines() {
        let entry = line.trim_start();
        let indent = line.len() - entry.len();
        if indent == 0 {
            if !entry.is_empty() {
                in_commands = entry.trim_end().to_lowercase().ends_with("commands:");
            }
            continue;
        }
        if indent <= DEEPEST_ENTRY {
            let listed = entry.split("  ").next().unwrap_or_default();
            let mut words = listed.split([' ', ',', '=']);
            if entry.starts_with('-') {
                names.extend(words.filter(|w| w.starts_with('-')).map(str::to_owned));
            } else if in_commands {
                names.extend(words.next().map(str::to_owned));
            }
        }
        for lead in ["[alias: ", "[aliases: "] {
            if let Some((aliases, _)) = entry
                .split_once(lead)
                .and_then(|(_, rest)| rest.split_once(']'))
            {
                names.extend(aliases.split(',').map(|alias| alias.trim().to_owned()));
            }
        }
    }
    names
}

/// The first line of what `--version` printed, safe to show.
pub fn native_cli_version(stdout: &[u8]) -> Option<String> {
    let version: String = String::from_utf8_lossy(stdout)
        .lines()
        .next()?
        .chars()
        .filter(|c| c.is_ascii_graphic() || *c == ' ')
        .take(80)
        .collect();
    (!version.trim().is_empty()).then_some(version)
}

struct Reading {
    modified: SystemTime,
    asked_at: Instant,
    abilities: Option<NativeAbilities>,
}

fn readings() -> &'static Mutex<HashMap<PathBuf, Reading>> {
    static READINGS: OnceLock<Mutex<HashMap<PathBuf, Reading>>> = OnceLock::new();
    READINGS.get_or_init(Mutex::default)
}

/// What the program at `executable` can do, `None` while Ocean does not know. It
/// looks at the file, but never waits for the program.
pub fn native_cli_abilities(executable: &Path) -> Option<NativeAbilities> {
    abilities_within(executable, STANDS_FOR, STATUS_DEADLINE)
}

fn abilities_within(
    executable: &Path,
    stands_for: Duration,
    deadline: Duration,
) -> Option<NativeAbilities> {
    if !cfg!(unix) {
        return None;
    }
    let file = executable.canonicalize().ok()?;
    let modified = file.metadata().ok()?.modified().ok()?;
    let mut readings = readings().lock().unwrap_or_else(PoisonError::into_inner);
    let last = readings.get(&file).filter(|last| last.modified == modified);
    let known = last.and_then(|last| last.abilities.clone());
    if last.is_some_and(|last| last.asked_at.elapsed() < stands_for) {
        return known;
    }
    let reading = Reading {
        modified,
        asked_at: Instant::now(),
        abilities: known.clone(),
    };
    readings.insert(file.clone(), reading);
    drop(readings);
    // The path as it was found: a program can go by the name it is started with.
    let executable = executable.to_owned();
    let reader = thread::Builder::new().name("native-abilities".into());
    // Without a thread, the next caller after `stands_for` tries again.
    let _ = reader.spawn(move || {
        let Some(abilities) = ask(&executable, deadline) else {
            return;
        };
        let mut readings = self::readings()
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(reading) = readings
            .get_mut(&file)
            .filter(|reading| reading.modified == modified)
        {
            reading.abilities = Some(abilities);
        }
    });
    known
}

fn ask(executable: &Path, deadline: Duration) -> Option<NativeAbilities> {
    let answer = |option| match bounded_cli_output(executable, &[option], deadline) {
        Ok((true, stdout, stderr)) => Some((stdout, stderr)),
        _ => None,
    };
    let (mut help, stderr) = answer("--help")?;
    // `agy` prints its help as an error.
    help.extend(stderr);
    if help.len() as u64 >= STATUS_OUTPUT_LIMIT {
        // Cut off: a missing option would say nothing.
        return None;
    }
    let version = answer("--version").and_then(|(stdout, _)| native_cli_version(&stdout));
    NativeAbilities::from_help(version, &String::from_utf8_lossy(&help))
}

#[cfg(test)]
mod tests {
    use super::*;

    const GROK: &str = include_str!("../tests/fixtures/grok_1.0.116_help.txt");
    const AGY: &str = include_str!("../tests/fixtures/agy_1.6.1_help.txt");
    /// The layout of Cursor's help. Not its text: it is not installed here.
    const COMMANDER: &str = "\
Usage: agent [options] [command] [prompt...]

Options:
  -v, --version              output the version number
  -p, --print                Print the answer, for example with
                             --output-format json
  --output-format <format>   text | json | stream-json (default: \"text\")
  --resume [chatId]          Go on with a chat

Commands:
  mcp                        Manage MCP servers
  status|whoami              Say who is signed in
";

    fn read(help: &str) -> NativeAbilities {
        NativeAbilities::from_help(Some("1.0".into()), help).unwrap()
    }

    #[test]
    fn the_help_of_each_program_says_what_it_can_do() {
        let abilities = |help| serde_json::to_value(read(help)).unwrap();
        assert_eq!(
            abilities(GROK),
            serde_json::json!({
                "version": "1.0", "resume": true, "step_limit": true, "effort": true,
                "tool_server": true, "many_messages": false, "asks_first": false,
            })
        );
        assert_eq!(
            abilities(AGY),
            serde_json::json!({
                "version": "1.0", "resume": true, "step_limit": false, "effort": true,
                "tool_server": true, "many_messages": true, "asks_first": true,
            })
        );
        assert_eq!(
            abilities(COMMANDER),
            serde_json::json!({
                "version": "1.0", "resume": true, "step_limit": false, "effort": false,
                "tool_server": true, "many_messages": false, "asks_first": false,
            })
        );
    }

    #[test]
    fn only_what_a_help_lists_is_named() {
        let grok = read(GROK);
        for option in ["-r", "--resume", "--effort", "--ref", "--max-turns"] {
            assert!(grok.names(option), "{option}");
        }
        // Mentioned as aliases of Claude Code, and in an example.
        for option in ["--allowedTools", "--fork-sessions", "--input-format", ""] {
            assert!(!grok.names(option), "{option}");
        }
        let without = GROK.replace("-r, --resume [<SESSION_ID_OR_TITLE>]", "--old");
        assert!(!read(&without).resume, "a description names it still");
        let agy = AGY
            .lines()
            .filter(|line| !line.starts_with("  --output-format"));
        let agy = agy.collect::<Vec<_>>().join("\n");
        assert!(agy.contains("requires --output-format"));
        assert!(!read(&agy).names("--output-format"));
        assert!(read(COMMANDER).names("-p"));
        for text in ["", "Welcome to the new grok", "error: no option --help"] {
            assert_eq!(NativeAbilities::from_help(None, text), None, "{text}");
        }
    }

    #[cfg(unix)]
    mod programs {
        use super::super::*;
        use crate::native_cli::tests::{script, spawn_lock};
        use std::fs;

        const LIMIT: Duration = Duration::from_secs(60);
        const HOUR: Duration = Duration::from_secs(60 * 60);

        /// A program that writes down each start.
        fn program(path: &Path, version: &str, help: &str) {
            let folder = path.parent().unwrap().display();
            script(
                path,
                &format!(
                    "echo \"$*\" >> '{folder}/starts'
case \"$*\" in
    --version) echo '{version}' ;;
    --help) {help} ;;
    *) exit 9 ;;
esac"
                ),
            );
        }

        fn starts(folder: &Path) -> usize {
            let starts = fs::read_to_string(folder.join("starts")).unwrap_or_default();
            starts.lines().count()
        }

        /// Asks until `done` likes the answer, with the deadline of a real reading.
        fn until(
            path: &Path,
            stands_for: Duration,
            done: impl Fn(&NativeAbilities) -> bool,
        ) -> NativeAbilities {
            let started = Instant::now();
            loop {
                match abilities_within(path, stands_for, LIMIT) {
                    Some(abilities) if done(&abilities) => return abilities,
                    _ => assert!(started.elapsed() < LIMIT, "no such answer"),
                }
                thread::sleep(Duration::from_millis(10));
            }
        }

        #[test]
        fn a_version_is_read_once_and_again_when_the_file_changes() {
            let _spawn = spawn_lock();
            let folder = tempfile::tempdir().unwrap();
            let grok = folder.path().join("grok");
            program(&grok, "grok 1.0", "echo '  --resume  Go on' >&2");
            assert_eq!(abilities_within(&grok, HOUR, LIMIT), None);
            let abilities = until(&grok, HOUR, |_| true);
            assert_eq!(abilities.version.as_deref(), Some("grok 1.0"));
            assert!(abilities.resume && !abilities.effort);
            for _ in 0..3 {
                assert_eq!(native_cli_abilities(&grok), Some(abilities.clone()));
            }
            assert_eq!(starts(folder.path()), 2);

            program(&grok, "grok 2.0", "echo '  --effort  Think'");
            let changed = fs::File::options().write(true).open(&grok).unwrap();
            let later = SystemTime::now() + Duration::from_secs(5);
            changed.set_modified(later).unwrap();
            drop(changed);
            assert_eq!(
                abilities_within(&grok, HOUR, LIMIT),
                None,
                "the old version says nothing about the new one"
            );
            let abilities = until(&grok, HOUR, |_| true);
            assert_eq!(abilities.version.as_deref(), Some("grok 2.0"));
            assert!(abilities.effort && !abilities.resume);
            assert_eq!(starts(folder.path()), 4);
        }

        #[test]
        fn a_program_behind_an_unchanged_wrapper_is_asked_again_later() {
            let _spawn = spawn_lock();
            let folder = tempfile::tempdir().unwrap();
            let agy = folder.path().join("agy");
            let options = folder.path().join("options");
            let help = format!("cat '{}'", options.display());
            program(&agy, "1.6", &help);
            fs::write(&options, "  --add-dir  Folder").unwrap();
            assert!(!until(&agy, HOUR, |_| true).effort);
            fs::write(&options, "  --effort  Think").unwrap();
            let stale = abilities_within(&agy, Duration::ZERO, LIMIT);
            assert!(!stale.unwrap().effort, "it stands until the new answer");
            until(&agy, HOUR, |abilities| abilities.effort);
        }

        #[test]
        fn a_program_that_hangs_or_says_too_much_is_not_waited_for() {
            let _spawn = spawn_lock();
            let folder = tempfile::tempdir().unwrap();
            let grok = folder.path().join("grok");
            let go = folder.path().join("go");
            let waits = format!(
                "for i in $(seq 600); do [ -e '{}' ] && break; sleep 0.1; done
        echo '  --resume  Go on'",
                go.display()
            );
            program(&grok, "grok 1.0", &waits);
            assert_eq!(abilities_within(&grok, HOUR, LIMIT), None);
            assert_eq!(abilities_within(&grok, HOUR, LIMIT), None);
            fs::write(&go, "").unwrap();
            assert!(until(&grok, HOUR, |_| true).resume);

            program(&grok, "grok 1.0", "sleep 30");
            let started = Instant::now();
            assert_eq!(ask(&grok, Duration::from_millis(50)), None);
            assert!(started.elapsed() < Duration::from_secs(30));

            let long = "echo '  --resume  Go on'; head -c 40000 /dev/zero | tr '\\0' x";
            program(&grok, "grok 1.0", long);
            assert_eq!(ask(&grok, LIMIT), None);
        }
    }
}
