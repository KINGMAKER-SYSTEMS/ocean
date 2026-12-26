//! Commands that run as jobs, with a host that keeps them in memory. What the
//! daemon's host saves is tested there.
#![cfg(unix)]

use std::collections::VecDeque;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use ocean_protocol::{
    AssistantMessage, AssistantMessageEvent, AssistantMessageEventStream, Content, Context,
    Message, Model, Provider, StopReason, StreamOptions, Usage,
};
use ocean_runtime::jobs::{runner, Runner, Stream};
use ocean_runtime::tools::{bash::BashTool, wait_for::WaitForTool};
use ocean_runtime::{AgentConfig, AgentEvent, AgentTool, AgentToolResult, SteeringMessage};
use serde_json::{json, Value};

mod memory_jobs;

use memory_jobs::Host;

/// This program in the role of a runner. It passes when it is only a test.
#[test]
fn the_runner() {
    runner::run_if_job(std::env::args_os().skip_while(|word| word != runner::ROLE));
}

fn this_program() -> Runner {
    let arguments = ["--exact", "the_runner", "--nocapture", "--"];
    Runner {
        program: std::env::current_exe().unwrap(),
        arguments: arguments.map(Into::into).to_vec(),
    }
}

/// A host whose commands this program watches.
fn new_host() -> Arc<Host> {
    Host::new(this_program())
}

fn send(host: &Host, text: &str) {
    let (id, text) = ("1".into(), text.into());
    host.inbox.push(SteeringMessage { id, text }).unwrap();
}

/// Stop a job that went on, and wait for its end.
async fn end(host: &Host, number: i64) {
    let ended = host.ended(number);
    host.folder(number).stop().unwrap();
    in_time("the end of a job", ended.cancelled()).await;
}

async fn in_time<T>(what: &str, work: impl Future<Output = T>) -> T {
    let done = tokio::time::timeout(Duration::from_secs(60), work).await;
    done.unwrap_or_else(|_| panic!("timed out waiting for {what}"))
}

fn text(result: &AgentToolResult) -> &str {
    result.content[0].as_text().unwrap()
}

async fn wait_for_file(path: &Path) -> String {
    in_time("a file", async {
        loop {
            match std::fs::read_to_string(path) {
                Ok(text) if text.ends_with('\n') => return text,
                _ => tokio::time::sleep(Duration::from_millis(10)).await,
            }
        }
    })
    .await
}

/// What `ps` says about a process: nothing for one that is gone, and `Z` for one that
/// has ended and still has its id.
fn state_of(pid: &str) -> String {
    let mut state = Command::new("ps");
    state.args(["-o", "stat=", "-p", pid.trim()]);
    String::from_utf8(state.output().unwrap().stdout).unwrap()
}

fn is_alive(pid: &str) -> bool {
    let state = state_of(pid);
    !state.is_empty() && !state.starts_with('Z')
}

async fn wait_until_gone(pid: &str) {
    in_time("the end of a process", async {
        while is_alive(pid) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
}

#[tokio::test]
async fn a_command_that_ends_in_its_call_gives_the_same_result_as_without_a_job() {
    let folder = tempfile::tempdir().unwrap();
    let folder = folder.path().canonicalize().unwrap();
    let host = new_host();
    let plain = BashTool::for_cwd(folder.clone()).with_argv_mode();
    let with_jobs = BashTool::for_cwd(folder)
        .with_argv_mode()
        .with_jobs(host.clone());
    for args in [
        json!({"command": "pwd; echo careful >&2; exit 3"}),
        json!({"command": "read line; echo \"[$line]\""}),
        json!({"command": "false | cat"}),
        json!({"command": "python3 -c 'import sys; sys.exit(-1)'"}),
        json!({"command": "seq 1 20000"}),
        json!({"command": "printf 'a\\0b'"}),
        json!({"command": "kill -9 $$"}),
        json!({"command": "echo early; sleep 30", "timeout_ms": 700}),
        json!({"argv": ["printf", "%s|", "a b", "$HOME"]}),
        json!({"argv": ["no-such-program-here"]}),
        json!({"command": "true", "argv": ["true"]}),
    ] {
        let expected = plain.execute("call", args.clone()).await;
        let result = with_jobs.execute("call", args.clone()).await;
        match (expected, result) {
            (Ok(expected), Ok(result)) => {
                assert_eq!(text(&result), text(&expected), "{args}");
                assert_eq!(result.details, expected.details, "{args}");
                assert!(result.goes_on.is_none(), "{args}");
            }
            (Err(expected), Err(result)) => assert_eq!(result, expected, "{args}"),
            (expected, result) => panic!("{args}: {expected:?} and {result:?}"),
        }
    }
}

/// Only a sleep that would go to the background anyway is another thing than a command.
#[tokio::test]
async fn a_long_sleep_is_a_wait_and_holds_up_nothing_that_comes_after_it() {
    let begun = Instant::now();
    for woken in [true, false] {
        let host = new_host();
        host.woken.set(woken).unwrap();
        let bash = BashTool::new().with_argv_mode().with_jobs(host.clone());
        for args in [
            json!({"command": "sleep 300"}),
            json!({"command": "sleep 5m", "timeout_ms": 120_000}),
            json!({"argv": ["sleep", "300"]}),
        ] {
            let result = bash.execute("call", args.clone()).await.unwrap();
            assert_eq!(text(&result), "wait_for 5 min 0 s", "{args}");
        }
        assert_eq!(host.waits.lock().unwrap().len(), 3);
        // This one is a clock beside other work.
        let args = json!({"command": "sleep 300", "background": true});
        let result = bash.execute("call", args).await.unwrap();
        assert!(text(&result).contains("job 1 runs in the background"));
        end(&host, 1).await;

        let args = json!({"command": "sleep 1; echo done"});
        let result = bash.execute("call", args).await.unwrap();
        assert_eq!(text(&result), "done\n\n[exit 0]");
        let args = json!({"command": "sleep 300; echo done", "timeout_ms": 500});
        let error = bash.execute("call", args).await.unwrap_err();
        assert!(
            error.starts_with("command timed out after 500ms"),
            "{error}"
        );
        assert_eq!(host.waits.lock().unwrap().len(), 3);
    }

    let host = new_host();
    host.woken.set(true).unwrap();
    let bash = BashTool::new().with_jobs(host.clone());
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("file");
    // The rest of the command is not lost.
    let command = format!("sleep 121; echo done > {}", file.display());
    let result = bash.execute("call", json!({ "command": command }));
    let result = result.await.unwrap();
    assert!(text(&result).contains("begins with a long sleep"));
    assert!(result.goes_on.is_some_and(|goes_on| goes_on.cut_off));
    assert!(host.folder(1).is_running() && host.waits.lock().unwrap().is_empty());
    end(&host, 1).await;
    assert!(begun.elapsed() < Duration::from_secs(60));
}

/// Every request carries the definition: 850 bytes, or about 210 tokens.
#[test]
fn the_definition_of_the_wait_is_short() {
    for woken in [true, false] {
        let host = new_host();
        host.woken.set(woken).unwrap();
        let tool = WaitForTool::new(host, PathBuf::from("/"));
        let ends = tool.description().contains("your turn ends here");
        assert_eq!(ends, woken);
        let bytes =
            tool.name().len() + tool.description().len() + tool.parameters().to_string().len();
        assert!(bytes < 860, "{bytes}");
    }
}

/// What leaves this computer needs a yes.
#[test]
fn a_wait_says_what_there_is_and_asks_before_it_asks_others() {
    let host = new_host();
    host.woken.set(true).unwrap();
    let tool = WaitForTool::new(host, "/".into());
    let what = &tool.parameters()["properties"]["what"];
    let all = json!(["job", "line", "file", "url", "checks", "time"]);
    assert_eq!(what["enum"], all);
    let said = what["description"].as_str().unwrap();
    assert!(said.starts_with("job: it ends. line: a file "), "{said}");
    for (what, asks) in [
        ("job", None),
        ("line", None),
        ("file", None),
        ("url", Some("wait_for url")),
        ("checks", Some("wait_for checks")),
        ("time", None),
        ("moon", None),
    ] {
        let asked = tool.permission_for(&json!({ "what": what }));
        assert_eq!(asked.as_deref(), asks, "{what}");
    }
}

/// It is not told to end its turn, because nothing would begin the next one.
#[tokio::test]
async fn a_chat_that_does_not_go_on_by_itself_is_told_how_to_wait_for_a_job() {
    for woken in [None, Some(true), Some(false)] {
        let host = new_host();
        if let Some(woken) = woken {
            host.woken.set(woken).unwrap();
        }
        let bash = BashTool::new().with_jobs(host.clone());
        let args = json!({"command": "sleep 60", "background": true});
        let result = bash.execute("call", args).await.unwrap();
        let ends = text(&result).contains("end your turn");
        let waits = text(&result).contains("call `wait_for` with job 1");
        assert_eq!((ends, waits), (woken != Some(false), woken == Some(false)));
        end(&host, 1).await;
    }
}

#[tokio::test]
async fn a_message_lets_a_command_go_on_and_a_short_one_end() {
    let host = new_host();
    let bash = BashTool::new().with_jobs(host.clone());
    send(&host, "stop that, look here");
    // On a busy computer the first start can take longer than the message waits.
    let short = async {
        loop {
            let short = bash.execute("call", json!({"command": "echo done"})).await;
            let short = short.unwrap();
            if short.goes_on.is_none() {
                return text(&short).to_owned();
            }
        }
    };
    let short = in_time("a short command that ends in its call", short).await;
    assert_eq!(short, "done\n\n[exit 0]");
    let number = host.next.load(Ordering::SeqCst);

    // A time limit of its own does not hold the message back.
    let begin = Instant::now();
    let args = json!({"command": "echo first; sleep 60; echo last", "timeout_ms": 300_000});
    let result = bash.execute("call", args).await.unwrap();
    assert!(
        begin.elapsed() < Duration::from_secs(10),
        "{:?}",
        begin.elapsed()
    );
    let log = host.folder(number).path().join("out");
    let shown = text(&result);
    let expected = format!(
        "\n[the person sent a message; the command goes on in the background as job {number};"
    );
    assert!(shown.contains(&expected), "{shown}");
    assert!(shown.contains(log.to_str().unwrap()), "{shown}");
    let goes_on = result.goes_on.unwrap();
    assert!(goes_on.cut_off && !goes_on.ended.is_cancelled());
    assert_eq!(result.details["job"], number);
    assert_eq!(wait_for_file(&log).await, "first\n");
    end(&host, number).await;
}

/// The clock of the call is a test clock, which the command does not know of.
#[tokio::test(start_paused = true)]
async fn a_command_without_a_limit_of_its_own_goes_on_after_two_minutes() {
    let host = new_host();
    let bash = BashTool::new().with_jobs(host.clone());
    let begin = tokio::time::Instant::now();
    for (number, limit) in [(1, None), (2, Some(120_000))] {
        let args = json!({"command": "sleep 60", "timeout_ms": limit});
        let result = bash.execute("call", args).await.unwrap();
        let expected = format!(
            "[still running after 2 minutes; it goes on in the background as job {number}; "
        );
        assert!(text(&result).starts_with(&expected), "{}", text(&result));
        assert!(result.goes_on.unwrap().cut_off);
        let waited = begin.elapsed().as_secs() / number as u64;
        assert!((120..125).contains(&waited), "{waited}");
    }
}

#[tokio::test]
async fn a_job_runs_from_the_start_when_it_is_asked_to_and_keeps_its_limit() {
    let host = new_host();
    let bash = BashTool::new().with_jobs(host.clone());
    let args = json!({"command": "sleep 0.5; echo done", "background": true});
    let result = bash.execute("call", args).await.unwrap();
    assert!(text(&result).starts_with("[job 1 runs in the background; "));
    assert!(!result.goes_on.unwrap().cut_off);
    in_time("the end", host.ended(1).cancelled()).await;
    let end = host.folder(1).exit().unwrap();
    let result = ocean_runtime::jobs::text::ending(Some(&end));
    assert_eq!(result, "ended: exit 0");
    assert_eq!(host.folder(1).read(Stream::Out, 0, 100).bytes, b"done\n");

    let args = json!({"command": "sleep 60", "background": true, "timeout_ms": 300});
    bash.execute("call", args).await.unwrap();
    in_time("the limit", host.ended(2).cancelled()).await;
    let end = host.folder(2).exit().unwrap();
    let ending = ocean_runtime::jobs::text::ending(Some(&end));
    assert_eq!(ending, "was killed, because its time was up");
}

#[tokio::test]
async fn what_a_shell_leaves_behind_goes_on_and_can_be_stopped() {
    let host = new_host();
    let bash = BashTool::new().with_jobs(host.clone());
    let pid = host.temp.path().join("pid");
    // Its output is closed, so only its session tells that it is there.
    let shell = host.temp.path().join("shell");
    let command = format!(
        "sleep 60 >/dev/null 2>&1 & echo $! > '{}'; echo $$ > '{}'; echo ready; exit 4",
        pid.display(),
        shell.display()
    );
    // The limit is for the command, and this server is what it leaves behind.
    let args = json!({"command": command, "timeout_ms": 4_000});
    let result = bash.execute("call", args).await;
    let result = result.unwrap();
    let expected = "ready\n\n[exit 4; a background process is still running as job 1; ";
    assert!(text(&result).starts_with(expected), "{}", text(&result));
    assert_eq!(result.details, json!({"job": 1, "exit_code": 4}));
    assert!(
        !result.goes_on.unwrap().cut_off,
        "the command itself is done"
    );
    let pid = wait_for_file(&pid).await;
    tokio::time::sleep(Duration::from_millis(4_200)).await;
    assert!(is_alive(&pid));
    // Not reaped, so the system gives the id of the session to nobody else.
    let shell = wait_for_file(&shell).await;
    assert!(state_of(&shell).starts_with('Z'), "{}", state_of(&shell));
    end(&host, 1).await;
    wait_until_gone(&pid).await;
}

/// Only the runner knows the command, so nothing can be left when it is asked to end.
#[tokio::test]
async fn a_stop_reaches_everything_that_the_command_started() {
    let host = new_host();
    let bash = BashTool::new().with_jobs(host.clone());
    let pid = host.temp.path().join("pid");
    let command = format!(
        "trap '' TERM HUP INT; (set -m; sleep 60 & echo $! > '{}'); sleep 60",
        pid.display()
    );
    let args = json!({"command": command, "background": true});
    bash.execute("call", args).await.unwrap();
    let pid = wait_for_file(&pid).await;
    end(&host, 1).await;
    assert!(!is_alive(&pid));
}

#[tokio::test]
async fn only_a_tool_with_jobs_offers_them() {
    let host = new_host();
    for argv_mode in [false, true] {
        let bash = || match argv_mode {
            true => BashTool::new().with_argv_mode(),
            false => BashTool::new(),
        };
        let plain = bash().parameters();
        let mut with_jobs = bash().with_jobs(host.clone()).parameters();
        assert!(plain["properties"].get("background").is_none());
        let properties = with_jobs["properties"].as_object_mut().unwrap();
        assert_eq!(properties.remove("background").unwrap()["type"], "boolean");
        let limit = properties["timeout_ms"].take();
        assert!(limit.get("default").is_none(), "models would fill it in");
        properties["timeout_ms"] = plain["properties"]["timeout_ms"].clone();
        assert_eq!(with_jobs, plain);
    }
}

/// Gives one prepared answer per round and keeps what it was asked.
struct Script {
    answers: Mutex<VecDeque<(Vec<Content>, StopReason)>>,
    asked: Mutex<Vec<Vec<Message>>>,
}

#[async_trait]
impl Provider for Script {
    async fn stream(
        &self,
        _: &Model,
        context: &Context,
        _: &StreamOptions,
    ) -> ocean_protocol::Result<AssistantMessageEventStream> {
        self.asked.lock().unwrap().push(context.messages.clone());
        let (content, reason) = self.answers.lock().unwrap().pop_front().unwrap();
        let message = AssistantMessage {
            content,
            api: "mock".into(),
            provider: "mock".into(),
            model: "mock".into(),
            usage: Usage::default(),
            stop_reason: reason,
            error_message: None,
            native_run: None,
            timestamp: 0,
        };
        let done = AssistantMessageEvent::Done { reason, message };
        Ok(Box::pin(futures::stream::iter([Ok(done)])))
    }
}

fn call(id: &str, arguments: Value) -> Content {
    Content::ToolCall {
        id: id.into(),
        name: "bash".into(),
        arguments,
        thought_signature: None,
    }
}

fn shown(message: &Message) -> String {
    let content = match message {
        Message::User { content, .. } => content,
        Message::Assistant(assistant) => &assistant.content,
        Message::ToolResult(result) => &result.content,
    };
    let texts = content.iter().filter_map(Content::as_text);
    texts.collect()
}

/// The next command of the same step may need the one before it to be done.
#[tokio::test]
async fn a_message_is_read_while_the_command_goes_on_and_the_rest_of_the_step_waits() {
    let host = new_host();
    let touched = host.temp.path().join("touched");
    let touch = format!("touch '{}'", touched.display());
    let script = Arc::new(Script {
        answers: Mutex::new(VecDeque::from([
            (
                vec![
                    call("long", json!({"command": "echo begun; sleep 60"})),
                    call("next", json!({ "command": touch })),
                ],
                StopReason::ToolUse,
            ),
            (vec![Content::text("I see")], StopReason::Stop),
        ])),
        asked: Mutex::default(),
    });
    let mut config = AgentConfig::new(Model::anthropic_claude_sonnet_4_6(), "test")
        .with_session_id("chat")
        .with_provider(script.clone())
        .with_steering(host.inbox.clone())
        .with_tools(vec![Arc::new(BashTool::new().with_jobs(host.clone()))]);
    config.jobs = Some(host.clone());
    let (tx, mut events) = tokio::sync::mpsc::unbounded_channel();
    let run = tokio::spawn(async move {
        ocean_runtime::run_agent(&config, Message::user_text("go"), Some(tx)).await
    });
    let mut sent = None;
    let mut read = None;
    while let Some(event) = in_time("the turn", events.recv()).await {
        match event {
            // Its output is shown while it runs, as without a job.
            AgentEvent::ToolOutput { chunk, .. } if sent.is_none() => {
                assert_eq!(chunk, "begun\n");
                *host.news.lock().unwrap() = Some(Message::runtime_note("job 7 is done"));
                send(&host, "what are you doing?");
                sent = Some(Instant::now());
            }
            AgentEvent::SteeringDelivered { .. } => read = Some(Instant::now()),
            _ => {}
        }
    }
    run.await.unwrap().unwrap();
    let took = read.unwrap() - sent.unwrap();
    assert!(took < Duration::from_secs(5), "the message waited {took:?}");
    assert!(!touched.exists());

    let last: Vec<_> = {
        let asked = script.asked.lock().unwrap();
        asked[1].iter().map(shown).collect()
    };
    let [_, _, long, next, note, message] = &last[..] else {
        panic!("{last:?}");
    };
    assert!(
        long.contains("goes on in the background as job 1"),
        "{long}"
    );
    assert!(next.starts_with("not started: "), "{next}");
    assert_eq!(note, "[Ocean runtime: job 7 is done]");
    assert_eq!(message, "what are you doing?");
    end(&host, 1).await;
}

/// The file of this program can be gone after an update.
#[tokio::test]
async fn a_command_runs_without_a_job_when_there_is_no_runner() {
    let host = Host::new(Runner {
        program: "/no/such/program".into(),
        arguments: Vec::new(),
    });
    let folder = host.temp.path().canonicalize().unwrap();
    let bash = BashTool::for_cwd(folder.clone()).with_jobs(host.clone());
    let command = "pwd; false | cat";
    let result = bash.execute("call", json!({ "command": command })).await;
    let plain = BashTool::for_cwd(folder);
    let expected = plain.execute("call", json!({ "command": command })).await;
    let (result, expected) = (result.unwrap(), expected.unwrap());
    assert!(result.goes_on.is_none());
    assert_eq!(text(&result), text(&expected));
}

/// A program named by a path that is not there has no shell to say so.
#[tokio::test]
async fn a_command_that_cannot_start_says_why() {
    let host = new_host();
    let folder = host.temp.path().join("gone");
    std::fs::create_dir(&folder).unwrap();
    let bash = BashTool::for_cwd(PathBuf::from(&folder)).with_jobs(host.clone());
    std::fs::remove_dir(&folder).unwrap();
    let error = bash.execute("call", json!({"command": "true"})).await;
    assert!(error.unwrap_err().starts_with("spawn: "));
}
