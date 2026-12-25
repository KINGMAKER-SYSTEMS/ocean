//! What the programs of two plans say about their limits. Their requests do not pass
//! Ocean, so no header tells it.
//!
//! `agy` prints its quota groups with what remains of each window. The JSON of `grok
//! usage` is not documented: Ocean reads the billing record of Grok's own source
//! (`xai-org/grok-build`, `extensions/billing.rs`), and anything else is no reading.

use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Duration;

use chrono::DateTime;
use ocean_core::usage_answers::{LimitWindow, LoginLimits};
use ocean_protocol::{now_ms, window_seconds};
use ocean_providers::{native_cli_executable_with, ProviderId};
use ocean_spawn::{command, Group, Purpose};
use serde_json::Value;
use tokio::io::AsyncReadExt as _;
use tokio::time::Instant;

/// A program asks its provider each time, so it starts this seldom at most.
const FRESH: Duration = Duration::from_secs(5 * 60);
/// Tests wait longer: a loaded machine can take seconds to start a script.
const TIME_LIMIT: Duration = Duration::from_secs(if cfg!(test) { 60 } else { 15 });
const OUTPUT_LIMIT: u64 = 256 * 1024;

type Windows = Result<Vec<LimitWindow>, String>;
type Program = (ProviderId, fn(&Value, i64) -> Option<Vec<LimitWindow>>);

static PROGRAMS: [Program; 2] = [
    (ProviderId::Antigravity, antigravity),
    (ProviderId::Grok, grok),
];

/// When a program was last asked, and what it said. The lock is held while it runs.
type Last = Arc<tokio::sync::Mutex<Option<(Instant, Windows)>>>;

/// The limits of the logins of the programs that `vars` lead to.
pub(super) async fn limits(vars: &BTreeMap<String, String>) -> Vec<LoginLimits> {
    let asked = PROGRAMS.iter().filter_map(|(provider, read)| {
        let program = native_cli_executable_with(provider, vars)?;
        let question = ask(program.clone(), *read, TIME_LIMIT);
        Some(async move {
            let (windows, problem) = match last_answer(program, question).await {
                Ok(windows) => (windows, None),
                Err(problem) => (vec![], Some(problem)),
            };
            LoginLimits {
                provider: provider.as_str().to_owned(),
                login: None,
                windows,
                problem,
            }
        })
    });
    futures::future::join_all(asked).await
}

/// What `program` said in the last five minutes, or else now.
async fn last_answer(
    program: PathBuf,
    question: impl Future<Output = Windows> + Send + 'static,
) -> Windows {
    static LAST: OnceLock<Mutex<HashMap<PathBuf, Last>>> = OnceLock::new();
    let last = {
        let all = LAST.get_or_init(Mutex::default).lock();
        let mut all = all.unwrap_or_else(PoisonError::into_inner);
        all.entry(program).or_default().clone()
    };
    // Goes on when the client hangs up, so that its next request starts nothing.
    let answer = tokio::spawn(async move {
        let mut last = last.lock().await;
        if let Some((at, said)) = &*last {
            if at.elapsed() < FRESH {
                return said.clone();
            }
        }
        let said = question.await;
        *last = Some((Instant::now(), said.clone()));
        said
    });
    answer
        .await
        .unwrap_or_else(|_| Err("Ocean could not read the answer".into()))
}

async fn ask(
    program: PathBuf,
    read: fn(&Value, i64) -> Option<Vec<LimitWindow>>,
    limit: Duration,
) -> Windows {
    let name = program.file_stem().unwrap_or_default().to_string_lossy();
    let question = format!("`{name} usage --json`");
    let mut command = command(&program, Purpose::Probe);
    command.args(["usage", "--json"]);
    // What it prints as an error can name the account.
    command.stdin(Stdio::null()).stderr(Stdio::null());
    command.stdout(Stdio::piped());
    let (mut child, mut group) =
        Group::start(&mut command.into()).map_err(|_| format!("{question} did not start"))?;
    let stdout = child.stdout.take().expect("piped above");
    let run = async {
        let mut text = Vec::new();
        stdout.take(OUTPUT_LIMIT).read_to_end(&mut text).await?;
        std::io::Result::Ok((text, child.wait().await?))
    };
    // Without an answer in time, dropping the group ends all that it started.
    let (text, status) = match tokio::time::timeout(limit, run).await {
        Err(_) => return Err(format!("{question} gave no answer in time")),
        Ok(Err(_)) => return Err(format!("{question} could not be read")),
        Ok(Ok(answer)) => answer,
    };
    group.disarm();
    if !status.success() {
        return Err(format!("{question} failed; is it signed in?"));
    }
    let answer = serde_json::from_slice(&text).ok();
    let windows = answer.and_then(|answer| read(&answer, now_ms()));
    windows.ok_or_else(|| format!("{question} did not say what is left"))
}

/// `agy usage --json`. The name of a window says which models use it: `gemini-5h`,
/// or `3p-weekly` for those of other makers.
fn antigravity(answer: &Value, read_at_ms: i64) -> Option<Vec<LimitWindow>> {
    let groups = answer.pointer("/command/data/groups")?.as_array()?;
    let buckets = groups
        .iter()
        .filter_map(|group| group["buckets"].as_array());
    let windows = buckets.flatten().filter_map(|bucket| {
        let left = bucket["remaining_fraction"].as_f64()?.clamp(0.0, 1.0);
        Some(LimitWindow {
            name: name(&bucket["id"])?,
            used_percent: (1.0 - left) * 100.0,
            // An untouched window has none yet.
            resets_at_ms: moment(&bucket["reset_time"]),
            seconds: window_seconds(bucket["window"].as_str()?),
            read_at_ms,
        })
    });
    let windows: Vec<_> = windows.collect();
    (!windows.is_empty()).then_some(windows)
}

/// `grok usage --json`: one window, a week or a month.
fn grok(answer: &Value, read_at_ms: i64) -> Option<Vec<LimitWindow>> {
    let billing = answer.get("config").unwrap_or(answer);
    let period = &billing["currentPeriod"];
    let (start, end) = (moment(&period["start"]), moment(&period["end"])?);
    let length = start.and_then(|start| u64::try_from(end - start).ok());
    let kind = period["type"].as_str()?;
    let kind = kind.strip_prefix("USAGE_PERIOD_TYPE_")?.to_lowercase();
    Some(vec![LimitWindow {
        name: name(&Value::String(kind))?,
        used_percent: billing["creditUsagePercent"]
            .as_f64()
            .filter(|share| *share >= 0.0)?,
        resets_at_ms: Some(end),
        seconds: length.map(|ms| ms / 1_000),
        read_at_ms,
    }])
}

fn moment(value: &Value) -> Option<i64> {
    let date = DateTime::parse_from_rfc3339(value.as_str()?).ok()?;
    Some(date.timestamp_millis())
}

/// The value if it is one short word.
fn name(value: &Value) -> Option<String> {
    let name = value.as_str()?;
    let plain = |byte: u8| byte.is_ascii_alphanumeric() || b"-_".contains(&byte);
    let short = (1..=40).contains(&name.len()) && name.bytes().all(plain);
    short.then(|| name.to_owned())
}

#[cfg(all(test, unix))]
pub(super) mod tests {
    use super::*;
    use std::path::Path;

    pub(in crate::usage) const AGY: &str = r#"{"command": {"data": {"groups": [
        {"name": "Gemini models", "buckets": [
            {"id": "gemini-5h", "window": "5h", "remaining_fraction": 0.75,
             "reset_time": "2126-12-25T10:00:00Z"}]},
        {"name": "Claude and GPT models", "buckets": [
            {"id": "3p-weekly", "window": "weekly", "remaining_fraction": 1},
            {"id": "of ana@example.com", "window": "5h", "remaining_fraction": 1},
            {"id": "3p-5h", "window": "5h", "remaining_fraction": "plenty"}]}
    ]}}}"#;
    const GROK: &str = r#"{"config": {"creditUsagePercent": 42.5, "currentPeriod": {
        "type": "USAGE_PERIOD_TYPE_WEEKLY",
        "start": "2126-12-20T00:00:00Z", "end": "2126-12-27T00:00:00Z"}}}"#;

    /// A stand-in for a program, which counts how often it starts.
    pub(in crate::usage) fn stand_in(folder: &Path, name: &str, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let program = folder.join(name);
        let script = format!(
            "#!/bin/sh\necho \"$@\" >> '{}'\n{body}\n",
            folder.join(format!("{name}.starts")).display()
        );
        // Another test that starts a program at this moment would keep the file open
        // for writing, and then it cannot start. A copy made by a program is closed.
        let source = folder.join(format!("{name}.sh"));
        std::fs::write(&source, script).unwrap();
        std::fs::set_permissions(&source, std::fs::Permissions::from_mode(0o700)).unwrap();
        let copied = std::process::Command::new("cp")
            .args(["-p".as_ref(), source.as_os_str(), program.as_os_str()])
            .status();
        assert!(copied.unwrap().success());
        program
    }

    pub(in crate::usage) fn prints(text: &str) -> String {
        format!("cat <<'END'\n{text}\nEND")
    }

    pub(in crate::usage) fn starts(folder: &Path, name: &str) -> String {
        std::fs::read_to_string(folder.join(format!("{name}.starts"))).unwrap_or_default()
    }

    fn only(folder: &Path) -> BTreeMap<String, String> {
        BTreeMap::from([("PATH".into(), folder.to_str().unwrap().into())])
    }

    #[tokio::test]
    async fn each_program_is_asked_once_in_five_minutes() {
        let folder = tempfile::tempdir().unwrap();
        stand_in(folder.path(), "agy", &prints(AGY));
        stand_in(folder.path(), "grok", &prints(GROK));
        let vars = only(folder.path());
        let before = now_ms();
        let (first, second) = tokio::join!(limits(&vars), limits(&vars));
        assert_eq!(first, second);
        assert_eq!(limits(&vars).await, first);
        for name in ["agy", "grok"] {
            assert_eq!(starts(folder.path(), name), "usage --json\n", "{name}");
        }

        let [agy, grok] = &first[..] else {
            panic!("{first:?}");
        };
        assert_eq!(
            (agy.provider.as_str(), &agy.problem),
            ("antigravity", &None)
        );
        let window = |name: &str, used_percent, resets_at_ms, seconds, read_at_ms| LimitWindow {
            name: name.into(),
            used_percent,
            resets_at_ms,
            seconds: Some(seconds),
            read_at_ms,
        };
        let read_at = agy.windows[0].read_at_ms;
        assert!((before..=now_ms()).contains(&read_at));
        let ten = DateTime::parse_from_rfc3339("2126-12-25T10:00:00Z").unwrap();
        let expected = [
            window(
                "gemini-5h",
                25.0,
                Some(ten.timestamp_millis()),
                18_000,
                read_at,
            ),
            window("3p-weekly", 0.0, None, 604_800, read_at),
        ];
        assert_eq!(agy.windows, expected);
        let end = DateTime::parse_from_rfc3339("2126-12-27T00:00:00Z").unwrap();
        let read_at = grok.windows[0].read_at_ms;
        let expected = [window(
            "weekly",
            42.5,
            Some(end.timestamp_millis()),
            604_800,
            read_at,
        )];
        assert_eq!(grok.windows, expected);
    }

    #[tokio::test]
    async fn a_program_that_does_not_say_it_is_a_problem_without_its_words() {
        let folder = tempfile::tempdir().unwrap();
        let cases = [
            (
                "echo 'ana@example.com is not signed in' >&2; exit 1",
                "`agy usage --json` failed; is it signed in?",
            ),
            (
                "echo '{\"usage\": 3}'",
                "`agy usage --json` did not say what is left",
            ),
            (
                "echo 'Usage limits are managed by your team.'",
                "`agy usage --json` did not say what is left",
            ),
        ];
        for (index, (body, problem)) in cases.into_iter().enumerate() {
            let folder = folder.path().join(index.to_string());
            std::fs::create_dir(&folder).unwrap();
            stand_in(&folder, "agy", body);
            let vars = only(&folder);
            let limits = [limits(&vars).await, limits(&vars).await].concat();
            assert_eq!(limits.len(), 2);
            for limits in limits {
                assert_eq!(limits.problem.as_deref(), Some(problem));
                assert_eq!(limits.windows, []);
            }
            // A failure counts as an answer too.
            assert_eq!(starts(&folder, "agy"), "usage --json\n");
        }
        assert_eq!(limits(&only(&folder.path().join("empty"))).await, []);
    }

    #[tokio::test]
    async fn a_program_that_hangs_ends_with_what_it_started() {
        let folder = tempfile::tempdir().unwrap();
        let pid = folder.path().join("pid");
        let body = format!("sleep 600 &\necho $! > '{}'\nwait", pid.display());
        let program = stand_in(folder.path(), "agy", &body);
        let limit = Duration::from_secs(3);
        let answer = ask(program, antigravity, limit).await;
        let problem = "`agy usage --json` gave no answer in time";
        assert_eq!(answer, Err(problem.into()));
        let pid: i32 = std::fs::read_to_string(pid)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        // SAFETY: signal 0 only asks whether the process exists.
        let alive = || unsafe { libc::kill(pid, 0) } == 0;
        for _ in 0..500 {
            if !alive() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("what it started goes on");
    }
}
