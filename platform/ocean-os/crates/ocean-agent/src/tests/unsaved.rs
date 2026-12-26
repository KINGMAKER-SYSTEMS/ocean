//! What a turn leaves in the chat that ends before its message or its reply is saved.

use super::{git_projects::Fixture, *};
use crate::dead_disk::DeadDisk;
use ocean_core::{SessionTranscriptEntry, NOTICE_ROLE};
use ocean_protocol::{AssistantMessageEvent, Context, Error, StopReason, StreamOptions};
use std::{collections::VecDeque, sync::Mutex, time::Duration};

mod native_runs;

type Events = Vec<ocean_protocol::Result<AssistantMessageEvent>>;

const CUT_OFF: &str = "[This reply was cut off before it finished.]";

/// Answers with the replies in order, and hangs at the end of one without an end. After
/// them it says "done".
#[derive(Default)]
struct Script {
    replies: Mutex<VecDeque<Events>>,
    seen: Mutex<Vec<Context>>,
    /// How many steps each native run could take.
    limits: Mutex<Vec<Option<u32>>>,
}

#[async_trait]
impl ocean_protocol::Provider for Script {
    async fn stream(
        &self,
        _: &Model,
        context: &Context,
        options: &StreamOptions,
    ) -> ocean_protocol::Result<ocean_protocol::AssistantMessageEventStream> {
        self.seen.lock().unwrap().push(context.clone());
        let limit = options.native_cli_steps;
        self.limits.lock().unwrap().push(limit);
        let reply = self.replies.lock().unwrap().pop_front();
        let reply = reply.unwrap_or_else(|| answers(vec![Content::text("done")]));
        let ends = matches!(
            reply.last(),
            Some(
                Err(_)
                    | Ok(AssistantMessageEvent::Done { .. } | AssistantMessageEvent::Error { .. })
            )
        );
        let reply = futures::stream::iter(reply);
        let reply: ocean_protocol::AssistantMessageEventStream = match ends {
            true => Box::pin(reply),
            false => Box::pin(futures::StreamExt::chain(reply, futures::stream::pending())),
        };
        let Some(log) = options.native_run.clone() else {
            return Ok(reply);
        };
        log.begin(native_runs::begun());
        let reply = log.clone().watch(reply);
        Ok(Box::pin(futures::StreamExt::map(reply, move |event| {
            native_runs::with_record(event, &log)
        })))
    }
}

fn answers(content: Vec<Content>) -> Events {
    let calls = |part: &Content| matches!(part, Content::ToolCall { .. });
    let reason = match content.iter().any(calls) {
        true => StopReason::ToolUse,
        false => StopReason::Stop,
    };
    let mut message = scripted_assistant("");
    (message.content, message.stop_reason) = (content, reason);
    vec![Ok(AssistantMessageEvent::Done { reason, message })]
}

fn shows(text: &str) -> ocean_protocol::Result<AssistantMessageEvent> {
    Ok(AssistantMessageEvent::TextDelta {
        content_index: 0,
        delta: text.into(),
    })
}

fn thinks(text: &str) -> ocean_protocol::Result<AssistantMessageEvent> {
    Ok(AssistantMessageEvent::ThinkingDelta {
        content_index: 0,
        delta: text.into(),
    })
}

fn breaks_off() -> ocean_protocol::Result<AssistantMessageEvent> {
    Err(Error::StreamDropped("fixture".into()))
}

struct Chat {
    folder: Fixture,
    runtime: AgentRuntime,
    script: Arc<Script>,
    id: SessionId,
}

impl Chat {
    fn new(replies: Vec<Events>) -> Self {
        Self::on(
            provider_config(ProviderId::Fake, ocean_runtime::FAKE_TOOL_MODEL, false),
            replies,
        )
    }

    fn on(provider: ProviderConfig, replies: Vec<Events>) -> Self {
        let folder = Fixture::new();
        std::fs::create_dir(folder.path("project")).unwrap();
        let mut runtime = runtime(folder.path("config").into(), provider);
        runtime.state.write().unwrap().model.context_window = 200_000;
        let script = Arc::new(Script::default());
        script.replies.lock().unwrap().extend(replies);
        runtime.test_turn_provider = Some(TestCompactProvider(script.clone()));
        Self {
            folder,
            runtime,
            script,
            id: SessionId::new_v4(),
        }
    }

    fn settings(&self, text: &str) {
        std::fs::write(self.folder.path("config/ocean.toml"), text).unwrap();
    }

    fn request(&self, prompt: &str) -> PromptRequest {
        let mut request = prompt_req(prompt, Some(self.id));
        request.request_id = Some(RequestId::new_v4());
        request.cwd = self.folder.path("project");
        request.client_type = Some("tui".into());
        request
    }

    /// The turn as the daemon admits it, before anything can fail.
    async fn admit(&self, request: &PromptRequest) -> SessionOperationLease {
        self.admit_as(request, TurnProvenance::default()).await
    }

    async fn admit_as(
        &self,
        request: &PromptRequest,
        provenance: TurnProvenance,
    ) -> SessionOperationLease {
        let lease = self.runtime.session_operation(self.id).await;
        let (turn, prompt) = (request.request_id.unwrap(), &request.prompt);
        if self.runtime.session_exists_with_lease(&lease).unwrap() {
            self.runtime
                .record_provenanced_turn_started_with_lease(&lease, turn, prompt, None, provenance)
        } else {
            self.runtime.record_new_provenanced_turn_started_with_lease(
                &lease,
                turn,
                prompt,
                "/",
                request.client_type.clone(),
                provenance,
            )
        }
        .unwrap();
        lease
    }

    /// Run the turn and end it as the daemon does.
    async fn send(&self, request: PromptRequest, control: PromptControl) -> PromptResponse {
        let lease = self.admit(&request).await;
        self.run(request, control, lease).await
    }

    async fn run(
        &self,
        request: PromptRequest,
        control: PromptControl,
        lease: SessionOperationLease,
    ) -> PromptResponse {
        let control = control.with_display_title(Some(request.prompt.clone()));
        let turn = self.runtime.prompt_with_lease(request, control, &lease);
        let response = tokio::time::timeout(Duration::from_secs(60), turn);
        let response = response.await.expect("a turn ends");
        self.runtime
            .record_turn_completed_with_lease(&lease, &response)
            .unwrap();
        response
    }

    async fn say(&self, prompt: &str) -> PromptResponse {
        self.send(self.request(prompt), PromptControl::yolo(true))
            .await
    }

    fn session(&self) -> session::Session {
        self.runtime.session_write_for_test(self.id)
    }

    /// Who says what in the chat, as a client shows it.
    fn shown(&self) -> Vec<(String, String)> {
        let entries = self.entries().into_iter();
        entries.map(|entry| (entry.role, entry.text)).collect()
    }

    fn entries(&self) -> Vec<SessionTranscriptEntry> {
        let window = SessionWindow {
            limit: Some(50),
            ..Default::default()
        };
        let detail = self.runtime.session_window(self.id, window).unwrap();
        detail.expect("a chat").transcript
    }

    /// The roles of the latest request, and all of its words.
    fn asked(&self) -> (Vec<&'static str>, String) {
        let seen = self.script.seen.lock().unwrap();
        let messages = &seen.last().expect("a request").messages;
        let roles = messages.iter().map(|message| match message {
            Message::User { .. } => "user",
            Message::Assistant(_) => "assistant",
            Message::ToolResult(_) => "tool",
        });
        (roles.collect(), serde_json::to_string(messages).unwrap())
    }

    /// Run `turn` until it has shown `text`, and then stop it.
    async fn stop_after(&self, text: &str) -> PromptResponse {
        let cancel = CancellationToken::new();
        let (sink, mut events) = mpsc::unbounded_channel();
        let control = PromptControl::yolo(true)
            .with_cancel(cancel.clone())
            .with_event_sink(sink);
        let stop = async {
            while let Some(event) = events.recv().await {
                if matches!(event, AgentEvent::TextDelta { delta, .. } if delta == text) {
                    cancel.cancel();
                }
            }
        };
        tokio::join!(self.send(self.request("go"), control), stop).0
    }
}

fn row(role: &str, text: impl Into<String>) -> (String, String) {
    (role.into(), text.into())
}

fn cut(text: &str) -> (String, String) {
    row("assistant", format!("{text}\n\n{CUT_OFF}"))
}

#[tokio::test]
async fn a_reply_that_breaks_off_for_good_stays_in_the_chat() {
    let half = || {
        vec![
            thinks("unspoken"),
            shows("The first "),
            shows("half"),
            breaks_off(),
        ]
    };
    let chat = Chat::new(vec![half(), half()]);
    let response = chat.say("go").await;
    assert_eq!(
        (response.ok, &*response.stop_reason),
        (false, "provider_error")
    );
    assert_eq!(chat.shown(), [row("user", "go"), cut("The first half")]);

    let session = chat.session();
    assert_eq!(session.last_turn_status.as_deref(), Some("failed"));
    let Message::Assistant(saved) = &session.messages[1] else {
        panic!("{:?}", session.messages);
    };
    assert_eq!(saved.content.len(), 1, "no thinking without its signature");
    assert_eq!(saved.stop_reason, StopReason::Error);
    assert_eq!((saved.usage.total_tokens, &saved.error_message), (0, &None));
    assert_eq!(saved.model, ocean_runtime::FAKE_TOOL_MODEL);

    assert!(chat.say("go on").await.ok);
    let (roles, words) = chat.asked();
    assert_eq!(roles, ["user", "assistant", "user"]);
    assert_eq!(words.matches("The first half").count(), 1);
    assert!(!words.contains("unspoken"));
}

/// The text of the first attempt is all that the person saw.
#[tokio::test]
async fn a_second_attempt_without_a_word_does_not_lose_the_first() {
    let chat = Chat::new(vec![vec![shows("half"), breaks_off()], vec![breaks_off()]]);
    assert!(!chat.say("go").await.ok);
    assert_eq!(chat.shown(), [row("user", "go"), cut("half")]);
}

#[tokio::test]
async fn a_second_attempt_that_works_leaves_nothing_of_the_first() {
    let chat = Chat::new(vec![vec![shows("half"), breaks_off()]]);
    assert!(chat.say("go").await.ok);
    assert_eq!(chat.shown(), [row("user", "go"), row("assistant", "done")]);
}

#[tokio::test]
async fn the_rounds_before_a_reply_that_breaks_off_are_there_once() {
    let write = Content::ToolCall {
        id: "call".into(),
        name: "write".into(),
        arguments: serde_json::json!({"path": "a.txt", "content": "x\n"}),
        thought_signature: None,
    };
    let round = || answers(vec![Content::text("I write."), write.clone()]);
    let half = || vec![shows("half"), breaks_off()];
    // In its last round the runtime first tells the model to come to an end.
    for max_turns in [None, Some(2)] {
        let chat = Chat::new(vec![round(), half(), half()]);
        let mut request = chat.request("go");
        request.max_turns = max_turns;
        let response = chat.send(request, PromptControl::yolo(true)).await;
        assert_eq!((response.ok, response.model_rounds), (false, 1));
        let notes = |message: &&Message| message.is_runtime_note();
        let notes = chat.session().messages.iter().filter(notes).count();
        assert_eq!(notes, usize::from(max_turns.is_some()));
        let mut shown = chat.shown();
        shown.retain(|(_, text)| !text.is_empty());
        let roles: Vec<_> = shown.iter().map(|(role, _)| role.as_str()).collect();
        assert_eq!(roles, ["user", "assistant", "tool", "assistant"]);
        assert_eq!((&*shown[1].1, &shown[3]), ("I write.", &cut("half")));
    }
}

#[tokio::test]
async fn a_stopped_turn_keeps_its_text() {
    let chat = Chat::new(vec![vec![shows("half")]]);
    let response = chat.stop_after("half").await;
    assert_eq!(response.stop_reason, "cancelled");
    assert_eq!(chat.shown(), [row("user", "go"), cut("half")]);
}

/// A Room and an old route drop a turn that they stop.
#[tokio::test]
async fn a_dropped_turn_keeps_its_text() {
    let chat = Chat::new(vec![vec![shows("half")]]);
    let request = chat.request("go");
    let lease = chat.admit(&request).await;
    let (sink, mut events) = mpsc::unbounded_channel();
    let control = PromptControl::yolo(true).with_event_sink(sink);
    let ended = PromptResponse {
        session_id: Some(chat.id),
        ..stopped(request.request_id)
    };
    let shown = async {
        loop {
            if let AgentEvent::TextDelta { .. } = events.recv().await.unwrap() {
                break;
            }
        }
    };
    let turn = chat.runtime.prompt_with_lease(request, control, &lease);
    tokio::time::timeout(Duration::from_secs(60), async {
        tokio::select! {
            _ = turn => panic!("the reply has no end"),
            () = shown => {}
        }
    })
    .await
    .unwrap();
    let record = || {
        chat.runtime
            .record_turn_completed_with_lease(&lease, &ended)
    };
    record().unwrap();
    record().unwrap();
    assert_eq!(chat.shown(), [row("user", "go"), cut("half")]);
}

fn stopped(request_id: Option<RequestId>) -> PromptResponse {
    PromptResponse {
        ok: false,
        request_id,
        session_id: None,
        code: Some(1),
        stop_reason: "cancelled".into(),
        model_rounds: 0,
        wall_ms: 0,
        stdout: String::new(),
        terminal_error: None,
        stderr: String::new(),
        cwd: String::new(),
        usage: TokenUsage::default(),
        tool_activity: String::new(),
    }
}

/// The provider takes it back.
#[tokio::test]
async fn nothing_of_a_declined_reply_is_kept() {
    let mut error = scripted_assistant("");
    error.error_message = Some("the provider declined to answer: fixture".into());
    let declined = AssistantMessageEvent::Error {
        reason: StopReason::Error,
        error,
    };
    let chat = Chat::new(vec![vec![shows("half"), Ok(declined)]]);
    let response = chat.say("go").await;
    assert!(response.stderr.contains("declined"), "{}", response.stderr);
    assert_eq!(chat.shown(), [row("user", "go")]);
    assert!(chat.say("something else").await.ok);
    assert!(!chat.asked().1.contains("half"));
}

#[tokio::test]
async fn only_the_end_of_a_long_reply_is_kept() {
    let long = format!("{}{}", "a".repeat(100), "ö".repeat(16_000));
    let chat = Chat::new(vec![vec![shows(&long)]]);
    chat.stop_after(&long).await;
    assert_eq!(chat.shown()[1], cut(&"ö".repeat(16_000)));
}

/// Stop a turn once it says that it waits for `phase`.
async fn stop_while_it_waits(chat: &Chat, request: PromptRequest, phase: &str) {
    let cancel = CancellationToken::new();
    let (sink, mut events) = mpsc::unbounded_channel();
    let control = PromptControl::yolo(true)
        .with_cancel(cancel.clone())
        .with_event_sink(sink);
    let stop = async {
        while let Some(event) = events.recv().await {
            if let AgentEvent::ProviderWaiting { phase: it, .. } = event {
                assert_eq!(it.as_str(), phase);
                cancel.cancel();
            }
        }
    };
    let (response, ()) = tokio::join!(chat.send(request, control), stop);
    assert_eq!(response.stop_reason, "cancelled");
}

fn picture() -> Vec<PromptImage> {
    vec![PromptImage {
        mime_type: "image/png".into(),
        data: "AA==".into(),
    }]
}

/// The message, with its picture and its title, in a chat that is new and in one that
/// goes on. The next turn sends it, and still counts as the first that asks a model.
#[tokio::test]
async fn a_turn_stopped_while_its_disk_sleeps_keeps_its_message() {
    let chat = Chat::new(Vec::new());
    std::fs::create_dir(chat.folder.path("unsaved-disk")).unwrap();
    let send = async |prompt: &str| {
        let disk = DeadDisk::with("/unsaved-disk");
        let mut request = chat.request(prompt);
        request.cwd = chat.folder.path("unsaved-disk");
        request.images = Some(picture());
        stop_while_it_waits(&chat, request, "folder").await;
        drop(disk);
    };
    send("one").await;
    assert_eq!(chat.shown(), [row("user", "one")]);
    assert_eq!(chat.entries()[0].images.len(), 1);
    let session = chat.session();
    assert_eq!(session.title.as_deref(), Some("one"));
    assert!(session.is_unasked());

    assert!(chat.say("two").await.ok);
    assert!(!chat.session().is_unasked());
    let (roles, words) = chat.asked();
    assert_eq!(roles, ["user", "user"]);
    assert_eq!(words.matches("AA==").count(), 1);

    send("three").await;
    let shown = chat.shown();
    assert_eq!(shown.last(), Some(&row("user", "three")));
    assert_eq!(shown.len(), 4);
    assert_eq!(chat.session().title.as_deref(), Some("one"));
}

/// The same when the future of the turn is dropped.
#[tokio::test]
async fn a_turn_dropped_while_its_disk_sleeps_keeps_its_message() {
    let chat = Chat::new(Vec::new());
    std::fs::create_dir(chat.folder.path("dropped-disk")).unwrap();
    let disk = DeadDisk::with("/dropped-disk");
    let mut request = chat.request("one");
    request.cwd = chat.folder.path("dropped-disk");
    request.images = Some(picture());
    let lease = chat.admit(&request).await;
    let ended = PromptResponse {
        session_id: Some(chat.id),
        ..stopped(request.request_id)
    };
    let control = PromptControl::yolo(true);
    let turn = chat.runtime.prompt_with_lease(request, control, &lease);
    let turn = tokio::time::timeout(Duration::from_millis(500), turn);
    assert!(turn.await.is_err());
    drop(disk);
    chat.runtime
        .record_turn_completed_with_lease(&lease, &ended)
        .unwrap();
    drop(lease);
    assert_eq!(chat.shown(), [row("user", "one")]);
    assert_eq!(chat.entries()[0].images.len(), 1);
    assert!(chat.say("two").await.ok);
    assert_eq!(chat.asked().0, ["user", "user"]);
}

#[tokio::test]
async fn a_turn_stopped_while_its_model_loads_keeps_its_message() {
    // It takes connections and never answers.
    let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = server.local_addr().unwrap();
    let mut model = provider_config(ProviderId::Ollama, "idle", false);
    model.selection.base_url = format!("http://{address}/v1");
    let chat = Chat::on(model, Vec::new());
    stop_while_it_waits(&chat, chat.request("one"), "load").await;
    assert_eq!(chat.shown(), [row("user", "one")]);
    assert_eq!(chat.session().local_only, Some(true));
}

/// No provider is ready, or the route may not run this turn. A later turn sends the
/// message, unless a hook would have had to look at it.
#[tokio::test]
async fn a_turn_without_a_route_keeps_its_message() {
    let hook = |event| format!("[[hooks.{event}]]\ncommand = 'true'\n");
    for (settings, sent) in [
        (String::new(), true),
        (hook("PreToolUse"), true),
        (hook("SessionStart"), false),
        (hook("UserPromptSubmit"), false),
    ] {
        for native in [false, true] {
            let provider = match native {
                false => provider_config(ProviderId::DeepSeek, "deepseek-v4-pro", false),
                true => provider_config(ProviderId::Fake, "fake-ok", false),
            };
            let chat = Chat::on(provider, Vec::new());
            chat.settings(&settings);
            let ready = chat.runtime.snapshot();
            let mut control = PromptControl::yolo(true);
            if native {
                chat.runtime.state.write().unwrap().model.api = "native-cli".into();
                control = control.without_tools();
            }
            let response = chat.send(chat.request("one"), control).await;
            let ending = match native {
                false => "provider_unavailable",
                true => "runtime_error",
            };
            assert_eq!(response.stop_reason, ending);
            assert_eq!(chat.shown(), [row("user", "one")], "{settings}");
            assert_eq!(chat.session().messages.len(), usize::from(sent));

            let mut works = ready;
            works.provider_config =
                provider_config(ProviderId::Fake, ocean_runtime::FAKE_TOOL_MODEL, false);
            works.model.id = ocean_runtime::FAKE_TOOL_MODEL.into();
            *chat.runtime.state.write().unwrap() = works;
            let response = chat.say("two").await;
            assert!(response.ok, "{}", response.stderr);
            assert_eq!(chat.asked().1.contains("one"), sent);
            let shown = chat.shown();
            assert_eq!(shown[..2], [row("user", "one"), row("user", "two")]);
        }
    }
}

/// People see it, with what the hook said. No request holds it until it is sent again
/// and the hook lets it through.
#[cfg(unix)]
#[tokio::test]
async fn no_model_gets_what_a_hook_refused() {
    let chat = Chat::new(Vec::new());
    let hook = |script: &str| {
        chat.settings(&format!(
            "[[hooks.UserPromptSubmit]]\nname = 'check'\ncommand = '/bin/sh'\n\
             args = ['-c', '''{script}''']\n"
        ));
    };
    let refuse = "grep -q secret && echo no secrets >&2 && exit 2; exit 0";
    hook(refuse);
    let mut request = chat.request("the secret");
    request.images = Some(picture());
    let refused = chat.send(request, PromptControl::yolo(true)).await;
    assert_eq!(refused.stop_reason, "hook_blocked");
    let entries = chat.entries();
    assert_eq!(chat.shown()[0], row("user", "the secret"));
    assert_eq!(entries[0].images.len(), 1);
    assert_eq!((entries.len(), &*entries[1].role), (2, NOTICE_ROLE));
    assert!(entries[0].timestamp_ms.is_some());
    assert!(chat.session().messages.is_empty());
    let hand_over = || {
        chat.runtime
            .write_handoff(chat.id, None, &SessionDiff::default())
    };
    assert!(hand_over().is_err(), "nothing that it may name was asked");

    // An Ocean from before shows it as a line and sends it as little.
    let saved = serde_json::to_value(chat.session()).unwrap();
    assert_eq!(saved["notices"][0]["text"], "the secret");
    assert_eq!(saved["notices"][0]["row"], 0);

    assert!(chat.say("hello").await.ok);
    let (roles, words) = chat.asked();
    assert_eq!(roles, ["user"]);
    assert!(!words.contains("secret"));
    assert_eq!(chat.session().title.as_deref(), Some("hello"));
    let handoff = hand_over().unwrap().unwrap();
    let handoff = std::fs::read_to_string(handoff.path).unwrap();
    assert!(!handoff.contains("secret"), "{handoff}");

    hook("exit 0");
    assert!(chat.say("the secret").await.ok);
    assert!(chat.asked().1.contains("the secret"));
    let said = chat.shown();
    let secrets = said.iter().filter(|(_, text)| text == "the secret");
    assert_eq!(secrets.count(), 2);
}

/// Nobody knows what the hook would have said.
#[cfg(unix)]
#[tokio::test]
async fn no_model_gets_a_message_whose_hook_was_stopped_or_is_broken() {
    let chat = Chat::new(Vec::new());
    let started = chat.folder.path("started");
    chat.settings(&format!(
        "[[hooks.UserPromptSubmit]]\ncommand = '/bin/sh'\n\
         args = ['-c', 'touch {started}; sleep 60']\ntimeout = 60\n"
    ));
    let cancel = CancellationToken::new();
    let control = PromptControl::yolo(true).with_cancel(cancel.clone());
    let stop = async {
        while !Path::new(&started).exists() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        cancel.cancel();
    };
    let (response, ()) = tokio::join!(chat.send(chat.request("one"), control), stop);
    assert_eq!(response.stop_reason, "cancelled");

    chat.settings("[[hooks.UserPromptSubmi]]\ncommand = 'x'\non_failure = 'block'\n");
    let response = chat.say("two").await;
    assert_eq!(response.stop_reason, "policy_hook_broken");
    assert_eq!(chat.shown(), [row("user", "one"), row("user", "two")]);

    chat.settings("");
    assert!(chat.say("three").await.ok);
    assert_eq!(chat.asked().0, ["user"]);
}

/// The chat it was sent to would carry it out of the computers of its owner.
#[tokio::test]
async fn no_model_gets_a_message_that_had_to_stay_here() {
    let hosted = provider_config(ProviderId::DeepSeek, "deepseek-v4-pro", true);
    let chat = Chat::on(hosted, Vec::new());
    let control = PromptControl::yolo(true).with_local_only(true);
    let refused = chat.send(chat.request("my diary"), control).await;
    assert_eq!(refused.stop_reason, "local_only");
    assert_eq!(chat.shown(), [row("user", "my diary")]);
    assert!(chat.say("two").await.ok);
    assert!(!chat.asked().1.contains("my diary"));
}

#[tokio::test]
async fn a_restart_keeps_the_message_of_a_turn_that_had_not_begun() {
    let chat = Chat::new(Vec::new());
    drop(chat.admit(&chat.request("one")).await);
    for _ in 0..2 {
        assert!(chat.runtime.interrupt_unfinished_turns().is_empty());
    }
    assert_eq!(chat.shown(), [row("user", "one")]);
    let owed = chat.runtime.pending_continuations();
    assert!(owed[0].1.full_request, "it holds the only copy for a model");
}

/// It has the message of the turn before it, however early it ends itself.
#[tokio::test]
async fn a_turn_that_goes_on_after_a_wait_repeats_no_message() {
    let chat = Chat::new(vec![vec![breaks_off()], vec![breaks_off()]]);
    assert!(!chat.say("one").await.ok);
    assert_eq!(chat.shown(), [row("user", "one")]);
    let request = chat.request("one");
    let goes_on = || TurnProvenance {
        goes_on: true,
        ..Default::default()
    };
    let admitted = async || {
        let mut request = request.clone();
        request.request_id = Some(RequestId::new_v4());
        let lease = chat.admit_as(&request, goes_on()).await;
        (request, lease)
    };

    drop(admitted().await);
    assert!(chat.runtime.interrupt_unfinished_turns().is_empty());
    assert_eq!(chat.shown(), [row("user", "one")], "after a restart");

    let (request, lease) = admitted().await;
    chat.runtime
        .record_turn_completed_with_lease(&lease, &stopped(request.request_id))
        .unwrap();
    drop(lease);
    assert_eq!(chat.shown(), [row("user", "one")], "after it was dropped");

    let ready = chat.runtime.snapshot();
    let not_ready = provider_config(ProviderId::DeepSeek, "deepseek-v4-pro", false);
    *chat.runtime.state.write().unwrap() = state_from_provider_config(not_ready);
    let control = || PromptControl::yolo(true).going_on_after(Some(1));
    let (request, lease) = admitted().await;
    let response = chat.run(request, control(), lease).await;
    assert_eq!(response.stop_reason, "provider_unavailable");
    assert_eq!(chat.shown(), [row("user", "one")]);

    *chat.runtime.state.write().unwrap() = ready;
    let (request, lease) = admitted().await;
    let response = chat.run(request, control(), lease).await;
    assert!(response.ok, "{}", response.stderr);
    assert_eq!(chat.shown(), [row("user", "one"), row("assistant", "done")]);
}

/// The next wake brings the same news.
#[tokio::test]
async fn a_wake_that_had_not_begun_leaves_nothing() {
    let chat = Chat::new(Vec::new());
    assert!(chat.say("one").await.ok);
    let mut session = chat.session();
    let turn = session.durable_turn.as_mut().unwrap();
    turn.origin = Some(TURN_ORIGIN_WAKE.into());
    turn.prompt = "Job 1 has ended.".into();
    turn.accepted_user_boundary = None;
    session.keep_unsaved(session::Unsaved::default());
    chat.runtime.save_session_for_test(session);
    assert_eq!(chat.shown(), [row("user", "one"), row("assistant", "done")]);
}
