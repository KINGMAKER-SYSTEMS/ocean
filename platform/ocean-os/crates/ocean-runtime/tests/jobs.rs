//! Commands that run as jobs, with a host that keeps them in memory. What the
//! daemon's host saves is tested there.
#![cfg(unix)]

use std::collections::VecDeque;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use ocean_protocol::{
    AssistantMessage, AssistantMessageEvent, AssistantMessageEventStream, Content, Context,
    Message, Model, Provider, StopReason, StreamOptions, Usage,
};
use ocean_runtime::jobs::{runner, Folder, Job, JobHost, Runner, Stream};
use ocean_runtime::tools::bash::BashTool;
use ocean_runtime::{
    AgentConfig, AgentEvent, AgentTool, AgentToolResult, SteeringInbox, SteeringMessage,
};
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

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

struct Host {
    temp: tempfile::TempDir,
    next: AtomicI64,
    inbox: Arc<SteeringInbox>,
    news: Mutex<Option<Message>>,
    detached: Arc<Mutex<Vec<(i64, CancellationToken)>>>,
}

impl Host {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            temp: tempfile::tempdir().unwrap(),
            next: AtomicI64::new(1),
            inbox: Arc::default(),
            news: Mutex::default(),
            detached: Arc::default(),
        })
    }

    fn folder(&self, number: i64) -> Folder {
        Folder::at(self.temp.path().join(number.to_string()))
    }

    fn send(&self, text: &str) {
        let (id, text) = ("1".into(), text.into());
        self.inbox.push(SteeringMessage { id, text }).unwrap();
    }

    /// Stop a job that went on, and wait for its end.
    async fn end(&self, number: i64) {
        let ended = self.ended(number);
        self.folder(number).stop().unwrap();
        in_time("the end of a job", ended.cancelled()).await;
    }

    fn ended(&self, number: i64) -> CancellationToken {
        let detached = self.detached.lock().unwrap();
        let mut detached = detached.iter();
        detached.find(|job| job.0 == number).unwrap().1.clone()
    }
}

/// Whatever a test does, no command outlives it.
impl Drop for Host {
    fn drop(&mut self) {
        for number in 1..self.next.load(Ordering::SeqCst) {
            let folder = self.folder(number);
            if folder.path().exists() {
                let _ = folder.stop();
                let _ = folder.wait();
            }
        }
    }
}

struct MemoryJob {
    number: i64,
    folder: Folder,
    ended: CancellationToken,
    detached: Arc<Mutex<Vec<(i64, CancellationToken)>>>,
}

#[async_trait]
impl JobHost for Host {
    async fn create(&self, _: &str, _: &str, _: &Path) -> Result<Option<Box<dyn Job>>, String> {
        let number = self.next.fetch_add(1, Ordering::SeqCst);
        let folder = self.folder(number);
        folder.create().unwrap();
        Ok(Some(Box::new(MemoryJob {
            number,
            folder,
            ended: CancellationToken::new(),
            detached: self.detached.clone(),
        })))
    }
    async fn message_arrived(&self) {
        self.inbox.message_arrived().await;
    }
    async fn list(&self) -> Result<String, String> {
        Ok("none".into())
    }
    async fn stop(&self, _: i64) -> Result<String, String> {
        Err("none".into())
    }
    async fn news(&self) -> Option<Message> {
        self.news.lock().unwrap().take()
    }
    async fn saved(&self, _: &[Message]) {}
}

#[async_trait]
impl Job for MemoryJob {
    fn number(&self) -> i64 {
        self.number
    }
    fn folder(&self) -> &Folder {
        &self.folder
    }
    async fn start(&mut self, command: Command, limit: Duration) -> Result<(), String> {
        let child = self.folder.start(&this_program(), &command, limit);
        let mut child = child.map_err(|error| error.to_string())?;
        let (folder, ended) = (self.folder.clone(), self.ended.clone());
        std::thread::spawn(move || {
            folder.wait().unwrap();
            child.wait().unwrap();
            ended.cancel();
        });
        Ok(())
    }
    fn ended(&self) -> CancellationToken {
        self.ended.clone()
    }
    fn returned(self: Box<Self>) {}
    async fn goes_on(self: Box<Self>) -> Result<(), String> {
        let job = (self.number, self.ended.clone());
        self.detached.lock().unwrap().push(job);
        Ok(())
    }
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

/// Whether a process still runs. Signal 0 is only a question.
fn is_alive(pid: &str) -> bool {
    let mut state = Command::new("ps");
    state.args(["-o", "stat=", "-p", pid.trim()]);
    let state = state.output().unwrap().stdout;
    !state.is_empty() && !state.starts_with(b"Z")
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
    let host = Host::new();
    let plain = BashTool::for_cwd(folder.clone()).with_argv_mode();
    let with_jobs = BashTool::for_cwd(folder)
        .with_argv_mode()
        .with_jobs(host.clone());
    for args in [
        json!({"command": "pwd; echo careful >&2; exit 3"}),
        json!({"command": "read line; echo \"[$line]\""}),
        json!({"command": "false | cat"}),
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

#[tokio::test]
async fn a_message_lets_a_command_go_on_and_a_short_one_end() {
    let host = Host::new();
    let bash = BashTool::new().with_jobs(host.clone());
    host.send("stop that, look here");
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
    host.end(number).await;
}

/// The clock of the call is a test clock, which the command does not know of.
#[tokio::test(start_paused = true)]
async fn a_command_without_a_limit_of_its_own_goes_on_after_two_minutes() {
    let host = Host::new();
    let bash = BashTool::new().with_jobs(host.clone());
    let begin = tokio::time::Instant::now();
    for (number, limit) in [(1, None), (2, Some(120_000))] {
        let args = json!({"command": "sleep 60", "timeout_ms": limit});
        let result = bash.execute("call", args).await.unwrap();
        let expected = format!(
            "\n[still running after 2 minutes; it goes on in the background as job {number}; "
        );
        assert!(text(&result).starts_with(&expected), "{}", text(&result));
        assert!(result.goes_on.unwrap().cut_off);
        let waited = begin.elapsed().as_secs() / number as u64;
        assert!((120..125).contains(&waited), "{waited}");
    }
}

#[tokio::test]
async fn a_job_runs_from_the_start_when_it_is_asked_to_and_keeps_its_limit() {
    let host = Host::new();
    let bash = BashTool::new().with_jobs(host.clone());
    let args = json!({"command": "sleep 0.5; echo done", "background": true});
    let result = bash.execute("call", args).await.unwrap();
    assert!(text(&result).starts_with("\n[job 1 runs in the background; "));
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
    let host = Host::new();
    let bash = BashTool::new().with_jobs(host.clone());
    let pid = host.temp.path().join("pid");
    // Its output is closed, so only its session tells that it is there.
    let command = format!(
        "sleep 60 >/dev/null 2>&1 & echo $! > '{}'; echo ready; exit 4",
        pid.display()
    );
    let result = bash.execute("call", json!({ "command": command })).await;
    let result = result.unwrap();
    let expected = "ready\n\n[exit 4; a background process is still running as job 1; ";
    assert!(text(&result).starts_with(expected), "{}", text(&result));
    assert_eq!(result.details, json!({"job": 1, "exit_code": 4}));
    assert!(
        !result.goes_on.unwrap().cut_off,
        "the command itself is done"
    );
    let pid = wait_for_file(&pid).await;
    assert!(is_alive(&pid));
    host.end(1).await;
    wait_until_gone(&pid).await;
}

/// Only the runner knows the command, so nothing can be left when it is asked to end.
#[tokio::test]
async fn a_stop_reaches_everything_that_the_command_started() {
    let host = Host::new();
    let bash = BashTool::new().with_jobs(host.clone());
    let pid = host.temp.path().join("pid");
    let command = format!(
        "trap '' TERM HUP INT; (set -m; sleep 60 & echo $! > '{}'); sleep 60",
        pid.display()
    );
    let args = json!({"command": command, "background": true});
    bash.execute("call", args).await.unwrap();
    let pid = wait_for_file(&pid).await;
    host.end(1).await;
    assert!(!is_alive(&pid));
}

#[tokio::test]
async fn only_a_tool_with_jobs_offers_them() {
    let host = Host::new();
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
    let host = Host::new();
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
                host.send("what are you doing?");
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
    host.end(1).await;
}

/// A program named by a path that is not there has no shell to say so.
#[tokio::test]
async fn a_command_that_cannot_start_says_why() {
    let host = Host::new();
    let folder = host.temp.path().join("gone");
    std::fs::create_dir(&folder).unwrap();
    let bash = BashTool::for_cwd(PathBuf::from(&folder)).with_jobs(host.clone());
    std::fs::remove_dir(&folder).unwrap();
    let error = bash.execute("call", json!({"command": "true"})).await;
    assert!(error.unwrap_err().starts_with("spawn: "));
}
