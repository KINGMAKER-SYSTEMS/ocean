//! Plays a saved chat through the turns of this build, and measures its requests.
//!
//! The recorded replies stand in for the model, and the recorded results for the
//! tools. Each tool keeps its name, description and schema, because a request holds
//! them. But nothing recorded ever runs: [`Recording::take_over`] covers every tool
//! that a turn has, whatever its name and wherever it came from.

use std::{
    collections::HashMap,
    path::Path,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use anyhow::{ensure, Context as _};
use async_trait::async_trait;
use ocean_core::{clients, PromptRequest, RequestId, SessionId, SessionKind};
use ocean_protocol::{
    AssistantMessageEvent, AssistantMessageEventStream, Content, Context, Error, Message, Model,
    Provider, StreamOptions, ToolResultMessage,
};
use ocean_providers::{resolve_model_selection, ProviderEnv};
use ocean_runtime::{
    capability::show_again,
    context_checkpoint::{CHECKPOINT, REWIND},
    types::{
        AgentConfig, AgentTool, AgentToolResult, SteeringInbox, SteeringMessage,
        ToolExecutionResult,
    },
    SharedTool,
};
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

pub use crate::session::recorded::{RecordedChat, RecordedReply, RecordedTurn};
use crate::{harness_profile, AgentRuntime, PromptControl};

/// The tools that the agent loop answers itself. What they say belongs to the build.
const ANSWERED_BY_THE_LOOP: [&str; 3] = ["search_tools", CHECKPOINT, REWIND];

/// One request in bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Request {
    pub bytes: usize,
    pub definitions: usize,
    pub results: usize,
    /// How much of its start equals the request before, which the cache of a provider
    /// can reuse. Providers put the system prompt and the tools in different orders,
    /// so nothing counts when either of them changed.
    pub reused: usize,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Played {
    pub requests: Vec<Request>,
    /// Calls that this build gave to no tool: a tool of the daemon or of a server, or
    /// one that it renamed or did not offer. The numbers have their recorded results.
    pub not_called: usize,
    /// Replies that this build did not ask for, because it ended the turn before.
    pub not_asked: usize,
}

/// Whether this build knows the model and writes its requests itself. A native CLI
/// builds its own, which Ocean never sees.
pub fn can_play(chat: &RecordedChat) -> bool {
    let mut env = ProviderEnv::from_process();
    env.vars.insert("OCEAN_MODEL".into(), chat.route.clone());
    resolve_model_selection(&env).is_ok_and(|selection| {
        let model = Model::from_selection(&selection);
        ocean_protocol::request_body(&model, &Context::default(), &Default::default()).is_ok()
    })
}

/// Play `chat` in `folder`, which is empty and holds nothing but what this writes.
///
/// The process must have no settings and no login of the owner: a turn reads both from
/// its environment. What an error displays has no word of the chat.
pub async fn play(chat: RecordedChat, folder: &Path) -> anyhow::Result<Played> {
    ensure!(can_play(&chat), "this build has no requests for its model");
    let (config, work) = (folder.join("config"), folder.join("work"));
    for folder in [&config, &work] {
        std::fs::create_dir(folder).context("its folder cannot be made")?;
    }
    crate::persist_last_model(&config, &chat.route);
    let runtime = AgentRuntime::with_config_dir(config).context("this build does not start")?;
    let mut runtime = runtime.with_extensions(Some(Default::default())).await;
    let state = runtime.snapshot();
    let recording = Arc::new(Recording::default());
    runtime.recording = Some(recording.clone());

    let id = SessionId::new_v4();
    let harness = clients::client(chat.client.as_deref()).harness;
    let able = harness_profile::effective_capabilities(harness);
    for turn in chat.turns {
        let rounds = u32::try_from(turn.replies.len()).unwrap_or(u32::MAX);
        let request = PromptRequest {
            prompt: turn.prompt,
            images: Some(turn.images),
            request_id: Some(RequestId::new_v4()),
            session_id: Some(id),
            create_if_missing: true,
            // Above the usual limit only if the recorded turn had a higher one.
            max_turns: Some(AgentConfig::DEFAULT_MAX_TURNS.max(rounds.saturating_add(3))),
            yolo: true,
            cwd: work.display().to_string(),
            project_id: None,
            client_type: chat.client.clone(),
            decision_token: None,
        };
        let title = request.prompt.clone();
        let (inbox, cancel) = recording.begin(turn.replies);
        let control = PromptControl::yolo(true)
            .with_display_title(Some(title))
            .with_person(chat.kind == SessionKind::Chat)
            .with_hashline_edits(able.hashline_edits)
            .with_artifact_spill(able.artifact_spill)
            .with_code_intelligence(able.code_intelligence)
            .with_command_output_minimization(able.command_output_minimization)
            .with_steering(inbox)
            .with_cancel(cancel);
        // A turn that ended early is seen in the replies that are left over.
        let _ = runtime.run_prompt(request, control, &state, None).await;
        recording.end();
    }
    let played = std::mem::take(&mut recording.state().played);
    Ok(played)
}

/// The recorded side of a chat: its model and all of its tools.
#[derive(Debug, Default)]
pub(crate) struct Recording(Mutex<State>);

#[derive(Default)]
struct State {
    /// Of the turn under way, the next one last.
    replies: Vec<RecordedReply>,
    /// Of the latest reply, those that no tool has given back yet.
    results: HashMap<String, ToolResultMessage>,
    /// The recorded results of calls that this build gave to no tool.
    not_called: HashMap<String, Vec<Content>>,
    steering: Arc<SteeringInbox>,
    cancel: CancellationToken,
    before: Option<Sent>,
    played: Played,
}

/// What the next request is compared with.
struct Sent {
    head: String,
    messages: Vec<String>,
}

impl std::fmt::Debug for State {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("State")
    }
}

impl Recording {
    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn begin(&self, mut replies: Vec<RecordedReply>) -> (Arc<SteeringInbox>, CancellationToken) {
        replies.reverse();
        let mut state = self.state();
        state.replies = replies;
        state.steering = Arc::default();
        state.cancel = CancellationToken::new();
        (state.steering.clone(), state.cancel.clone())
    }

    fn end(&self) {
        let mut state = self.state();
        state.settle_results();
        state.played.not_asked += state.replies.len();
        state.replies.clear();
    }

    /// Put the recording in the place of everything that could act, ask or read the
    /// disk while the turn runs.
    pub(crate) fn take_over(self: &Arc<Self>, config: &mut AgentConfig) {
        config.provider = Some(self.clone());
        for tool in &mut config.tools {
            *tool = Arc::new(RecordedTool {
                tool: tool.clone(),
                recording: self.clone(),
            });
        }
        config.listeners.clear();
        config.jobs = None;
        config.undo = None;
        config.tool_hooks = None;
    }

    fn result_of(&self, id: &str) -> Result<AgentToolResult, String> {
        let result = self.state().results.remove(id);
        let result = result.ok_or("no result was recorded")?;
        // The loop writes this before the text of a tool that failed.
        if let (true, [Content::Text { text }]) = (result.is_error, &result.content[..]) {
            if let Some(error) = text.strip_prefix("tool error: ") {
                return Err(error.to_owned());
            }
        }
        Ok(AgentToolResult {
            content: result.content,
            ..Default::default()
        })
    }
}

impl State {
    /// The round is over, so no tool will be called for the results that are left.
    fn settle_results(&mut self) {
        for (id, result) in self.results.drain() {
            if !ANSWERED_BY_THE_LOOP.contains(&result.tool_name.as_str()) {
                self.played.not_called += 1;
                self.not_called.insert(id, result.content);
            }
        }
    }

    fn measure(
        &mut self,
        model: &Model,
        mut context: Context,
        options: &StreamOptions,
    ) -> ocean_protocol::Result<()> {
        let mut results = 0;
        for message in &mut context.messages {
            if let Message::ToolResult(result) = message {
                if let Some(recorded) = self.not_called.get(&result.tool_call_id) {
                    result.content.clone_from(recorded);
                }
                results += json!(result.content).to_string().len();
            }
        }
        let mut body = ocean_protocol::request_body(model, &context, options)?;
        let bytes = body.to_string().len();
        let declared = context.dynamic_tool_declarations.iter();
        let declared = declared.map(|declaration| json!(declaration.tools).to_string().len());
        let definitions = body.get("tools").map_or(0, |tools| tools.to_string().len());
        let lists = ["messages", "input", "contents"];
        let list = lists.into_iter().find(|name| body.get(name).is_some());
        let messages = list.and_then(|name| body[name].as_array_mut());
        let mut said = 0;
        let messages = messages.into_iter().flatten().map(|message| {
            said += message.to_string().len();
            unmarked(message)
        });
        let sent = Sent {
            head: json!([context.system_prompt, context.tools]).to_string(),
            messages: messages.collect(),
        };
        let reused = match &self.before {
            Some(before) if before.head == sent.head => {
                let pairs = before.messages.iter().zip(&sent.messages);
                let same = pairs.take_while(|(old, new)| old == new).count();
                let again: usize = sent.messages[..same].iter().map(String::len).sum();
                // Each new message has a comma before it.
                (bytes - said + again).saturating_sub(sent.messages.len() - same)
            }
            _ => 0,
        };
        self.played.requests.push(Request {
            bytes,
            definitions: definitions + declared.sum::<usize>(),
            results,
            reused,
        });
        self.before = Some(sent);
        Ok(())
    }
}

/// The text of a message without the mark that tells Claude how far to cache: it moves
/// on with every request.
fn unmarked(message: &mut Value) -> String {
    let parts = message.get_mut("content").and_then(Value::as_array_mut);
    for part in parts.into_iter().flatten() {
        if let Some(part) = part.as_object_mut() {
            part.remove("cache_control");
        }
    }
    message.to_string()
}

#[async_trait]
impl Provider for Recording {
    async fn stream(
        &self,
        model: &Model,
        context: &Context,
        options: &StreamOptions,
    ) -> ocean_protocol::Result<AssistantMessageEventStream> {
        let mut state = self.state();
        state.settle_results();
        // The chat was stopped here, or the request cannot be built.
        let is_answered =
            !state.replies.is_empty() && state.measure(model, context.clone(), options).is_ok();
        let Some(reply) = is_answered.then(|| state.replies.pop()).flatten() else {
            state.cancel.cancel();
            return Err(Error::Cancelled);
        };
        let results = reply.results.into_iter();
        state.results = results.map(|r| (r.tool_call_id.clone(), r)).collect();
        for text in reply.steered {
            let id = String::new();
            // Refused only when more came in at once than a real turn takes.
            let _ = state.steering.push(SteeringMessage { id, text });
        }
        let reason = reply.message.stop_reason;
        let message = reply.message;
        let answer = Ok(AssistantMessageEvent::Done { reason, message });
        Ok(Box::pin(futures::stream::iter([answer])))
    }
}

/// A tool of this build as a request shows it, its results too. Everything that it could
/// do is left at the default, which does nothing.
struct RecordedTool {
    tool: SharedTool,
    recording: Arc<Recording>,
}

#[async_trait]
impl AgentTool for RecordedTool {
    fn name(&self) -> &str {
        self.tool.name()
    }

    fn description(&self) -> &str {
        self.tool.description()
    }

    fn parameters(&self) -> Value {
        self.tool.parameters()
    }

    async fn execute(&self, id: &str, _args: Value) -> Result<AgentToolResult, String> {
        self.recording.result_of(id)
    }

    async fn execute_for_run(&self, id: &str, args: Value) -> Result<ToolExecutionResult, String> {
        let result = self.recording.result_of(id)?;
        Ok(show_again(&self.tool, &args, result))
    }
}

#[cfg(test)]
#[path = "tests/turn_replay.rs"]
mod tests;
