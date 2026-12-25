//! Which servers run, who asks for them and what the model hears of them, with the
//! in-repo `fake_lsp` as every server.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use ocean_lsp::{LspTool, NewErrors, ServerDef, Servers};
use ocean_protocol::{
    AssistantMessage, AssistantMessageEvent, AssistantMessageEventStream, Content, Context,
    Message, Model, Provider, StopReason, StreamOptions, Usage,
};
use ocean_runtime::capability::SpillingTool;
use ocean_runtime::{run_agent, AgentConfig, AgentTool, PermissionDecision, PermissionPolicy};
use serde_json::{json, Value};
use tempfile::TempDir;

const HOUR: Duration = Duration::from_secs(3600);
/// What a server writes in the root of its project: its process id and some messages.
const RECEIPT: &str = "server.log";

const fn server(
    name: &'static str,
    args: &'static [&'static str],
    root_markers: &'static [&'static str],
) -> ServerDef {
    ServerDef {
        name,
        command: env!("CARGO_BIN_EXE_fake_lsp"),
        args,
        root_markers,
        extensions: &["rs"],
    }
}

static ONE: [ServerDef; 1] = [server("one", &["normal", RECEIPT], &["one.toml"])];
static THREE: [ServerDef; 3] = [
    server("slow", &["loading", RECEIPT, "slow"], &["one.toml"]),
    server("quick", &["normal", RECEIPT, "quick"], &["one.toml"]),
    server("third", &["normal", RECEIPT, "third"], &["one.toml"]),
];

fn project() -> (TempDir, PathBuf) {
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().canonicalize().unwrap();
    std::fs::write(root.join("one.toml"), "").unwrap();
    std::fs::write(root.join("a.rs"), "fn foo() {}\n").unwrap();
    (folder, root)
}

fn tool(servers: &Arc<Servers>, root: &Path) -> LspTool {
    LspTool::among(servers.clone(), root.to_path_buf(), None)
}

/// A call as the loop makes it, with a yes to whatever it asks.
async fn call(tool: &LspTool, args: Value) -> (Option<String>, Result<String, String>) {
    let asked = tool.permission_for(&args);
    let answer = tool.execute("id", args).await;
    let text = |content: &Content| content.as_text().unwrap().to_owned();
    (asked, answer.map(|answer| text(&answer.content[0])))
}

fn hover() -> Value {
    json!({ "action": "hover", "file": "a.rs", "line": 1, "symbol": "foo" })
}

async fn status(tool: &LspTool) -> String {
    let (asked, status) = call(tool, json!({ "action": "status" })).await;
    assert_eq!(asked, None);
    status.unwrap()
}

/// Waits until `done`, but not for ever.
async fn until(mut done: impl AsyncFnMut() -> bool) {
    let wait = async {
        while !done().await {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(20), wait)
        .await
        .expect("it never came to that");
}

fn receipt(root: &Path) -> Vec<String> {
    let log = std::fs::read_to_string(root.join(RECEIPT)).unwrap_or_default();
    log.lines().map(str::to_owned).collect()
}

/// The process ids of the servers that were started in the project.
fn started(root: &Path) -> Vec<u32> {
    receipt(root)
        .iter()
        .filter_map(|line| line.parse().ok())
        .collect()
}

/// End the server that was started last as a crash does.
#[cfg(unix)]
async fn crash(tool: &LspTool, root: &Path) {
    let server = started(root).pop().unwrap().to_string();
    let killed = std::process::Command::new("kill")
        .args(["-9", &server])
        .status();
    assert!(killed.unwrap().success());
    until(async || status(tool).await.contains("ended by itself")).await;
}

#[cfg(unix)]
#[tokio::test]
async fn a_server_that_ended_is_started_again_but_not_for_ever() {
    let (_folder, root) = project();
    let servers = Servers::new(&ONE, HOUR);
    let tool = tool(&servers, &root);
    assert!(status(&tool).await.ends_with("\tnot running\n"));

    for times in 1..=4 {
        let (asked, answer) = call(&tool, hover()).await;
        assert_eq!(asked.as_deref(), Some("lsp start one"));
        assert_eq!(answer.unwrap(), "hover at 0:3");
        until(async || status(&tool).await.ends_with("\trunning\n")).await;
        assert_eq!(call(&tool, hover()).await.0, None, "it runs");
        crash(&tool, &root).await;
        let shown = format!("did not start {times} time(s)");
        assert!(status(&tool).await.contains(&shown));
    }
    let (asked, answer) = call(&tool, hover()).await;
    assert_eq!(asked, None, "nobody is asked for what does not happen");
    let error = answer.unwrap_err();
    assert!(error.contains("does not start it now"), "{error}");
    assert_eq!(started(&root).len(), 4);
}

/// The person was not asked about a start, because the server still ran then.
#[cfg(unix)]
#[tokio::test]
async fn a_server_that_ends_after_the_question_is_not_started_without_one() {
    let (_folder, root) = project();
    let servers = Servers::new(&ONE, HOUR);
    let tool = tool(&servers, &root);
    call(&tool, hover()).await.1.unwrap();

    assert_eq!(tool.permission_for(&hover()), None);
    crash(&tool, &root).await;
    let error = tool.execute("id", hover()).await.unwrap_err();
    assert!(error.contains("repeat the call"), "{error}");
    assert_eq!(started(&root).len(), 1);

    let (asked, answer) = call(&tool, hover()).await;
    assert_eq!(asked.as_deref(), Some("lsp start one"));
    answer.unwrap();
}

#[tokio::test]
async fn a_server_without_work_is_closed_and_one_in_use_is_not() {
    let (_folder, root) = project();
    let servers = Servers::new(&ONE, Duration::from_millis(200));
    let tool = tool(&servers, &root);
    call(&tool, hover()).await.1.unwrap();
    let held = servers.get_or_start(&ONE[0], &root).await.unwrap();
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert!(held.stopped_at().is_none(), "somebody uses it");

    drop(held);
    until(async || receipt(&root).ends_with(&["shutdown".into(), "exit".into()])).await;
    assert!(
        status(&tool).await.ends_with("\tnot running\n"),
        "it did not end by itself"
    );
}

#[tokio::test]
async fn a_third_server_takes_the_place_of_the_one_used_least_recently() {
    let servers = Servers::new(&ONE, HOUR);
    let (first, second, third) = (project(), project(), project());
    for (_, root) in [&first, &second, &first] {
        call(&tool(&servers, root), hover()).await.1.unwrap();
    }
    call(&tool(&servers, &third.1), hover()).await.1.unwrap();
    let runs = |root: &Path| servers.find(&ONE[0], root).is_some();
    assert_eq!(
        [&first, &second, &third].map(|(_, root)| runs(root)),
        [true, false, true]
    );
    assert_eq!(receipt(&second.1)[1..], ["shutdown", "exit"]);

    // Nobody loses a server in the middle of a call.
    let _held = [&first, &third].map(|(_, root)| servers.find(&ONE[0], root));
    let error = call(&tool(&servers, &second.1), hover())
        .await
        .1
        .unwrap_err();
    assert!(error.contains("2 language servers are at work"), "{error}");
}

#[tokio::test]
async fn a_symbol_search_waits_for_the_project_and_asks_every_server() {
    let (_folder, root) = project();
    let servers = Servers::new(&THREE, HOUR);
    let tool = tool(&servers, &root);
    let args = json!({ "action": "symbols", "query": "foo" });
    let (asked, answer) = call(&tool, args.clone()).await;
    assert_eq!(asked.as_deref(), Some("lsp start slow and quick"));
    let answer = answer.unwrap();
    assert!(
        answer.contains("foo_slow") && answer.contains("foo_quick"),
        "{answer}"
    );
    assert!(
        answer.ends_with("(not asked: third; only 2 servers run at once)"),
        "{answer}"
    );
    assert_eq!(call(&tool, args).await.0, None);
}

#[tokio::test]
async fn the_status_tells_a_server_that_still_loads() {
    let (_folder, root) = project();
    let servers = Servers::new(&THREE[..1], HOUR);
    servers.get_or_start(&THREE[0], &root).await.unwrap();
    let tool = tool(&servers, &root);
    assert!(status(&tool).await.contains("still loading the project"));
    until(async || status(&tool).await.ends_with("\trunning\n")).await;
}

/// A server takes our word for the files that it has open, also when a shell command
/// changes one.
#[tokio::test]
async fn every_question_first_tells_what_changed_on_the_disk() {
    let (_folder, root) = project();
    std::fs::write(root.join("b.rs"), "fn b() {}\n").unwrap();
    let servers = Servers::new(&ONE, HOUR);
    let tool = tool(&servers, &root);
    let b = json!({ "action": "diagnostics", "file": "b.rs" });
    assert_eq!(call(&tool, b).await.1.unwrap(), "no diagnostics");
    std::fs::write(root.join("b.rs"), "BUG\n").unwrap();
    call(&tool, hover()).await.1.unwrap();
    let client = servers.find(&ONE[0], &root).unwrap();
    until(async || {
        client
            .last_report(&root.join("b.rs"))
            .is_some_and(|all| all.len() == 1)
    })
    .await;
    until(async || receipt(&root).contains(&"didSave b.rs".into())).await;
}

#[tokio::test]
async fn a_file_without_a_report_is_not_called_fine() {
    let (_folder, root) = project();
    std::fs::write(root.join("a.rs"), "NO_PUBLISH\n").unwrap();
    let tool = tool(&Servers::new(&ONE, HOUR), &root);
    let args = json!({ "action": "diagnostics", "file": "a.rs" });
    let answer = call(&tool, args).await.1.unwrap();
    assert!(
        answer.contains("has reported nothing on this file yet"),
        "{answer}"
    );
}

/// A question asks nobody and its errors show a line, so it opens only what a server owns.
#[tokio::test]
async fn a_question_reads_no_other_files() {
    let (_folder, root) = project();
    std::fs::write(root.join(".env"), "KEY=secret\n").unwrap();
    let tool = tool(&Servers::new(&ONE, HOUR), &root);
    let mut args = hover();
    args["file"] = json!(".env");
    let (asked, answer) = call(&tool, args).await;
    assert_eq!(asked, None);
    let error = answer.unwrap_err();
    assert!(error.starts_with("no language server available"), "{error}");
    assert!(started(&root).is_empty());
}

#[tokio::test]
async fn a_note_names_the_errors_that_a_change_brought() {
    let (_folder, root) = project();
    let servers = Servers::new(&ONE, HOUR);
    let (a, b) = (root.join("a.rs"), root.join("b.rs"));
    std::fs::write(&a, "BUG old\n").unwrap();
    let listener = NewErrors::among(servers.clone(), &root);

    listener.wrote(&a);
    assert_eq!(listener.note(&[]).await, None);
    assert!(receipt(&root).is_empty(), "it starts no server");

    let look = json!({ "action": "diagnostics", "file": "a.rs" });
    call(&tool(&servers, &root), look).await.1.unwrap();
    let write = |path: &Path, text: &str| {
        std::fs::write(path, text).unwrap();
        listener.wrote(path);
    };
    write(&a, "BUG old\nBUG\u{7}new\n// LATE\n");
    write(&b, "BUG b\n");
    let note = listener.note(&[]).await.unwrap();
    let errors: Vec<_> = note.lines().skip(1).collect();
    assert_eq!(
        errors,
        [
            "- a.rs line 2, one: found the string BUG new",
            "- b.rs line 1, one (perhaps older than your change): found the string BUG b",
        ]
    );

    // The server found one more only after the round, and nothing is told twice.
    let mut late = None;
    until(async || {
        late = listener.note(&[]).await;
        late.is_some()
    })
    .await;
    let late = late.unwrap();
    assert!(
        late.ends_with("\n- a.rs line 3, one: found the string // LATE"),
        "{late}"
    );
    assert_eq!(late.lines().count(), 2);
    assert_eq!(listener.note(&[]).await, None);
    let saves = receipt(&root)
        .into_iter()
        .filter(|line| line.starts_with("didSave"));
    assert_eq!(saves.collect::<Vec<_>>(), ["didSave a.rs", "didSave b.rs"]);

    // An error that comes back is new again.
    write(&a, "BUG old\n");
    assert_eq!(listener.note(&[]).await, None);
    write(&a, "BUG old\nBUG new\n");
    let note = listener.note(&[]).await.unwrap();
    assert!(
        note.ends_with("- a.rs line 2, one: found the string BUG new"),
        "{note}"
    );
}

/// Makes the calls one after another, then answers.
struct Script(Mutex<std::vec::IntoIter<Value>>);

#[async_trait]
impl Provider for Script {
    async fn stream(
        &self,
        model: &Model,
        _: &Context,
        _: &StreamOptions,
    ) -> ocean_protocol::Result<AssistantMessageEventStream> {
        let (reason, content) = match self.0.lock().unwrap().next() {
            Some(arguments) => {
                let call = Content::ToolCall {
                    id: "call".into(),
                    name: "lsp".into(),
                    arguments,
                    thought_signature: None,
                };
                (StopReason::ToolUse, call)
            }
            None => (StopReason::Stop, Content::text("done")),
        };
        let message = AssistantMessage {
            content: vec![content],
            api: model.api.clone(),
            provider: model.provider.clone(),
            model: model.id.clone(),
            usage: Usage::default(),
            stop_reason: reason,
            error_message: None,
            timestamp: 0,
        };
        let done = AssistantMessageEvent::Done { reason, message };
        Ok(Box::pin(futures::stream::iter([Ok(done)])))
    }
}

/// Says "always allow" to everything, and keeps what it was asked.
#[derive(Default)]
struct Always(Mutex<Vec<String>>);

#[async_trait]
impl PermissionPolicy for Always {
    async fn check(&self, tool: &str, _: &Value) -> PermissionDecision {
        self.0.lock().unwrap().push(tool.to_owned());
        PermissionDecision::AllowSession
    }
}

/// A question does not ask, a rename does, and a yes to the start is none to the rename.
#[tokio::test]
async fn a_yes_to_a_start_is_no_yes_to_a_rename() {
    let (_folder, root) = project();
    let servers = Servers::new(&ONE, HOUR);
    let rename = |apply| {
        let mut args = hover();
        args["action"] = json!("rename");
        args["new_name"] = json!("bar");
        args["apply"] = json!(apply);
        args
    };
    let calls = vec![hover(), hover(), rename(false), rename(true)];
    let lsp = SpillingTool::new(
        Arc::new(tool(&servers, &root)),
        ocean_runtime::artifacts::new_shared(),
    );
    let policy = Arc::<Always>::default();
    let config = AgentConfig::new(Model::anthropic_claude_sonnet_4_6(), "system")
        .with_tools(vec![Arc::new(lsp)])
        .with_provider(Arc::new(Script(Mutex::new(calls.into_iter()))))
        .with_permission(policy.clone());
    run_agent(&config, Message::user_text("go"), None)
        .await
        .unwrap();

    assert_eq!(*policy.0.lock().unwrap(), ["lsp start one", "lsp rename"]);
    let text = std::fs::read_to_string(root.join("a.rs")).unwrap();
    assert_eq!(text, "fn bar() {}\n");

    // One question for both says both, so that neither yes covers it.
    let (_other, root) = project();
    let asked = tool(&servers, &root).permission_for(&rename(true));
    assert_eq!(asked.as_deref(), Some("lsp start one and rename"));
}
