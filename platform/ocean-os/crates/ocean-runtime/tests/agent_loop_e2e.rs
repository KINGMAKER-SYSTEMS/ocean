//! End-to-end agent-loop tests (OCEAN-105).
//!
//! These drive the *real* `run_agent` loop through a scripted [`MockProvider`]
//! injected via [`AgentConfig::with_provider`] — no network, no credentials. The
//! loop's actual behavior (truncation handling, error surfacing, multi-round
//! tool loops, cancellation) is exercised through the same code path production
//! takes, only with the provider stream swapped for a canned sequence.
//!
//! Covers the regressions the OCEAN-99/101/103 sweeps fixed:
//! - OCEAN-103: a complete tool_use that stops on `Length` (truncation) must be
//!   paired with a synthetic error tool_result — no orphan tool_use survives.
//! - OCEAN-101: a provider `Error`/blocked frame must surface as `Err`, not a
//!   silent empty success.
//! - Multi-round tool loop: tool_use → tool runs → final text → clean completion.
//! - Cancellation: a cancel mid-loop unwinds with `Cancelled`, no orphan call.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

use async_trait::async_trait;
use futures::stream;
use ocean_protocol::{
    AssistantMessage, AssistantMessageEvent, AssistantMessageEventStream, Content, Context, Error,
    Message, Model, Provider, StopReason, StreamOptions, ThinkingLevel, Usage,
};
use ocean_runtime::types::{
    AgentConfig, AgentEvent, AgentTool, AgentToolResult, PermissionDecision, PermissionPolicy,
};
use serde_json::Value;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

// ---------------------------------------------------------------------------
// MockProvider — replays a scripted sequence of provider "turns".
// ---------------------------------------------------------------------------

/// One scripted round of streamed provider events. Each call to
/// [`Provider::stream`] consumes the next `Turn` in order, so a multi-round
/// agent loop (tool_use → tool runs → final text) is driven by supplying a
/// `Vec<Turn>`.
type Turn = Vec<AssistantMessageEvent>;

/// A provider whose `stream` returns a canned sequence of events per call.
/// Round N of the agent loop receives `turns[N]`. Running past the end of the
/// script panics (a test bug — the loop asked for more turns than scripted).
struct MockProvider {
    turns: std::sync::Mutex<std::collections::VecDeque<Turn>>,
    contexts: std::sync::Mutex<Vec<Context>>,
    reasoning: std::sync::Mutex<Vec<Option<ThinkingLevel>>>,
    max_tokens: std::sync::Mutex<Vec<Option<u32>>>,
    calls: AtomicUsize,
    saw_bound_session_id: AtomicBool,
    fail_at: Option<usize>,
    /// When set, every reply reports a prompt this many times the loop's own
    /// estimate of the request: a local tokenizer denser than JSON length / 4.
    prompt_density: Option<f64>,
}

impl MockProvider {
    fn new(turns: Vec<Turn>) -> Self {
        Self {
            turns: std::sync::Mutex::new(turns.into()),
            contexts: std::sync::Mutex::new(Vec::new()),
            reasoning: std::sync::Mutex::new(Vec::new()),
            max_tokens: std::sync::Mutex::new(Vec::new()),
            calls: AtomicUsize::new(0),
            saw_bound_session_id: AtomicBool::new(false),
            fail_at: None,
            prompt_density: None,
        }
    }

    fn with_prompt_density(mut self, density: f64) -> Self {
        self.prompt_density = Some(density);
        self
    }

    fn call_count(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    fn saw_bound_session_id(&self) -> bool {
        self.saw_bound_session_id.load(Ordering::SeqCst)
    }

    fn contexts(&self) -> Vec<Context> {
        self.contexts.lock().unwrap().clone()
    }

    /// The reasoning level each provider round was asked for.
    fn reasoning(&self) -> Vec<Option<ThinkingLevel>> {
        self.reasoning.lock().unwrap().clone()
    }

    /// The output limit each provider round was sent.
    fn max_tokens(&self) -> Vec<Option<u32>> {
        self.max_tokens.lock().unwrap().clone()
    }
}

#[async_trait]
impl Provider for MockProvider {
    async fn stream(
        &self,
        model: &Model,
        context: &Context,
        options: &StreamOptions,
    ) -> ocean_protocol::Result<AssistantMessageEventStream> {
        self.saw_bound_session_id.store(
            options.session_id.as_deref() == Some("e2e"),
            Ordering::SeqCst,
        );
        let call = self.calls.fetch_add(1, Ordering::SeqCst);
        self.contexts.lock().unwrap().push(context.clone());
        self.reasoning.lock().unwrap().push(options.reasoning);
        self.max_tokens.lock().unwrap().push(options.max_tokens);
        if self.fail_at == Some(call) {
            return Ok(Box::pin(stream::iter([Err(Error::ProviderError {
                status: 503,
                body: "fixture unavailable".into(),
            })])));
        }
        let prompt = self
            .prompt_density
            .map(|density| (density * request_estimate(context) as f64).ceil() as u64);
        let turn = self.turns.lock().unwrap().pop_front().expect(
            "MockProvider ran out of scripted turns — loop requested more rounds than scripted",
        );
        let events: Vec<ocean_protocol::Result<AssistantMessageEvent>> = turn
            .into_iter()
            .map(|mut event| {
                let message = match &mut event {
                    AssistantMessageEvent::Done { message, .. }
                    | AssistantMessageEvent::Error { error: message, .. } => Some(message),
                    _ => None,
                };
                if let Some(message) = message {
                    if let Some(prompt) = prompt {
                        message.usage.input = prompt;
                        message.usage.output = 10;
                        message.usage.total_tokens = prompt + 10;
                    }
                    message.api.clone_from(&model.api);
                    message.provider.clone_from(&model.provider);
                    message.model.clone_from(&model.id);
                }
                Ok(event)
            })
            .collect();
        Ok(Box::pin(stream::iter(events)))
    }
}

/// A request's size as the loop estimates it: JSON length / 4 for the system
/// prompt, the tool schemas and each message.
fn request_estimate(context: &Context) -> usize {
    let estimate = |json: String| json.len() / 4;
    context
        .system_prompt
        .as_ref()
        .map_or(0, |system| estimate(serde_json::to_string(system).unwrap()))
        + estimate(serde_json::to_string(&context.tools).unwrap())
        + context
            .messages
            .iter()
            .map(|message| estimate(serde_json::to_string(message).unwrap()))
            .sum::<usize>()
}

// ---------------------------------------------------------------------------
// Helpers to build scripted events.
// ---------------------------------------------------------------------------

fn assistant_msg(content: Vec<Content>, stop: StopReason) -> AssistantMessage {
    AssistantMessage {
        content,
        api: "mock".into(),
        provider: "mock".into(),
        model: "mock".into(),
        usage: Usage::default(),
        stop_reason: stop,
        error_message: None,
        native_run: None,
        timestamp: 0,
    }
}

fn tool_call(id: &str, name: &str, args: Value) -> Content {
    Content::ToolCall {
        id: id.into(),
        name: name.into(),
        arguments: args,
        thought_signature: None,
    }
}

/// A `Done` terminal event carrying `content` and the given stop reason.
fn done(content: Vec<Content>, stop: StopReason) -> AssistantMessageEvent {
    AssistantMessageEvent::Done {
        reason: stop,
        message: assistant_msg(content, stop),
    }
}

/// A streamed text delta (so the loop's TextDelta emit path is exercised).
fn text_delta(s: &str) -> AssistantMessageEvent {
    AssistantMessageEvent::TextDelta {
        content_index: 0,
        delta: s.into(),
    }
}

// ---------------------------------------------------------------------------
// A no-op echo tool — records that it ran and echoes its args back.
// ---------------------------------------------------------------------------

struct EchoTool {
    ran: Arc<AtomicUsize>,
}

#[async_trait]
impl AgentTool for EchoTool {
    fn name(&self) -> &str {
        "echo"
    }
    fn description(&self) -> &str {
        "echoes its input back"
    }
    fn parameters(&self) -> Value {
        serde_json::json!({ "type": "object", "properties": {} })
    }
    // No permission required, so the loop runs it without consulting the policy.
    fn requires_permission(&self) -> bool {
        false
    }
    async fn execute(&self, _id: &str, args: Value) -> Result<AgentToolResult, String> {
        self.ran.fetch_add(1, Ordering::SeqCst);
        Ok(AgentToolResult::text(format!("echo: {args}")))
    }
}

// ---------------------------------------------------------------------------
// A permission-requiring tool — same as EchoTool but `requires_permission()`
// is true, so the loop consults `config.permission.check(...)` before running
// it. This is the seam that exercises the Allow / AllowSession / Deny gate arms.
// ---------------------------------------------------------------------------

struct GatedTool {
    ran: Arc<AtomicUsize>,
}

#[async_trait]
impl AgentTool for GatedTool {
    fn name(&self) -> &str {
        "gated"
    }
    fn description(&self) -> &str {
        "a tool that requires permission before running"
    }
    fn parameters(&self) -> Value {
        serde_json::json!({ "type": "object", "properties": {} })
    }
    // The crux: this forces the loop through the permission gate.
    fn requires_permission(&self) -> bool {
        true
    }
    async fn execute(&self, _id: &str, args: Value) -> Result<AgentToolResult, String> {
        self.ran.fetch_add(1, Ordering::SeqCst);
        Ok(AgentToolResult::text(format!("gated ran: {args}")))
    }
}

// ---------------------------------------------------------------------------
// A scriptable mock permission policy. Returns a pre-set decision and counts
// how many times `check` was consulted, so a test can assert the session cache
// (AllowSession) means the policy is NOT re-consulted on the second call.
//
// Implemented entirely in the test crate against the public `PermissionPolicy`
// trait + `PermissionDecision` enum — no production permission code is touched.
// ---------------------------------------------------------------------------

struct ScriptedPolicy {
    decision: PermissionDecision,
    checks: Arc<AtomicUsize>,
    check_all: bool,
}

impl ScriptedPolicy {
    fn new(decision: PermissionDecision) -> (Arc<Self>, Arc<AtomicUsize>) {
        Self::with_check_all(decision, false)
    }

    fn always_check(decision: PermissionDecision) -> (Arc<Self>, Arc<AtomicUsize>) {
        Self::with_check_all(decision, true)
    }

    fn with_check_all(
        decision: PermissionDecision,
        check_all: bool,
    ) -> (Arc<Self>, Arc<AtomicUsize>) {
        let checks = Arc::new(AtomicUsize::new(0));
        (
            Arc::new(Self {
                decision,
                checks: checks.clone(),
                check_all,
            }),
            checks,
        )
    }
}

#[async_trait]
impl PermissionPolicy for ScriptedPolicy {
    fn should_check(
        &self,
        _tool_name: &str,
        _args: &Value,
        tool_requires_permission: bool,
    ) -> bool {
        self.check_all || tool_requires_permission
    }

    async fn check(&self, _tool_name: &str, _args: &Value) -> PermissionDecision {
        self.checks.fetch_add(1, Ordering::SeqCst);
        self.decision.clone()
    }
}

fn user(s: &str) -> Message {
    Message::user_text(s)
}

fn collect_events(rx: &mut mpsc::UnboundedReceiver<AgentEvent>) -> Vec<AgentEvent> {
    let mut out = Vec::new();
    while let Ok(ev) = rx.try_recv() {
        out.push(ev);
    }
    out
}

/// No assistant tool_use may be left without a matching tool_result later in the
/// transcript (the invariant providers enforce on the *next* turn).
fn assert_no_orphan_tool_use(messages: &[Message]) {
    use std::collections::HashSet;
    let mut answered: HashSet<&str> = HashSet::new();
    for m in messages {
        if let Message::ToolResult(r) = m {
            answered.insert(r.tool_call_id.as_str());
        }
    }
    for m in messages {
        if let Message::Assistant(a) = m {
            for c in &a.content {
                if let Content::ToolCall { id, .. } = c {
                    assert!(
                        answered.contains(id.as_str()),
                        "orphan tool_use {id:?} has no matching tool_result: {messages:#?}",
                    );
                }
            }
        }
    }
}

fn base_config(provider: Arc<MockProvider>) -> AgentConfig {
    AgentConfig::new(Model::anthropic_claude_sonnet_4_6(), "test system")
        .with_session_id("e2e")
        .with_provider(provider)
}

fn dynamic_declaration_names(context: &Context) -> Vec<Vec<&str>> {
    context
        .dynamic_tool_declarations
        .iter()
        .map(|declaration| {
            declaration
                .tools
                .iter()
                .map(|tool| tool.name.as_str())
                .collect()
        })
        .collect()
}

fn kimi_k3_config(provider: Arc<MockProvider>) -> AgentConfig {
    AgentConfig::new(
        Model::openai_compat(
            "kimi",
            "kimi-k3",
            "https://api.moonshot.ai/v1",
            1_000_000,
            8_192,
        ),
        "test system",
    )
    .with_session_id("e2e")
    .with_provider(provider)
}

#[tokio::test]
async fn session_identity_reaches_every_provider_round() {
    let provider = Arc::new(MockProvider::new(vec![vec![done(
        vec![Content::text("done")],
        StopReason::Stop,
    )]]));
    let cfg = base_config(provider.clone());

    ocean_runtime::run_agent(&cfg, user("finish"), None)
        .await
        .expect("agent run succeeds");

    assert!(
        provider.saw_bound_session_id(),
        "AgentConfig.session_id must reach StreamOptions for provider cache identity"
    );
}

/// An explicit `Off` is an instruction, not the absence of one. Several models
/// think by default and bill for it (DeepSeek, current Claude, GPT-6), and each
/// encoder has a distinct wire shape for "off". The loop used to drop `Off`
/// before the encoder saw it, so picking "off" silently ran at the default.
#[tokio::test]
async fn explicit_thinking_off_reaches_the_provider_and_unset_stays_unset() {
    for (configured, expected) in [
        (None, None),
        (Some(ThinkingLevel::Off), Some(ThinkingLevel::Off)),
        (Some(ThinkingLevel::High), Some(ThinkingLevel::High)),
    ] {
        let provider = Arc::new(MockProvider::new(vec![vec![done(
            vec![Content::text("done")],
            StopReason::Stop,
        )]]));
        let mut cfg = base_config(provider.clone());
        if let Some(level) = configured {
            cfg = cfg.with_thinking(level);
        }

        ocean_runtime::run_agent(&cfg, user("finish"), None)
            .await
            .expect("agent run succeeds");

        assert_eq!(provider.reasoning(), vec![expected], "{configured:?}");
    }
}

/// A level already present on the caller's `StreamOptions` wins over the
/// config's level, as before.
#[tokio::test]
async fn stream_option_reasoning_takes_precedence_over_the_configured_level() {
    let provider = Arc::new(MockProvider::new(vec![vec![done(
        vec![Content::text("done")],
        StopReason::Stop,
    )]]));
    let mut cfg = base_config(provider.clone()).with_thinking(ThinkingLevel::Off);
    cfg.stream_options.reasoning = Some(ThinkingLevel::Low);

    ocean_runtime::run_agent(&cfg, user("finish"), None)
        .await
        .expect("agent run succeeds");

    assert_eq!(provider.reasoning(), vec![Some(ThinkingLevel::Low)]);
}

// ===========================================================================
// Scenario 1 — Truncated tool_use (OCEAN-103).
// Provider emits a *complete* tool_use but the round stops on `Length`
// (output truncated at the token limit after the call was assembled). The loop
// must NOT execute it and must pair it with a synthetic error tool_result so the
// transcript has no orphan tool_use.
// ===========================================================================
#[tokio::test]
async fn truncated_tool_use_is_paired_with_error_result_no_orphan() {
    let ran = Arc::new(AtomicUsize::new(0));
    let provider = Arc::new(MockProvider::new(vec![vec![
        text_delta("partial answer "),
        done(
            vec![
                Content::text("partial answer "),
                tool_call("call-trunc", "echo", serde_json::json!({ "x": 1 })),
            ],
            // Complete tool_use, but stopped on Length, NOT ToolUse.
            StopReason::Length,
        ),
    ]]));

    let cfg =
        base_config(provider.clone()).with_tools(vec![Arc::new(EchoTool { ran: ran.clone() })]);

    let run = ocean_runtime::run_agent(&cfg, user("do a thing"), None)
        .await
        .expect("truncated tool_use must not error the run; it pairs a synthetic result");

    // The tool was NOT executed (its args may be truncated, and the stop reason
    // was not ToolUse).
    assert_eq!(
        ran.load(Ordering::SeqCst),
        0,
        "truncated tool_use must not run the tool"
    );

    // Transcript is provider-valid: the orphan tool_use got a paired result.
    assert_no_orphan_tool_use(&run.messages);

    // That paired result is a flagged error so the model sees the call didn't
    // run (not a fake success).
    let Some(Message::ToolResult(tr)) = run.messages.last() else {
        panic!(
            "last message must be the synthetic paired tool result, got {:#?}",
            run.messages.last()
        );
    };
    assert!(tr.is_error, "truncated tool_use result must be is_error");
    assert_eq!(tr.tool_call_id, "call-trunc");

    // Exactly one provider round happened — the loop did not spin again.
    assert_eq!(provider.call_count(), 1);
}

// ===========================================================================
// Scenario 2 — Blocked / error response (OCEAN-101).
// Provider emits an `Error` frame → the loop must surface it as `Err`, never a
// silent empty success.
// ===========================================================================
#[tokio::test]
async fn provider_error_frame_surfaces_as_err_not_silent_success() {
    let provider = Arc::new(MockProvider::new(vec![vec![
        AssistantMessageEvent::Error {
            reason: StopReason::Error,
            error: AssistantMessage {
                error_message: Some("content blocked by provider safety filter".into()),
                ..assistant_msg(vec![], StopReason::Error)
            },
        },
    ]]));

    let cfg = base_config(provider);

    let err = ocean_runtime::run_agent(&cfg, user("trigger a block"), None)
        .await
        .err()
        .expect("a provider error frame must produce Err, not Ok(empty success)");

    let msg = format!("{err}");
    assert!(
        msg.contains("content blocked"),
        "the provider error message must surface to the caller, got: {msg}"
    );
}

// A provider stream that ends abruptly (no `Done`, no `Error` — abrupt EOF) must
// surface as an error after retrying once, not a silent empty success.
#[tokio::test]
async fn abrupt_eof_without_terminal_event_is_an_error() {
    let provider = Arc::new(MockProvider::new(vec![
        // Some text, then the stream just ends — no Done/Error terminal frame.
        vec![text_delta("typing")],
        // Retry also ends abruptly with no terminal frame.
        vec![text_delta("typing again")],
    ]));

    let cfg = base_config(provider.clone());

    let err = ocean_runtime::run_agent(&cfg, user("hi"), None)
        .await
        .err()
        .expect("a stream with no terminal event must be Err, not Ok");
    assert!(
        format!("{err}").contains("without a terminal event"),
        "abrupt EOF must surface as a 'without a terminal event' error, got: {err}"
    );
    assert_eq!(
        provider.call_count(),
        2,
        "abrupt EOF should retry once before failing"
    );
}

// A transport-level `Err` mid-stream must surface as an `Err` from the run.
#[tokio::test]
async fn transport_error_mid_stream_surfaces_as_err() {
    // Hand-roll a stream that yields a transport error directly (not the
    // protocol-level `Error` event, but a `Result::Err`).
    struct ErrProvider;
    #[async_trait]
    impl Provider for ErrProvider {
        async fn stream(
            &self,
            _m: &Model,
            _c: &Context,
            _o: &StreamOptions,
        ) -> ocean_protocol::Result<AssistantMessageEventStream> {
            let events: Vec<ocean_protocol::Result<AssistantMessageEvent>> =
                vec![Err(Error::Other("connection reset".into()))];
            Ok(Box::pin(stream::iter(events)))
        }
    }

    let cfg = AgentConfig::new(Model::anthropic_claude_sonnet_4_6(), "test")
        .with_session_id("e2e")
        .with_provider(Arc::new(ErrProvider));

    let err = ocean_runtime::run_agent(&cfg, user("hi"), None)
        .await
        .err()
        .expect("a transport error mid-stream must be Err");
    assert!(
        format!("{err}").contains("connection reset"),
        "transport error text must surface, got: {err}"
    );
}

// ===========================================================================
// Scenario 3 — Multi-round tool loop.
// Round 1: provider emits a tool_use (stop=ToolUse). The loop runs the tool.
// Round 2: provider emits final text (stop=Stop). Loop completes cleanly.
// ===========================================================================
#[tokio::test]
async fn final_round_after_tool_result_asks_for_the_reply_in_a_note() {
    /// Calls a tool in every round until a note tells it to stop.
    struct FinalizeOnNoteProvider {
        calls: AtomicUsize,
    }

    #[async_trait]
    impl Provider for FinalizeOnNoteProvider {
        async fn stream(
            &self,
            _model: &Model,
            context: &Context,
            _options: &StreamOptions,
        ) -> ocean_protocol::Result<AssistantMessageEventStream> {
            let round = self.calls.fetch_add(1, Ordering::SeqCst);
            let events = if context.messages.last().unwrap().is_runtime_note() {
                vec![
                    text_delta("final"),
                    done(vec![Content::text("final answer")], StopReason::Stop),
                ]
            } else {
                vec![done(
                    vec![tool_call(
                        &format!("call-{round}"),
                        "echo",
                        serde_json::json!({ "round": round }),
                    )],
                    StopReason::ToolUse,
                )]
            };
            Ok(Box::pin(stream::iter(events.into_iter().map(Ok))))
        }
    }

    let ran = Arc::new(AtomicUsize::new(0));
    let provider = Arc::new(FinalizeOnNoteProvider {
        calls: AtomicUsize::new(0),
    });
    let cfg = AgentConfig::new(Model::anthropic_claude_sonnet_4_6(), "test system")
        .with_session_id("e2e")
        .with_provider(provider.clone())
        .with_max_turns(2)
        .with_tools(vec![Arc::new(EchoTool { ran: ran.clone() })]);

    let run = ocean_runtime::run_agent(&cfg, user("use tools, then answer"), None)
        .await
        .expect("final round should produce text instead of another tool call");

    assert_eq!(
        ran.load(Ordering::SeqCst),
        1,
        "only the first round runs a tool"
    );
    assert_eq!(provider.calls.load(Ordering::SeqCst), 2);
    assert_eq!(run.stop_reason, "max_turns");
    assert!(!run.stopped_at_turn_limit);
    let Some(Message::Assistant(reply)) = run.messages.last() else {
        panic!("expected a final assistant reply");
    };
    let text: String = reply.content.iter().filter_map(Content::as_text).collect();
    assert_eq!(
        text,
        "final answer\n\nI reached the step limit for this turn."
    );
}

const DIAGNOSTIC_NOTE: &str = "Deferred diagnostics for example.rs";

fn diagnostic_write_config(
    cwd: &std::path::Path,
    max_turns: u32,
    followup: Option<Turn>,
) -> (AgentConfig, Arc<MockProvider>) {
    use ocean_runtime::tools::write::WriteTool;
    use ocean_runtime::types::{MutationSink, ToolSideEffect};

    #[derive(Default)]
    struct DiagnosticSink(AtomicBool);

    #[async_trait]
    impl MutationSink for DiagnosticSink {
        fn record(&self, _mutation: &ToolSideEffect) {
            self.0.store(true, Ordering::SeqCst);
        }

        async fn drain(&self) -> Option<String> {
            self.0
                .swap(false, Ordering::SeqCst)
                .then(|| DIAGNOSTIC_NOTE.to_string())
        }
    }

    let write_round = vec![done(
        vec![tool_call(
            "write-1",
            "write",
            serde_json::json!({ "path": "example.rs", "content": "fn main() {}" }),
        )],
        StopReason::ToolUse,
    )];
    let provider = Arc::new(MockProvider::new(
        std::iter::once(write_round).chain(followup).collect(),
    ));
    let sink = Arc::new(DiagnosticSink::default());
    let (permission, _) = ScriptedPolicy::new(PermissionDecision::Allow);
    let config = base_config(provider.clone())
        .with_max_turns(max_turns)
        .with_permission(permission)
        .with_tools(vec![Arc::new(
            WriteTool::for_cwd(cwd.to_path_buf()).with_mutation_sink(sink.clone()),
        )])
        .with_mutation_sink(sink);
    (config, provider)
}

#[tokio::test]
async fn deferred_diagnostics_preserve_the_reserved_synthesis_round() {
    let dir = tempfile::tempdir().unwrap();
    let (config, provider) = diagnostic_write_config(
        dir.path(),
        2,
        Some(vec![done(
            vec![Content::text("wrote the file")],
            StopReason::Stop,
        )]),
    );
    let run = ocean_runtime::run_agent(&config, user("write the file"), None)
        .await
        .unwrap();

    let contexts = provider.contexts();
    assert_requests_only_append(&contexts);
    assert!(matches!(
        contexts[1].messages.as_slice(),
        [.., Message::ToolResult(result), Message::User { content, .. }, note]
            if result.tool_call_id == "write-1"
                && content.iter().filter_map(Content::as_text).eq([DIAGNOSTIC_NOTE])
                && note.is_runtime_note()
    ));
    assert_eq!(run.stop_reason, "max_turns");
    assert!(!run.stopped_at_turn_limit);
    let Some(Message::Assistant(reply)) = run.messages.last() else {
        panic!("expected a final assistant reply");
    };
    let text: String = reply.content.iter().filter_map(Content::as_text).collect();
    assert_eq!(
        text,
        "wrote the file\n\nI reached the step limit for this turn."
    );
}

#[tokio::test]
async fn deferred_diagnostics_preserve_the_capped_tool_result_fallback() {
    let dir = tempfile::tempdir().unwrap();
    let (config, _) = diagnostic_write_config(dir.path(), 1, None);
    let run = ocean_runtime::run_agent(&config, user("write the file"), None)
        .await
        .unwrap();

    assert_eq!(run.stop_reason, "max_turns");
    assert!(run.stopped_at_turn_limit);
    assert!(matches!(
        run.messages.as_slice(),
        [.., Message::ToolResult(result), Message::User { content, .. }, Message::Assistant(reply)]
            if result.tool_call_id == "write-1"
                && content.iter().filter_map(Content::as_text).eq([DIAGNOSTIC_NOTE])
                && reply.content.iter().filter_map(Content::as_text).eq([
                    "I reached the step limit for this turn. The work so far is saved in this session; send \"continue\" to pick it up."
                ])
    ));
}

fn last_assistant_text(messages: &[Message]) -> String {
    messages
        .iter()
        .rev()
        .find_map(|message| match message {
            Message::Assistant(assistant) => Some(
                assistant
                    .content
                    .iter()
                    .filter_map(Content::as_text)
                    .collect::<String>(),
            ),
            _ => None,
        })
        .expect("final assistant text")
}

fn echo_call(id: &str) -> Turn {
    vec![done(
        vec![tool_call(
            id,
            "echo",
            serde_json::json!({ "marker": "RAW-TOOL-OUTPUT" }),
        )],
        StopReason::ToolUse,
    )]
}

#[tokio::test]
async fn tool_call_on_synthesis_round_is_refused_and_gets_one_more_summary_round() {
    let ran = Arc::new(AtomicUsize::new(0));
    let provider = Arc::new(MockProvider::new(vec![
        echo_call("call-1"),
        // Synthesis round: the model asks for a tool anyway.
        echo_call("call-2"),
        vec![done(
            vec![Content::text("Here is what I did and what is left.")],
            StopReason::Stop,
        )],
    ]));
    let cfg = AgentConfig::new(Model::anthropic_claude_sonnet_4_6(), "test system")
        .with_session_id("e2e")
        .with_provider(provider.clone())
        .with_max_turns(2)
        .with_tools(vec![Arc::new(EchoTool { ran: ran.clone() })]);

    let run = ocean_runtime::run_agent(&cfg, user("work, then answer"), None)
        .await
        .expect("the extra synthesis round should produce the reply");

    assert_eq!(provider.call_count(), 3);
    assert_eq!(
        ran.load(Ordering::SeqCst),
        1,
        "the synthesis-round tool call must not execute"
    );
    let contexts = provider.contexts();
    assert_requests_only_append(&contexts);
    assert!(contexts[1].messages.last().unwrap().is_runtime_note());
    let notes = runtime_notes(&run.messages);
    assert_eq!(notes.len(), 1, "the note is saved once: {notes:?}");
    assert!(notes[0].starts_with(WRAP_UP_NOTE), "{}", notes[0]);
    assert!(!run.stopped_at_turn_limit);
    assert_no_orphan_tool_use(&run.messages);
    let reply = last_assistant_text(&run.messages);
    assert!(
        reply.starts_with("Here is what I did and what is left."),
        "{reply}"
    );
    assert!(!reply.contains("RAW-TOOL-OUTPUT"), "{reply}");
}

#[tokio::test]
async fn round_limit_without_summary_ends_on_one_plain_line_not_tool_output() {
    let ran = Arc::new(AtomicUsize::new(0));
    let provider = Arc::new(MockProvider::new(vec![
        echo_call("call-1"),
        echo_call("call-2"),
        echo_call("call-3"),
    ]));
    let (tx, mut rx) = mpsc::unbounded_channel();
    let cfg = AgentConfig::new(Model::anthropic_claude_sonnet_4_6(), "test system")
        .with_session_id("e2e")
        .with_provider(provider.clone())
        .with_max_turns(2)
        .with_tools(vec![Arc::new(EchoTool { ran: ran.clone() })]);

    let run = ocean_runtime::run_agent(&cfg, user("never stops calling tools"), Some(tx))
        .await
        .expect("a turn that hits the limit still ends cleanly");

    assert_eq!(provider.call_count(), 3, "limit plus one synthesis retry");
    assert_eq!(ran.load(Ordering::SeqCst), 1);
    assert!(run.stopped_at_turn_limit);
    assert_no_orphan_tool_use(&run.messages);

    let reply = last_assistant_text(&run.messages);
    assert!(reply.starts_with("I reached the step limit"), "{reply}");
    assert!(!reply.contains("RAW-TOOL-OUTPUT"), "{reply}");
    assert!(!reply.contains("echo"), "{reply}");
    assert!(!reply.contains('\n'), "one line, no dump: {reply}");

    let streamed: String = collect_events(&mut rx)
        .into_iter()
        .filter_map(|event| match event {
            AgentEvent::TextDelta { delta, .. } => Some(delta),
            _ => None,
        })
        .collect();
    assert!(!streamed.contains("RAW-TOOL-OUTPUT"), "{streamed}");
    assert!(streamed.ends_with(&reply), "{streamed}");
}

#[tokio::test]
async fn clean_final_synthesis_error_retries_without_replaying_tools() {
    let ran = Arc::new(AtomicUsize::new(0));
    let provider = Arc::new(MockProvider::new(vec![
        vec![done(
            vec![tool_call("call-1", "echo", serde_json::json!({}))],
            StopReason::ToolUse,
        )],
        vec![AssistantMessageEvent::Error {
            reason: StopReason::Error,
            error: AssistantMessage {
                error_message: Some("one-off final synthesis failure".into()),
                ..assistant_msg(vec![], StopReason::Error)
            },
        }],
        vec![done(
            vec![Content::text("recovered final answer")],
            StopReason::Stop,
        )],
    ]));
    let cfg = AgentConfig::new(Model::anthropic_claude_sonnet_4_6(), "test system")
        .with_session_id("e2e")
        .with_provider(provider.clone())
        .with_max_turns(2)
        .with_tools(vec![Arc::new(EchoTool { ran: ran.clone() })]);

    let run = ocean_runtime::run_agent(&cfg, user("inspect, then answer"), None)
        .await
        .expect("a clean final synthesis failure should recover");

    assert_eq!(provider.call_count(), 3);
    assert_eq!(
        ran.load(Ordering::SeqCst),
        1,
        "tool side effects must not replay"
    );
    let last_text = run
        .messages
        .iter()
        .rev()
        .find_map(|message| match message {
            Message::Assistant(assistant) => assistant.content.iter().find_map(|c| c.as_text()),
            _ => None,
        })
        .expect("recovered final assistant text");
    assert_eq!(last_text, "recovered final answer");
}

#[tokio::test]
async fn multi_round_tool_loop_runs_tool_then_completes() {
    let ran = Arc::new(AtomicUsize::new(0));
    let provider = Arc::new(MockProvider::new(vec![
        // Round 1: a tool call.
        vec![done(
            vec![tool_call(
                "call-1",
                "echo",
                serde_json::json!({ "msg": "hi" }),
            )],
            StopReason::ToolUse,
        )],
        // Round 2: final answer.
        vec![
            text_delta("all "),
            text_delta("done"),
            done(vec![Content::text("all done")], StopReason::Stop),
        ],
    ]));

    let cfg =
        base_config(provider.clone()).with_tools(vec![Arc::new(EchoTool { ran: ran.clone() })]);

    let (tx, mut rx) = mpsc::unbounded_channel();
    let run = ocean_runtime::run_agent(&cfg, user("use the tool"), Some(tx))
        .await
        .expect("multi-round tool loop must complete cleanly");

    // The tool ran exactly once.
    assert_eq!(
        ran.load(Ordering::SeqCst),
        1,
        "echo tool should have run once"
    );
    // Two provider rounds: the tool-call round and the final-text round.
    assert_eq!(provider.call_count(), 2);
    // Transcript is provider-valid — the tool_use has its matching result.
    assert_no_orphan_tool_use(&run.messages);
    // The run did not stop at the turn limit.
    assert!(!run.stopped_at_turn_limit);

    // Transcript shape: user, assistant(tool_use), tool_result, assistant(text).
    assert!(matches!(run.messages.first(), Some(Message::User { .. })));
    let last_text = run
        .messages
        .iter()
        .rev()
        .find_map(|m| match m {
            Message::Assistant(a) => a.content.iter().find_map(|c| c.as_text()),
            _ => None,
        })
        .expect("a final assistant text block");
    assert_eq!(last_text, "all done");

    // Event stream carried a ToolExecutionStart + End pair for the call.
    let events = collect_events(&mut rx);
    assert!(
        events.iter().any(
            |e| matches!(e, AgentEvent::ToolExecutionStart { tool_name, .. } if tool_name == "echo")
        ),
        "expected a ToolExecutionStart for echo"
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, AgentEvent::ToolExecutionEnd { tool_name, is_error, .. } if tool_name == "echo" && !is_error)),
        "expected a non-error ToolExecutionEnd for echo"
    );
    // And the streamed text deltas reached the bus.
    assert!(
        events
            .iter()
            .any(|e| matches!(e, AgentEvent::TextDelta { delta, .. } if delta == "all ")),
        "expected the streamed text delta to be emitted"
    );
}

// ===========================================================================
// Scenario 4 — Cancellation mid-loop.
// The loop checks the cancel token between rounds and mid-stream. We cancel
// after round 1's tool call, so round 2 must never run and the loop unwinds with
// `Cancelled` — without leaving an orphan tool_use. Cancellation becomes ready
// at the exact tool-completion boundary, so the runtime must checkpoint a
// conservative consumed/error result before returning.
// ===========================================================================
#[tokio::test]
async fn cancel_after_tool_round_unwinds_clean_no_orphan() {
    let ran = Arc::new(AtomicUsize::new(0));
    let later_ran = Arc::new(AtomicUsize::new(0));
    let token = CancellationToken::new();

    // A tool whose execution cancels the run — simulating a halt arriving while
    // a tool was running. The loop's between-rounds cancel check then fires
    // before round 2.
    struct CancellingTool {
        ran: Arc<AtomicUsize>,
        token: CancellationToken,
    }
    #[async_trait]
    impl AgentTool for CancellingTool {
        fn name(&self) -> &str {
            "echo"
        }
        fn description(&self) -> &str {
            "cancels the run when called"
        }
        fn parameters(&self) -> Value {
            serde_json::json!({ "type": "object", "properties": {} })
        }
        async fn execute(&self, _id: &str, _args: Value) -> Result<AgentToolResult, String> {
            self.ran.fetch_add(1, Ordering::SeqCst);
            self.token.cancel();
            Ok(AgentToolResult::text("ran, then cancelled"))
        }
    }

    // A later exclusive barrier that must never execute after the first tool
    // cancels, but whose assistant tool call still needs a synthetic result in
    // the durable checkpoint.
    struct NeverTool(Arc<AtomicUsize>);
    #[async_trait]
    impl AgentTool for NeverTool {
        fn name(&self) -> &str {
            "later"
        }
        fn description(&self) -> &str {
            "must not run after cancellation"
        }
        fn parameters(&self) -> Value {
            serde_json::json!({ "type": "object", "properties": {} })
        }
        async fn execute(&self, _id: &str, _args: Value) -> Result<AgentToolResult, String> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(AgentToolResult::text("unexpected"))
        }
    }

    let provider = Arc::new(MockProvider::new(vec![
        // Round 1: cancelling tool followed by a later exclusive barrier.
        vec![done(
            vec![
                tool_call("call-1", "echo", serde_json::json!({})),
                tool_call("call-2", "later", serde_json::json!({})),
            ],
            StopReason::ToolUse,
        )],
        // Round 2 should NEVER be requested — the cancel check fires first. If
        // the loop did request it, MockProvider has a scripted turn to give, so
        // we'd see call_count == 2 (and the test below catches that).
        vec![done(
            vec![Content::text("should not happen")],
            StopReason::Stop,
        )],
    ]));

    let mut cfg = base_config(provider.clone()).with_tools(vec![
        Arc::new(CancellingTool {
            ran: ran.clone(),
            token: token.clone(),
        }),
        Arc::new(NeverTool(later_ran.clone())),
    ]);
    cfg.stream_options.cancel = Some(token);

    let (tx, mut rx) = mpsc::unbounded_channel();
    let err = ocean_runtime::run_agent(&cfg, user("use the tool then we halt"), Some(tx))
        .await
        .err()
        .expect("a cancel after the tool round must unwind with Err(Cancelled)");
    assert!(
        matches!(err, ocean_runtime::AgentError::Cancelled),
        "expected AgentError::Cancelled, got {err:?}"
    );

    // The tool ran once (round 1), and round 2 was never requested from the
    // provider — the between-rounds cancel check stopped the loop.
    assert_eq!(ran.load(Ordering::SeqCst), 1);
    assert_eq!(
        later_ran.load(Ordering::SeqCst),
        0,
        "later execution barrier must not start after cancellation"
    );
    assert_eq!(
        provider.call_count(),
        1,
        "round 2 must not have been requested after cancel"
    );

    let mut checkpoint = None;
    while let Ok(event) = rx.try_recv() {
        if let AgentEvent::TurnCheckpoint { messages, .. } = event {
            checkpoint = Some(messages);
        }
    }
    let checkpoint = checkpoint.expect("cancelled tool batch must be checkpointed");
    assert_eq!(
        checkpoint.len(),
        3,
        "assistant batch + both ordered results stay paired"
    );
    assert!(matches!(checkpoint[0], Message::Assistant(_)));
    assert!(matches!(
        &checkpoint[1],
        Message::ToolResult(result) if result.tool_call_id == "call-1"
    ));
    assert!(matches!(
        &checkpoint[2],
        Message::ToolResult(result)
            if result.is_error && result.tool_call_id == "call-2"
    ));
}

// ===========================================================================
// Scenario 5 — Cancellation DURING a long-running tool call (OCEAN-116).
// Before this fix, once a tool started executing the loop blocked on it until
// it returned, even if the turn was cancelled — the only cancel checks were at
// turn-start and between provider stream chunks, never while a tool was in
// flight. This test fires a tool that sleeps far longer than the test's patience,
// cancels the run from another task shortly after the tool starts, and asserts:
//   1. the run unwinds with `Cancelled` PROMPTLY (well under the tool's duration),
//   2. the slow tool never reached its completion line (it was aborted, not awaited).
// If the loop awaited the tool to completion, the test would block for the full
// sleep and the "finished" flag would be set — both of which we reject.
// ===========================================================================
#[tokio::test]
async fn cancel_during_long_tool_aborts_promptly_without_awaiting_completion() {
    use std::sync::atomic::AtomicBool;
    use std::time::{Duration, Instant};

    // How long the fake tool "runs" for. Deliberately huge relative to the
    // promptness bound below: if cancellation were NOT racing the tool, the run
    // would block for this entire duration.
    const TOOL_RUN: Duration = Duration::from_secs(30);
    // Cancellation is fired this long after the run starts (enough for the tool
    // to have begun executing).
    const CANCEL_AFTER: Duration = Duration::from_millis(150);
    // The run must return within this bound after cancel — far below TOOL_RUN.
    const PROMPTNESS_BOUND: Duration = Duration::from_secs(5);

    let started = Arc::new(AtomicBool::new(false));
    let finished = Arc::new(AtomicBool::new(false));
    let token = CancellationToken::new();

    // A tool that records when it starts, sleeps for a long time, then records
    // completion. The cancel must abort it between "started" and "finished".
    struct SlowTool {
        started: Arc<AtomicBool>,
        finished: Arc<AtomicBool>,
        run_for: Duration,
    }
    #[async_trait]
    impl AgentTool for SlowTool {
        fn name(&self) -> &str {
            "slow"
        }
        fn description(&self) -> &str {
            "sleeps for a long time, simulating a slow bash / network tool"
        }
        fn parameters(&self) -> Value {
            serde_json::json!({ "type": "object", "properties": {} })
        }
        // No permission gate, so the loop runs it directly.
        fn requires_permission(&self) -> bool {
            false
        }
        async fn execute(&self, _id: &str, _args: Value) -> Result<AgentToolResult, String> {
            self.started.store(true, Ordering::SeqCst);
            tokio::time::sleep(self.run_for).await;
            // Reached ONLY if the tool was awaited to completion — i.e. the bug.
            self.finished.store(true, Ordering::SeqCst);
            Ok(AgentToolResult::text("slow tool finished"))
        }
    }

    let provider = Arc::new(MockProvider::new(vec![
        // Round 1: emit the slow tool call.
        vec![done(
            vec![tool_call("call-slow", "slow", serde_json::json!({}))],
            StopReason::ToolUse,
        )],
        // Round 2 must NEVER run — the tool is aborted mid-flight and the loop
        // unwinds with Cancelled before requesting another round.
        vec![done(
            vec![Content::text("should not happen")],
            StopReason::Stop,
        )],
    ]));

    let mut cfg = base_config(provider.clone()).with_tools(vec![Arc::new(SlowTool {
        started: started.clone(),
        finished: finished.clone(),
        run_for: TOOL_RUN,
    })]);
    cfg.stream_options.cancel = Some(token.clone());

    // Fire the cancel from a separate task shortly after the run begins, while
    // the slow tool is mid-sleep.
    let canceller = {
        let token = token.clone();
        tokio::spawn(async move {
            tokio::time::sleep(CANCEL_AFTER).await;
            token.cancel();
        })
    };

    let start = Instant::now();
    let err = ocean_runtime::run_agent(&cfg, user("run the slow tool"), None)
        .await
        .err()
        .expect("cancel during a long tool call must unwind with Err(Cancelled)");
    let elapsed = start.elapsed();
    let _ = canceller.await;

    // 1. Unwound with Cancelled.
    assert!(
        matches!(err, ocean_runtime::AgentError::Cancelled),
        "expected AgentError::Cancelled, got {err:?}"
    );
    // 2. The tool DID start (so we genuinely tested mid-execution cancel, not a
    //    between-rounds one).
    assert!(
        started.load(Ordering::SeqCst),
        "the slow tool should have started executing before the cancel"
    );
    // 3. The tool was aborted, NOT awaited to completion.
    assert!(
        !finished.load(Ordering::SeqCst),
        "the slow tool must have been aborted mid-flight, not run to completion"
    );
    // 4. The run returned PROMPTLY — well under the tool's full duration. This is
    //    the core of OCEAN-116: cancel takes effect without waiting for the tool.
    assert!(
        elapsed < PROMPTNESS_BOUND,
        "run must unwind promptly after cancel ({elapsed:?}), not block for the \
         tool's full {TOOL_RUN:?}"
    );
    // 5. Round 2 was never requested.
    assert_eq!(
        provider.call_count(),
        1,
        "the loop must not request another round after cancelling a tool"
    );
}

// ===========================================================================
// Scenario 5b — Halt DURING a silent (never-yielding) provider stream.
//
// The defect (spec §1): the stream-read boundary at `agent_loop.rs:205` checks
// the cancel token *post-yield* — `if is_cancelled(config)` runs only after
// `stream.next().await` resolves. A provider that accepts the connection and
// then goes silent (no Done, no error, no bytes — the "accepts then stalls"
// hang) leaves `stream.next().await` blocked forever, so a user Halt landing on
// that silent socket is ignored until the 120s byte-idle read_timeout or the
// 300s round deadline fires — NOT immediate.
//
// This test reproduces the silent socket with a provider whose stream is
// `futures::stream::pending()` (next() is Pending forever), trips the
// CancellationToken from a second task ~50ms in, and asserts the post-fix
// contract: the run unwinds with `Err(AgentError::Cancelled)` inside a
// sub-second outer budget — far below 120s/300s — proving a cancel-race at the
// read boundary (not a wall-clock bound) broke the blocking read.
//
// ASSERTION DIRECTION (load-bearing): the outer-budget-elapsed branch is a
// TEST FAILURE (panic), never an expected pass. Pre-fix the run stays blocked
// in `stream.next().await` past the 750ms budget and the test MUST fail here;
// post-fix the biased `select!` resolves the cancel arm promptly and it passes.
// Real time only — `start_paused` would auto-fire the 300s round deadline and
// invalidate the proof.
// ===========================================================================
#[tokio::test]
async fn halt_during_silent_provider_stream_cancels_promptly() {
    use std::time::{Duration, Instant};

    // Trip the token this long after the run starts — long enough for round 1
    // to have entered `stream_work` and be blocked on `stream.next().await`,
    // short enough to land well inside the outer budget.
    const CANCEL_AFTER: Duration = Duration::from_millis(50);
    // Sub-second outer budget. Far below the 120s read_timeout and the 300s
    // round deadline — if the run is still live at this point, Halt did NOT
    // break the silent read, i.e. the pre-fix bug. Elapsing here is a failure.
    const OUTER_BUDGET: Duration = Duration::from_millis(750);

    let token = CancellationToken::new();

    // A provider whose stream NEVER resolves — its `next()` is `Pending`
    // forever (no Done, no Error, no items). This is the silent socket: the
    // existing MockProvider can't express "never yields" (it pops scripted
    // turns), so we reuse the same `Provider` impl pattern locally and return
    // `futures::stream::pending()` boxed as the protocol's event stream.
    struct SilentProvider {
        calls: Arc<AtomicUsize>,
    }
    #[async_trait]
    impl Provider for SilentProvider {
        async fn stream(
            &self,
            _model: &Model,
            _context: &Context,
            _options: &StreamOptions,
        ) -> ocean_protocol::Result<AssistantMessageEventStream> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            // `pending::<T>()` is a stream of `T` that never yields anything —
            // `StreamExt::next()` on it is Pending forever, exactly the silent
            // socket. `Box::pin` coerces the concrete stream to `BoxStream`.
            Ok(Box::pin(stream::pending::<
                ocean_protocol::Result<AssistantMessageEvent>,
            >()))
        }
    }

    let calls = Arc::new(AtomicUsize::new(0));
    // `with_provider` takes `Arc<dyn Provider>`, so build the config directly
    // (mirroring `base_config`) rather than through the `Arc<MockProvider>`
    // helper.
    let provider: Arc<dyn Provider> = Arc::new(SilentProvider {
        calls: calls.clone(),
    });
    let mut cfg = AgentConfig::new(Model::anthropic_claude_sonnet_4_6(), "test system")
        .with_session_id("e2e")
        .with_provider(provider);
    cfg.stream_options.cancel = Some(token.clone());

    // Trip the token from a second task a fixed interval after the run begins,
    // while the loop is blocked mid-stream-read. (Not at run start: the
    // start-of-round `is_cancelled` guard would bail before calling the
    // provider, which is a different path and wouldn't exercise the boundary.)
    let canceller = {
        let token = token.clone();
        tokio::spawn(async move {
            tokio::time::sleep(CANCEL_AFTER).await;
            token.cancel();
        })
    };

    let start = Instant::now();
    let outcome = tokio::time::timeout(
        OUTER_BUDGET,
        ocean_runtime::run_agent(&cfg, user("anything — provider is silent"), None),
    )
    .await;
    let elapsed = start.elapsed();
    let _ = canceller.await;

    // SELF-VALIDATION (deliberately BEFORE the budget panic below): the provider
    // stream MUST have been entered — call_count == 1 proves the run got past
    // the start-of-round `is_cancelled` guard and was genuinely blocked on the
    // never-yielding read (`stream.next().await`), not stalled earlier in setup.
    // This is what makes the budget-elapse failure proof of the read-boundary
    // defect rather than a generic hang that never reached the provider.
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "round 1 must have entered stream_work and blocked on the silent stream"
    );

    // The load-bearing assertion: the run MUST resolve inside the budget.
    // Elapsing means the silent-stream read was not broken by Halt — the
    // post-fix cancel-race at the read boundary is missing (the pre-fix bug).
    let result = outcome.unwrap_or_else(|_elapsed| {
        panic!(
            "run did NOT unwind on Halt within {OUTER_BUDGET:?} (elapsed {elapsed:?}); \
             the silent provider stream blocked `stream.next().await` past the \
             budget, so Halt was ignored until the 120s/300s wall-clock bound — \
             the read-boundary cancel-race (spec §6) is absent"
        );
    });

    match result {
        Err(ocean_runtime::AgentError::Cancelled) => {}
        other => panic!(
            "expected Err(AgentError::Cancelled) within {OUTER_BUDGET:?}; got {}",
            match other {
                Err(e) => format!("Err({e:?})"),
                Ok(_) => "Ok(AgentRun)".to_string(),
            }
        ),
    }
}

// Pre-cancelled before any round: must bail before touching the provider at all.
#[tokio::test]
async fn pre_cancelled_run_never_calls_provider() {
    let token = CancellationToken::new();
    token.cancel();

    let provider = Arc::new(MockProvider::new(vec![vec![done(
        vec![Content::text("never reached")],
        StopReason::Stop,
    )]]));

    let mut cfg = base_config(provider.clone());
    cfg.stream_options.cancel = Some(token);

    let err = ocean_runtime::run_agent(&cfg, user("hi"), None)
        .await
        .err()
        .expect("a pre-cancelled run must return Err");
    assert!(matches!(err, ocean_runtime::AgentError::Cancelled));
    assert_eq!(
        provider.call_count(),
        0,
        "pre-cancelled run must never call the provider"
    );
}

// ===========================================================================
// Scenario 6 — Permission gate: Deny arm + OCEAN-60 orphan invariant (OCEAN-197).
//
// The model calls a permission-requiring tool; the policy returns `Deny`. The
// gate must:
//   1. NOT execute the tool (no side effect — `ran` stays 0),
//   2. emit a `PermissionDenied` event and append an is_error tool_result so the
//      transcript stays provider-valid (the call has a matching result),
//   3. NEVER emit a `ToolExecutionStart` for that tool_call_id — the Deny arm's
//      `continue` fires *before* the Start emit (OCEAN-60: no Start-without-End
//      orphan on the event stream for a denied call).
//
// This proves no-execution (ran == 0, no Start) and the orphan invariant: if the
// gate were broken (Deny fell through to execution or emitted Start), `ran` would
// be 1 and/or a ToolExecutionStart for "gated" would appear — both rejected here.
// ===========================================================================
#[tokio::test]
async fn denied_tool_does_not_run_and_emits_no_execution_start() {
    let ran = Arc::new(AtomicUsize::new(0));
    let (policy, checks) = ScriptedPolicy::new(PermissionDecision::Deny {
        reason: "operator denied".into(),
    });

    let provider = Arc::new(MockProvider::new(vec![
        // Round 1: the model calls the gated tool.
        vec![done(
            vec![tool_call(
                "call-deny",
                "gated",
                serde_json::json!({ "x": 1 }),
            )],
            StopReason::ToolUse,
        )],
        // Round 2: after the denial result is fed back, the model wraps up. (The
        // loop continues the turn — denial is not a hard stop — so it needs a
        // final round to terminate cleanly.)
        vec![done(
            vec![Content::text("understood, stopping")],
            StopReason::Stop,
        )],
    ]));

    let cfg = base_config(provider.clone())
        .with_tools(vec![Arc::new(GatedTool { ran: ran.clone() })])
        .with_permission(policy);

    let (tx, mut rx) = mpsc::unbounded_channel();
    let run = ocean_runtime::run_agent(&cfg, user("call the gated tool"), Some(tx))
        .await
        .expect("a denied tool does not error the run — it pairs a denial result");

    // 1. The policy WAS consulted for the gated call.
    assert_eq!(
        checks.load(Ordering::SeqCst),
        1,
        "the Deny gate must be consulted once"
    );
    // 2. The tool was NEVER executed — no side effect.
    assert_eq!(
        ran.load(Ordering::SeqCst),
        0,
        "a denied tool must not execute"
    );
    // 3. Transcript is provider-valid: the tool_use got a matching (error) result.
    assert_no_orphan_tool_use(&run.messages);
    let denial = run
        .messages
        .iter()
        .find_map(|m| match m {
            Message::ToolResult(tr) if tr.tool_call_id == "call-deny" => Some(tr),
            _ => None,
        })
        .expect("the denied call must have a paired tool_result");
    assert!(
        denial.is_error,
        "the denial tool_result must be flagged is_error"
    );

    let events = collect_events(&mut rx);
    // 4. A PermissionDenied event was emitted for the gated tool.
    assert!(
        events.iter().any(|e| matches!(
            e,
            AgentEvent::PermissionDenied { tool_name, reason, .. }
                if tool_name == "gated" && reason == "operator denied"
        )),
        "expected a PermissionDenied event for the gated tool"
    );
    // 5. OCEAN-60 orphan invariant: NO ToolExecutionStart for the denied call.
    //    The Deny arm `continue`s before the Start emit, so a denied call must
    //    never appear on the stream as a Start (which would then have no End).
    assert!(
        !events.iter().any(|e| matches!(
            e,
            AgentEvent::ToolExecutionStart { tool_call_id, .. } if tool_call_id == "call-deny"
        )),
        "a denied tool must NOT emit ToolExecutionStart (OCEAN-60 orphan invariant)"
    );
    // And, symmetrically, no End either (nothing ran).
    assert!(
        !events.iter().any(|e| matches!(
            e,
            AgentEvent::ToolExecutionEnd { tool_name, .. } if tool_name == "gated"
        )),
        "a denied tool must not emit ToolExecutionEnd"
    );
}

// ===========================================================================
// Scenario 7 — Permission gate: AllowSession caches across calls (OCEAN-197).
//
// The policy returns `AllowSession` on first check. The model calls the same
// gated tool twice in one session/run. The gate must consult the policy only
// ONCE — the first AllowSession records the tool name in the run's session
// allow-set, and the second call skips the gate entirely (`needs_perm` is false
// once the name is cached). Both calls execute.
//
// Verified by the policy's check counter: `checks == 1` despite two executions.
// If the cache were broken, the policy would be consulted twice (checks == 2).
// ===========================================================================
#[tokio::test]
async fn allow_session_caches_decision_across_calls() {
    let ran = Arc::new(AtomicUsize::new(0));
    let (policy, checks) = ScriptedPolicy::new(PermissionDecision::AllowSession);

    let provider = Arc::new(MockProvider::new(vec![
        // Round 1: first call to the gated tool — gate is consulted, returns
        // AllowSession, caches the name.
        vec![done(
            vec![tool_call("call-a", "gated", serde_json::json!({ "n": 1 }))],
            StopReason::ToolUse,
        )],
        // Round 2: second call to the SAME tool — must run WITHOUT consulting the
        // policy again (session cache hit).
        vec![done(
            vec![tool_call("call-b", "gated", serde_json::json!({ "n": 2 }))],
            StopReason::ToolUse,
        )],
        // Round 3: wrap up.
        vec![done(vec![Content::text("both done")], StopReason::Stop)],
    ]));

    let cfg = base_config(provider.clone())
        .with_tools(vec![Arc::new(GatedTool { ran: ran.clone() })])
        .with_permission(policy);

    let run = ocean_runtime::run_agent(&cfg, user("call gated twice"), None)
        .await
        .expect("AllowSession run must complete cleanly");

    // Both calls executed.
    assert_eq!(
        ran.load(Ordering::SeqCst),
        2,
        "both gated calls should have run"
    );
    // The cache works: the policy was consulted exactly ONCE across two calls.
    assert_eq!(
        checks.load(Ordering::SeqCst),
        1,
        "AllowSession must cache — the policy is consulted once, not per call"
    );
    // Transcript stays provider-valid.
    assert_no_orphan_tool_use(&run.messages);
    assert_eq!(provider.call_count(), 3);
}

// ===========================================================================
// Scenario 8 — Permission gate: Allow arm (OCEAN-197 sanity/contrast).
//
// The policy returns `Allow`. The gated tool runs normally and emits a
// Start/End pair. Allow does NOT cache (unlike AllowSession), so a second call
// would consult the policy again — but here one call suffices to confirm the
// happy path: gate consulted, tool runs, Start+End emitted.
// ===========================================================================
#[tokio::test]
async fn allow_lets_gated_tool_run_normally() {
    let ran = Arc::new(AtomicUsize::new(0));
    let (policy, checks) = ScriptedPolicy::new(PermissionDecision::Allow);

    let provider = Arc::new(MockProvider::new(vec![
        vec![done(
            vec![tool_call("call-ok", "gated", serde_json::json!({}))],
            StopReason::ToolUse,
        )],
        vec![done(vec![Content::text("done")], StopReason::Stop)],
    ]));

    let cfg = base_config(provider.clone())
        .with_tools(vec![Arc::new(GatedTool { ran: ran.clone() })])
        .with_permission(policy);

    let (tx, mut rx) = mpsc::unbounded_channel();
    let run = ocean_runtime::run_agent(&cfg, user("call gated once"), Some(tx))
        .await
        .expect("Allow run must complete cleanly");

    assert_eq!(
        checks.load(Ordering::SeqCst),
        1,
        "the Allow gate must be consulted once"
    );
    assert_eq!(
        ran.load(Ordering::SeqCst),
        1,
        "an allowed gated tool must run"
    );
    assert_no_orphan_tool_use(&run.messages);

    let events = collect_events(&mut rx);
    assert!(
        events.iter().any(|e| matches!(
            e,
            AgentEvent::ToolExecutionStart { tool_call_id, tool_name, .. }
                if tool_call_id == "call-ok" && tool_name == "gated"
        )),
        "an allowed gated tool must emit ToolExecutionStart"
    );
    assert!(
        events.iter().any(|e| matches!(
            e,
            AgentEvent::ToolExecutionEnd { tool_name, is_error, .. }
                if tool_name == "gated" && !is_error
        )),
        "an allowed gated tool must emit a non-error ToolExecutionEnd"
    );
}

// ===========================================================================
// Scenario 9 — Manual policy broadens approval to otherwise-safe tools.
// ===========================================================================
#[tokio::test]
async fn manual_policy_can_check_every_tool_call() {
    let ran = Arc::new(AtomicUsize::new(0));
    let (policy, checks) = ScriptedPolicy::always_check(PermissionDecision::Allow);
    let provider = Arc::new(MockProvider::new(vec![
        vec![done(
            vec![tool_call("call-safe", "echo", serde_json::json!({}))],
            StopReason::ToolUse,
        )],
        vec![done(vec![Content::text("done")], StopReason::Stop)],
    ]));

    let cfg = base_config(provider)
        .with_tools(vec![Arc::new(EchoTool { ran: ran.clone() })])
        .with_permission(policy);

    ocean_runtime::run_agent(&cfg, user("call the safe tool"), None)
        .await
        .expect("manual approval of a safe tool must complete");

    assert_eq!(checks.load(Ordering::SeqCst), 1);
    assert_eq!(ran.load(Ordering::SeqCst), 1);
}

// ===========================================================================
/// An OpenAI route, where the next round lists what a search found until
/// `call_tool` is turned on there.
fn listed_config(provider: Arc<MockProvider>) -> AgentConfig {
    let mut config = base_config(provider);
    config.model = Model::codex("gpt-6.2", 272_000, 128_000);
    config
}

fn search_call(id: &str, query: &str) -> Content {
    tool_call(id, "search_tools", serde_json::json!({ "query": query }))
}

#[tokio::test]
async fn tool_discovery_reduces_context_and_preserves_active_tools_across_retry() {
    let registry = ocean_runtime::CapabilityRegistry::builtin_only();
    let mut tools = registry
        .tools_for_session(&ocean_runtime::SessionContext::default())
        .await;
    let ran = Arc::new(AtomicUsize::new(0));
    tools.push(Arc::new(EchoTool { ran: ran.clone() }));
    let gated_ran = Arc::new(AtomicUsize::new(0));
    tools.push(Arc::new(GatedTool {
        ran: gated_ran.clone(),
    }));
    let catalog_len = tools.len();

    let done_round = vec![done(vec![Content::text("done")], StopReason::Stop)];
    let eager = Arc::new(MockProvider::new(vec![done_round.clone()]));
    let prompt = Message::user_text("find an Ocean tool");
    ocean_runtime::run_agent(
        &listed_config(eager.clone())
            .with_tools(tools.clone())
            .with_tool_discovery(true)
            .with_max_turns(2),
        prompt.clone(),
        None,
    )
    .await
    .unwrap();

    let provider = Arc::new(MockProvider {
        fail_at: Some(1),
        ..MockProvider::new(vec![
            vec![done(
                vec![
                    search_call("find-echo", "echo"),
                    search_call("find-denied", "unavailablewidget"),
                    tool_call("same-batch", "echo", Value::Null),
                    tool_call("guessed", "unavailablewidget", Value::Null),
                ],
                StopReason::ToolUse,
            )],
            vec![done(
                vec![
                    tool_call("after-retry", "echo", Value::Null),
                    search_call("find-gated", "gated"),
                ],
                StopReason::ToolUse,
            )],
            vec![done(
                vec![
                    tool_call("denied", "gated", Value::Null),
                    search_call("late-search", "web_fetch"),
                ],
                StopReason::ToolUse,
            )],
            done_round,
        ])
    });
    let (policy, checks) = ScriptedPolicy::new(PermissionDecision::Deny {
        reason: "fixture".into(),
    });
    let config = listed_config(provider.clone())
        .with_tools(tools)
        .with_tool_discovery(true)
        .with_max_turns(4)
        .with_permission(policy);
    let run = ocean_runtime::run_agent(&config, prompt, None)
        .await
        .unwrap();
    let attempts = provider.contexts();
    let [initial, failure, retry, next, last] = attempts.as_slice() else {
        panic!("expected four rounds with a clean retry");
    };
    assert_eq!(initial.tools.len(), 7);
    assert!(initial
        .system_prompt
        .as_deref()
        .unwrap()
        .contains("search_tools"));
    assert!(attempts
        .iter()
        .all(|ctx| ctx.system_prompt == initial.system_prompt));
    assert!(attempts
        .iter()
        .all(|ctx| ctx.dynamic_tool_declarations.is_empty()));
    let definitions = |ctx: &Context| serde_json::to_value(&ctx.tools).unwrap();
    assert_eq!(definitions(failure), definitions(retry));
    assert_eq!(retry.tools.last().unwrap().name, "echo");
    assert!(next.tools.iter().any(|tool| tool.name == "echo"));
    assert_eq!(next.tools.last().unwrap().name, "gated");
    assert!(next
        .tools
        .iter()
        .all(|tool| tool.name != "unavailablewidget"));
    assert_eq!(definitions(next), definitions(last));

    // Same JSON bytes / 4 estimate as the runtime's context-trimming heuristic.
    let estimated_tokens = |ctx: &Context| {
        serde_json::to_vec(&(&ctx.system_prompt, &ctx.messages, &ctx.tools))
            .unwrap()
            .len()
            / 4
    };
    let eager_context = &eager.contexts()[0];
    assert_eq!(eager_context.tools.len(), catalog_len);
    assert!(eager_context
        .tools
        .iter()
        .all(|tool| tool.name != "search_tools"));
    let before = estimated_tokens(eager_context);
    let after = estimated_tokens(initial);
    eprintln!("Initial context estimate: {before} tokens ({catalog_len} schemas) -> {after} tokens ({} schemas)", initial.tools.len());
    assert!(
        after * 2 < before,
        "first request should use less than half the context"
    );

    let result = |id| {
        run.messages
            .iter()
            .find_map(|message| match message {
                Message::ToolResult(result) if result.tool_call_id == id => Some(result),
                _ => None,
            })
            .unwrap()
    };
    assert!(result("same-batch").is_error);
    assert!(result("guessed").is_error);
    let unknown: Value =
        serde_json::from_str(result("find-denied").content[0].as_text().unwrap()).unwrap();
    assert_eq!(unknown["matches"], serde_json::json!([]));
    assert!(result("denied").is_error);
    let late = result("late-search");
    assert!(late.is_error);
    assert!(late.content[0]
        .as_text()
        .unwrap()
        .contains("another tool-use round"));
    assert_eq!(checks.load(Ordering::SeqCst), 1);
    assert_eq!(gated_ran.load(Ordering::SeqCst), 0);
    assert_eq!(ran.load(Ordering::SeqCst), 1);
}

/// A tool that only has a name to be found by.
struct NamedTool(String);

#[async_trait]
impl AgentTool for NamedTool {
    fn name(&self) -> &str {
        &self.0
    }
    fn description(&self) -> &str {
        "x"
    }
    fn parameters(&self) -> Value {
        serde_json::json!({ "type": "object", "properties": {} })
    }
    async fn execute(&self, _id: &str, _args: Value) -> Result<AgentToolResult, String> {
        Ok(AgentToolResult::text("ok"))
    }
}

#[tokio::test]
async fn a_search_with_a_full_tool_list_keeps_the_tool_called_beside_it() {
    let tools: Vec<Arc<dyn AgentTool>> = ["alpha", "beta"]
        .iter()
        .flat_map(|group| (0..8).map(move |i| format!("{group}_{i}")))
        .chain(["navigate".to_string()])
        .map(|name| Arc::new(NamedTool(name)) as Arc<dyn AgentTool>)
        .collect();
    let provider = Arc::new(MockProvider::new(vec![
        vec![done(
            vec![search_call("a", "alpha"), search_call("b", "beta")],
            StopReason::ToolUse,
        )],
        vec![done(
            vec![
                search_call("n", "navigate"),
                tool_call("use", "alpha_7", Value::Null),
            ],
            StopReason::ToolUse,
        )],
        vec![done(vec![Content::text("done")], StopReason::Stop)],
    ]));
    let config = listed_config(provider.clone())
        .with_tools(tools)
        .with_tool_discovery(true)
        .with_max_turns(5);
    ocean_runtime::run_agent(&config, user("open a page"), None)
        .await
        .unwrap();
    let contexts = provider.contexts();
    let offered = |round: usize, name: &str| contexts[round].tools.iter().any(|t| t.name == name);
    assert!(offered(1, "alpha_7") && offered(1, "alpha_6") && !offered(1, "navigate"));
    assert!(offered(2, "navigate"), "a full list makes room");
    assert!(offered(2, "alpha_7"), "just called");
    assert!(!offered(2, "alpha_6"), "weakest match of the oldest search");
}

#[tokio::test]
async fn a_blank_tool_search_activates_the_tool_the_user_named() {
    let mut tools = ocean_runtime::CapabilityRegistry::builtin_only()
        .tools_for_session(&ocean_runtime::SessionContext::default())
        .await;
    let ran = Arc::new(AtomicUsize::new(0));
    tools.push(Arc::new(EchoTool { ran: ran.clone() }));
    let provider = Arc::new(MockProvider::new(vec![
        vec![done(
            vec![tool_call("blank", "search_tools", serde_json::json!({}))],
            StopReason::ToolUse,
        )],
        vec![done(
            vec![tool_call("use", "echo", Value::Null)],
            StopReason::ToolUse,
        )],
        vec![done(vec![Content::text("done")], StopReason::Stop)],
    ]));
    let config = listed_config(provider.clone())
        .with_tools(tools)
        .with_tool_discovery(true)
        .with_max_turns(4);
    ocean_runtime::run_agent(&config, user("Call echo and report back"), None)
        .await
        .unwrap();
    let offered = |round: usize| {
        provider.contexts()[round]
            .tools
            .iter()
            .any(|tool| tool.name == "echo")
    };
    assert!(!offered(0));
    assert!(offered(1));
    assert_eq!(ran.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn tool_discovery_rebuilds_schema_metadata_on_same_session_after_upgrade() {
    struct VersionedTool(AtomicUsize);
    #[async_trait]
    impl AgentTool for VersionedTool {
        fn name(&self) -> &str {
            "versioned_fixture"
        }
        fn description(&self) -> &str {
            "Fixture with an upgraded parameter"
        }
        fn parameters(&self) -> Value {
            match self.0.load(Ordering::SeqCst) {
                1 => {
                    serde_json::json!({"type": "object", "properties": {"indigo": {"type": "string"}}})
                }
                _ => {
                    serde_json::json!({"type": "object", "properties": {"vermilion": {"type": "string"}}})
                }
            }
        }
        async fn execute(&self, _: &str, _: Value) -> Result<AgentToolResult, String> {
            unreachable!("only discovery is scripted")
        }
    }

    let tool = Arc::new(VersionedTool(AtomicUsize::new(1)));
    let mut tools = ocean_runtime::tools::default_tools();
    tools.push(tool.clone());
    let mut history = Vec::new();
    for (version, key) in [(1, "indigo"), (2, "vermilion")] {
        tool.0.store(version, Ordering::SeqCst);
        history.push(Message::user_text(key));
        let provider = Arc::new(MockProvider::new(vec![
            vec![done(
                vec![search_call(&format!("old-key-{version}"), "indigo")],
                StopReason::ToolUse,
            )],
            vec![done(
                vec![search_call(&format!("new-key-{version}"), "vermilion")],
                StopReason::ToolUse,
            )],
            vec![done(vec![Content::text("done")], StopReason::Stop)],
        ]));
        let cfg = listed_config(provider.clone())
            .with_tools(tools.clone())
            .with_tool_discovery(true);
        history = ocean_runtime::run_agent_with_history(&cfg, history, None)
            .await
            .unwrap()
            .messages;
        let contexts = provider.contexts();
        let schema = |round: usize| {
            contexts[round]
                .tools
                .iter()
                .find(|definition| definition.name == tool.name())
        };
        assert!(schema(0).is_none());
        assert_eq!(schema(1).is_some(), version == 1);
        let properties = schema(2).unwrap().parameters["properties"]
            .as_object()
            .unwrap();
        assert_eq!(properties.len(), 1);
        assert!(properties.contains_key(key));
    }
}

// Kimi K3 dynamic tools. The first round sees only search_tools; a successful
// search loads full schemas for the next request, never the current batch.
// ===========================================================================
#[tokio::test]
async fn kimi_k3_without_real_tools_preserves_the_no_tools_boundary() {
    let provider = Arc::new(MockProvider::new(vec![vec![done(
        vec![Content::text("no tools")],
        StopReason::Stop,
    )]]));
    let cfg = kimi_k3_config(provider.clone());

    ocean_runtime::run_agent(&cfg, user("answer directly"), None)
        .await
        .expect("tool-free K3 run succeeds");

    let contexts = provider.contexts();
    assert_eq!(contexts.len(), 1);
    assert!(contexts[0].tools.is_empty());
    assert!(contexts[0].dynamic_tool_declarations.is_empty());
    assert!(
        !contexts[0]
            .system_prompt
            .as_deref()
            .unwrap_or_default()
            .contains("search_tools"),
        "without real tools, Ocean must not advertise a synthetic tool"
    );
}

#[tokio::test]
async fn kimi_k3_reserved_search_tool_collision_fails_closed() {
    struct CollisionTool;

    #[async_trait]
    impl AgentTool for CollisionTool {
        fn name(&self) -> &str {
            "search_tools"
        }
        fn description(&self) -> &str {
            "must not shadow Ocean's synthetic discovery tool"
        }
        fn parameters(&self) -> Value {
            serde_json::json!({"type": "object"})
        }
        fn requires_permission(&self) -> bool {
            false
        }
        async fn execute(&self, _id: &str, _args: Value) -> Result<AgentToolResult, String> {
            panic!("colliding tool must never execute")
        }
    }

    let provider = Arc::new(MockProvider::new(vec![vec![done(
        vec![Content::text("must not be reached")],
        StopReason::Stop,
    )]]));
    let cfg = kimi_k3_config(provider.clone()).with_tools(vec![Arc::new(CollisionTool)]);

    let error = match ocean_runtime::run_agent(&cfg, user("test collision"), None).await {
        Ok(_) => panic!("reserved collision must fail closed"),
        Err(error) => error,
    };
    assert!(error.to_string().contains("reserved"));
    assert_eq!(
        provider.call_count(),
        0,
        "no eager fallback request is sent"
    );
}

#[tokio::test]
async fn kimi_k3_search_loads_then_executes_target_on_next_round() {
    let ran = Arc::new(AtomicUsize::new(0));
    let provider = Arc::new(MockProvider::new(vec![
        vec![done(
            vec![tool_call(
                "search-1",
                "search_tools",
                serde_json::json!({"query": "echo"}),
            )],
            StopReason::ToolUse,
        )],
        vec![done(
            vec![tool_call(
                "echo-1",
                "echo",
                serde_json::json!({"value": "hello"}),
            )],
            StopReason::ToolUse,
        )],
        vec![done(vec![Content::text("finished")], StopReason::Stop)],
    ]));
    let cfg =
        kimi_k3_config(provider.clone()).with_tools(vec![Arc::new(EchoTool { ran: ran.clone() })]);

    let run = ocean_runtime::run_agent(&cfg, user("echo hello"), None)
        .await
        .expect("dynamic tool run succeeds");

    assert_eq!(ran.load(Ordering::SeqCst), 1, "loaded target executes once");
    assert_no_orphan_tool_use(&run.messages);
    let contexts = provider.contexts();
    assert_eq!(contexts.len(), 3);
    assert_eq!(
        contexts[0]
            .tools
            .iter()
            .map(|tool| tool.name.as_str())
            .collect::<Vec<_>>(),
        vec!["search_tools"]
    );
    assert!(contexts[0].dynamic_tool_declarations.is_empty());
    assert_eq!(contexts[1].dynamic_tool_declarations.len(), 1);
    assert_eq!(
        contexts[1].dynamic_tool_declarations[0]
            .tools
            .iter()
            .map(|tool| tool.name.as_str())
            .collect::<Vec<_>>(),
        vec!["echo"],
        "search result injects the full target schema on the next round"
    );
    assert_eq!(
        contexts[1].dynamic_tool_declarations[0].before_message,
        contexts[1].messages.len(),
        "the first declaration follows the completed search result"
    );
    assert_eq!(
        contexts[2].dynamic_tool_declarations[0].before_message, 3,
        "later requests retain the declaration before the historical target call"
    );
    assert!(matches!(
        &contexts[2].messages[3],
        Message::Assistant(message)
            if message.content.iter().any(|content| matches!(
                content,
                Content::ToolCall { name, .. } if name == "echo"
            ))
    ));
}

#[tokio::test]
async fn kimi_k3_rejects_unloaded_target_smuggled_beside_search_in_same_batch() {
    let ran = Arc::new(AtomicUsize::new(0));
    let provider = Arc::new(MockProvider::new(vec![
        vec![done(
            vec![
                tool_call(
                    "search-1",
                    "search_tools",
                    serde_json::json!({"query": "echo"}),
                ),
                tool_call("echo-early", "echo", serde_json::json!({"value": "no"})),
            ],
            StopReason::ToolUse,
        )],
        vec![done(vec![Content::text("stopped")], StopReason::Stop)],
    ]));
    let cfg =
        kimi_k3_config(provider.clone()).with_tools(vec![Arc::new(EchoTool { ran: ran.clone() })]);

    let run = ocean_runtime::run_agent(&cfg, user("try both"), None)
        .await
        .expect("unoffered target becomes a paired error result");

    assert_eq!(
        ran.load(Ordering::SeqCst),
        0,
        "same-batch target must not execute"
    );
    assert_no_orphan_tool_use(&run.messages);
    let rejected = run.messages.iter().find_map(|message| match message {
        Message::ToolResult(result) if result.tool_call_id == "echo-early" => Some(result),
        _ => None,
    });
    let rejected = rejected.expect("same-batch call has a result");
    assert!(rejected.is_error);
    assert!(rejected.content[0]
        .as_text()
        .expect("text error")
        .contains("not offered in this provider round"));
    assert_eq!(
        provider.contexts()[1].dynamic_tool_declarations[0].tools[0].name,
        "echo",
        "the search still loads echo for later, without authorizing the current batch"
    );
}

#[tokio::test]
async fn kimi_k3_search_bypasses_permission_but_loaded_real_tool_keeps_gate() {
    let ran = Arc::new(AtomicUsize::new(0));
    let provider = Arc::new(MockProvider::new(vec![
        vec![done(
            vec![tool_call(
                "search-1",
                "search_tools",
                serde_json::json!({"query": "gated"}),
            )],
            StopReason::ToolUse,
        )],
        vec![done(
            vec![tool_call("gated-1", "gated", serde_json::json!({}))],
            StopReason::ToolUse,
        )],
        vec![done(vec![Content::text("denied safely")], StopReason::Stop)],
    ]));
    let (policy, checks) = ScriptedPolicy::always_check(PermissionDecision::Deny {
        reason: "operator denied".into(),
    });
    let cfg = kimi_k3_config(provider)
        .with_tools(vec![Arc::new(GatedTool { ran: ran.clone() })])
        .with_permission(policy);

    let run = ocean_runtime::run_agent(&cfg, user("use gated"), None)
        .await
        .expect("permission denial stays provider-valid");

    assert_eq!(
        checks.load(Ordering::SeqCst),
        1,
        "synthetic search_tools must bypass permission; only the real target is checked"
    );
    assert_eq!(
        ran.load(Ordering::SeqCst),
        0,
        "denied target never executes"
    );
    assert_no_orphan_tool_use(&run.messages);
    assert!(run.messages.iter().any(|message| matches!(
        message,
        Message::ToolResult(result)
            if result.tool_call_id == "gated-1" && result.is_error
    )));
}

#[tokio::test]
async fn resumed_kimi_k3_turn_restores_declarations_on_its_first_request() {
    let ran = Arc::new(AtomicUsize::new(0));
    let first_provider = Arc::new(MockProvider::new(vec![
        vec![done(
            vec![tool_call(
                "search-1",
                "search_tools",
                serde_json::json!({"query": "echo"}),
            )],
            StopReason::ToolUse,
        )],
        vec![done(
            vec![tool_call("echo-1", "echo", serde_json::json!({}))],
            StopReason::ToolUse,
        )],
        vec![done(vec![Content::text("first done")], StopReason::Stop)],
    ]));
    let first_cfg =
        kimi_k3_config(first_provider).with_tools(vec![Arc::new(EchoTool { ran: ran.clone() })]);
    let first = ocean_runtime::run_agent(&first_cfg, user("load and use echo"), None)
        .await
        .expect("first K3 turn succeeds");

    let mut resumed_history = first.messages;
    resumed_history.push(user("use the retained context"));
    let resumed_provider = Arc::new(MockProvider::new(vec![vec![done(
        vec![Content::text("resumed")],
        StopReason::Stop,
    )]]));
    let resumed_cfg =
        kimi_k3_config(resumed_provider.clone()).with_tools(vec![Arc::new(EchoTool { ran })]);
    ocean_runtime::run_agent_with_history(&resumed_cfg, resumed_history, None)
        .await
        .expect("resumed K3 turn succeeds");

    let contexts = resumed_provider.contexts();
    assert_eq!(contexts.len(), 1);
    assert_eq!(dynamic_declaration_names(&contexts[0]), vec![vec!["echo"]]);
    assert_eq!(contexts[0].dynamic_tool_declarations[0].before_message, 3);
    assert_eq!(contexts[0].tool_choice, ocean_protocol::ToolChoice::Auto);
}

#[tokio::test]
async fn kimi_k3_multiple_search_epochs_remain_separate_and_position_stable() {
    let echo_ran = Arc::new(AtomicUsize::new(0));
    let gated_ran = Arc::new(AtomicUsize::new(0));
    let provider = Arc::new(MockProvider::new(vec![
        vec![done(
            vec![tool_call(
                "search-1",
                "search_tools",
                serde_json::json!({"query": "echo"}),
            )],
            StopReason::ToolUse,
        )],
        vec![done(
            vec![tool_call("echo-1", "echo", serde_json::json!({}))],
            StopReason::ToolUse,
        )],
        vec![done(
            vec![tool_call(
                "search-2",
                "search_tools",
                serde_json::json!({"query": "gated"}),
            )],
            StopReason::ToolUse,
        )],
        vec![done(
            vec![tool_call("gated-1", "gated", serde_json::json!({}))],
            StopReason::ToolUse,
        )],
        vec![done(vec![Content::text("all done")], StopReason::Stop)],
    ]));
    let cfg = kimi_k3_config(provider.clone()).with_tools(vec![
        Arc::new(EchoTool {
            ran: echo_ran.clone(),
        }),
        Arc::new(GatedTool {
            ran: gated_ran.clone(),
        }),
    ]);
    ocean_runtime::run_agent(&cfg, user("use both"), None)
        .await
        .expect("multi-epoch K3 run succeeds");

    assert_eq!(echo_ran.load(Ordering::SeqCst), 1);
    assert_eq!(gated_ran.load(Ordering::SeqCst), 1);
    let contexts = provider.contexts();
    assert_eq!(contexts.len(), 5);
    assert_eq!(
        dynamic_declaration_names(&contexts[3]),
        vec![vec!["echo"], vec!["gated"]]
    );
    assert_eq!(
        contexts[3]
            .dynamic_tool_declarations
            .iter()
            .map(|declaration| declaration.before_message)
            .collect::<Vec<_>>(),
        vec![3, 7]
    );
    assert_eq!(
        dynamic_declaration_names(&contexts[4]),
        dynamic_declaration_names(&contexts[3]),
        "later request must not merge or rewrite prior epochs"
    );
    assert_eq!(
        contexts[4]
            .dynamic_tool_declarations
            .iter()
            .map(|declaration| declaration.before_message)
            .collect::<Vec<_>>(),
        vec![3, 7]
    );
}

#[tokio::test]
async fn kimi_k3_final_synthesis_keeps_its_tools_with_tool_choice_none() {
    let ran = Arc::new(AtomicUsize::new(0));
    let provider = Arc::new(MockProvider::new(vec![
        vec![done(
            vec![tool_call(
                "search-1",
                "search_tools",
                serde_json::json!({"query": "echo"}),
            )],
            StopReason::ToolUse,
        )],
        vec![done(
            vec![tool_call("echo-1", "echo", serde_json::json!({}))],
            StopReason::ToolUse,
        )],
        // Deliberately violate tool_choice none. Runtime dispatch must still
        // refuse the call, though its tool is declared.
        vec![done(
            vec![tool_call("echo-final", "echo", serde_json::json!({}))],
            StopReason::ToolUse,
        )],
        // The refused call earns one more round for the summary.
        vec![done(vec![Content::text("summary")], StopReason::Stop)],
    ]));
    let cfg = kimi_k3_config(provider.clone())
        .with_tools(vec![Arc::new(EchoTool { ran: ran.clone() })])
        .with_max_turns(3);
    let run = ocean_runtime::run_agent(&cfg, user("load then synthesize"), None)
        .await
        .expect("final synthesis succeeds");

    assert_eq!(ran.load(Ordering::SeqCst), 1);
    assert!(run.messages.iter().any(|message| matches!(
        message,
        Message::ToolResult(result)
            if result.tool_call_id == "echo-final" && result.is_error
    )));
    let contexts = provider.contexts();
    assert_requests_only_append(&contexts);
    assert_eq!(contexts[0].tools[0].name, "search_tools");
    for context in &contexts[1..] {
        assert_eq!(dynamic_declaration_names(context), vec![vec!["echo"]]);
        assert_eq!(context.dynamic_tool_declarations[0].before_message, 3);
    }
    use ocean_protocol::ToolChoice;
    assert_eq!(
        contexts.iter().map(|c| c.tool_choice).collect::<Vec<_>>(),
        [
            ToolChoice::Auto,
            ToolChoice::Auto,
            ToolChoice::None,
            ToolChoice::None
        ]
    );
    assert!(!run.stopped_at_turn_limit);
}

#[tokio::test]
async fn a_turn_too_short_to_use_a_search_is_not_told_to_search() {
    for (max_turns, told) in [(2, false), (3, true)] {
        let provider = Arc::new(MockProvider::new(vec![vec![done(
            vec![Content::text("done")],
            StopReason::Stop,
        )]]));
        let cfg = kimi_k3_config(provider.clone())
            .with_tools(vec![Arc::new(EchoTool {
                ran: Arc::default(),
            })])
            .with_max_turns(max_turns);
        ocean_runtime::run_agent(&cfg, user("answer"), None)
            .await
            .unwrap();
        let prompt = provider.contexts()[0].system_prompt.clone().unwrap();
        assert_eq!(prompt.contains("search_tools"), told, "{max_turns} rounds");
    }
}

#[tokio::test]
async fn ast_edit_uses_the_current_turn_and_exact_operator_approval() {
    use ocean_runtime::capability::{BuiltinProvider, CapabilityRegistry, SessionContext};
    use serde_json::json;
    use std::path::PathBuf;

    struct CodemodProvider(AtomicUsize);
    #[async_trait]
    impl Provider for CodemodProvider {
        async fn stream(
            &self,
            _: &Model,
            context: &Context,
            _: &StreamOptions,
        ) -> ocean_protocol::Result<AssistantMessageEventStream> {
            let event = match self.0.fetch_add(1, Ordering::SeqCst) {
                0 => done(
                    vec![tool_call(
                        "preview",
                        "ast_edit",
                        json!({
                            "path": "example.rs",
                            "query": "(function_item name: (identifier) @target)",
                            "replacement": "new"
                        }),
                    )],
                    StopReason::ToolUse,
                ),
                1 => {
                    let Some(Message::ToolResult(preview)) = context.messages.last() else {
                        panic!("missing preview result");
                    };
                    assert!(!preview.is_error);
                    let Content::Text { text } = &preview.content[0] else {
                        panic!("expected a text preview");
                    };
                    let info: Value = serde_json::from_str(text).unwrap();
                    done(
                        vec![tool_call(
                            "apply",
                            "ast_edit_apply",
                            json!({
                                "preview_id": info["preview_id"],
                                "changes": "fake model-supplied approval content"
                            }),
                        )],
                        StopReason::ToolUse,
                    )
                }
                _ => done(vec![Content::text("finished")], StopReason::Stop),
            };
            Ok(Box::pin(stream::iter([Ok(event)])))
        }
    }

    struct Operator {
        action: &'static str,
        path: PathBuf,
        cancel: CancellationToken,
        approvals: AtomicUsize,
    }

    #[async_trait]
    impl PermissionPolicy for Operator {
        fn should_check(&self, _: &str, _: &Value, _: bool) -> bool {
            false
        }

        async fn check(&self, _: &str, _: &Value) -> PermissionDecision {
            panic!("ordinary permission cannot approve a codemod");
        }

        async fn check_explicit(&self, tool_name: &str, preview: &Value) -> PermissionDecision {
            self.approvals.fetch_add(1, Ordering::SeqCst);
            assert_eq!(tool_name, "ast_edit_apply");
            assert_eq!(preview["path"], "example.rs");
            assert_eq!(preview["replacement_count"], 1);
            assert_eq!(preview["changes"][0]["before"], "old");
            assert_eq!(preview["changes"][0]["after"], "new");
            assert_eq!(std::fs::read_to_string(&self.path).unwrap(), "fn old() {}");
            match self.action {
                "deny" => PermissionDecision::Deny {
                    reason: "operator rejected".into(),
                },
                "cancel" => {
                    self.cancel.cancel();
                    PermissionDecision::Allow
                }
                "stale" => {
                    std::fs::write(&self.path, "fn out_of_band() {}").unwrap();
                    PermissionDecision::Allow
                }
                _ => PermissionDecision::AllowSession,
            }
        }
    }

    for (action, expected) in [
        ("allow", "fn new() {}"),
        ("deny", "fn old() {}"),
        ("cancel", "fn old() {}"),
        ("stale", "fn out_of_band() {}"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("example.rs");
        std::fs::write(&path, "fn old() {}").unwrap();
        let cancel = CancellationToken::new();
        let operator = Arc::new(Operator {
            action,
            path: path.clone(),
            cancel: cancel.clone(),
            approvals: AtomicUsize::new(0),
        });
        let registry = CapabilityRegistry::new(vec![Arc::new(BuiltinProvider::new())]);
        let ctx = SessionContext {
            cwd: dir.path().to_owned(),
            session_id: Some("fixture".into()),
            artifacts: true,
            structural_edits: true,
            ..Default::default()
        };
        let query_only = registry
            .tools_for_session(&SessionContext {
                structural_edits: false,
                ..ctx.clone()
            })
            .await;
        assert!(query_only.iter().any(|tool| tool.name() == "ast_grep"));
        assert!(query_only
            .iter()
            .all(|tool| !tool.name().starts_with("ast_edit")));
        let tools = registry.tools_for_session(&ctx).await;
        let mut config = AgentConfig::new(Model::anthropic_claude_sonnet_4_6(), "fixture")
            .with_provider(Arc::new(CodemodProvider(AtomicUsize::new(0))))
            .with_tools(tools)
            .with_permission(operator.clone());
        config.stream_options.cancel = Some(cancel);
        let run = ocean_runtime::run_agent(&config, user("structural edit"), None).await;
        if action == "cancel" {
            assert!(matches!(run, Err(ocean_runtime::AgentError::Cancelled)));
        } else {
            let run = run.unwrap();
            assert_no_orphan_tool_use(&run.messages);
            let applied = run
                .messages
                .iter()
                .find_map(|message| match message {
                    Message::ToolResult(result) if result.tool_call_id == "apply" => Some(result),
                    _ => None,
                })
                .unwrap();
            assert_eq!(applied.is_error, action != "allow");
            if action == "stale" {
                assert!(
                    matches!(&applied.content[0], Content::Text { text } if text.contains("stale structural preview"))
                );
            }
        }
        assert_eq!(operator.approvals.load(Ordering::SeqCst), 1);
        assert_eq!(std::fs::read_to_string(path).unwrap(), expected, "{action}");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }
}

/// A tool whose every result is `bytes` long, so a few rounds fill a small
/// context window.
struct BulkTool {
    bytes: usize,
}

#[async_trait]
impl AgentTool for BulkTool {
    fn name(&self) -> &str {
        "bulk"
    }
    fn description(&self) -> &str {
        "returns a large body"
    }
    fn parameters(&self) -> Value {
        serde_json::json!({ "type": "object", "properties": {} })
    }
    fn requires_permission(&self) -> bool {
        false
    }
    async fn execute(&self, _id: &str, _args: Value) -> Result<AgentToolResult, String> {
        Ok(AgentToolResult::text("x".repeat(self.bytes)))
    }
}

fn bulk_call(id: &str) -> Turn {
    vec![done(
        vec![tool_call(id, "bulk", serde_json::json!({}))],
        StopReason::ToolUse,
    )]
}

/// What the operator wrote in one provider request, message by message.
fn user_texts(context: &Context) -> Vec<String> {
    context
        .messages
        .iter()
        .filter(|message| !message.is_runtime_note())
        .filter_map(|message| match message {
            Message::User { content, .. } => {
                Some(content.iter().filter_map(Content::as_text).collect())
            }
            _ => None,
        })
        .collect()
}

/// The loop's own size estimate: serialized JSON length / 4.
fn estimated_tokens<T: serde::Serialize>(value: &T) -> usize {
    serde_json::to_string(value).unwrap().len() / 4
}

/// The number of tool results in one provider request.
fn tool_results(context: &Context) -> usize {
    context
        .messages
        .iter()
        .filter(|message| matches!(message, Message::ToolResult(_)))
        .count()
}

/// Runs three tool rounds whose results are `bytes` long against an 8k window
/// on a provider that is not GLM, and returns every provider request. Every
/// request must stay inside the trim's budget: window, less the reply, the
/// system prompt and the 5% margin that also covers the uncounted tool schemas.
async fn tight_window_requests(prompt: &str, bytes: usize) -> Vec<Context> {
    window_requests(prompt, bytes, 8_000).await
}

/// [`tight_window_requests`] against a window of `window` tokens.
async fn window_requests(prompt: &str, bytes: usize, window: u32) -> Vec<Context> {
    const REPLY: u32 = 1_000;
    const SYSTEM: &str = "test system";
    let provider = Arc::new(MockProvider::new(vec![
        bulk_call("bulk-1"),
        bulk_call("bulk-2"),
        bulk_call("bulk-3"),
        vec![done(vec![Content::text("done")], StopReason::Stop)],
    ]));
    let cfg = AgentConfig::new(
        Model::openai_compat(
            "mesh",
            "local-model",
            "http://peer.invalid/v1",
            window,
            REPLY,
        ),
        SYSTEM,
    )
    .with_session_id("e2e")
    .with_provider(provider.clone())
    .with_tools(vec![Arc::new(BulkTool { bytes })]);

    let run = ocean_runtime::run_agent(&cfg, user(prompt), None)
        .await
        .expect("agent run succeeds");
    assert_no_orphan_tool_use(&run.messages);
    assert_eq!(provider.call_count(), 4);
    let contexts = provider.contexts();
    let budget = (window - REPLY) as usize - estimated_tokens(&SYSTEM) - window as usize / 20;
    for context in &contexts {
        let size: usize = context.messages.iter().map(estimated_tokens).sum();
        assert!(size <= budget, "{size} > {budget}: {context:#?}");
    }
    contexts
}

#[tokio::test]
async fn a_tight_window_keeps_the_turns_instruction_on_every_provider() {
    let prompt = "Read with bulk three times, then answer with the first codeword.";
    let contexts = tight_window_requests(prompt, 12_000).await;
    let last = contexts.last().unwrap();

    // The window cannot hold the whole loop: the oldest tool round was trimmed.
    assert_eq!(tool_results(last), 2, "{last:#?}");
    // But the turn's own instruction is still the first thing the model reads.
    assert!(
        matches!(&last.messages[0], Message::User { .. }),
        "{last:#?}"
    );
    for context in &contexts {
        assert_eq!(user_texts(context), vec![prompt.to_string()]);
    }
}

#[tokio::test]
async fn a_restored_instruction_takes_its_room_from_the_oldest_kept_round() {
    // About 250 estimated tokens: inside the margin, so it is restored. Two
    // rounds of about 3,160 each fit the budget alone, but not with it, so
    // restoring it costs a round instead of overrunning the budget (asserted
    // for every request by the helper).
    let prompt = format!("Read with bulk three times. {}", "context ".repeat(110));
    let contexts = tight_window_requests(&prompt, 12_500).await;
    let last = contexts.last().unwrap();
    assert_eq!(tool_results(last), 1, "{last:#?}");
    assert_eq!(user_texts(last), vec![prompt.clone()]);
    assert!(matches!(&last.messages[0], Message::User { .. }));
}

#[tokio::test]
async fn an_instruction_past_the_trimming_margin_is_not_brought_back() {
    // window / 20 = 400 estimated tokens, about 1,600 bytes of JSON.
    let prompt = format!("Read with bulk three times. {}", "context ".repeat(300));
    let contexts = tight_window_requests(&prompt, 12_000).await;
    assert!(user_texts(contexts.last().unwrap()).is_empty());
}

/// The folder is only in the message that began the turn, so its line comes back when
/// the trim drops that message: for a steered turn and for a request that is too long
/// to come back itself.
#[tokio::test]
async fn a_tight_window_never_costs_the_turn_its_workspace_line() {
    let folder = std::path::Path::new("/work/ocean");
    let line = ocean_agent_sdk::turn_notes::workspace_line(folder, folder, Some("main"), None);
    let steer = "also run the tests";
    for (request, steered) in [
        ("Read with bulk.".to_owned(), None),
        ("Read with bulk.".to_owned(), Some(steer)),
        ("context ".repeat(300), None),
        ("context ".repeat(300), Some(steer)),
    ] {
        const WINDOW: u32 = 8_000;
        const REPLY: u32 = 1_000;
        let inbox = Arc::new(ocean_runtime::SteeringInbox::new());
        if let Some(text) = steered {
            let message = ocean_runtime::SteeringMessage {
                id: "s1".into(),
                text: text.into(),
            };
            // Delivered after the first round.
            inbox.push(message).unwrap();
        }
        // Different arguments, or the loop takes the rounds for repeats.
        let mut rounds = Vec::from_iter((0..6).map(|i| {
            let call = tool_call(&format!("bulk-{i}"), "bulk", serde_json::json!({"part": i}));
            vec![done(vec![call], StopReason::ToolUse)]
        }));
        rounds.push(vec![done(vec![Content::text("done")], StopReason::Stop)]);
        let provider = Arc::new(MockProvider::new(rounds));
        let mut model = Model::anthropic_claude_sonnet_4_6();
        (model.context_window, model.max_tokens) = (WINDOW, REPLY);
        let cfg = AgentConfig::new(model, "test system")
            .with_provider(provider.clone())
            .with_steering(inbox)
            .with_tools(vec![Arc::new(BulkTool { bytes: 9_000 })]);
        let prompt = format!("[TUI] {line}{request}");
        let run = ocean_runtime::run_agent(&cfg, user(&prompt), None)
            .await
            .expect("agent run succeeds");
        // The transcript keeps what was said, and no more.
        let saved = serde_json::to_string(&run.messages).unwrap();
        assert_eq!(saved.matches("[workspace: ").count(), 1);

        let contexts = provider.contexts();
        let last = contexts.last().unwrap();
        assert!(tool_results(last) < 6, "something was trimmed");
        let first = &user_texts(last)[0];
        match steered {
            Some(text) => assert_eq!(*first, format!("{line}{text}")),
            None if request.len() > 100 => assert_eq!(*first, line),
            None => assert_eq!(*first, prompt),
        }
        for context in &contexts {
            let sent = user_texts(context).concat();
            assert_eq!(sent.matches(&line).count(), 1, "{sent}");
            let size: usize = context.messages.iter().map(estimated_tokens).sum();
            assert!(size <= (WINDOW - REPLY - WINDOW / 20) as usize, "{size}");
        }
    }
}

/// The code before a task counts for nothing where the trim asks how long the task is.
#[tokio::test]
async fn looked_up_code_does_not_cost_the_turn_its_task() {
    let folder = std::path::Path::new("/work/ocean");
    let line = ocean_agent_sdk::turn_notes::workspace_line(folder, folder, Some("main"), None);
    let code = ocean_agent_sdk::turn_notes::looked_up_code(&"1\tlet a = 1;\n".repeat(300));
    let prompt = format!("[?] {code}{line}Read with bulk three times.");
    let contexts = window_requests(&prompt, 22_000, 16_384).await;
    assert!(tool_results(contexts.last().unwrap()) < 3);
    for context in &contexts {
        assert_eq!(user_texts(context), vec![prompt.clone()]);
    }
}

/// The longest goal ocean-agent accepts, on a local model's default window: the
/// turn's request and the goal stay in every round.
#[tokio::test]
async fn a_long_session_goal_does_not_cost_the_turn_its_instruction() {
    use ocean_protocol::session_goal::{ACTIVE_LINE, FOOTER, HEADER};
    let goal = |words: &str| format!("[TUI] {HEADER}Goal set.{ACTIVE_LINE}\"{words}\"{FOOTER}");
    let prompt = format!("{}Read with bulk three times.", goal(&"g".repeat(4_000)));
    let contexts = window_requests(&prompt, 22_000, 16_384).await;
    // The window cannot hold the whole loop, so something was trimmed.
    assert!(tool_results(contexts.last().unwrap()) < 3);
    for context in &contexts {
        assert_eq!(user_texts(context), vec![prompt.clone()]);
    }

    // The goal is no way around the limits: neither a long request beside it
    // nor a block no session accepts comes back.
    for prompt in [
        format!("{}{}", goal("short"), "context ".repeat(500)),
        format!("{}Read three times.", goal(&"g".repeat(20_000))),
    ] {
        let contexts = window_requests(&prompt, 22_000, 16_384).await;
        assert!(user_texts(contexts.last().unwrap()).is_empty());
    }
}

/// In a long turn after a compaction, the summary is all the model has of the
/// messages it stands for: it stays in every request, beside the turn's own
/// instruction, while the oldest tool rounds are dropped.
#[tokio::test]
async fn a_tight_window_keeps_the_summary_of_a_compacted_session() {
    const PROMPT: &str = "Read with bulk three times.";
    let saved = vec![
        user("Port the parser."),
        Message::Assistant(assistant_msg(
            vec![Content::text("Started.")],
            StopReason::Stop,
        )),
        user(PROMPT),
    ];
    // window / 20 = 400 estimated tokens; window / 4 = 2,000.
    for (words, kept) in [(500, true), (1_200, false)] {
        let provider = Arc::new(MockProvider::new(vec![
            bulk_call("bulk-1"),
            bulk_call("bulk-2"),
            bulk_call("bulk-3"),
            vec![done(vec![Content::text("done")], StopReason::Stop)],
        ]));
        let model = Model::openai_compat(
            "mesh",
            "local-model",
            "http://peer.invalid/v1",
            8_000,
            1_000,
        );
        let mut cfg = AgentConfig::new(model, "test system")
            .with_provider(provider.clone())
            .with_tools(vec![Arc::new(BulkTool { bytes: 10_000 })]);
        let view = cfg
            .context_history
            .project_with(&saved, |index| saved[index].clone());
        cfg.context_history.compact(
            saved.len(),
            2,
            |hidden| format!("[{hidden} hidden]"),
            view.hidden_request(&saved, 2, 8_000, |_| true),
            &"summary ".repeat(words),
        );
        let run = ocean_runtime::run_agent_with_history(&cfg, saved.clone(), None)
            .await
            .expect("agent run succeeds");
        assert_eq!(
            serde_json::to_value(&run.messages[..3]).unwrap(),
            serde_json::to_value(&saved).unwrap()
        );
        let contexts = provider.contexts();
        assert!(user_texts(&contexts[0])[0].starts_with("[2 hidden]"));
        let last = contexts.last().unwrap();
        assert!(tool_results(last) < 3, "something was trimmed");
        let texts = user_texts(last);
        assert_eq!(texts.last().unwrap(), PROMPT);
        assert_eq!(texts.len(), 1 + usize::from(kept), "{texts:?}");
        let size: usize = last.messages.iter().map(estimated_tokens).sum();
        assert!(size <= 8_000 - 1_000 - 400, "{size}");
    }
}

/// Runs three tool rounds of about 3,000 estimated tokens each on `provider`
/// against a scripted server that counts 1.5 tokens for each estimated one,
/// and returns every provider request.
async fn dense_server_requests(provider_id: &str, window: u32) -> Vec<Context> {
    let provider = Arc::new(
        MockProvider::new(vec![
            bulk_call("bulk-1"),
            bulk_call("bulk-2"),
            bulk_call("bulk-3"),
            vec![done(vec![Content::text("done")], StopReason::Stop)],
        ])
        .with_prompt_density(1.5),
    );
    let cfg = AgentConfig::new(
        Model::openai_compat(
            provider_id,
            "local-model",
            "http://peer.invalid/v1",
            window,
            DENSE_REPLY,
        ),
        "test system",
    )
    .with_session_id("e2e")
    .with_provider(provider.clone())
    .with_tools(vec![Arc::new(BulkTool { bytes: 12_000 })]);

    let run = ocean_runtime::run_agent(&cfg, user(DENSE_PROMPT), None)
        .await
        .expect("agent run succeeds");
    assert_no_orphan_tool_use(&run.messages);
    let contexts = provider.contexts();
    assert_eq!(contexts.len(), 4);
    for context in &contexts {
        assert_eq!(user_texts(context), vec![DENSE_PROMPT.to_string()]);
    }
    contexts
}

const DENSE_REPLY: u32 = 1_000;
const DENSE_PROMPT: &str = "Read with bulk three times, then answer with the first codeword.";

/// The request's size as the scripted dense server counts it.
fn dense_count(context: &Context) -> u32 {
    (1.5 * request_estimate(context) as f64).ceil() as u32
}

#[tokio::test]
async fn a_local_route_trims_to_the_servers_own_count() {
    // A trim to the plain estimate overfills this window by the third round.
    let contexts = dense_server_requests("mesh", 8_000).await;
    // The first request, and the second, are sent before any sample. Every
    // later one leaves the reply its room as the server counts it.
    for context in &contexts[2..] {
        let counted = dense_count(context);
        assert!(counted <= 8_000 - DENSE_REPLY, "{counted}: {context:#?}");
    }
}

#[tokio::test]
async fn a_calibrated_local_route_still_keeps_what_fits() {
    // All three rounds fit this window as the server counts them, so the
    // calibrated trim keeps them all.
    let contexts = dense_server_requests("mesh", 16_500).await;
    let last = contexts.last().unwrap();
    assert_eq!(tool_results(last), 3, "{last:#?}");
    assert!(dense_count(last) <= 16_500 - DENSE_REPLY);
}

#[tokio::test]
async fn a_cloud_route_ignores_the_servers_count() {
    // The same dense server behind a cloud provider: the trim keeps the plain
    // estimate, two rounds of three, as it always has.
    let contexts = dense_server_requests("glm", 8_000).await;
    assert_eq!(tool_results(contexts.last().unwrap()), 2);
}

/// One round asks for three reads at once, whose results alone are larger than
/// an 8,000-token window, then the model answers. Returns every request.
async fn one_oversized_batch(provider_id: &str) -> Vec<Context> {
    let provider = Arc::new(MockProvider::new(vec![
        vec![done(
            vec![
                tool_call("bulk-1", "bulk", serde_json::json!({})),
                tool_call("bulk-2", "bulk", serde_json::json!({})),
                tool_call("bulk-3", "bulk", serde_json::json!({})),
            ],
            StopReason::ToolUse,
        )],
        vec![done(vec![Content::text("done")], StopReason::Stop)],
    ]));
    let cfg = AgentConfig::new(
        Model::openai_compat(
            provider_id,
            "local-model",
            "http://peer.invalid/v1",
            8_000,
            DENSE_REPLY,
        ),
        "test system",
    )
    .with_session_id("e2e")
    .with_provider(provider.clone())
    .with_tools(vec![Arc::new(BulkTool { bytes: 12_000 })]);

    let run = ocean_runtime::run_agent(&cfg, user(DENSE_PROMPT), None)
        .await
        .expect("agent run succeeds");
    assert_no_orphan_tool_use(&run.messages);
    // The transcript keeps every result whole.
    for message in &run.messages {
        if let Message::ToolResult(result) = message {
            assert_eq!(result.content[0].as_text().map(str::len), Some(12_000));
        }
    }
    provider.contexts()
}

#[tokio::test]
async fn a_local_route_cuts_an_oversized_batch_to_fit_its_window() {
    let contexts = one_oversized_batch("mesh").await;
    let last = contexts.last().unwrap();
    // Window less the reply and the 5% margin, as the trim counts it.
    let size = request_estimate(last);
    assert!(
        size <= 8_000 - DENSE_REPLY as usize - 400,
        "{size}: {last:#?}"
    );
    // The instruction and all three results are still there, each keeping
    // its head and tail and noting the cut.
    assert_eq!(user_texts(last), vec![DENSE_PROMPT.to_string()]);
    assert_eq!(tool_results(last), 3);
    for message in &last.messages {
        if let Message::ToolResult(result) = message {
            let text = result.content[0].as_text().unwrap();
            assert!(text.starts_with("xxxx") && text.ends_with("xxxx"), "{text}");
            assert!(
                text.contains("of this tool result's 12000 bytes were cut here"),
                "{text}"
            );
        }
    }
}

/// An attached image costs a local window about what the model spends on it,
/// not its base64 length, so it and its question stay through the tool loop.
#[tokio::test]
async fn a_local_route_keeps_an_attached_image_through_a_tool_loop() {
    // A screenshot on a small window, then a 3 MB photo on a larger one.
    keeps_an_attached_image(100 * 1024, 16_384).await;
    keeps_an_attached_image(4 * 1024 * 1024, 32_768).await;
}

async fn keeps_an_attached_image(base64_len: usize, window: u32) {
    let provider = Arc::new(MockProvider::new(vec![
        bulk_call("bulk-1"),
        bulk_call("bulk-2"),
        vec![done(vec![Content::text("done")], StopReason::Stop)],
    ]));
    let mut model = Model::openai_compat(
        "mesh",
        "local-model",
        "http://peer.invalid/v1",
        window,
        DENSE_REPLY,
    );
    model.supports_images = true;
    let cfg = AgentConfig::new(model, "test system")
        .with_session_id("e2e")
        .with_provider(provider.clone())
        .with_tools(vec![Arc::new(BulkTool { bytes: 400 })]);
    let question = Message::User {
        content: vec![
            Content::text(DENSE_PROMPT),
            Content::Image {
                data: "i".repeat(base64_len),
                mime_type: "image/jpeg".into(),
            },
        ],
        timestamp: 0,
    };

    ocean_runtime::run_agent(&cfg, question, None)
        .await
        .expect("agent run succeeds");
    let contexts = provider.contexts();
    assert_eq!(contexts.len(), 3);
    for (round, context) in contexts.iter().enumerate() {
        assert_eq!(tool_results(context), round);
        assert!(
            matches!(&context.messages[0], Message::User { content, .. }
                if matches!(content[1], Content::Image { .. })),
            "round {round} lost the {base64_len}-byte image"
        );
    }
}

#[tokio::test]
async fn a_cloud_route_sends_an_oversized_batch_as_before() {
    let contexts = one_oversized_batch("glm").await;
    for message in &contexts.last().unwrap().messages {
        if let Message::ToolResult(result) = message {
            assert_eq!(result.content[0].as_text().map(str::len), Some(12_000));
        }
    }
}

// ===========================================================================
// Malformed tool-call arguments fail closed.
// The OpenAI-compatible finalizer turns argument text that is not a JSON object
// into the invalid-arguments marker. The loop must answer that call with a
// bounded, content-free error BEFORE the permission gate and never run the tool,
// while a valid or repaired call in the same batch still goes through the
// existing permission check and runs.
// ===========================================================================
#[tokio::test]
async fn malformed_tool_arguments_never_run_and_valid_calls_keep_the_permission_gate() {
    use ocean_protocol::tool_args::finalize_tool_arguments;
    const SECRET: &str = "sk-live-DO-NOT-ECHO";

    let ran = Arc::new(AtomicUsize::new(0));
    // Ask the policy about EVERY call, so a malformed call reaching the gate
    // would show up as an extra check.
    let (policy, checks) = ScriptedPolicy::always_check(PermissionDecision::Allow);

    let malformed = finalize_tool_arguments(&format!("{{\"token\": \"{SECRET}"));
    let repaired = finalize_tool_arguments("{\"x\": 1,}");
    assert_eq!(
        repaired,
        serde_json::json!({ "x": 1 }),
        "trailing comma repaired"
    );

    let provider = Arc::new(MockProvider::new(vec![
        vec![done(
            vec![
                tool_call("call-bad", "gated", malformed),
                tool_call("call-ok", "gated", repaired),
            ],
            StopReason::ToolUse,
        )],
        vec![done(vec![Content::text("done")], StopReason::Stop)],
    ]));
    let cfg = base_config(provider.clone())
        .with_tools(vec![Arc::new(GatedTool { ran: ran.clone() })])
        .with_permission(policy);

    let (tx, mut rx) = mpsc::unbounded_channel();
    let run = ocean_runtime::run_agent(&cfg, user("call the gated tool twice"), Some(tx))
        .await
        .expect("a malformed call does not error the run");

    assert_eq!(
        checks.load(Ordering::SeqCst),
        1,
        "only the valid call reaches the permission gate"
    );
    assert_eq!(
        ran.load(Ordering::SeqCst),
        1,
        "only the valid call executes"
    );
    assert_no_orphan_tool_use(&run.messages);

    let result_text = |id: &str| {
        run.messages
            .iter()
            .find_map(|m| match m {
                Message::ToolResult(tr) if tr.tool_call_id == id => Some((
                    tr.is_error,
                    tr.content
                        .iter()
                        .filter_map(|c| c.as_text())
                        .collect::<String>(),
                )),
                _ => None,
            })
            .unwrap_or_else(|| panic!("{id} must have a paired tool_result"))
    };
    let (bad_is_error, bad_text) = result_text("call-bad");
    assert!(bad_is_error, "the refused call is an error result");
    assert!(
        bad_text.starts_with("tool not run: the JSON ended early (truncated)"),
        "{bad_text}"
    );
    assert!(
        !bad_text.contains(SECRET),
        "feedback must not echo argument text: {bad_text}"
    );
    assert!(
        bad_text.len() < 256,
        "feedback is bounded: {} bytes",
        bad_text.len()
    );
    let (ok_is_error, ok_text) = result_text("call-ok");
    assert!(!ok_is_error, "the valid call succeeds: {ok_text}");

    let events = collect_events(&mut rx);
    let started = |id: &str| {
        events.iter().any(|e| {
            matches!(e, AgentEvent::ToolExecutionStart { tool_call_id, .. } if tool_call_id == id)
        })
    };
    assert!(
        !started("call-bad"),
        "a refused call never starts executing"
    );
    assert!(started("call-ok"), "the valid call starts executing");
}

/// Records the arguments every permission check is asked about.
struct RecordingPolicy {
    seen: std::sync::Mutex<Vec<(String, Value)>>,
}

#[async_trait]
impl PermissionPolicy for RecordingPolicy {
    fn should_check(
        &self,
        _tool_name: &str,
        _args: &Value,
        tool_requires_permission: bool,
    ) -> bool {
        tool_requires_permission
    }

    async fn check(&self, tool_name: &str, args: &Value) -> PermissionDecision {
        self.seen
            .lock()
            .unwrap()
            .push((tool_name.to_string(), args.clone()));
        PermissionDecision::Allow
    }
}

#[tokio::test]
async fn repaired_arguments_reach_the_normal_permission_check_with_values_unchanged() {
    use ocean_protocol::tool_args::finalize_tool_arguments;

    // Trailing commas outside strings; comma-bracket text and an escaped quote
    // inside strings that must arrive verbatim.
    let sloppy = r#"{"cmd": "echo \",}\" [a,]", "paths": ["a,]", "b",], "n": 2,}"#;
    let expected = serde_json::json!({ "cmd": "echo \",}\" [a,]", "paths": ["a,]", "b"], "n": 2 });
    let repaired = finalize_tool_arguments(sloppy);
    assert_eq!(repaired, expected);

    let ran = Arc::new(AtomicUsize::new(0));
    let policy = Arc::new(RecordingPolicy {
        seen: std::sync::Mutex::new(Vec::new()),
    });
    let provider = Arc::new(MockProvider::new(vec![
        vec![done(
            vec![tool_call("call-fixed", "gated", repaired)],
            StopReason::ToolUse,
        )],
        vec![done(vec![Content::text("done")], StopReason::Stop)],
    ]));
    let cfg = base_config(provider)
        .with_tools(vec![Arc::new(GatedTool { ran: ran.clone() })])
        .with_permission(policy.clone());

    let (tx, mut rx) = mpsc::unbounded_channel();
    ocean_runtime::run_agent(&cfg, user("run it"), Some(tx))
        .await
        .expect("repaired call runs");

    let seen = policy.seen.lock().unwrap().clone();
    assert_eq!(
        seen,
        vec![("gated".to_string(), expected.clone())],
        "permission saw exact values"
    );
    assert_eq!(ran.load(Ordering::SeqCst), 1);
    let events = collect_events(&mut rx);
    assert!(events.iter().any(|e| matches!(
        e,
        AgentEvent::ToolExecutionStart { tool_call_id, args, .. }
            if tool_call_id == "call-fixed" && *args == expected
    )));
}

// ===========================================================================
// Advisory hints never change what runs.
// An unknown tool name is answered with the plain unknown-tool error plus an
// advisory line; the suggested tool is NOT run and the permission policy is NOT
// asked. A call missing a schema-required argument is refused before the
// permission check and nothing is filled in; a complete call keeps the normal
// permission path.
// ===========================================================================

/// A permission-requiring tool whose schema requires `path`.
struct RequiresPathTool {
    ran: Arc<AtomicUsize>,
}

#[async_trait]
impl AgentTool for RequiresPathTool {
    fn name(&self) -> &str {
        "needs_path"
    }
    fn description(&self) -> &str {
        "requires a path"
    }
    fn parameters(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": { "path": { "type": "string" }, "mode": { "type": "string" } },
            "required": ["path"]
        })
    }
    fn requires_permission(&self) -> bool {
        true
    }
    async fn execute(&self, _id: &str, args: Value) -> Result<AgentToolResult, String> {
        self.ran.fetch_add(1, Ordering::SeqCst);
        Ok(AgentToolResult::text(format!("ran with {args}")))
    }
}

fn tool_result<'a>(messages: &'a [Message], id: &str) -> (bool, Vec<&'a str>) {
    messages
        .iter()
        .find_map(|m| match m {
            Message::ToolResult(tr) if tr.tool_call_id == id => Some((
                tr.is_error,
                tr.content.iter().filter_map(|c| c.as_text()).collect(),
            )),
            _ => None,
        })
        .unwrap_or_else(|| panic!("{id} must have a paired tool_result"))
}

#[tokio::test]
async fn unknown_tool_hint_is_advisory_and_never_runs_the_suggestion() {
    let ran = Arc::new(AtomicUsize::new(0));
    let (policy, checks) = ScriptedPolicy::always_check(PermissionDecision::Allow);
    let provider = Arc::new(MockProvider::new(vec![
        vec![done(
            vec![
                tool_call("call-typo", "gatd", serde_json::json!({ "x": 1 })),
                tool_call("call-far", "deploy_everything", serde_json::json!({})),
            ],
            StopReason::ToolUse,
        )],
        vec![done(vec![Content::text("done")], StopReason::Stop)],
    ]));
    let cfg = base_config(provider)
        .with_tools(vec![Arc::new(GatedTool { ran: ran.clone() })])
        .with_permission(policy);

    let run = ocean_runtime::run_agent(&cfg, user("go"), None)
        .await
        .expect("unknown tools do not error the run");

    assert_eq!(
        ran.load(Ordering::SeqCst),
        0,
        "the suggested tool must not run"
    );
    assert_eq!(
        checks.load(Ordering::SeqCst),
        0,
        "no permission asked for an unknown name"
    );
    assert_no_orphan_tool_use(&run.messages);

    let (is_error, texts) = tool_result(&run.messages, "call-typo");
    assert!(is_error);
    assert_eq!(
        texts[0], "unknown tool: gatd",
        "the plain error is unchanged"
    );
    assert_eq!(
        texts[1],
        "\nNothing was run. Did you mean `gated`? Call again using one exact tool name that was offered."
    );
    let (is_error, texts) = tool_result(&run.messages, "call-far");
    assert!(is_error);
    assert_eq!(
        texts,
        vec!["unknown tool: deploy_everything"],
        "no hint when nothing is close"
    );
}

#[tokio::test]
async fn missing_required_argument_is_refused_before_permission_and_complete_calls_pass() {
    let ran = Arc::new(AtomicUsize::new(0));
    let (policy, checks) = ScriptedPolicy::always_check(PermissionDecision::Allow);
    let provider = Arc::new(MockProvider::new(vec![
        vec![done(
            vec![
                tool_call(
                    "call-missing",
                    "needs_path",
                    serde_json::json!({ "mode": "w" }),
                ),
                tool_call(
                    "call-complete",
                    "needs_path",
                    serde_json::json!({ "path": "a.txt" }),
                ),
            ],
            StopReason::ToolUse,
        )],
        vec![done(vec![Content::text("done")], StopReason::Stop)],
    ]));
    let cfg = base_config(provider)
        .with_tools(vec![Arc::new(RequiresPathTool { ran: ran.clone() })])
        .with_permission(policy);

    let (tx, mut rx) = mpsc::unbounded_channel();
    let run = ocean_runtime::run_agent(&cfg, user("go"), Some(tx))
        .await
        .expect("a refused call does not error the run");

    assert_eq!(
        checks.load(Ordering::SeqCst),
        1,
        "only the complete call is permission-checked"
    );
    assert_eq!(ran.load(Ordering::SeqCst), 1, "only the complete call runs");
    assert_no_orphan_tool_use(&run.messages);

    let (is_error, texts) = tool_result(&run.messages, "call-missing");
    assert!(is_error);
    assert_eq!(
        texts,
        vec!["tool not run: `needs_path` is missing required argument(s) `path`. Nothing was filled in; call again with every required argument."]
    );
    let (is_error, texts) = tool_result(&run.messages, "call-complete");
    assert!(!is_error);
    assert_eq!(
        texts,
        vec![r#"ran with {"path":"a.txt"}"#],
        "arguments reach the tool unchanged"
    );

    let events = collect_events(&mut rx);
    assert!(
        !events.iter().any(|e| matches!(
            e,
            AgentEvent::ToolExecutionStart { tool_call_id, .. } if tool_call_id == "call-missing"
        )),
        "a refused call never starts executing"
    );
}

// A built-in whose code defaults an optional key must not be refused by the
// required-argument check: `component_render` without `props` still runs.
#[tokio::test]
async fn component_render_without_props_runs_through_the_loop() {
    let provider = Arc::new(MockProvider::new(vec![
        vec![done(
            vec![tool_call(
                "call-render",
                "component_render",
                serde_json::json!({ "id": "c1", "kind": "table" }),
            )],
            StopReason::ToolUse,
        )],
        vec![done(vec![Content::text("shown")], StopReason::Stop)],
    ]));
    let cfg = base_config(provider.clone()).with_tools(vec![Arc::new(
        ocean_runtime::tools::component::ComponentRenderTool,
    )]);

    let run = ocean_runtime::run_agent(&cfg, user("render"), None)
        .await
        .expect("turn completes");

    let result = run
        .messages
        .iter()
        .find_map(|m| match m {
            Message::ToolResult(r) if r.tool_call_id == "call-render" => Some(r.clone()),
            _ => None,
        })
        .expect("a result for the render call");
    assert!(!result.is_error, "not refused: {:?}", result.content);
    let text = result
        .content
        .iter()
        .filter_map(|c| c.as_text())
        .collect::<String>();
    assert!(!text.contains("missing required"), "{text}");
}

/// The text of every runtime note among `messages`.
fn runtime_notes(messages: &[Message]) -> Vec<&str> {
    messages
        .iter()
        .filter(|message| message.is_runtime_note())
        .filter_map(|message| match message {
            Message::User { content, .. } => content[0].as_text(),
            _ => None,
        })
        .collect()
}

/// How the note that opens the last round of a turn starts.
const WRAP_UP_NOTE: &str = "[Ocean runtime: this turn's tool budget is used up. Do not call tools;";

/// Every request has the system prompt and the tools of the request before it
/// and starts with exactly its rows, so a provider's cache of the earlier one
/// still counts.
fn assert_requests_only_append(contexts: &[Context]) {
    let requests: Vec<(String, Vec<Value>)> = contexts
        .iter()
        .map(|context| {
            let front = (&context.system_prompt, &context.tools);
            let rows = context
                .messages
                .iter()
                .map(|message| serde_json::to_value(message).unwrap())
                .collect();
            (serde_json::to_string(&front).unwrap(), rows)
        })
        .collect();
    for (i, pair) in requests.windows(2).enumerate() {
        assert_eq!(
            pair[1].0,
            pair[0].0,
            "request {} changed the system prompt or the tools",
            i + 1
        );
        assert!(
            pair[1].1.starts_with(&pair[0].1),
            "request {} changed a row that request {i} sent",
            i + 1
        );
    }
}

// ===========================================================================
// Repeated identical tool rounds: an advisory runtime note after 3 in a row,
// then the final synthesis round after 6. Every call the model made before
// that still ran normally; the guard never skips or rewrites one.
// ===========================================================================
#[tokio::test]
async fn repeated_identical_tool_rounds_get_a_note_then_the_synthesis_round() {
    let ran = Arc::new(AtomicUsize::new(0));
    let same_call = || {
        vec![done(
            vec![tool_call(
                "call-loop",
                "echo",
                serde_json::json!({ "msg": "again" }),
            )],
            StopReason::ToolUse,
        )]
    };
    let mut turns: Vec<Turn> = (0..6).map(|_| same_call()).collect();
    turns.push(vec![done(vec![Content::text("summary")], StopReason::Stop)]);
    let provider = Arc::new(MockProvider::new(turns));
    let cfg =
        base_config(provider.clone()).with_tools(vec![Arc::new(EchoTool { ran: ran.clone() })]);

    let run = ocean_runtime::run_agent(&cfg, user("loop"), None)
        .await
        .expect("the guarded loop completes");

    assert_eq!(
        ran.load(Ordering::SeqCst),
        6,
        "every requested call still ran"
    );
    assert_eq!(
        provider.call_count(),
        7,
        "stopped after six repeats, not at max_turns"
    );
    assert!(!run.stopped_at_turn_limit);
    assert_eq!(run.stop_reason, "repeat");
    let contexts = provider.contexts();
    assert_requests_only_append(&contexts);
    assert_eq!(contexts[0].system_prompt.as_deref(), Some("test system"));
    let (synthesis, before) = contexts.split_last().unwrap();
    for (i, context) in before.iter().enumerate() {
        let notes = runtime_notes(&context.messages);
        assert_eq!(
            notes.len(),
            usize::from(i >= 3),
            "one note, after 3 repeats (request {i})"
        );
        assert!(notes
            .iter()
            .all(|note| note.contains("repeated the same calls")));
    }
    let notes = runtime_notes(&synthesis.messages);
    assert_eq!(notes.len(), 2, "{notes:?}");
    assert!(notes[1].starts_with(WRAP_UP_NOTE), "{}", notes[1]);
    assert_eq!(
        last_assistant_text(&run.messages),
        "summary\n\nI stopped because the same step kept repeating."
    );
}

/// Runs a turn whose model calls `echo` with `args(round)` in every round but
/// the last, where it answers, and returns the provider requests, the transcript
/// and the events.
async fn run_to_the_round_limit(
    max_turns: u32,
    args: impl Fn(u32) -> Value,
) -> (Vec<Context>, Vec<Message>, Vec<AgentEvent>) {
    let mut turns: Vec<Turn> = (1..max_turns)
        .map(|round| {
            vec![done(
                vec![tool_call(&format!("call-{round}"), "echo", args(round))],
                StopReason::ToolUse,
            )]
        })
        .collect();
    turns.push(vec![done(vec![Content::text("done")], StopReason::Stop)]);
    let provider = Arc::new(MockProvider::new(turns));
    let cfg = base_config(provider.clone())
        .with_max_turns(max_turns)
        .with_tools(vec![Arc::new(EchoTool {
            ran: Arc::default(),
        })]);
    let (tx, mut rx) = mpsc::unbounded_channel();
    let run = ocean_runtime::run_agent(&cfg, user("keep going"), Some(tx))
        .await
        .expect("the turn completes");
    let contexts = provider.contexts();
    assert_eq!(contexts.len(), max_turns as usize);
    (contexts, run.messages, collect_events(&mut rx))
}

#[tokio::test]
async fn a_long_turn_is_warned_twice_before_its_tools_are_switched_off() {
    let (contexts, messages, events) =
        run_to_the_round_limit(40, |round| serde_json::json!({ "round": round })).await;

    assert_eq!(contexts[0].system_prompt.as_deref(), Some("test system"));
    let (last, with_tools) = contexts.split_last().unwrap();
    let notes = runtime_notes(&last.messages);
    assert_eq!(notes.len(), 3, "two warnings and the last round's note");
    assert!(notes[2].starts_with(WRAP_UP_NOTE), "{}", notes[2]);
    for (i, context) in with_tools.iter().enumerate() {
        let left = with_tools.len() - i;
        let notes = runtime_notes(&context.messages);
        let expected = usize::from(left <= 10) + usize::from(left <= 3);
        assert_eq!(notes.len(), expected, "request {i}");
        if [10, 3].contains(&left) {
            let newest = notes.last().unwrap();
            let text = format!("[Ocean runtime: {left} more rounds with tools in this turn");
            assert!(newest.starts_with(&text), "{newest}");
        }
    }

    // Each note is saved before its round starts, in a checkpoint of its own,
    // and the model is sent exactly the saved rows.
    let checkpoints: Vec<&Vec<Message>> = events
        .iter()
        .filter_map(|event| match event {
            AgentEvent::TurnCheckpoint { messages, .. } => Some(messages),
            _ => None,
        })
        .collect();
    let with_note: Vec<usize> = checkpoints
        .iter()
        .filter(|rows| rows.iter().any(Message::is_runtime_note))
        .map(|rows| rows.len())
        .collect();
    assert_eq!(with_note, [1, 1, 1]);
    let saved: Vec<&Message> = checkpoints.into_iter().flatten().collect();
    assert_eq!(serde_json::json!(saved), serde_json::json!(messages[1..]));
    assert_requests_only_append(&contexts);
    assert_eq!(
        serde_json::json!(last.messages),
        serde_json::json!(messages[..messages.len() - 1])
    );
}

#[tokio::test]
async fn a_short_turn_gets_no_warning() {
    let (_, messages, _) =
        run_to_the_round_limit(4, |round| serde_json::json!({ "round": round })).await;
    let notes = runtime_notes(&messages);
    assert_eq!(notes.len(), 1, "{notes:?}");
    assert!(notes[0].starts_with(WRAP_UP_NOTE), "{}", notes[0]);
}

#[tokio::test]
async fn notes_due_in_the_same_round_share_one_message() {
    // Rounds 6, 7 and 8 are the same, and before round 9 three are left.
    let (_, messages, _) =
        run_to_the_round_limit(12, |round| serde_json::json!({ "round": round.min(6) })).await;
    let notes = runtime_notes(&messages);
    assert_eq!(notes.len(), 2, "{notes:?}");
    assert!(notes[0].contains("repeated the same calls"));
    assert!(notes[0].contains("3 more rounds with tools in this turn"));
    assert!(notes[1].starts_with(WRAP_UP_NOTE), "{}", notes[1]);
}

#[tokio::test]
async fn the_last_rounds_note_replaces_any_other() {
    // Three identical rounds make the repeat note due in round 4, the last one.
    let (_, messages, _) = run_to_the_round_limit(4, |_| serde_json::json!({})).await;
    let notes = runtime_notes(&messages);
    assert_eq!(notes.len(), 1, "{notes:?}");
    assert!(notes[0].starts_with(WRAP_UP_NOTE), "{}", notes[0]);
    assert!(!notes[0].contains("repeated the same calls"));
}

/// Every route sends the last round, and the extra one after a refused call,
/// like the rounds before them. Only two fields may differ, and only where the
/// route takes the change without losing its cache: `tool_choice`, and the limit
/// on what the model may write.
#[tokio::test]
async fn the_last_round_changes_no_more_than_its_route_can_take() {
    use ocean_protocol::ToolChoice::{Auto, None as Never};

    let compat = |provider: &str, max_tokens| {
        Model::openai_compat(provider, "model", "http://localhost", 1_000_000, max_tokens)
    };
    let claude = Model::anthropic_claude_sonnet_4_6();
    let gemini = Model::gemini("gemini-4-hydrogen", 1_000_000, 65_536);
    let codex = Model::codex("gpt-5.6", 500_000, 128_000);
    let openai = Model::openai_responses("gpt-5.6", "http://localhost", 500_000, 128_000);
    let glm = compat("glm", 128_000);
    // For a local model this is the room kept free for a reply, not its limit.
    let local = compat("ollama", 2_048);
    let hub = Model {
        api: "ocean-hub".into(),
        ..glm.clone()
    };
    let (chat, responses) = (Some("openai-completions"), Some("openai-responses"));

    for (model, behind_hub, caller, choice, limit) in [
        (claude, None, Some(50_000), Auto, Some(50_000)),
        (gemini, None, None, Auto, None),
        (codex, None, None, Never, None),
        (openai, None, None, Never, None),
        (glm.clone(), None, None, Auto, Some(32_768)),
        (glm.clone(), None, Some(4_096), Auto, Some(4_096)),
        (glm, None, Some(50_000), Auto, Some(32_768)),
        (local, None, None, Auto, None),
        (hub.clone(), chat, None, Auto, Some(32_768)),
        (hub, responses, None, Never, None),
    ] {
        let route = format!("{} {behind_hub:?} {caller:?}", model.api);
        let provider = Arc::new(MockProvider::new(vec![
            echo_call("call-1"),
            echo_call("call-2"),
            vec![done(vec![Content::text("summary")], StopReason::Stop)],
        ]));
        let mut cfg = base_config(provider.clone())
            .with_max_turns(2)
            .with_tools(vec![Arc::new(EchoTool {
                ran: Arc::default(),
            })]);
        cfg.model = model;
        cfg.checkpoint_tools = true;
        cfg.stream_options.max_tokens = caller;
        cfg.stream_options.hub_upstream_api = behind_hub.map(str::to_owned);
        ocean_runtime::run_agent(&cfg, user("work, then answer"), None)
            .await
            .unwrap();

        let contexts = provider.contexts();
        assert_requests_only_append(&contexts);
        assert_eq!(contexts[0].tools.len(), 3, "{route}");
        let choices: Vec<_> = contexts.iter().map(|c| c.tool_choice).collect();
        assert_eq!(choices, [Auto, choice, choice], "{route}");
        assert_eq!(provider.max_tokens(), [caller, limit, limit], "{route}");
    }
}

#[tokio::test]
async fn a_summary_cut_by_its_length_still_ends_the_turn_at_the_limit() {
    let provider = Arc::new(MockProvider::new(vec![
        echo_call("call-1"),
        vec![done(
            vec![Content::text("I changed two files and")],
            StopReason::Length,
        )],
    ]));
    let cfg = base_config(provider)
        .with_max_turns(2)
        .with_tools(vec![Arc::new(EchoTool {
            ran: Arc::default(),
        })]);
    let run = ocean_runtime::run_agent(&cfg, user("work, then answer"), None)
        .await
        .unwrap();
    assert_eq!(run.stop_reason, "max_turns");
    assert_eq!(
        last_assistant_text(&run.messages),
        "I changed two files and\n\nI reached the step limit for this turn."
    );
}

// A status-check tool that takes real time (a build or subagent poll).
struct SlowPollTool {
    ran: Arc<AtomicUsize>,
}

#[async_trait]
impl AgentTool for SlowPollTool {
    fn name(&self) -> &str {
        "poll"
    }
    fn description(&self) -> &str {
        "waits, then reports status"
    }
    fn parameters(&self) -> Value {
        serde_json::json!({ "type": "object", "properties": {} })
    }
    fn requires_permission(&self) -> bool {
        false
    }
    async fn execute(&self, _id: &str, _args: Value) -> Result<AgentToolResult, String> {
        self.ran.fetch_add(1, Ordering::SeqCst);
        tokio::time::sleep(std::time::Duration::from_secs(15)).await;
        Ok(AgentToolResult::text("still running"))
    }
}

// Waiting is not looping: seven identical polls that each take real time keep
// their tools and get no note, and the model finishes normally. Paused clock:
// the 15 s waits advance virtual time only (no provider round is idle).
#[tokio::test(start_paused = true)]
async fn slow_identical_polls_are_waiting_not_a_loop() {
    let ran = Arc::new(AtomicUsize::new(0));
    let mut turns: Vec<Turn> = (0..7)
        .map(|_| {
            vec![done(
                vec![tool_call("call-poll", "poll", serde_json::json!({}))],
                StopReason::ToolUse,
            )]
        })
        .collect();
    turns.push(vec![done(
        vec![Content::text("build finished")],
        StopReason::Stop,
    )]);
    let provider = Arc::new(MockProvider::new(turns));
    let cfg =
        base_config(provider.clone()).with_tools(vec![Arc::new(SlowPollTool { ran: ran.clone() })]);

    let run = ocean_runtime::run_agent(&cfg, user("wait for the build"), None)
        .await
        .expect("the polling turn completes");

    assert_eq!(ran.load(Ordering::SeqCst), 7);
    assert_eq!(provider.call_count(), 8);
    for (i, context) in provider.contexts().iter().enumerate() {
        assert!(!context.tools.is_empty(), "tools kept on request {i}");
    }
    assert_eq!(runtime_notes(&run.messages), [""; 0]);
    assert_eq!(last_assistant_text(&run.messages), "build finished");
}

// After the guard trips, a model that keeps calling tools gets the same budget
// as at the step limit: the synthesis round plus one more, then the turn ends.
// Calls on those rounds are refused, never run.
#[tokio::test]
async fn forced_synthesis_is_capped_when_the_model_keeps_calling_tools() {
    let ran = Arc::new(AtomicUsize::new(0));
    let call = || {
        vec![done(
            vec![tool_call(
                "call-loop",
                "echo",
                serde_json::json!({ "msg": "again" }),
            )],
            StopReason::ToolUse,
        )]
    };
    let turns: Vec<Turn> = (0..12).map(|_| call()).collect();
    let provider = Arc::new(MockProvider::new(turns));
    let cfg =
        base_config(provider.clone()).with_tools(vec![Arc::new(EchoTool { ran: ran.clone() })]);

    let run = ocean_runtime::run_agent(&cfg, user("loop"), None)
        .await
        .expect("the capped turn completes");

    assert_eq!(
        ran.load(Ordering::SeqCst),
        6,
        "only the six pre-guard calls ran"
    );
    assert_eq!(
        provider.call_count(),
        8,
        "six rounds, the synthesis round, one more"
    );
    assert!(run.stopped_at_turn_limit);
    assert_eq!(run.stop_reason, "repeat");
    assert_requests_only_append(&provider.contexts());
    let notes = runtime_notes(&run.messages);
    assert_eq!(
        notes.len(),
        2,
        "the advice, then the last round's: {notes:?}"
    );
    assert_eq!(
        last_assistant_text(&run.messages),
        "I stopped because the same step kept repeating. The work so far is saved in \
         this session; send \"continue\" to pick it up."
    );
}

// A call that fails slowly the same way every time (a dead host, a hung
// server) is not waiting on progress: the guard still notes it at 3 and
// stops it at 6, as for fast repeats.
struct SlowFailTool {
    ran: Arc<AtomicUsize>,
}

#[async_trait]
impl AgentTool for SlowFailTool {
    fn name(&self) -> &str {
        "fetch"
    }
    fn description(&self) -> &str {
        "fetches after a long timeout"
    }
    fn parameters(&self) -> Value {
        serde_json::json!({ "type": "object", "properties": {} })
    }
    fn requires_permission(&self) -> bool {
        false
    }
    async fn execute(&self, _id: &str, _args: Value) -> Result<AgentToolResult, String> {
        self.ran.fetch_add(1, Ordering::SeqCst);
        tokio::time::sleep(std::time::Duration::from_secs(15)).await;
        Err("connection timed out".into())
    }
}

#[tokio::test(start_paused = true)]
async fn slow_identical_failures_still_trip_the_guard() {
    let ran = Arc::new(AtomicUsize::new(0));
    let mut turns: Vec<Turn> = (0..6)
        .map(|_| {
            vec![done(
                vec![tool_call("call-fetch", "fetch", serde_json::json!({}))],
                StopReason::ToolUse,
            )]
        })
        .collect();
    turns.push(vec![done(
        vec![Content::text("host is down")],
        StopReason::Stop,
    )]);
    let provider = Arc::new(MockProvider::new(turns));
    let cfg =
        base_config(provider.clone()).with_tools(vec![Arc::new(SlowFailTool { ran: ran.clone() })]);

    let run = ocean_runtime::run_agent(&cfg, user("fetch it"), None)
        .await
        .expect("the guarded turn completes");

    assert_eq!(ran.load(Ordering::SeqCst), 6);
    let contexts = provider.contexts();
    assert_eq!(contexts.len(), 7, "stopped after six repeats");
    assert!(contexts[3].messages.last().unwrap().is_runtime_note());
    let notes = runtime_notes(&contexts[6].messages);
    assert!(notes[1].starts_with(WRAP_UP_NOTE), "{}", notes[1]);
    assert!(last_assistant_text(&run.messages).starts_with("host is down"));
}

// ===========================================================================
// A turn that goes on after its provider stopped.
// ===========================================================================

/// What a model answers in a round, counted from 1.
type Script = fn(usize, &Context) -> AssistantMessageEvent;

/// Answers as its script says, from `round` on. Refuses the round `refuses`.
struct Worker {
    script: Script,
    round: AtomicUsize,
    refuses: Option<usize>,
    offered: std::sync::Mutex<Vec<Vec<String>>>,
}

impl Worker {
    fn new(script: Script, round: usize, refuses: Option<usize>) -> Arc<Self> {
        Arc::new(Self {
            script,
            round: AtomicUsize::new(round),
            refuses,
            offered: Default::default(),
        })
    }
}

#[async_trait]
impl Provider for Worker {
    async fn stream(
        &self,
        _: &Model,
        context: &Context,
        _: &StreamOptions,
    ) -> ocean_protocol::Result<AssistantMessageEventStream> {
        let round = self.round.fetch_add(1, Ordering::SeqCst);
        if self.refuses == Some(round) {
            return Err(Error::ProviderError {
                status: 402,
                body: "pay".into(),
            });
        }
        let offered = context.tools.iter().map(|tool| tool.name.clone());
        self.offered.lock().unwrap().push(offered.collect());
        let mut reply = (self.script)(round, context);
        if let AssistantMessageEvent::Done { message, .. } = &mut reply {
            message.timestamp = ocean_protocol::now_ms();
        }
        Ok(Box::pin(stream::iter([Ok(reply)])))
    }
}

const STEP_LIMIT: usize = 14;

fn calls(round: usize, tool: &str, args: Value) -> AssistantMessageEvent {
    let call = tool_call(&format!("call-{round}"), tool, args);
    done(vec![call], StopReason::ToolUse)
}

/// A call of a tool that a search found, the way the route takes it.
fn call_found(id: &str, context: &Context, tool: &str, args: Value) -> Content {
    if context.tools.iter().any(|tool| tool.name == "call_tool") {
        let args = serde_json::json!({"name": tool, "arguments": args});
        return tool_call(id, "call_tool", args);
    }
    tool_call(id, tool, args)
}

/// Searches for a tool, calls it once a round and answers in the last one.
fn uses_a_found_tool(round: usize, context: &Context) -> AssistantMessageEvent {
    match round {
        1 => calls(round, "search_tools", serde_json::json!({"query": "echo"})),
        STEP_LIMIT => done(vec![Content::text("done")], StopReason::Stop),
        _ => {
            let args = serde_json::json!({"round": round});
            let call = call_found(&format!("call-{round}"), context, "echo", args);
            done(vec![call], StopReason::ToolUse)
        }
    }
}

/// Explores between a checkpoint and its rewind, and then repeats one call until the
/// guard ends the turn, although it is told to answer.
fn explores_and_repeats(round: usize, context: &Context) -> AssistantMessageEvent {
    match round {
        1 => calls(round, "checkpoint", serde_json::json!({"goal": "explore"})),
        4 => {
            let id = context.messages.iter().find_map(|row| match row {
                Message::ToolResult(result) if result.tool_name == "checkpoint" => {
                    result.content[0].as_text()
                }
                _ => None,
            });
            let args = serde_json::json!({"checkpoint_id": id, "report": "nothing there"});
            calls(round, "rewind", args)
        }
        2 => calls(round, "search_tools", serde_json::json!({"query": "echo"})),
        3 => calls(round, "echo", serde_json::json!({"round": round})),
        _ => calls(round, "echo", serde_json::json!({"again": true})),
    }
}

/// The rows of a run, without their times and with one name for its checkpoint.
fn rows(messages: &[Message]) -> Vec<String> {
    let id = messages.iter().find_map(|message| match message {
        Message::ToolResult(result) if result.tool_name == "checkpoint" => {
            result.content[0].as_text()
        }
        _ => None,
    });
    let rows = messages.iter().map(|message| {
        let mut row = serde_json::to_value(message).unwrap();
        row.as_object_mut().unwrap().remove("timestamp");
        row.to_string().replace(id.unwrap_or("no checkpoint"), "ID")
    });
    rows.collect()
}

/// A route that lists what a search found in the next round.
fn listed_model() -> Model {
    Model::codex("gpt-6.2", 272_000, 128_000)
}

/// What a session has saved of a turn whose provider refuses a round.
async fn saved_until_refused(config: &AgentConfig, request: Vec<Message>) -> Vec<Message> {
    let (sink, mut events) = mpsc::unbounded_channel();
    let run = ocean_runtime::run_agent_with_history(config, request.clone(), Some(sink)).await;
    assert!(run.is_err());
    let mut saved = request;
    for event in collect_events(&mut events) {
        if let AgentEvent::TurnCheckpoint { messages, .. } = event {
            saved.extend(messages);
        }
    }
    saved
}

/// Whichever round is refused, the turn ends with the rows, the notes, the tools
/// and the round count of one that nothing stopped, and no tool runs again.
async fn assert_goes_on_as_if_nothing_stopped(
    model: Model,
    script: Script,
    rounds: usize,
    runs: usize,
) {
    let ran = Arc::new(AtomicUsize::new(0));
    let config = |worker: Arc<Worker>| {
        let mut tools: Vec<Arc<dyn AgentTool>> = vec![Arc::new(EchoTool { ran: ran.clone() })];
        for index in 0..12 {
            tools.push(Arc::new(NamedTool(format!("other_{index}"))));
        }
        let mut config = AgentConfig::new(model.clone(), "test system")
            .with_provider(worker)
            .with_tools(tools)
            .with_tool_discovery(true)
            .with_max_turns(STEP_LIMIT as u32);
        config.checkpoint_tools = true;
        config
    };
    let request = || vec![user("work")];

    let whole = Worker::new(script, 1, None);
    let expected = ocean_runtime::run_agent_with_history(&config(whole.clone()), request(), None)
        .await
        .unwrap();
    assert_eq!(expected.model_rounds as usize, rounds);
    assert_eq!(ran.swap(0, Ordering::SeqCst), runs);
    let notes = expected.messages.iter();
    let notes = notes.filter(|message| message.is_runtime_note()).count();
    assert_eq!(notes, 2, "one warning and the last call to answer");

    for refused in 2..=rounds {
        let first = config(Worker::new(script, 1, Some(refused)));
        let saved = saved_until_refused(&first, request()).await;
        let next = Worker::new(script, refused, None);
        let mut goes_on = config(next.clone());
        goes_on.rounds_done = refused as u32 - 1;
        let run = ocean_runtime::run_agent_with_history(&goes_on, saved, None)
            .await
            .unwrap();
        assert_eq!(rows(&run.messages), rows(&expected.messages), "{refused}");
        assert_eq!(run.model_rounds, expected.model_rounds, "{refused}");
        assert_eq!(run.stop_reason, expected.stop_reason, "{refused}");
        assert_eq!(ran.swap(0, Ordering::SeqCst), runs, "{refused}");
        let offered = next.offered.lock().unwrap();
        let without_a_stop = whole.offered.lock().unwrap();
        assert_eq!(offered[..], without_a_stop[refused - 1..], "{refused}");
    }
}

#[tokio::test]
async fn a_turn_that_goes_on_elsewhere_equals_one_that_nothing_stopped() {
    let runs = STEP_LIMIT - 2;
    for model in [listed_model(), Model::anthropic_claude_sonnet_4_6()] {
        assert_goes_on_as_if_nothing_stopped(model, uses_a_found_tool, STEP_LIMIT, runs).await;
    }
}

/// Rounds 5 to 10 are the same, and the two after them run no tool.
#[tokio::test]
async fn a_turn_that_goes_on_keeps_its_checkpoint_and_its_repeats() {
    let model = listed_model();
    assert_goes_on_as_if_nothing_stopped(model, explores_and_repeats, 12, 1 + 6).await;
}

/// The first route runs found tools through `call_tool`, without a limit, and the
/// second one lists them, up to 16. It lists what the turn used, though an earlier
/// turn found it, and what its last search found.
#[tokio::test]
async fn a_turn_that_goes_on_lists_what_was_found_for_call_tool() {
    fn script(round: usize, context: &Context) -> AssistantMessageEvent {
        let found = |id: &str, tool: &str| call_found(id, context, tool, serde_json::json!({}));
        let content = match round {
            1 => vec![search_call("a", "old")],
            2 => return done(vec![Content::text("found it")], StopReason::Stop),
            3 => vec![search_call("a", "alpha")],
            4 => vec![search_call("a", "beta")],
            5 => vec![found("a", "old_0"), found("b", "alpha_3")],
            6 => vec![search_call("a", "gamma")],
            7 => vec![found("a", "old_0"), found("b", "gamma_7")],
            _ => return done(vec![Content::text("done")], StopReason::Stop),
        };
        done(content, StopReason::ToolUse)
    }
    let names = |group: &str| -> Vec<_> { (0..8).map(|i| format!("{group}_{i}")).collect() };
    let config = |model: Model, worker: Arc<Worker>| {
        let groups = ["alpha", "beta", "gamma"].into_iter().flat_map(names);
        let tools = groups.chain(["old_0".to_string()]);
        let tools = tools.map(|name| Arc::new(NamedTool(name)) as Arc<dyn AgentTool>);
        AgentConfig::new(model, "test system")
            .with_provider(worker)
            .with_tools(tools.collect())
            .with_tool_discovery(true)
            .with_max_turns(STEP_LIMIT as u32)
    };

    let claude = Model::anthropic_claude_sonnet_4_6();
    let first = config(claude, Worker::new(script, 1, Some(7)));
    let earlier = ocean_runtime::run_agent(&first, user("find it"), None)
        .await
        .unwrap();
    let mut history = earlier.messages;
    history.push(user("work"));
    let saved = saved_until_refused(&first, history).await;

    let next = Worker::new(script, 7, None);
    let mut goes_on = config(listed_model(), next.clone());
    goes_on.rounds_done = 4;
    let run = ocean_runtime::run_agent_with_history(&goes_on, saved, None)
        .await
        .unwrap();

    let failed = run.messages.iter().find(|message| match message {
        Message::ToolResult(result) => result.is_error,
        _ => false,
    });
    assert!(failed.is_none(), "{failed:?}");
    assert_eq!(last_assistant_text(&run.messages), "done");
    let offered = next.offered.lock().unwrap();
    assert_eq!(offered[0].len(), 1 + 16, "{:?}", offered[0]);
    let kept = ["old_0", "alpha_3"].map(String::from);
    for name in names("gamma").iter().chain(&kept) {
        assert!(offered[0].contains(name), "{name}: {:?}", offered[0]);
    }
}
