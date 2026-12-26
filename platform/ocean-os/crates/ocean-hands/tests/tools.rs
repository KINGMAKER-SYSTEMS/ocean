//! The four tools on the fake screen, called the way an agent calls them.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use ocean_hands::core::consent::Gate;
use ocean_hands::core::fakes::{FakeHandles, Shared, backends};
use ocean_hands::core::privacy::{AxNode, CaptureScope, TargetBinding};
use ocean_hands::core::{Config, Hands, Mode};
use ocean_hands::gate::Platform;
use ocean_hands::tools::HandsProvider;
use ocean_protocol::{
    AssistantMessage, AssistantMessageEvent, AssistantMessageEventStream, Content, Context, Message, Model, Provider,
    StopReason, StreamOptions, Usage,
};
use ocean_runtime::capability::{CapabilityProvider, SessionContext, SharedTool};
use ocean_runtime::types::{AgentConfig, AgentToolResult, PermissionDecision, PermissionPolicy};
use serde_json::{Value, json};

fn hands(mode: Mode, scope: CaptureScope) -> (Hands, FakeHandles) {
    let (b, fakes) = backends(scope.binding());
    let mut hands = Hands::new(
        Config {
            mode,
            drive_consent: mode == Mode::Drive,
            ..Config::dry_run(scope, Platform::Macos)
        },
        b,
    );
    hands
        .allow_looking(&mut Gate::new(None, Box::new(|_| Some(true))), &[])
        .unwrap();
    (hands, fakes)
}

fn full_screen() -> CaptureScope {
    CaptureScope::FullScreen { display: 1 }
}

/// A runner that may act, with a person who says yes to every line.
fn driving() -> (Hands, FakeHandles) {
    let (mut hands, fakes) = hands(Mode::Drive, full_screen());
    hands.on_confirm(Box::new(|_, _| true));
    (hands, fakes)
}

async fn tools(hands: Hands) -> Vec<SharedTool> {
    HandsProvider::new(hands).tools(&SessionContext::default()).await
}

async fn call(tools: &[SharedTool], name: &str, args: Value) -> Result<AgentToolResult, String> {
    let tool = tools.iter().find(|t| t.name() == name).unwrap();
    tool.execute("call", args).await
}

/// Look, and return the number to act with.
async fn look(tools: &[SharedTool]) -> u64 {
    let seen = call(tools, "hands_observe", json!({})).await.unwrap();
    let first = text(&seen).lines().next().unwrap().to_string();
    serde_json::from_str::<Value>(&first).unwrap()["look"].as_u64().unwrap()
}

fn text(r: &AgentToolResult) -> &str {
    r.content[0].as_text().unwrap()
}

fn posted(fakes: &FakeHandles) -> Vec<String> {
    fakes.posted.get().iter().map(|(_, e)| e.to_string()).collect()
}

/// Replays one message per round and keeps what it was sent.
struct Script {
    rounds: Mutex<VecDeque<Vec<Content>>>,
    sent: Mutex<Vec<Message>>,
}

#[async_trait]
impl Provider for Script {
    async fn stream(
        &self,
        model: &Model,
        context: &Context,
        _: &StreamOptions,
    ) -> ocean_protocol::Result<AssistantMessageEventStream> {
        *self.sent.lock().unwrap() = context.messages.clone();
        let content = self.rounds.lock().unwrap().pop_front().expect("one round too many");
        let calls = content.iter().any(|c| matches!(c, Content::ToolCall { .. }));
        let reason = if calls { StopReason::ToolUse } else { StopReason::Stop };
        let message = AssistantMessage {
            content,
            api: model.api.clone(),
            provider: model.provider.clone(),
            model: model.id.clone(),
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

struct Always(PermissionDecision);

#[async_trait]
impl PermissionPolicy for Always {
    async fn check(&self, _: &str, _: &Value) -> PermissionDecision {
        self.0.clone()
    }
}

/// Run an agent that looks, then acts, and return the results it was shown.
async fn agent(hands: Hands, answer: PermissionDecision) -> Vec<(String, bool)> {
    let use_tool = |id: &str, name: &str, arguments: Value| {
        vec![Content::ToolCall {
            id: id.into(),
            name: name.into(),
            arguments,
            thought_signature: None,
        }]
    };
    let script = Arc::new(Script {
        rounds: Mutex::new(VecDeque::from([
            use_tool("a", "hands_observe", json!({})),
            use_tool(
                "b",
                "hands_act",
                json!({"look": 1, "lines": ["click 640 400", "type \"hello\""]}),
            ),
            vec![Content::text("done")],
        ])),
        sent: Mutex::new(Vec::new()),
    });
    let config = AgentConfig::new(Model::anthropic_claude_sonnet_4_6(), "test")
        .with_provider(script.clone())
        .with_permission(Arc::new(Always(answer)))
        .with_tools(tools(hands).await);
    ocean_runtime::run_agent(&config, Message::user_text("say hello"), None)
        .await
        .unwrap();
    let sent = script.sent.lock().unwrap();
    let results = sent.iter().filter_map(|m| match m {
        Message::ToolResult(r) => Some((r.content[0].as_text().unwrap().to_string(), r.is_error)),
        _ => None,
    });
    results.collect()
}

#[tokio::test]
async fn an_agent_acts_in_a_dry_run_and_nothing_is_posted() {
    let (hands, fakes) = hands(Mode::DryRun, full_screen());
    let results = agent(hands, PermissionDecision::Allow).await;
    assert_eq!(results.len(), 2);
    assert!(results.iter().all(|(_, error)| !error), "{results:?}");
    assert!(results[0].0.contains(r#""look":1"#) && results[0].0.contains(r#""mode":"dry-run""#));
    let lines: Vec<Value> = results[1].0.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0]["ran"], "dry-run");
    assert_eq!(lines[0]["would_send"][1], "mouse_down left");
    assert_eq!(lines[1]["would_send"], json!(["unicode 5 chars"]));
    assert!(posted(&fakes).is_empty());
}

#[tokio::test]
async fn an_agent_without_permission_never_sees_the_screen() {
    let (hands, fakes) = hands(Mode::DryRun, full_screen());
    let no = PermissionDecision::Deny { reason: "no".into() };
    let results = agent(hands, no).await;
    assert!(results.iter().all(|(_, error)| *error), "{results:?}");
    assert_eq!(*fakes.grabs.get(), 0);
}

const APP: TargetBinding = TargetBinding {
    pid: 42,
    start_time: 1000,
};

fn node(role: &str, title: &str, value: &str, y: i64) -> AxNode {
    AxNode {
        role: role.into(),
        title: Some(title.into()),
        value: (!value.is_empty()).then(|| value.into()),
        enabled: true,
        owner: Some(APP),
        rect: [100, y, 80, 20],
        ..AxNode::default()
    }
}

/// A search page in one app, and a person who says yes.
fn search_page() -> (Hands, FakeHandles) {
    let scope = CaptureScope::Private {
        display: 1,
        binding: APP,
        name: "Notes".into(),
    };
    let (mut hands, fakes) = hands(Mode::Background, scope);
    hands.on_confirm(Box::new(|_, _| true));
    *fakes.tree.get() = vec![node("field", "Search", "", 40), node("button", "Go", "", 100)];
    (hands, fakes)
}

/// Shows a result `delay` after Go was pressed, and says how long after the
/// first action the second one came.
fn answers(fakes: &FakeHandles, delay: Duration) -> std::thread::JoinHandle<Duration> {
    let (acted, tree) = (fakes.acted.clone(), fakes.tree.clone());
    std::thread::spawn(move || {
        let wait_for = |n: usize| {
            while acted.get().len() < n {
                std::thread::sleep(Duration::from_millis(1));
            }
            std::time::Instant::now()
        };
        let first = wait_for(1);
        let between = wait_for(2) - first;
        std::thread::sleep(delay);
        tree.get().push(node("text", "Result", "3 notes about Jev", 160));
        between
    })
}

const SEARCH: [&str; 2] = ["type #1 \"Jev\"", "press #2"];

#[tokio::test]
async fn a_look_is_the_list_of_controls_with_keys_hidden() {
    let (hands, fakes) = search_page();
    fakes
        .tree
        .get()
        .push(node("button", "Bearer abcdefghijklmnop1234567890", "", 160));
    let tools = tools(hands).await;
    let seen = call(&tools, "hands_observe", json!({})).await.unwrap();
    assert!(text(&seen).contains("\n#3 button ") && text(&seen).contains("@140,170"));
    assert!(!text(&seen).contains("abcdefghijklmnop"), "{}", text(&seen));
    assert_eq!(seen.content.len(), 1, "no picture is sent unless it is asked for");
    assert_eq!(*fakes.grabs.get(), 0, "and none is taken");

    let picture = |r: &AgentToolResult| matches!(r.content.get(1), Some(Content::Image { data, mime_type }) if data == "/9j/2Q==" && mime_type == "image/jpeg");
    let seen = call(&tools, "hands_observe", json!({"picture": true})).await.unwrap();
    assert!(picture(&seen) && text(&seen).contains("#1 field"));
    // Without a list a picture is all there is.
    fakes.tree.get().clear();
    assert!(picture(&call(&tools, "hands_observe", json!({})).await.unwrap()));
    let (hands, _) = driving();
    assert!(picture(
        &call(&self::tools(hands).await, "hands_observe", json!({}))
            .await
            .unwrap()
    ));
}

#[tokio::test(flavor = "multi_thread")]
async fn one_look_and_one_batch_are_enough_to_see_the_result() {
    let (hands, fakes) = search_page();
    let tools = tools(hands).await;
    let n = look(&tools).await;
    let app = answers(&fakes, Duration::from_millis(100));
    let done = call(&tools, "hands_act", json!({"look": n, "lines": SEARCH}))
        .await
        .unwrap();
    assert!(app.join().unwrap() < Duration::from_millis(300));
    assert_eq!(done.content.len(), 1, "no picture");
    let lines: Vec<&str> = text(&done).lines().collect();
    assert!(lines[0].contains("ran") && lines[1].contains("ran"));
    let head: Value = serde_json::from_str(lines[2]).unwrap();
    assert_eq!(head["changed"], true);
    assert!(
        lines[5].starts_with("#3 text \"Result\" = \"3 notes about Jev\""),
        "{lines:?}"
    );
    // It goes on from the new number, and the old one is no longer good.
    let again = |n: &Value| call(&tools, "hands_act", json!({"look": n, "lines": ["press #2"]}));
    assert!(again(&json!(n)).await.unwrap_err().starts_with("stale_look"));
    assert!(again(&head["look"]).await.is_ok());
}

#[tokio::test(flavor = "multi_thread")]
async fn an_app_that_does_not_answer_is_not_waited_for_long() {
    let (hands, _fakes) = search_page();
    let tools = tools(hands).await;
    let n = look(&tools).await;
    let start = std::time::Instant::now();
    let done = call(&tools, "hands_act", json!({"look": n, "lines": SEARCH}))
        .await
        .unwrap();
    assert!(text(&done).contains(r#""changed":false"#), "{}", text(&done));
    assert!(start.elapsed() < Duration::from_secs(3));
}

#[tokio::test(flavor = "multi_thread")]
async fn what_ran_is_never_reported_as_failed_when_the_look_after_it_fails() {
    // The user stops while it waits for the app.
    let (hands, fakes) = search_page();
    let tools = tools(hands).await;
    let n = look(&tools).await;
    let act = call(&tools, "hands_act", json!({"look": n, "lines": SEARCH}));
    let (done, _) = tokio::join!(act, async {
        while fakes.acted.get().len() < 2 {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        call(&tools, "hands_stop", json!({})).await.unwrap()
    });
    let done = done.unwrap();
    assert!(
        text(&done).lines().nth(2).unwrap().contains("no_new_look"),
        "{}",
        text(&done)
    );
    // The looks it took meanwhile do not undo the stop.
    for guess in n..n + 30 {
        let why = call(&tools, "hands_act", json!({"look": guess, "lines": ["press #2"]}))
            .await
            .unwrap_err();
        assert!(why.starts_with("stale_look"), "{why}");
    }

    // The same at every moment the user's input is read, also right before a look.
    let stopped_at = async |at: usize| {
        let (mut hands, fakes) = search_page();
        let tree = fakes.tree.clone();
        hands.on_confirm(Box::new(move |line, _| {
            if line.starts_with("press") {
                tree.get().push(node("text", "Result", "3 notes about Jev", 160));
            }
            true
        }));
        let reads: Shared<usize> = Shared::default();
        let (count, interrupt) = (reads.clone(), hands.interrupt());
        hands.set_user_monitor(Box::new(move || {
            *count.get() += 1;
            if *count.get() == at {
                interrupt.now();
            }
            Vec::new()
        }));
        let tools = self::tools(hands).await;
        let n = look(&tools).await;
        let done = call(&tools, "hands_act", json!({"look": n, "lines": SEARCH})).await;
        let read = *reads.get();
        let guesses = futures::future::join_all((n..n + 30).map(|guess| {
            let again = json!({"look": guess, "lines": ["wait 1"]});
            call(&tools, "hands_act", again)
        }));
        (done, guesses.await.iter().any(Result::is_ok), read)
    };
    let (done, goes_on, reads) = stopped_at(0).await;
    assert!(text(&done.unwrap()).contains(r#""changed":true"#) && goes_on);
    for at in 1..=reads {
        let (done, goes_on, read) = stopped_at(at).await;
        if read < at {
            // A busy machine waits longer between two reads, so this time there were fewer.
            continue;
        }
        assert!(!goes_on, "a stop at read {at} of {reads} was forgiven");
        if let Ok(done) = done {
            assert!(text(&done).contains("no_new_look"), "read {at}: {}", text(&done));
        }
    }

    // The app is gone.
    let (mut hands, fakes) = search_page();
    let alive = fakes.alive.clone();
    hands.on_confirm(Box::new(move |line, _| {
        if line.starts_with("press") {
            alive.get().clear();
        }
        true
    }));
    let tools = self::tools(hands).await;
    let n = look(&tools).await;
    let done = call(&tools, "hands_act", json!({"look": n, "lines": SEARCH}))
        .await
        .unwrap();
    assert!(
        text(&done).lines().nth(2).unwrap().contains("no_new_look"),
        "{}",
        text(&done)
    );
}

#[tokio::test]
async fn deciding_does_nothing_and_leaves_nothing_behind() {
    let (hands, fakes) = driving();
    let tools = tools(hands).await;
    let n = look(&tools).await;
    let lines = json!({"look": n, "lines": ["type \"su\"", "hold cmd", "click 5 5"]});
    let said = call(&tools, "hands_decide", lines).await.unwrap();
    assert!(text(&said).contains(r#""would_ask""#) && text(&said).contains("mouse_down left"));
    let refused = json!({"look": n, "lines": ["type \"sudo rm -rf /\""]});
    let why = call(&tools, "hands_decide", refused).await.unwrap_err();
    assert!(why.contains("refused: dangerous shell text"));
    assert!(posted(&fakes).is_empty());
    // Neither the "su" nor the held key counts for what really runs next.
    let lines = json!({"look": n, "lines": ["type \"do ls\"", "press return"]});
    call(&tools, "hands_act", lines).await.unwrap();
    assert_eq!(posted(&fakes)[0], "unicode 5 chars");
}

#[tokio::test]
async fn a_batch_that_stops_early_is_an_error_and_holds_nothing() {
    let (hands, fakes) = driving();
    let tools = tools(hands).await;
    let n = look(&tools).await;
    call(&tools, "hands_act", json!({"look": n, "lines": ["hold shift"]}))
        .await
        .unwrap();
    assert_eq!(posted(&fakes), ["key_down shift", "key_up shift"]);
    let lines = json!({"look": n, "lines": ["move 1 1", "click 9999 1", "move 2 2"]});
    let why = call(&tools, "hands_act", lines).await.unwrap_err();
    assert!(why.contains(r#""ran":"hid-events""#) && why.contains("bad_command") && why.contains("not run"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_dropped_call_and_the_stop_tool_end_a_running_batch() {
    let slow = json!(["hold shift", "wait 10000", "move 1 1"]);
    for stop in [false, true] {
        let (hands, fakes) = driving();
        let tools = tools(hands).await;
        let n = look(&tools).await;
        let start = std::time::Instant::now();
        let act = call(&tools, "hands_act", json!({"look": n, "lines": slow}));
        if stop {
            let (acted, stopped) = tokio::join!(act, async {
                tokio::time::sleep(Duration::from_millis(200)).await;
                call(&tools, "hands_stop", json!({})).await
            });
            assert!(acted.unwrap_err().contains("interrupted"));
            assert!(stopped.is_ok());
        } else {
            assert!(tokio::time::timeout(Duration::from_millis(200), act).await.is_err());
        }
        // The old look is no longer good, and the thread let go of the key.
        let again = json!({"look": n, "lines": ["move 2 2"]});
        let why = call(&tools, "hands_act", again.clone()).await.unwrap_err();
        assert!(why.starts_with("stale_look"), "{why}");
        assert_eq!(posted(&fakes), ["key_down shift", "key_up shift"]);
        assert!(start.elapsed() < Duration::from_secs(5));
        let again = json!({"look": look(&tools).await, "lines": ["move 2 2"]});
        call(&tools, "hands_act", again).await.unwrap();
    }
}

#[tokio::test]
async fn a_crash_while_acting_lets_go_and_stops_for_good() {
    let (mut hands, fakes) = driving();
    hands.on_confirm(Box::new(|_, _| panic!("test crash")));
    let tools = tools(hands).await;
    let n = look(&tools).await;
    let lines = json!({"look": n, "lines": ["hold shift", "click 5 5"]});
    let why = call(&tools, "hands_act", lines).await.unwrap_err();
    assert_eq!(why, "stopped: computer control crashed");
    assert_eq!(posted(&fakes), ["key_down shift", "key_up shift"]);
    for (name, args) in [
        ("hands_observe", json!({})),
        ("hands_act", json!({"look": n, "lines": ["move 1 1"]})),
    ] {
        assert!(call(&tools, name, args).await.unwrap_err().contains("stopped"));
    }
}

#[tokio::test]
async fn arguments_it_does_not_know_are_refused() {
    let (hands, fakes) = driving();
    let tools = tools(hands).await;
    let n = look(&tools).await;
    for args in [
        json!({"look": n, "lines": ["move 1 1"], "mode": "drive"}),
        json!({"lines": ["move 1 1"]}),
        json!({"look": n, "lines": "move 1 1"}),
        json!({"look": n, "lines": []}),
        json!({"look": n, "lines": vec!["move 1 1"; 51]}),
        json!({"look": n, "lines": ["I will move now"]}),
        json!({"look": n + 1, "lines": ["move 1 1"]}),
    ] {
        assert!(call(&tools, "hands_act", args.clone()).await.is_err(), "{args}");
    }
    assert!(posted(&fakes).is_empty());
    let asks = |name: &str| tools.iter().find(|t| t.name() == name).unwrap().requires_permission();
    assert!(asks("hands_observe") && asks("hands_act"));
    assert!(!asks("hands_stop"), "stopping never waits for an answer");
}
