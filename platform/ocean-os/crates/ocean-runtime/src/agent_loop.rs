//! Agent loop.
//!
//! Streams assistant deltas, executes tool calls, and surfaces permission
//! decisions. Cancellation is honored via `StreamOptions::cancel`.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt;
use ocean_agent_sdk::turn_notes;
use ocean_protocol::call_tool::{self, CALL_TOOL};
use ocean_protocol::native_run::{NativeRunEnd, NativeRunLog};
use ocean_protocol::{
    stream_simple, AssistantMessage, AssistantMessageEvent, Content, Context, Message, StopReason,
    ToolResultMessage, Usage, RUNTIME_NOTE_PREFIX,
};
use serde_json::Value;
use tokio::sync::mpsc;
use tokio::task::unconstrained;
use tracing::{instrument, Instrument};

use crate::artifacts::SharedArtifacts;
use crate::called_tools;
use crate::context_checkpoint::{self, ContextChange, OpenCheckpoint, CHECKPOINT, REWIND};
use crate::error::{AgentError, Result};
use crate::output_meta::OutputMeta;
use crate::progress::ToolProgress;
use crate::request_measure::RequestMeasure;
use crate::round_listener;
use crate::round_retry::RoundRetry;
use crate::tool_files::StoredFiles;
use crate::tool_hooks::{BeforeTool, HookedCall, HookedResult};
use crate::types::{
    AgentConfig, AgentEvent, AgentTool, AgentToolResult, GoesOn, PermissionDecision,
    ProviderProjection, RetryScope, SharedMutationSink, ToolSideEffect, WaitPhase,
};

/// Active-run, provider-request-only tool-result replacements (minimizer M2).
///
/// `messages` in [`run_agent_with_history`] is append-only for the life of a
/// run, so a message's index is its monotonic run-local execution ordinal.
/// Each override is bound to exactly one ordinal and carries the expected
/// tool-call id only as a pairing assertion, never as identity — a later round
/// that reuses a provider id (`call_1`) cannot retarget it. Overrides (and the
/// artifact leases that keep their recovery URIs reachable) are dropped when
/// the run returns on success, error, or cancellation; they are never emitted,
/// checkpointed, or persisted.
#[derive(Default)]
struct ProviderOverrides {
    by_ordinal: HashMap<usize, (String, ProviderProjection)>,
}

impl ProviderOverrides {
    fn record(&mut self, ordinal: usize, expected_call_id: &str, projection: ProviderProjection) {
        self.by_ordinal
            .insert(ordinal, (expected_call_id.to_string(), projection));
    }

    /// Clone the provider-valid kept messages, replacing only the exact
    /// aligned tool results. With no overrides this is exactly the clone the
    /// loop sent before M2.
    fn provider_messages(&self, messages: &[Message], kept: &[usize]) -> Vec<Message> {
        kept.iter()
            .map(|&ordinal| self.provider_message(messages, ordinal))
            .collect()
    }

    fn provider_message(&self, messages: &[Message], ordinal: usize) -> Message {
        let message = &messages[ordinal];
        match (message, self.by_ordinal.get(&ordinal)) {
            (Message::ToolResult(result), Some((expected_id, projection)))
                if result.tool_call_id == *expected_id =>
            {
                let mut projected = result.clone();
                projected.content = cap_tool_content(projection.content.clone());
                Message::ToolResult(projected)
            }
            (Message::Assistant(answer), _) if answer.native_run.is_some() => {
                let mut told = answer.clone();
                ocean_protocol::native_run::tell_model(&mut told);
                Message::Assistant(told)
            }
            _ => message.clone(),
        }
    }
}

pub(crate) const DYNAMIC_SEARCH_TOOL: &str = "search_tools";
const MAX_DYNAMIC_TOOLS: usize = 16;
const MAX_DYNAMIC_SEARCH_RESULTS: usize = 8;
const MAX_DYNAMIC_SEARCH_QUERY_CHARS: usize = 256;
const MAX_DYNAMIC_SEARCH_TEXT_CHARS: usize = 4_096;
const MAX_DYNAMIC_SEARCH_CATALOG_TOOLS: usize = 4_096;
pub(crate) const MAX_DYNAMIC_TOOL_SCHEMA_BYTES: usize = 128 * 1024;
const MAX_DYNAMIC_DECLARATION_BYTES: usize = 512 * 1024;
/// Shortest quiet limit for a delegated native CLI. An HTTP stream sends
/// keep-alive bytes while a model thinks; a CLI can print nothing until its
/// model answers, so the HTTP stall limit would stop healthy runs.
const NATIVE_QUIET_SECS: u64 = 600;

/// What failed in a provider round, in a fixed vocabulary safe to log.
fn failure_kind(error: &AgentError) -> &'static str {
    match error {
        AgentError::Provider(error) => error.failure_kind(),
        AgentError::IdleTimeout { .. } => "idle stall",
        AgentError::Timeout { .. } | AgentError::NativeTimeout { .. } => "total ceiling",
        AgentError::Cancelled => "cancelled",
        AgentError::MaxTurns(_) => "max turns",
        AgentError::Tool { .. } => "tool",
        AgentError::Other(_) => "other",
    }
}

/// A provider round's error for the log: the whole message, Ocean's and
/// whatever a provider put in it, cut to a bounded length with everything
/// outside printable ASCII (and every backslash) escaped, since a provider's text is
/// attacker-influenced and could forge, reorder or hide part of a line.
fn log_text(error: &AgentError) -> String {
    const MAX_CHARS: usize = 512;
    let mut text = String::new();
    let mut written = 0;
    for c in error.to_string().chars() {
        // A backslash is escaped too, so every one in the output is ours.
        let escaped: Vec<char> = if c == '\\' || !(' '..='~').contains(&c) {
            c.escape_default().collect()
        } else {
            vec![c]
        };
        if written + escaped.len() > MAX_CHARS {
            text.push('…');
            break;
        }
        written += escaped.len();
        text.extend(escaped);
    }
    text
}

fn essential_tool(name: &str) -> bool {
    matches!(
        name,
        "read"
            | "bash"
            | "edit"
            | "write"
            | "glob"
            | "grep"
            | "jobs"
            | "session_send"
            | "session_ask"
    )
}

pub(crate) fn search_tool_def() -> ocean_protocol::Tool {
    ocean_protocol::Tool {
        name: DYNAMIC_SEARCH_TOOL.into(),
        description: "Search available Ocean tools by keyword. Matches marked loaded are callable in the next round.".into(),
        parameters: serde_json::json!({
            "type": "object",
            "properties": {
                "query": {
                    "type": "string",
                    "description": "Tool name, capability, or domain keyword"
                }
            },
            "required": ["query"],
            "additionalProperties": false
        }),
    }
}

struct SearchableTool<'a> {
    definition: &'a ocean_protocol::Tool,
    name: String,
    description: String,
    properties: String,
}

impl<'a> SearchableTool<'a> {
    fn new(definition: &'a ocean_protocol::Tool) -> Self {
        let normalize = |text: &str| {
            text.chars()
                .take(MAX_DYNAMIC_SEARCH_TEXT_CHARS)
                .collect::<String>()
                .to_ascii_lowercase()
        };
        let properties = definition
            .parameters
            .get("properties")
            .and_then(Value::as_object)
            .into_iter()
            .flat_map(|properties| properties.keys())
            .flat_map(|key| key.chars().chain(std::iter::once(' ')))
            .take(MAX_DYNAMIC_SEARCH_TEXT_CHARS)
            .collect::<String>()
            .to_ascii_lowercase();
        Self {
            definition,
            name: normalize(&definition.name),
            description: normalize(&definition.description),
            properties,
        }
    }

    fn score(&self, query: Option<&str>, terms: &HashSet<&str>) -> u32 {
        let phrase_score = match query {
            Some(query) if self.name == query => 1_000,
            Some(query) if self.name.starts_with(query) => 500,
            Some(query) if self.name.contains(query) => 250,
            _ => 0,
        };
        phrase_score
            + terms
                .iter()
                .map(|term| {
                    100 * u32::from(self.name.contains(*term))
                        + 10 * u32::from(self.description.contains(*term))
                        + 5 * u32::from(self.properties.contains(*term))
                })
                .sum::<u32>()
    }

    fn catalog(tools: &'a [ocean_protocol::Tool], eager_essentials: bool) -> Vec<Self> {
        tools
            .iter()
            .filter(|tool| !(eager_essentials && essential_tool(&tool.name)))
            .take(MAX_DYNAMIC_SEARCH_CATALOG_TOOLS)
            .map(Self::new)
            .collect()
    }
}

struct LoadedTool {
    schema_bytes: usize,
    last_used: u64,
}

#[derive(Default)]
struct LoadedDynamicTools {
    /// In load order, which is the order they are offered in.
    names: Vec<String>,
    entries: HashMap<String, LoadedTool>,
    schema_bytes: usize,
    /// Counts uses, to tell which tool was used longest ago.
    clock: u64,
}

impl LoadedDynamicTools {
    /// Note that a loaded tool was called or found again.
    fn touch(&mut self, name: &str) {
        if let Some(entry) = self.entries.get_mut(name) {
            self.clock += 1;
            entry.last_used = self.clock;
        }
    }

    /// Drop a tool that a search result names as unloaded, so a rebuilt list
    /// replays the same eviction the live search made.
    fn forget(&mut self, name: &str) {
        if let Some(entry) = self.entries.remove(name) {
            self.schema_bytes = self.schema_bytes.saturating_sub(entry.schema_bytes);
            self.names.retain(|loaded| loaded != name);
        }
    }

    /// Drop the tools used longest ago until `tool` fits, never one in `keep`.
    /// Drops nothing when that cannot make enough room. Returns the names.
    fn make_room(&mut self, tool: &ocean_protocol::Tool, keep: &HashSet<&str>) -> Vec<String> {
        let schema_bytes = serde_json::to_vec(tool).map_or(usize::MAX, |json| json.len());
        if self.entries.contains_key(&tool.name) || schema_bytes > MAX_DYNAMIC_TOOL_SCHEMA_BYTES {
            return Vec::new();
        }
        let mut idle: Vec<_> = self
            .entries
            .iter()
            .filter(|(name, _)| !keep.contains(name.as_str()))
            .map(|(name, entry)| (entry.last_used, entry.schema_bytes, name.clone()))
            .collect();
        idle.sort_unstable();
        let mut idle = idle.into_iter();
        let mut dropped = Vec::new();
        let mut total = self.schema_bytes;
        while self.names.len() - dropped.len() >= MAX_DYNAMIC_TOOLS
            || total + schema_bytes > MAX_DYNAMIC_DECLARATION_BYTES
        {
            let Some((_, bytes, name)) = idle.next() else {
                return Vec::new();
            };
            total -= bytes;
            dropped.push(name);
        }
        self.schema_bytes = total;
        self.entries.retain(|name, _| !dropped.contains(name));
        self.names.retain(|name| !dropped.contains(name));
        dropped
    }

    /// Returns true when the tool was already active.
    fn try_add(&mut self, tool: &ocean_protocol::Tool) -> std::result::Result<bool, &'static str> {
        if self.entries.contains_key(&tool.name) {
            self.touch(&tool.name);
            return Ok(true);
        }
        if self.names.len() >= MAX_DYNAMIC_TOOLS {
            return Err("tool_limit");
        }
        let schema_bytes = serde_json::to_vec(tool)
            .map_err(|_| "schema_encoding")?
            .len();
        if schema_bytes > MAX_DYNAMIC_TOOL_SCHEMA_BYTES {
            return Err("schema_too_large");
        }
        if self.schema_bytes + schema_bytes > MAX_DYNAMIC_DECLARATION_BYTES {
            return Err("byte_budget");
        }
        self.schema_bytes += schema_bytes;
        self.names.push(tool.name.clone());
        self.clock += 1;
        self.entries.insert(
            tool.name.clone(),
            LoadedTool {
                schema_bytes,
                last_used: self.clock,
            },
        );
        Ok(false)
    }
}

/// Whose replies count when the tools that a search loaded are found again in a
/// transcript.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Searched {
    /// Kimi K3 declares tools inside the conversation, so what it loaded once
    /// stays loaded.
    ByKimi,
    /// The rows are all of the turn that goes on, whichever model wrote them.
    InThisTurn,
}

impl Searched {
    fn counts(self, reply: &AssistantMessage) -> bool {
        self == Self::InThisTurn || ocean_protocol::is_kimi_k3(&reply.provider, &reply.model)
    }
}

fn search_result_matches(
    messages: &[Message],
    index: usize,
    searched: Searched,
) -> Option<Vec<(String, bool)>> {
    let Message::ToolResult(result) = &messages[index] else {
        return None;
    };
    if result.tool_name != DYNAMIC_SEARCH_TOOL || result.is_error {
        return None;
    }
    // Provider IDs can repeat across rounds and routes. Bind the result to its
    // own assistant batch before using it.
    let Message::Assistant(assistant) = messages[..index]
        .iter()
        .rev()
        .find(|message| !matches!(message, Message::ToolResult(_)))?
    else {
        return None;
    };
    if !searched.counts(assistant)
        || !assistant.content.iter().any(|content| {
            matches!(content, Content::ToolCall { id, name, .. }
                if id == &result.tool_call_id && name == DYNAMIC_SEARCH_TOOL)
        })
    {
        return None;
    }
    let text = result
        .content
        .iter()
        .filter_map(Content::as_text)
        .collect::<String>();
    let value: Value = serde_json::from_str(&text).ok()?;
    let matches = value.get("matches")?.as_array()?;
    Some(
        matches
            .iter()
            .filter(|entry| entry.get("loaded").and_then(Value::as_bool) != Some(false))
            .filter_map(|entry| {
                let name = entry.get("name")?.as_str()?.to_string();
                let already_loaded = entry
                    .get("already_loaded")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                Some((name, already_loaded))
            })
            .collect(),
    )
}

/// Names a valid search result reports as unloaded, in the order dropped.
fn search_result_unloaded(messages: &[Message], index: usize) -> Vec<String> {
    let Message::ToolResult(result) = &messages[index] else {
        return Vec::new();
    };
    let text = result
        .content
        .iter()
        .filter_map(Content::as_text)
        .collect::<String>();
    serde_json::from_str::<Value>(&text)
        .ok()
        .and_then(|value| value.get("unloaded")?.as_array().cloned())
        .unwrap_or_default()
        .iter()
        .filter_map(|name| name.as_str().map(str::to_string))
        .collect()
}

/// Whether the assistant batch holding result `index` called `name` as `id`.
fn batch_called(
    messages: &[Message],
    index: usize,
    id: &str,
    name: &str,
    searched: Searched,
) -> bool {
    let Some(Message::Assistant(assistant)) = messages[..index]
        .iter()
        .rev()
        .find(|message| !matches!(message, Message::ToolResult(_)))
    else {
        return false;
    };
    searched.counts(assistant)
        && assistant.content.iter().any(|content| {
            matches!(content, Content::ToolCall { id: called_id, name: called, .. }
                if called_id == id && called == name)
        })
}

fn after_tool_result_batch(messages: &[Message], result_index: usize) -> usize {
    let mut index = result_index.saturating_add(1);
    while matches!(messages.get(index), Some(Message::ToolResult(_))) {
        index = index.saturating_add(1);
    }
    index
}

/// What the rounds that an earlier run of this turn finished have left behind, read
/// from their rows. It has saved the notes up to the round that is now asked again.
#[derive(Default)]
struct FinishedRounds {
    repeat_guard: crate::repeat_guard::RepeatGuard,
    told_to_answer: bool,
    /// The round after which the model has to answer without tools.
    forced_after: Option<u32>,
}

impl FinishedRounds {
    fn read(config: &AgentConfig, rows: &[Message]) -> Self {
        let mut found = Self::default();
        let (mut round, mut replied_at) = (0, 0);
        for (index, row) in rows.iter().enumerate() {
            match row {
                Message::Assistant(reply) => {
                    round += config.rounds_of(reply);
                    replied_at = reply.timestamp;
                }
                Message::ToolResult(_)
                    if matches!(rows.get(index + 1), Some(Message::ToolResult(_))) => {}
                Message::ToolResult(last) => {
                    let took = last.timestamp - replied_at;
                    let waited = took >= crate::repeat_guard::WAITING_ROUND.as_millis() as i64;
                    let repeats = found.repeat_guard.observe(&rows[..=index], waited);
                    found.repeat_guard.take_note();
                    if repeats >= crate::repeat_guard::SYNTHESIZE_AFTER {
                        found.forced_after.get_or_insert(round);
                    }
                }
                Message::User { content, .. } => {
                    // The loop's own note begins with it. The result of a job is a
                    // note too, and may say anything.
                    let text = content.first().and_then(Content::as_text);
                    let note = text.and_then(|text| text.strip_prefix(RUNTIME_NOTE_PREFIX));
                    if note.is_some_and(|note| note.starts_with(WRAP_UP_NOTE)) {
                        found.told_to_answer = true;
                        found.forced_after.get_or_insert(round);
                    }
                }
            }
        }
        found
    }
}

/// The last round of a turn whose model has to answer after `round`: the one that
/// answers, and the extra ones if it calls a tool instead.
fn forced_limit(round: u32) -> u32 {
    round.saturating_add(1 + MAX_EXTRA_SYNTHESIS_ROUNDS)
}

/// Where the last `config.rounds_done` rounds of `messages` begin.
fn first_row_of(config: &AgentConfig, messages: &[Message]) -> usize {
    let mut first = messages.len();
    let mut left = config.rounds_done;
    for (index, message) in messages.iter().enumerate().rev() {
        if left == 0 {
            break;
        }
        if let Message::Assistant(reply) = message {
            first = index;
            left = left.saturating_sub(config.rounds_of(reply));
        }
    }
    first
}

fn reconstruct_loaded_dynamic_tools(
    messages: &[Message],
    all_tools: &[ocean_protocol::Tool],
    searched: Searched,
) -> LoadedDynamicTools {
    let tool_defs: HashMap<&str, &ocean_protocol::Tool> = all_tools
        .iter()
        .map(|tool| (tool.name.as_str(), tool))
        .collect();
    let mut loaded = LoadedDynamicTools::default();

    // Replay in transcript order, so each eviction lands where the live search
    // made it. Durable successful search results are authoritative. Names
    // only are persisted; current full schemas are resolved from this turn's registry.
    for index in 0..messages.len() {
        let Message::ToolResult(result) = &messages[index] else {
            continue;
        };
        let names = if result.tool_name == DYNAMIC_SEARCH_TOOL {
            let Some(matches) = search_result_matches(messages, index, searched) else {
                continue;
            };
            for name in search_result_unloaded(messages, index) {
                loaded.forget(&name);
            }
            matches.into_iter().map(|(name, _)| name).collect()
        } else if !result.is_error
            && batch_called(
                messages,
                index,
                &result.tool_call_id,
                &result.tool_name,
                searched,
            )
        {
            // Compaction may remove a search result while retaining a later historical
            // call. Require its paired successful result: a model can guess a name
            // without activating it and must not gain visibility from that error.
            vec![result.tool_name.clone()]
        } else {
            continue;
        };
        let keep = names.iter().map(String::as_str).collect();
        for tool in names.iter().filter_map(|name| tool_defs.get(name.as_str())) {
            // A search for `call_tool` loads without a limit and unloads nothing.
            if searched == Searched::InThisTurn {
                loaded.make_room(tool, &keep);
            }
            let _ = loaded.try_add(tool);
        }
    }
    loaded
}

fn dynamic_declarations_for_messages(
    messages: &[Message],
    loaded: &LoadedDynamicTools,
    all_tools: &[ocean_protocol::Tool],
) -> Vec<ocean_protocol::DynamicToolDeclaration> {
    let tool_defs: HashMap<&str, &ocean_protocol::Tool> = all_tools
        .iter()
        .map(|tool| (tool.name.as_str(), tool))
        .collect();
    let mut declared = HashSet::new();
    let mut declarations = Vec::new();
    // A tool is declared in its latest load epoch. One evicted and loaded again
    // moves there, so a removed declaration is never restored at an earlier spot.
    let mut last_load: HashMap<String, usize> = HashMap::new();
    for message_index in 0..messages.len() {
        for (name, already_loaded) in
            search_result_matches(messages, message_index, Searched::ByKimi).unwrap_or_default()
        {
            if !already_loaded {
                last_load.insert(name, message_index);
            }
        }
    }

    // Preserve each retained search epoch as its own unchanged group.
    for message_index in 0..messages.len() {
        let Some(matches) = search_result_matches(messages, message_index, Searched::ByKimi) else {
            continue;
        };
        let tools: Vec<ocean_protocol::Tool> = matches
            .into_iter()
            .filter(|(_, already_loaded)| !already_loaded)
            .filter_map(|(name, _)| {
                if !loaded.entries.contains_key(&name)
                    || last_load.get(&name) != Some(&message_index)
                    || !declared.insert(name.clone())
                {
                    return None;
                }
                tool_defs.get(name.as_str()).copied().cloned()
            })
            .collect();
        if !tools.is_empty() {
            declarations.push(ocean_protocol::DynamicToolDeclaration {
                tools,
                before_message: after_tool_result_batch(messages, message_index),
            });
        }
    }

    // If an epoch was compacted, anchor its tool immediately before the first
    // surviving historical call. If no call survives, append at the end so a
    // resumed turn still restores the loaded capability.
    for name in &loaded.names {
        if declared.contains(name) {
            continue;
        }
        let before_message = messages
            .iter()
            .position(|message| {
                match message {
                Message::Assistant(assistant)
                    if ocean_protocol::is_kimi_k3(&assistant.provider, &assistant.model) =>
                {
                    assistant.content.iter().any(|content| {
                        matches!(content, Content::ToolCall { name: called, .. } if called == name)
                    })
                }
                _ => false,
            }
            })
            .unwrap_or(messages.len());
        let Some(tool) = tool_defs.get(name.as_str()).copied().cloned() else {
            continue;
        };
        declared.insert(name.clone());
        declarations.push(ocean_protocol::DynamicToolDeclaration {
            tools: vec![tool],
            before_message,
        });
    }

    // Search epochs are discovered in transcript order; fallback declarations
    // may point earlier. Stable sorting preserves epoch order at equal indices.
    declarations.sort_by_key(|declaration| declaration.before_message);
    declarations
}

fn find_workspace_line(message: &Message) -> Option<&str> {
    let Message::User { content, .. } = message else {
        return None;
    };
    content
        .iter()
        .filter_map(Content::as_text)
        .find_map(turn_notes::find_workspace_line)
}

/// What the starting code in `message` costs.
fn looked_up_code_tokens(message: &Message) -> usize {
    let Message::User { content, .. } = message else {
        return 0;
    };
    let mut texts = content.iter().filter_map(Content::as_text);
    let code = texts.find_map(turn_notes::find_looked_up_code);
    code.map_or(0, |code| estimate_tokens_json(&code))
}

/// Text of the newest user message that has any, steering included.
fn latest_user_text(messages: &[Message]) -> String {
    messages
        .iter()
        .rev()
        .filter(|message| !message.is_runtime_note())
        .find_map(|message| {
            let Message::User { content, .. } = message else {
                return None;
            };
            let text: Vec<_> = content.iter().filter_map(Content::as_text).collect();
            let text = text.join(" ");
            // The words of a folder's path would match tools that nobody asked for.
            let text = turn_notes::prompt(&text).unwrap_or(&text);
            (!text.trim().is_empty()).then(|| text.to_owned())
        })
        .unwrap_or_default()
}

/// What a search found, the best match first, each with whether the request names
/// it and its score.
pub(crate) struct FoundTools<'a> {
    /// Empty when the model gave none and the user's words were searched.
    pub(crate) query: String,
    pub(crate) ranked: Vec<((bool, u32), &'a ocean_protocol::Tool)>,
}

fn find_tools<'a>(
    catalog: &[SearchableTool<'a>],
    args: &Value,
    request: &str,
) -> std::result::Result<FoundTools<'a>, String> {
    const NEEDS_QUERY: &str =
        r#"search_tools requires a non-empty string `query`, for example {"query":"browser"}"#;
    let query = match args.get("query") {
        None | Some(Value::Null) => "",
        Some(Value::String(query)) => query.trim(),
        Some(_) => return Err(NEEDS_QUERY.into()),
    };
    // A local model's server can lose `query` call after call, whatever the
    // error says. Search for what the user asked instead of failing the turn:
    // the catalog holds only tools this turn may already use.
    let blank = query.is_empty();

    if query.chars().count() > MAX_DYNAMIC_SEARCH_QUERY_CHARS {
        return Err(format!(
            "search_tools query exceeds {MAX_DYNAMIC_SEARCH_QUERY_CHARS} characters"
        ));
    }

    let normalized = if blank {
        // Keep the end: goals and room history are put before the user's words.
        let skip = request
            .chars()
            .count()
            .saturating_sub(MAX_DYNAMIC_SEARCH_TEXT_CHARS);
        request
            .chars()
            .skip(skip)
            .collect::<String>()
            .to_ascii_lowercase()
    } else {
        query.to_ascii_lowercase()
    };
    // Prose is full of short words that match any description; a query is not.
    let shortest_term = if blank { 4 } else { 1 };
    let terms = normalized
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|term| term.len() >= shortest_term)
        .collect();
    let named: HashSet<&str> = if blank {
        normalized
            .split(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '_' | '-'))
            .collect()
    } else {
        HashSet::new()
    };
    let mut ranked: Vec<_> = catalog
        .iter()
        .filter_map(|tool| {
            // A tool the request names outranks any number of word matches.
            let score = (
                named.contains(tool.name.as_str()),
                tool.score((!blank).then_some(normalized.as_str()), &terms),
            );
            (score.1 > 0 || score.0).then_some((score, tool.definition))
        })
        .collect();
    ranked.sort_by(|(left_score, left), (right_score, right)| {
        right_score
            .cmp(left_score)
            .then_with(|| left.name.cmp(&right.name))
    });
    ranked.truncate(MAX_DYNAMIC_SEARCH_RESULTS);
    if blank && ranked.is_empty() {
        return Err(NEEDS_QUERY.into());
    }
    Ok(FoundTools {
        query: query.to_owned(),
        ranked,
    })
}

/// Loads what a search finds, for the routes where a match is declared or listed
/// in the next round.
fn search_dynamic_tools(
    catalog: &[SearchableTool<'_>],
    loaded: &mut LoadedDynamicTools,
    args: &Value,
    request: &str,
) -> std::result::Result<String, String> {
    let FoundTools { query, ranked } = find_tools(catalog, args, request)?;
    let blank = query.is_empty();
    let mut matches = Vec::with_capacity(ranked.len());
    let mut excluded_count = 0usize;
    let matched: HashSet<&str> = ranked.iter().map(|(_, tool)| tool.name.as_str()).collect();
    let mut unloaded = Vec::new();
    let best = ranked.iter().map(|((_, score), _)| *score).max();
    for &((named, score), tool) in &ranked {
        // A weak match may take a free place, but not another tool's.
        if named || Some(score.saturating_mul(2)) >= best {
            unloaded.extend(loaded.make_room(tool, &matched));
        }
        let was_loaded = match loaded.try_add(tool) {
            Ok(was_loaded) => was_loaded,
            Err(reason) => {
                excluded_count += 1;
                matches.push(serde_json::json!({
                    "name": tool.name,
                    "loaded": false,
                    "excluded_reason": reason
                }));
                continue;
            }
        };
        // Do not persist descriptions in the synthetic ToolResult. The full
        // schema is supplied only in the request-scoped declaration on the next
        // round, while durable history records only the selected public name.
        matches.push(serde_json::json!({
            "name": tool.name,
            "loaded": true,
            "already_loaded": was_loaded
        }));
    }
    // Of one search's matches, the weakest is dropped first.
    for (_, tool) in ranked.iter().rev() {
        loaded.touch(&tool.name);
    }
    let mut result = serde_json::json!({
        "query": query,
        "matches": matches,
        "loaded_count": loaded.names.len(),
        "loaded_limit": MAX_DYNAMIC_TOOLS,
        "excluded_count": excluded_count
    });
    if !unloaded.is_empty() {
        // Tell the model, so it searches again instead of calling one of these.
        result["unloaded"] = unloaded.into();
    }
    if blank {
        result["note"] = "`query` was missing, so the user's latest message was searched. Call a loaded tool in the next round.".into();
    }
    serde_json::to_string(&result)
        .map_err(|error| format!("failed to encode search result: {error}"))
}

const TURN_LIMIT_NOTE: &str = "I reached the step limit for this turn.";

/// [`AgentRun::stop_reason`] of a turn the repeat guard ended before its step
/// limit. Handled like `"max_turns"` everywhere; only the reason differs.
pub const STOP_REASON_REPEAT: &str = "repeat";

pub struct AgentRun {
    pub messages: Vec<Message>,
    pub stopped_at_turn_limit: bool,
    pub stop_reason: &'static str,
    /// Total provider model rounds executed during this run (including any
    /// reserved final synthesis round).
    pub model_rounds: u32,
    /// Real provider token usage, summed across every round of the turn.
    /// `Usage::default()` (all zero) when the provider reported none.
    /// Provider-reported total context consumption for the final provider round.
    /// This is deliberately not a sum: each round's request includes prior rounds.
    pub context_tokens: u64,
    pub usage: ocean_protocol::Usage,
}

pub async fn run_agent(
    config: &AgentConfig,
    initial_prompt: Message,
    events: Option<mpsc::UnboundedSender<AgentEvent>>,
) -> Result<AgentRun> {
    run_agent_with_history(config, vec![initial_prompt], events).await
}

/// Whether the two OpenAI routes run searched tools through `call_tool` too. Off
/// until a live call on the ChatGPT login route has shown that `arguments` arrive
/// whole there. Then delete this constant.
const CALL_TOOL_ON_OPENAI: bool = false;

/// The smallest context window for [`Discovery::Called`]. In a smaller one, a few
/// tool results push the definitions that a search gave out of the request, or have
/// them cut to fit, and the tool that the model just found cannot be called.
const MIN_CALL_TOOL_WINDOW: u32 = 65_536;

/// How the model gets at the tools that a request does not list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Discovery {
    /// There are none: every tool is listed.
    Off,
    /// Kimi K3: messages declare the tools that a search loaded.
    Declared,
    /// The next round lists the tools that a search loaded.
    Listed,
    /// The search result holds the definitions, and `call_tool` runs them. The
    /// list never changes. See [`called_tools`].
    Called,
}

fn tool_discovery(config: &AgentConfig) -> Discovery {
    if config.model.supports_dynamic_tools() && !config.tools.is_empty() {
        return Discovery::Declared;
    }
    let eligible = config.tool_discovery
        && !config
            .tools
            .iter()
            .any(|tool| matches!(tool.name(), DYNAMIC_SEARCH_TOOL | CALL_TOOL))
        && config.max_turns >= 3
        && (MAX_DYNAMIC_SEARCH_RESULTS + 1..=MAX_DYNAMIC_SEARCH_CATALOG_TOOLS)
            .contains(&config.tools.len());
    if !eligible {
        return Discovery::Off;
    }
    let call_tool = match config.model.api.as_str() {
        "openai-responses" | "codex-responses" => CALL_TOOL_ON_OPENAI,
        "anthropic-messages" | "openai-completions" | "google-generative-ai" => true,
        _ => return Discovery::Off,
    };
    if call_tool && config.model.context_window >= MIN_CALL_TOOL_WINDOW {
        Discovery::Called
    } else {
        Discovery::Listed
    }
}

/// The estimated tokens of a run's first request without its messages: the
/// system prompt and the tools that it lists.
pub(crate) fn prompt_and_tools_estimate(config: &AgentConfig) -> usize {
    let discovery = tool_discovery(config);
    let tools = config
        .tools
        .iter()
        .filter(|tool| match discovery {
            Discovery::Off => true,
            Discovery::Declared => false,
            Discovery::Listed | Discovery::Called => essential_tool(tool.name()),
        })
        .map(|tool| estimate_tokens_json(&crate::types::tool_def(tool.as_ref())));
    estimate_tokens_json(&config.system_prompt) + tools.sum::<usize>()
}

/// Continue a run with an existing transcript. Use this for `pi --resume`.
///
/// Instrumented as the `agent_loop` span (OCEAN-274). This — not `run_agent` —
/// is the real entry the daemon drives per turn (the session layer spawns it
/// directly), so the loop span lives here and becomes the parent of the
/// per-round `provider_stream` / `tool_exec` child spans. Stamping `session_id`
/// onto the span (alongside the daemon's `turn_id`/`request_id` root span, into
/// which this future is `.instrument()`-ed) makes every log line emitted while
/// the loop runs attributable to one turn even under concurrent turns. The
/// transcript and event sink are skipped — `messages` carries prompt/tool text
/// that must never land in a span field.
#[instrument(
    name = "agent_loop",
    skip(config, messages, events),
    fields(session_id = config.session_id.as_deref().unwrap_or("-"), model = %config.model.id)
)]
pub async fn run_agent_with_history(
    config: &AgentConfig,
    mut messages: Vec<Message>,
    events: Option<mpsc::UnboundedSender<AgentEvent>>,
) -> Result<AgentRun> {
    // Session this run belongs to (if any). Stamped onto every event we emit so
    // the daemon/SDK can route by session natively instead of re-attaching it.
    let sid = config.session_id.clone();
    let rounds_done = config.rounds_done;

    if let Some(last) = messages.last().filter(|_| rounds_done == 0).cloned() {
        emit(
            &events,
            AgentEvent::UserMessage {
                session_id: sid.clone(),
                message: last,
            },
        );
    }
    emit(
        &events,
        AgentEvent::AgentStart {
            session_id: sid.clone(),
        },
    );

    let tool_index: HashMap<String, Arc<dyn AgentTool>> = config
        .tools
        .iter()
        .map(|t| (t.name().to_string(), t.clone()))
        .collect();
    let tool_defs: Vec<ocean_protocol::Tool> = config
        .tools
        .iter()
        .map(|t| crate::types::tool_def(t.as_ref()))
        .collect();
    let reserved_search_collision = tool_index.contains_key(DYNAMIC_SEARCH_TOOL);
    let checkpoint_tools = config.checkpoint_tools
        && !tool_index.contains_key(CHECKPOINT)
        && !tool_index.contains_key(REWIND);
    let first_row = first_row_of(config, &messages);
    let mut context_history = config.context_history.clone();
    let mut open_checkpoint = OpenCheckpoint::left_open(&messages, first_row, &context_history);
    if config.model.supports_dynamic_tools() && reserved_search_collision {
        return Err(AgentError::Other(format!(
            "tool name `{DYNAMIC_SEARCH_TOOL}` is reserved for Kimi K3 dynamic discovery"
        )));
    }
    let discovery = tool_discovery(config);
    let kimi_declarations = discovery == Discovery::Declared;
    // One system prompt for the whole turn: every message comes after it, so a
    // change would cost the provider's cache of the conversation. A turn of one
    // or two rounds has none left to use what a search finds, so it gets no hint.
    let hint = match discovery {
        _ if config.max_turns < 3 => None,
        Discovery::Off => None,
        Discovery::Declared | Discovery::Listed => Some(
            "[Ocean runtime: call search_tools with a capability or domain keyword to \
             find tools absent from this request. Use matches marked loaded starting in the \
             next round.]",
        ),
        Discovery::Called => Some(called_tools::HINT),
    };
    let system_prompt = match hint {
        Some(hint) => format!("{}\n\n{hint}", config.system_prompt),
        None => config.system_prompt.clone(),
    };
    // A hub passes the request on: what counts is the API behind it.
    let wire_api = config
        .stream_options
        .hub_upstream_api
        .as_deref()
        .unwrap_or(&config.model.api);
    // The routes that document that `tool_choice: "none"` keeps the cache. On the
    // last round it stops a tool call before it is made. On Claude a changed value
    // drops the cached messages, GLM knows only "auto", and Gemini reads it as a
    // request without tools.
    let can_forbid_calls =
        kimi_declarations || matches!(wire_api, "codex-responses" | "openai-responses");
    let mut loaded_state = if kimi_declarations {
        let projected = context_history
            .has_projection()
            .then(|| context_history.project(&messages));
        let history = projected.as_deref().unwrap_or(&messages);
        reconstruct_loaded_dynamic_tools(history, &tool_defs, Searched::ByKimi)
    } else if discovery == Discovery::Listed && rounds_done > 0 {
        let found: Vec<_> = tool_defs
            .iter()
            .filter(|tool| !essential_tool(&tool.name))
            .cloned()
            .collect();
        let rows = call_tool::with_targets(&messages[first_row..]);
        reconstruct_loaded_dynamic_tools(&rows, &found, Searched::InThisTurn)
    } else {
        LoadedDynamicTools::default()
    };
    let tool_defs_by_name: HashMap<_, _> = tool_defs
        .iter()
        .map(|tool| (tool.name.as_str(), tool))
        .collect();
    // Cache searchable metadata only for this immutable, already-authorized
    // definition snapshot. New runs rebuild it from current schemas (including
    // provider/extension upgrades). Clean retries reuse the frozen round below.
    let mut search_catalog = None;

    let mut session_allowed: HashSet<String> = HashSet::new();
    let mut turn = rounds_done;
    let mut stop_reason = None;
    let mut total_usage = ocean_protocol::Usage::default();
    // Zero is the protocol's unavailable-total sentinel. Once any completed
    // round lacks an authoritative provider total, the aggregate stays unknown
    // instead of presenting a misleading partial sum.
    let mut total_tokens_complete = true;
    let mut latest_context_tokens = 0;
    let mut local_trim = LocalTrim::for_model(&config.model);
    // Completed-round durability cursor. Checkpoints carry only the transcript
    // delta since the previous valid boundary, avoiding a full-history clone on
    // every browser/tool round while preserving provider ordering.
    let mut checkpointed_messages = messages.len();
    // Budget decisions use the transcript boundary before any deferred
    // diagnostic note. Delivered operator steering still takes precedence.
    let mut round_message_end = messages
        .iter()
        .rposition(|message| !message.is_runtime_note())
        .map_or(0, |last| last + 1);
    // Minimizer M2 provider-only projections for this run (empty unless the
    // default-off gate produced one). Dropped — releasing every artifact pin —
    // on every return path.
    let mut provider_overrides = ProviderOverrides::default();

    // The reserved synthesis round can be answered with yet another tool call
    // (the tools are still listed). That call is refused, and the model gets
    // exactly one more round to write its summary.
    let mut extra_synthesis_rounds = (rounds_done + 1).saturating_sub(config.max_turns);
    let finished = FinishedRounds::read(config, &messages[first_row..]);
    let mut wrap_up_note = (!finished.told_to_answer).then_some(WRAP_UP_NOTE);
    let mut step_warnings = crate::step_warnings::StepWarnings::new(config.max_turns);
    for round in 1..=rounds_done {
        step_warnings.take_note(config.max_turns.saturating_sub(round + 1));
    }
    // Repeated identical tool rounds: a note, then the synthesis round for the
    // rest of the turn (sticky) at SYNTHESIZE_AFTER.
    let mut repeat_guard = finished.repeat_guard;
    let mut forced_synthesis = finished.forced_after.is_some();
    // Once the guard trips, the turn gets the same budget as at the real step
    // limit: one synthesis round plus at most MAX_EXTRA_SYNTHESIS_ROUNDS more if
    // the model answers it with another (refused) tool call.
    let mut forced_round_limit = finished.forced_after.map_or(u32::MAX, forced_limit);

    'outer: while turn
        < config
            .max_turns
            .saturating_add(extra_synthesis_rounds)
            .min(forced_round_limit)
    {
        // Honor a cancellation request before starting another round. The daemon
        // signals `StreamOptions::cancel` from POST /v1/requests/{id}/cancel; the
        // provider stream also observes it mid-flight, but checking here stops the
        // loop cleanly between rounds (e.g. cancel arriving during tool execution)
        // and unwinds with `AgentError::Cancelled` rather than running one more turn.
        if is_cancelled(config) {
            return Err(AgentError::Cancelled);
        }

        // Mid-turn steering: once a round has completed, deliver whatever the
        // operator sent while it ran, as user messages after that round's tool
        // results, and persist them right away. Never before the first round:
        // the model has not seen the request itself yet. The results of jobs that
        // ended meanwhile go before it, in the same way.
        if turn > 0 {
            if let Some(jobs) = &config.jobs {
                messages.extend(jobs.news().await);
            }
            if deliver_steering(config, &events, &sid, &mut messages) {
                round_message_end = messages.len();
            }
            emit_turn_checkpoint(&events, &sid, &messages, &mut checkpointed_messages, None);
        }

        turn += 1;
        approve_native_relaunch(config, turn).await?;
        let _outside_program = record_outside_program(config).await;
        // Per-round span (OCEAN-274): one `round` under the `agent_loop` span per
        // provider→tools iteration of the turn. The provider call and each tool
        // execution below are entered as children of this span, so the logs read
        // as turn → round → provider_stream / tool_exec. `round` is the loop's
        // 1-based iteration counter (renamed from `turn` to avoid colliding with
        // the agent_loop-level notion of a turn).
        let round_span = tracing::info_span!("round", round = turn);
        emit(
            &events,
            AgentEvent::TurnStart {
                session_id: sid.clone(),
            },
        );

        // Reserve the final provider round after a tool result for synthesis, not
        // another tool call. Without this, a model that keeps choosing tools can
        // consume `max_turns` with `assistant(tool_use) -> tool_result` loops and
        // return no user-visible reply. A note tells the model to answer from the
        // results it already has, and a call it makes anyway is refused below.
        let after_tools = matches!(
            messages[..round_message_end].last(),
            Some(Message::ToolResult(_))
        );
        let final_answer_round = after_tools && (turn >= config.max_turns || forced_synthesis);
        // Advice for the model goes after the tool results as a row of its own,
        // never into the system prompt or the tool list: those and every row
        // already sent stay the same, so the provider's cache holds.
        if after_tools {
            let note = if final_answer_round {
                wrap_up_note.take().unwrap_or_default().to_owned()
            } else {
                [
                    repeat_guard.take_note().map(str::to_owned),
                    step_warnings.take_note(config.max_turns - turn),
                ]
                .into_iter()
                .flatten()
                .chain(round_listener::notes(config, &context_history, &messages).await)
                .collect::<Vec<_>>()
                .join("\n")
            };
            if !note.is_empty() {
                messages.push(Message::runtime_note(&note));
                emit_turn_checkpoint(&events, &sid, &messages, &mut checkpointed_messages, None);
            }
        }
        // The synthesis round was reached by the repeat guard, not the step limit.
        let loop_synthesis = final_answer_round && forced_synthesis && turn < config.max_turns;
        let can_discover = turn < config.max_turns.saturating_sub(1);
        let essentials = tool_defs
            .iter()
            .filter(|tool| essential_tool(&tool.name))
            .cloned();
        let mut round_tools: Vec<ocean_protocol::Tool> = match discovery {
            Discovery::Off => tool_defs.clone(),
            Discovery::Declared => vec![search_tool_def()],
            Discovery::Listed => std::iter::once(search_tool_def())
                .chain(essentials)
                .chain(
                    loaded_state
                        .names
                        .iter()
                        .map(|name| tool_defs_by_name[name.as_str()].clone()),
                )
                .collect(),
            Discovery::Called => called_tools::listed(wire_api == "google-generative-ai")
                .into_iter()
                .chain(essentials)
                .collect(),
        };
        if checkpoint_tools {
            round_tools.extend(context_checkpoint::definitions());
        }
        let projected = context_history.has_projection().then(|| {
            context_history.project_with(&messages, |index| {
                provider_overrides.provider_message(&messages, index)
            })
        });
        let provider_history = projected
            .as_ref()
            .map_or(messages.as_slice(), |history| history.messages.as_slice());
        let tools_estimate = local_trim.tools_estimate(&round_tools);
        let (trim_window, trim_reply) = if config.model.api == "native-cli" {
            // Its limit is lower than any window, and whoever fits the text to that also
            // counts what is left out.
            (u32::MAX, 0)
        } else {
            local_trim.budget(&config.model, tools_estimate)
        };
        let mut kept = trim_indices_to_context_window(
            provider_history,
            &system_prompt,
            trim_window,
            trim_reply,
            |message| estimate_for(message, &config.model),
        );
        // Preserve the most recent real user instruction when a long tool
        // loop outlasts it, on every provider: the trim keeps the newest
        // messages, so in a tight window (a local model's, say) the turn's
        // own prompt is the first thing dropped and the model is left
        // reading tool output with no task. Only an instruction within the
        // trimming margin comes back, so a whole old prompt cannot expand
        // the trimmed suffix arbitrarily. Its room is reserved by trimming
        // again with it counted, so the restored request stays inside the same
        // budget: the margin it would otherwise eat also covers the tool
        // schemas the trim does not count, and a local server refuses a prompt
        // past its window.
        // The summary of a compacted session comes back the same way: it is all
        // the model has of the messages it stands for.
        let latest_operator_input = match &projected {
            Some(history) => history.latest_operator_input(),
            None => provider_history.iter().rposition(|message| {
                matches!(message, Message::User { .. }) && !message.is_runtime_note()
            }),
        };
        let summary = projected
            .as_ref()
            .and_then(|history| history.summarized.then_some(0));
        let protected = [summary, latest_operator_input];
        // The system prompt sends the model to the newest workspace line for the
        // folder it works in, so no request may go without it. The message that
        // holds it can be too long to come back, or older than a steered one.
        let workspace_line = provider_history
            .iter()
            .enumerate()
            .rev()
            .find_map(|(index, message)| Some((index, find_workspace_line(message)?)));
        if protected
            .into_iter()
            .chain([workspace_line.map(|(index, _)| index)])
            .flatten()
            .any(|index| !kept.contains(&index))
        {
            // A summary, and a session goal or looked-up code inside the instruction,
            // do not count toward the margin: they have size limits of their own, and
            // none of them must cost the model the task. The
            // quarter-window bound keeps the whole message from crowding out the
            // tool output.
            let window = trim_window as usize;
            let protected: Vec<_> = protected
                .into_iter()
                .flatten()
                .map(|index| (index, estimate_for(&provider_history[index], &config.model)))
                .filter(|&(index, cost)| {
                    let goal =
                        ocean_protocol::session_goal::newest(&provider_history[index..=index])
                            .map_or(0, |(_, block)| estimate_tokens_json(&block));
                    let notes = goal + looked_up_code_tokens(&provider_history[index]);
                    (Some(index) == summary || cost.saturating_sub(notes) <= window / 20)
                        && cost <= window / 4
                })
                .collect();
            let line_cost = workspace_line.map_or(0, |(_, line)| {
                estimate_tokens_json(&Message::user_text(line))
            });
            let reserve = line_cost + protected.iter().map(|(_, cost)| cost).sum::<usize>();
            if reserve > 0 {
                kept = trim_indices_to_context_window(
                    provider_history,
                    &system_prompt,
                    trim_window,
                    trim_reply.saturating_add(u32::try_from(reserve).unwrap_or(u32::MAX)),
                    |message| estimate_for(message, &config.model),
                );
                for (index, _) in protected.into_iter().rev() {
                    if !kept.contains(&index) {
                        kept.insert(0, index);
                    }
                }
            }
        }
        let mut trimmed_messages = match &projected {
            Some(_) => kept
                .iter()
                .map(|&index| provider_history[index].clone())
                .collect(),
            None => provider_overrides.provider_messages(&messages, &kept),
        };
        if let Some((_, line)) = workspace_line.filter(|(index, _)| !kept.contains(index)) {
            // After the summary, which can repeat a request with an older line.
            let first = usize::from(summary.is_some_and(|index| kept.first() == Some(&index)));
            match trimmed_messages.get_mut(first) {
                Some(Message::User { content, .. }) => content.insert(0, Content::text(line)),
                _ => trimmed_messages.insert(first, Message::user_text(line)),
            }
        }
        let dynamic_tool_declarations = if kimi_declarations {
            dynamic_declarations_for_messages(&trimmed_messages, &loaded_state, &tool_defs)
        } else {
            Vec::new()
        };
        local_trim.fit_tool_results(
            &mut trimmed_messages,
            &system_prompt,
            trim_window,
            trim_reply,
        );
        // Read from the request itself: an older search may have been trimmed away.
        let mut visible_definitions = if discovery == Discovery::Called {
            called_tools::visible(&trimmed_messages, &tool_defs_by_name)
        } else {
            HashSet::new()
        };
        // The last round sends the same tools and declarations as any other, but
        // none of them can run.
        let offered_this_round: HashSet<String> =
            if final_answer_round {
                HashSet::new()
            } else {
                round_tools
                    .iter()
                    .map(|tool| tool.name.clone())
                    .chain(dynamic_tool_declarations.iter().flat_map(|declaration| {
                        declaration.tools.iter().map(|tool| tool.name.clone())
                    }))
                    .chain(visible_definitions.iter().cloned())
                    .collect()
            };
        let request_estimate =
            local_trim.request_estimate(&system_prompt, tools_estimate, &trimmed_messages);
        let ctx = Context {
            system_prompt: Some(system_prompt.clone()),
            messages: trimmed_messages,
            tools: round_tools,
            dynamic_tool_declarations,
            tool_choice: if final_answer_round && can_forbid_calls {
                ocean_protocol::ToolChoice::None
            } else {
                ocean_protocol::ToolChoice::Auto
            },
        };

        let mut options = config.stream_options.clone();
        if config.session_id.is_some() {
            options.session_id.clone_from(&config.session_id);
        }
        if let Some(meter) = &mut options.meter {
            meter.asker.round = Some(turn);
        }
        if options.reasoning.is_none() {
            options.reasoning = config.thinking_level;
        }
        // A run counts its steps itself, so it gets what the turn has left for it.
        options.native_cli_steps = options
            .native_cli_steps
            .map(|_| config.max_turns.saturating_sub(turn - 1).max(1));
        if final_answer_round
            && wire_api == "openai-completions"
            && config.model.max_tokens > MAX_SUMMARY_TOKENS
        {
            let limit = options.max_tokens.unwrap_or(MAX_SUMMARY_TOKENS);
            options.max_tokens = Some(limit.min(MAX_SUMMARY_TOKENS));
        }
        // Let the provider layer's request retries reach this turn's event
        // stream. Without this the only trace of a reconnect is a daemon log
        // line, so a client on a bad link sees an unchanging "working" for the
        // entire retry budget and cannot tell a slow model from a dead network.
        // Only installed when the caller wired a sink, and never overrides an
        // observer a caller set deliberately.
        if options.retry_observer.is_none() {
            if let Some(sink) = events.clone() {
                let sid = sid.clone();
                options.retry_observer = Some(ocean_protocol::retry::RetryObserver::new(
                    move |notice: ocean_protocol::retry::RetryNotice| {
                        let _ = sink.send(AgentEvent::ProviderRetrying {
                            session_id: sid.clone(),
                            attempt: notice.attempt,
                            max_attempts: notice.max_attempts,
                            delay_ms: notice.delay_ms,
                            reason: notice.reason.as_str().to_string(),
                            scope: RetryScope::Request,
                        });
                    },
                ));
            }
        }

        let mut final_message: Option<ocean_protocol::AssistantMessage> = None;
        let mut stop = StopReason::Stop;
        let mut streamed_text = String::new();

        let timeout_secs = config.turn_timeout_secs();
        let stall = ocean_protocol::http::StreamingTimeouts::from_env().stall;
        let native = config.model.api == "native-cli";
        let idle = if native {
            stall.max(std::time::Duration::from_secs(NATIVE_QUIET_SECS))
        } else {
            stall
        };
        // HTTP uses the transport's byte-level read timeout, including SSE
        // keepalives and incomplete frames. Other providers expose only events.
        let event_idle = config
            .provider
            .as_ref()
            .is_some_and(|provider| !provider.uses_http_transport())
            || native;
        let local_base_url = options
            .base_url
            .clone()
            .unwrap_or_else(|| config.model.base_url.clone());
        let local_wait = ocean_protocol::providers::openai::is_local_route(
            &config.model.provider,
            &local_base_url,
        );
        let work_at_stake = (turn > 1 || config.goes_on) && !native;
        let mut retry = RoundRetry::new(work_at_stake, final_answer_round);
        loop {
            streamed_text.clear();
            let mut visible = false;
            // Native tools can have effects while the reply is streaming.
            let mut native_started = false;

            let mut native_activity = std::collections::BTreeMap::<String, String>::new();
            let stream_work = async {
                let wait_started = std::time::Instant::now();
                let mut first_event_seen = false;
                let open_stream = async {
                    match &config.provider {
                        Some(provider) => provider.stream(&config.model, &ctx, &options).await,
                        None => stream_simple(&config.model, &ctx, &options).await,
                    }
                };
                let mut stream = tokio::select! {
                    biased;
                    () = cancelled(config) => return Err(AgentError::Cancelled),
                    () = tokio::time::sleep(idle), if event_idle => {
                        return Err(AgentError::IdleTimeout { secs: idle.as_secs() });
                    }
                    never = announce_waiting(
                        &events,
                        &sid,
                        WaitPhase::Gate,
                        wait_started,
                        || ocean_protocol::providers::openai::gate_queue_ahead(
                            &config.model.provider,
                            &local_base_url,
                            &config.model.id,
                        ),
                    ), if local_wait => match never {},
                    stream = open_stream => stream?,
                };
                let first_token_started = std::time::Instant::now();
                loop {
                    let next = tokio::select! {
                        biased;
                        () = cancelled(config) => return Err(AgentError::Cancelled),
                        () = tokio::time::sleep(idle), if event_idle && native_activity.is_empty() => {
                            return Err(AgentError::IdleTimeout { secs: idle.as_secs() });
                        }
                        never = announce_waiting(
                            &events,
                            &sid,
                            WaitPhase::FirstToken,
                            first_token_started,
                            || None,
                        ), if local_wait && !first_event_seen => match never {},
                        ev = stream.next() => ev,
                    };
                    first_event_seen = true;
                    let Some(ev) = next else {
                        return Err(ocean_protocol::Error::StreamDropped(
                            "stream ended without a terminal event".into(),
                        )
                        .into());
                    };
                    let ev = match ev {
                        Ok(ev) => ev,
                        Err(ocean_protocol::Error::Http(ref e))
                            if e.is_timeout() && !e.is_connect() =>
                        {
                            return Err(AgentError::IdleTimeout {
                                secs: idle.as_secs(),
                            });
                        }
                        Err(e) => return Err(AgentError::from(e)),
                    };
                    match ev {
                        AssistantMessageEvent::NativeProgress { usage } => {
                            emit(
                                &events,
                                AgentEvent::NativeUsage {
                                    session_id: sid.clone(),
                                    usage,
                                },
                            );
                        }
                        AssistantMessageEvent::NativeRun => {
                            native_started = true;
                            let run = options.native_run.as_ref().and_then(NativeRunLog::read);
                            let left_out = run.and_then(|run| run.left_out(&config.model.provider));
                            if let Some(message) = left_out {
                                let session_id = sid.clone();
                                emit(
                                    &events,
                                    AgentEvent::Notice {
                                        session_id,
                                        message,
                                    },
                                );
                            }
                        }
                        AssistantMessageEvent::NativeToolStart {
                            id,
                            name,
                            arguments,
                        } => {
                            native_started = true;
                            if native_activity.contains_key(&id) {
                                continue;
                            }
                            native_activity.insert(id.clone(), name.clone());
                            emit(
                                &events,
                                AgentEvent::ToolExecutionStart {
                                    session_id: sid.clone(),
                                    tool_call_id: id,
                                    tool_name: format!("native_{}::{name}", config.model.provider),
                                    args: arguments,
                                },
                            );
                        }
                        AssistantMessageEvent::NativeToolEnd { id, name, is_error } => {
                            if native_activity.remove(&id).is_none() {
                                continue;
                            }
                            native_started = true;
                            emit(
                                &events,
                                AgentEvent::ToolExecutionEnd {
                                    session_id: sid.clone(),
                                    tool_call_id: id,
                                    tool_name: format!("native_{}::{name}", config.model.provider),
                                    is_error,
                                    content: vec![],
                                    details: serde_json::json!({"native": true}),
                                },
                            );
                        }
                        AssistantMessageEvent::Done { reason, message } => {
                            stop = reason;
                            // Accumulate this round's real provider usage.
                            total_usage.input += message.usage.input;
                            total_usage.output += message.usage.output;
                            total_usage.cache_read += message.usage.cache_read;
                            total_usage.cache_write += message.usage.cache_write;
                            if message.usage.total_tokens == 0 {
                                total_tokens_complete = false;
                            }
                            if total_tokens_complete {
                                total_usage.total_tokens += message.usage.total_tokens;
                            } else {
                                total_usage.total_tokens = 0;
                            }
                            latest_context_tokens = message.context_tokens();
                            local_trim.observe(request_estimate, &message.usage);
                            // A native CLI builds its own request around the
                            // one it is given, and its usage sums several.
                            if config.model.api != "native-cli" {
                                emit(
                                    &events,
                                    AgentEvent::RequestMeasured {
                                        session_id: sid.clone(),
                                        request: RequestMeasure::of(
                                            &ctx,
                                            &config.model,
                                            &tool_defs,
                                            provider_history.len(),
                                            message.usage.clone(),
                                        ),
                                    },
                                );
                            }
                            final_message = Some(message);
                            break;
                        }
                        AssistantMessageEvent::Error { reason, error } => {
                            if reason == StopReason::Aborted {
                                return Err(AgentError::Cancelled);
                            }
                            let detail = error
                                .error_message
                                .unwrap_or_else(|| "provider error".into());
                            return Err(ocean_protocol::Error::InvalidResponse(detail).into());
                        }
                        AssistantMessageEvent::TextDelta { delta, .. } => {
                            native_started |= native;
                            visible |= !delta.trim().is_empty();
                            streamed_text.push_str(&delta);
                            emit(
                                &events,
                                AgentEvent::TextDelta {
                                    session_id: sid.clone(),
                                    delta,
                                },
                            );
                        }
                        AssistantMessageEvent::ThinkingDelta { delta, .. } => {
                            native_started |= native;
                            visible |= !delta.trim().is_empty();
                            emit(
                                &events,
                                AgentEvent::ThinkingDelta {
                                    session_id: sid.clone(),
                                    delta,
                                },
                            );
                        }
                        _ => {}
                    }
                }
                Ok::<(), AgentError>(())
            };

            // Drive the provider stream inside the round span so `provider_stream`
            // (emitted by `stream_simple`) nests under `round` → `agent_loop`.
            let result = match tokio::time::timeout(
                std::time::Duration::from_secs(timeout_secs.into()),
                stream_work,
            )
            .instrument(round_span.clone())
            .await
            {
                Ok(result) => result,
                Err(_elapsed) if native => Err(AgentError::NativeTimeout { secs: timeout_secs }),
                Err(_elapsed) => Err(AgentError::Timeout { secs: timeout_secs }),
            };

            // Close native activity even on cancellation, parse failure or timeout.
            for (id, name) in native_activity {
                emit(
                    &events,
                    AgentEvent::ToolExecutionEnd {
                        session_id: sid.clone(),
                        tool_call_id: id,
                        tool_name: format!("native_{}::{name}", config.model.provider),
                        is_error: true,
                        content: vec![],
                        details: serde_json::json!({"native": true, "interrupted": true}),
                    },
                );
            }
            match result {
                Ok(()) => break,
                Err(e) => {
                    let next = retry.after(&e, visible, native_started);
                    let attempt = retry.attempt;
                    let Some(next) = next else {
                        tracing::error!(
                            error = %log_text(&e),
                            kind = failure_kind(&e),
                            status = e.http_status(),
                            attempt,
                            final_answer_round,
                            "provider round failed"
                        );
                        return Err(e);
                    };
                    let delay_ms = next.delay.as_millis() as u64;
                    tracing::warn!(
                        error = %log_text(&e),
                        kind = failure_kind(&e),
                        status = e.http_status(),
                        attempt,
                        final_answer_round,
                        delay_ms,
                        "provider round failed; retrying"
                    );
                    if next.single_request {
                        options.send_once();
                    }
                    // Announce the wait so the operator knows why the answer
                    // is delayed.
                    emit(
                        &events,
                        AgentEvent::ProviderRetrying {
                            session_id: sid.clone(),
                            attempt,
                            max_attempts: next.max_attempts,
                            delay_ms,
                            reason: next.reason.into(),
                            scope: RetryScope::Round,
                        },
                    );
                    // A user halt during the wait still lands promptly.
                    tokio::select! {
                        biased;
                        () = cancelled(config) => return Err(AgentError::Cancelled),
                        () = tokio::time::sleep(next.delay) => {}
                    }
                }
            }
        }

        let Some(mut msg) = final_message else {
            return Err(AgentError::Other(
                "provider stream produced no terminal event".into(),
            ));
        };
        let tool_calls: Vec<(String, String, Value)> = msg
            .content
            .iter()
            .filter_map(|c| match c {
                Content::ToolCall {
                    id,
                    name,
                    arguments,
                    ..
                } => Some((id.clone(), name.clone(), arguments.clone())),
                _ => None,
            })
            .collect();
        let ends_without_tools = tool_calls.is_empty() || stop != StopReason::ToolUse;
        turn = turn.saturating_add(config.rounds_of(&msg) - 1);
        let native_run = msg.native_run.as_deref();
        let out_of_steps = native_run.is_some_and(|run| run.end == NativeRunEnd::MaxTurns);
        let terminal_text = assistant_text(&msg);
        let has_text = !terminal_text.trim().is_empty() || !streamed_text.trim().is_empty();
        if streamed_text.is_empty() && !terminal_text.is_empty() {
            emit(
                &events,
                AgentEvent::TextDelta {
                    session_id: sid.clone(),
                    delta: terminal_text,
                },
            );
        }
        if (final_answer_round || out_of_steps) && ends_without_tools {
            let limit_note = if loop_synthesis {
                crate::repeat_guard::LOOP_STOP_NOTE
            } else {
                TURN_LIMIT_NOTE
            };
            let note = if has_text {
                format!("\n\n{limit_note}")
            } else {
                limit_note.to_string()
            };
            emit(
                &events,
                AgentEvent::TextDelta {
                    session_id: sid.clone(),
                    delta: note.clone(),
                },
            );
            msg.content.push(Content::text(note));
        }

        let assistant_message = Message::Assistant(msg);
        messages.push(assistant_message.clone());
        emit(
            &events,
            AgentEvent::AssistantMessage {
                session_id: sid.clone(),
                message: assistant_message,
            },
        );

        if ends_without_tools {
            // The turn is ending without executing tools. There is one hazard
            // here: the model may have *emitted* a complete tool_use block and
            // still stopped for a non-ToolUse reason — most commonly
            // `StopReason::Length`, where output was truncated at the token
            // limit after a tool_call was already assembled (the provider
            // reports `max_tokens`, not `tool_use`, as the stop reason). If we
            // simply break, that assistant tool_use is pushed (above) and
            // persisted with NO matching tool_result. On the *next* turn of the
            // session the transcript replays `Assistant(tool_use) … User(prompt)`
            // with an unanswered call — which Anthropic/OpenAI both 400 on
            // ("tool_use ids found without tool_result"), silently breaking the
            // whole session for every client. The trim path only drops orphan
            // tool_*results*, never an orphan tool_*call*, so nothing downstream
            // rescues this. We do NOT execute the call (its args may be truncated
            // and the model did not intend ToolUse); instead we pair each orphan
            // tool_use with a synthetic error tool_result so the transcript stays
            // provider-valid and the truncation is surfaced honestly to the model
            // on resume. See OCEAN-103.
            for (id, name, _args) in &tool_calls {
                messages.push(truncated_tool_use_result(id, name));
            }
            round_message_end = messages.len();
            emit(
                &events,
                AgentEvent::TurnEnd {
                    session_id: sid.clone(),
                },
            );
            emit_turn_checkpoint(&events, &sid, &messages, &mut checkpointed_messages, None);
            // The model is done, unless the operator steered while this round
            // ran: then run one more round so the message is answered rather
            // than dropped (delivered at the top of the loop).
            if steering_waiting(config) && !final_answer_round && !out_of_steps {
                continue 'outer;
            }
            stop_reason = Some(if loop_synthesis {
                STOP_REASON_REPEAT
            } else if final_answer_round || out_of_steps {
                "max_turns"
            } else {
                match stop {
                    StopReason::Stop => "completed",
                    StopReason::Length => "provider_length",
                    StopReason::Error => "provider_error",
                    StopReason::Aborted => "cancelled",
                    StopReason::ToolUse => "provider_tool_use_without_calls",
                }
            });
            break 'outer;
        }

        // Execute this batch of tool calls. Two phases (OCEAN — parallel tools):
        //
        // 1. Permission (SEQUENTIAL): a permission check may prompt the user, so
        //    the batch is gated one call at a time, in order — two concurrent
        //    interactive prompts would race the user. Each call resolves to
        //    either "run" or "denied" (with a ready synthetic error result).
        //
        // 2. Execution (SCHEDULED): the gated batch is walked in order and split
        //    into segments — a maximal run of consecutive `Shared` (read-only)
        //    calls forms ONE segment executed concurrently; every `Exclusive`
        //    call, unknown tool, or denied slot is its own singleton. Segments
        //    run sequentially, so an `Exclusive` tool is a full barrier:
        //    everything before it finishes, it runs alone, everything after
        //    waits. This fans out the read-heavy common case (several
        //    read/grep/glob in one batch) while never racing a mutating tool
        //    against a neighbour. Mirrors oh-my-pi's `executeToolCalls`.
        //
        // Transcript order is ALWAYS the original batch order: results are
        // emitted and pushed in index order regardless of which finished first,
        // so the persisted tool_use/tool_result pairing stays deterministic and
        // provider-valid. `ToolExecutionStart` is still emitted only for calls
        // that actually run (never a denied one — OCEAN-60), and every Start is
        // paired with a `ToolExecutionEnd`.

        // Phase 1 — permission gate, in order.
        let singleton = tool_calls.len() == 1;
        let mut gated: Vec<Gated> = Vec::with_capacity(tool_calls.len());
        // Before any search in this batch, so it does not drop a tool called
        // beside it.
        for (_, name, _) in &tool_calls {
            loaded_state.touch(name);
        }
        for (id, wire_name, args) in tool_calls {
            if final_answer_round {
                // Never run a tool on the synthesis round, whatever the model
                // asked for: answer the call so the transcript stays valid and
                // grant one more round for the summary.
                extra_synthesis_rounds = MAX_EXTRA_SYNTHESIS_ROUNDS;
                gated.push(Gated::ReadyResult {
                    id,
                    wire_name,
                    content: BUDGET_EXHAUSTED_TOOL_RESULT.to_string(),
                    is_error: true,
                });
                continue;
            }
            // Fail closed on argument text the provider could not parse into a
            // JSON object: answer with a bounded, content-free error and never
            // reach the permission gate or the tool. Valid and repaired calls
            // fall through to the checks below unchanged.
            if let Some(content) = ocean_protocol::tool_args::invalid_tool_arguments_message(&args)
            {
                tracing::warn!(tool_name = %wire_name, tool_call_id = %id, "tool call refused: invalid arguments");
                gated.push(Gated::ReadyResult {
                    id,
                    wire_name,
                    content,
                    is_error: true,
                });
                continue;
            }
            // From here on everything sees the tool that runs: checks, approval,
            // events, hooks and the undo record. Only the saved row keeps the name
            // that the model called, which providers pair results by.
            let through_call_tool = discovery == Discovery::Called && wire_name == CALL_TOOL;
            let target = if through_call_tool {
                call_tool::target(&args).and_then(|(name, args)| {
                    if tool_index.contains_key(&name) || !offered_this_round.contains(&name) {
                        Ok((name, args))
                    } else {
                        Err(format!(
                            "tool `{name}` not run: call it directly, not through {CALL_TOOL}"
                        ))
                    }
                })
            } else if wire_name == CALL_TOOL && !tool_index.contains_key(CALL_TOOL) {
                Err(called_tools::NO_CALL_TOOL.into())
            } else {
                Ok((wire_name.clone(), args))
            };
            let (name, args) = match target {
                Ok(target) => target,
                Err(content) => {
                    gated.push(Gated::ReadyResult {
                        id,
                        wire_name,
                        content,
                        is_error: true,
                    });
                    continue;
                }
            };
            if discovery != Discovery::Off && !offered_this_round.contains(&name) {
                let content = if discovery == Discovery::Called {
                    called_tools::not_visible(&name)
                } else {
                    format!(
                        "tool `{name}` was not offered in this provider round; call search_tools first and wait for the next round"
                    )
                };
                gated.push(Gated::ReadyResult {
                    id,
                    wire_name,
                    content,
                    is_error: true,
                });
                continue;
            }
            if discovery != Discovery::Off && name == DYNAMIC_SEARCH_TOOL {
                let result = if can_discover {
                    let catalog = search_catalog.get_or_insert_with(|| {
                        SearchableTool::catalog(&tool_defs, !kimi_declarations)
                    });
                    let request = latest_user_text(&messages);
                    if discovery == Discovery::Called {
                        find_tools(catalog, &args, &request).map(|found| {
                            called_tools::search_result(&found, &mut visible_definitions)
                        })
                    } else {
                        search_dynamic_tools(catalog, &mut loaded_state, &args, &request)
                    }
                } else {
                    Err("search_tools needs another tool-use round to activate matches".into())
                };
                let (content, is_error) = match result {
                    Ok(content) => (content, false),
                    Err(error) => (error, true),
                };
                gated.push(Gated::ReadyResult {
                    id,
                    wire_name,
                    content,
                    is_error,
                });
                continue;
            }
            let context_tool = checkpoint_tools && matches!(name.as_str(), CHECKPOINT | REWIND);
            if context_tool && !singleton {
                gated.push(Gated::ReadyResult {
                    id,
                    wire_name,
                    content: "checkpoint and rewind must each be the only tool call in their batch"
                        .into(),
                    is_error: true,
                });
                continue;
            }
            let tool_obj = tool_index.get(&name).cloned();
            // Fail closed on a call missing a required argument named by the
            // tool's own schema: refuse before any permission check or preview,
            // and never fill anything in. Complete calls continue unchanged.
            if let Some(missing) = tool_obj.as_ref().and_then(|tool| {
                crate::tool_hints::missing_required_arguments(&tool.parameters(), &args)
            }) {
                gated.push(Gated::ReadyResult {
                    content: crate::tool_hints::missing_required_message(&name, &missing),
                    id,
                    wire_name,
                    is_error: true,
                });
                continue;
            }
            let explicit_preview = match tool_obj.as_ref() {
                Some(tool) => tool.explicit_permission_preview(&args),
                None => Ok(None),
            };
            let explicit_preview = match explicit_preview {
                Ok(preview) => preview,
                Err(content) => {
                    gated.push(Gated::ReadyResult {
                        id,
                        wire_name,
                        content,
                        is_error: true,
                    });
                    continue;
                }
            };
            let exists = context_tool || tool_obj.is_some();
            // A hook reads what a person would be shown, if the tool shows that.
            let mut shown = explicit_preview
                .as_ref()
                .and_then(|preview| Some(over(&args, preview.as_object()?)));
            let mut said = BeforeTool::default();
            if let Some(hooks) = config.tool_hooks.as_ref().filter(|_| exists) {
                let call = HookedCall {
                    id: &id,
                    name: &name,
                    args: shown.as_ref().unwrap_or(&args),
                };
                said = hooks.before(call).await;
            }
            let needs_perm = exists
                && config.permission.should_check(
                    &name,
                    &args,
                    context_tool
                        || tool_obj
                            .as_ref()
                            .is_some_and(|tool| tool.requires_permission()),
                )
                && !session_allowed.contains(&name);
            let for_person = match said.ask.take() {
                Some(why) => {
                    let mut action = explicit_preview.unwrap_or_else(|| args.clone());
                    say_who_asks(&mut action, why);
                    Some(action)
                }
                None => explicit_preview,
            };
            let refusal = if said.refusal.is_some() {
                said.refusal
            } else if for_person.is_some() || needs_perm {
                let decision = match &for_person {
                    Some(action) => config.permission.check_explicit(&name, action).await,
                    None => config.permission.check(&name, &args).await,
                };
                match decision {
                    PermissionDecision::Allow => None,
                    PermissionDecision::AllowSession => {
                        if for_person.is_none() {
                            session_allowed.insert(name.clone());
                        }
                        None
                    }
                    PermissionDecision::Deny { reason } => Some(reason),
                }
            } else {
                None
            };
            if let Some(reason) = refusal {
                emit(
                    &events,
                    AgentEvent::PermissionDenied {
                        session_id: sid.clone(),
                        tool_name: name.clone(),
                        reason: reason.clone(),
                    },
                );
                gated.push(Gated::Denied {
                    id,
                    wire_name,
                    reason,
                });
                continue;
            }
            let shared = tool_obj
                .as_ref()
                .map(|t| t.concurrency_for(&args) == crate::types::Concurrency::Shared)
                .unwrap_or(false);
            gated.push(Gated::Run {
                id,
                wire_name,
                name,
                args,
                tool: tool_obj,
                shared,
                hooked: (exists && config.tool_hooks.is_some()).then(|| Hooked {
                    shown: shown.take(),
                    context: said.context,
                }),
            });
        }

        // Phase 2 — execute in original order, fanning out consecutive Shared
        // runs into one concurrent segment each.
        // Time spent running tools; a slow round is waiting, not looping. A slow hook
        // says nothing about that.
        let tools_started = tokio::time::Instant::now();
        let mut hooks_took = Duration::ZERO;
        let mut any_terminate = false;
        let mut context_change = None;
        // Set when a command goes on without having been asked to.
        let mut cut_off = false;
        let mut i = 0usize;
        while i < gated.len() {
            // Ready slots never execute. Permission denials and synthetic
            // dynamic-search results still land in place so the transcript
            // remains call/result-paired.
            match &gated[i] {
                Gated::Denied {
                    id,
                    wire_name,
                    reason,
                } => {
                    messages.push(Message::ToolResult(ToolResultMessage {
                        tool_call_id: id.clone(),
                        tool_name: wire_name.clone(),
                        content: vec![Content::text(format!("permission denied: {reason}"))],
                        is_error: true,
                        timestamp: ocean_protocol::now_ms(),
                    }));
                    i += 1;
                    continue;
                }
                Gated::ReadyResult {
                    id,
                    wire_name,
                    content,
                    is_error,
                } => {
                    messages.push(Message::ToolResult(ToolResultMessage {
                        tool_call_id: id.clone(),
                        tool_name: wire_name.clone(),
                        content: vec![Content::text(content.clone())],
                        is_error: *is_error,
                        timestamp: ocean_protocol::now_ms(),
                    }));
                    i += 1;
                    continue;
                }
                Gated::Run { id, wire_name, .. } if cut_off => {
                    messages.push(Message::ToolResult(ToolResultMessage {
                        tool_call_id: id.clone(),
                        tool_name: wire_name.clone(),
                        content: vec![Content::text(NOT_STARTED)],
                        is_error: true,
                        timestamp: ocean_protocol::now_ms(),
                    }));
                    i += 1;
                    continue;
                }
                Gated::Run {
                    id,
                    wire_name,
                    name,
                    args,
                    hooked,
                    ..
                } if checkpoint_tools
                    && matches!(name.as_str(), CHECKPOINT | REWIND)
                    && !is_cancelled(config) =>
                {
                    emit(
                        &events,
                        AgentEvent::ToolExecutionStart {
                            session_id: sid.clone(),
                            tool_call_id: id.clone(),
                            tool_name: name.clone(),
                            args: args.clone(),
                        },
                    );
                    let (text, is_error) = match open_checkpoint.execute(name, args, &messages) {
                        Ok((text, change)) => {
                            context_change = Some(change);
                            (text, false)
                        }
                        Err(error) => (error.into(), true),
                    };
                    let mut outcome = Outcome {
                        content: vec![Content::text(text)],
                        is_error,
                        terminate: false,
                        side_effects: Vec::new(),
                        details: Value::Null,
                        output_meta: None,
                        goes_on: None,
                        projection: None,
                        hooks_say: Vec::new(),
                    };
                    emit_outcome_events(&events, &sid, id, name, &outcome);
                    record_mutations(config, &outcome);
                    let call = HookedCall { id, name, args };
                    let hooks_started = tokio::time::Instant::now();
                    hear_hooks(config, call, hooked, &mut outcome, Duration::ZERO).await;
                    hooks_took += hooks_started.elapsed();
                    finalize_outcome(
                        &mut messages,
                        &mut provider_overrides,
                        config.artifacts.as_ref(),
                        id,
                        wire_name,
                        name,
                        outcome,
                    );
                    i += 1;
                    continue;
                }
                Gated::Run { .. } => {}
            }

            // A shared run: gather the maximal run of consecutive Shared calls.
            // An exclusive/unknown call yields a segment of exactly one.
            let start = i;
            let is_shared = matches!(gated[i], Gated::Run { shared: true, .. });
            if is_shared {
                while i < gated.len() && matches!(gated[i], Gated::Run { shared: true, .. }) {
                    i += 1;
                }
            } else {
                i += 1;
            }
            let segment = &gated[start..i];

            // Emit Start for every member (in order), then run the whole segment
            // concurrently, racing it against cancellation (OCEAN-116). If cancel
            // wins we drop the in-flight futures, synthesize error results for
            // every unfinished/not-yet-started call in this assistant batch, and
            // checkpoint the full provider-valid batch before unwinding. A tool
            // may have crossed its side-effect boundary just before cancellation;
            // discarding its call/result row would make a later replay unsafe.
            let mut futs = Vec::with_capacity(segment.len());
            for g in segment {
                let Gated::Run {
                    id,
                    name,
                    args,
                    tool,
                    ..
                } = g
                else {
                    unreachable!("segment holds only Run entries");
                };
                emit(
                    &events,
                    AgentEvent::ToolExecutionStart {
                        session_id: sid.clone(),
                        tool_call_id: id.clone(),
                        tool_name: name.clone(),
                        args: args.clone(),
                    },
                );
                // Unknown name: still the plain unknown-tool error (nothing runs,
                // the name is never rewritten); add an advisory line naming close
                // offered tools when there are any.
                let hint = if tool.is_none() {
                    if discovery != Discovery::Off {
                        crate::tool_hints::unknown_tool_hint(
                            name,
                            offered_this_round.iter().map(String::as_str),
                        )
                    } else {
                        crate::tool_hints::unknown_tool_hint(
                            name,
                            tool_index.keys().map(String::as_str),
                        )
                    }
                } else {
                    None
                };
                let (events, sid) = (&events, &sid);
                let run = run_one(
                    tool.clone(),
                    config.artifacts.as_ref(),
                    id.clone(),
                    name.clone(),
                    args.clone(),
                    &round_span,
                    move |offset, chunk| {
                        emit(
                            events,
                            AgentEvent::ToolOutput {
                                session_id: sid.clone(),
                                tool_call_id: id.clone(),
                                offset,
                                chunk,
                            },
                        );
                    },
                );
                // The record is about one call at a time, and those that run side by
                // side only read.
                let may_write = !is_shared && tool.as_ref().is_some_and(|tool| tool.writes_files());
                let undo = config.undo.clone().filter(|_| may_write);
                let (id, name) = (id.clone(), name.clone());
                futs.push(async move {
                    // Dropped after the tool, however the tool ends.
                    let recorded = match undo {
                        Some(undo) => undo.before(&name, &id).await,
                        None => None,
                    };
                    let started = tokio::time::Instant::now();
                    let mut outcome = run.await;
                    if let Some(hint) = hint {
                        outcome.content.push(Content::text(hint));
                    }
                    (outcome, recorded, started.elapsed())
                });
            }
            // Run the segment with LIVE completion events: each member's End
            // (and its side-effect events) is emitted the moment that member
            // finishes, so a batch's drawers update one by one instead of all
            // flipping when the slowest tool completes. Outcomes are buffered
            // by index and the transcript below is assembled in ORIGINAL call
            // order (provider-valid), independent of finish order. Cancellation
            // races every completion (biased) and drops in-flight futures,
            // exactly like the old join_all path.
            let mut in_flight = futures::stream::FuturesUnordered::new();
            for (k, fut) in futs.into_iter().enumerate() {
                in_flight.push(async move { (k, fut.await) });
            }
            let mut outcomes: Vec<Option<Outcome>> = Vec::new();
            outcomes.resize_with(segment.len(), || None);
            // Open until the hooks have run, so that an undo also takes back what a
            // formatter did to a file.
            let mut finished = Vec::new();
            let mut segment_cancelled = false;
            loop {
                let next = tokio::select! {
                    biased;
                    () = cancelled(config) => {
                        segment_cancelled = true;
                        break;
                    },
                    next = futures::StreamExt::next(&mut in_flight) => next,
                };
                let Some((k, (outcome, recorded, took))) = next else {
                    break;
                };
                let Gated::Run { id, name, .. } = &segment[k] else {
                    unreachable!("segment holds only Run entries");
                };
                emit_outcome_events(&events, &sid, id, name, &outcome);
                // IDE01: a committed write is reported to the turn's mutation
                // sink the moment its tool finishes (completion order), before
                // its transcript row exists.
                record_mutations(config, &outcome);
                if let Some(goes_on) = &outcome.goes_on {
                    cut_off |= goes_on.cut_off;
                    // The record of the call ends after its hooks, and the command does not.
                    let running = config.undo.as_ref().and_then(|undo| undo.still_running());
                    let ended = goes_on.ended.clone();
                    tokio::spawn(async move {
                        ended.cancelled().await;
                        drop(running);
                    });
                }
                finished.push((k, took, recorded));
                outcomes[k] = Some(outcome);
            }
            drop(in_flight);
            let ran = segment.iter().zip(&mut outcomes);
            let hooks = ran.enumerate().filter_map(|(k, (call, outcome))| {
                let (_, took, _) = finished.iter().find(|(ran, ..)| *ran == k)?;
                let Gated::Run {
                    id,
                    name,
                    args,
                    hooked,
                    ..
                } = call
                else {
                    unreachable!("segment holds only Run entries");
                };
                let call = HookedCall { id, name, args };
                Some(hear_hooks(config, call, hooked, outcome.as_mut()?, *took))
            });
            let hooks_started = tokio::time::Instant::now();
            futures::future::join_all(hooks).await;
            hooks_took += hooks_started.elapsed();
            drop(finished);

            if segment_cancelled {
                // Close every emitted Start and make the current segment
                // transcript-complete. Some futures may have crossed an external
                // side-effect boundary before being dropped, so conservatively
                // record them as consumed rather than permitting replay.
                for (k, outcome) in outcomes.iter_mut().enumerate() {
                    if outcome.is_none() {
                        let Gated::Run { id, name, .. } = &segment[k] else {
                            unreachable!("segment holds only Run entries");
                        };
                        let cancelled = cancelled_tool_outcome("cancelled before completion");
                        emit_outcome_events(&events, &sid, id, name, &cancelled);
                        *outcome = Some(cancelled);
                    }
                }
            }

            // Assemble the transcript in index order, deterministically.
            for (g, outcome) in segment.iter().zip(outcomes) {
                let Gated::Run {
                    id,
                    wire_name,
                    name,
                    ..
                } = g
                else {
                    unreachable!("segment holds only Run entries");
                };
                let outcome = outcome.expect("every segment member completed");
                if finalize_outcome(
                    &mut messages,
                    &mut provider_overrides,
                    config.artifacts.as_ref(),
                    id,
                    wire_name,
                    name,
                    outcome,
                ) {
                    any_terminate = true;
                }
            }

            if segment_cancelled {
                // Complete calls in later barrier segments that never started.
                // The assistant message already contains those tool calls, so
                // omitting their results would persist an invalid orphan batch.
                for pending in &gated[i..] {
                    match pending {
                        Gated::Denied {
                            id,
                            wire_name,
                            reason,
                        } => {
                            messages.push(Message::ToolResult(ToolResultMessage {
                                tool_call_id: id.clone(),
                                tool_name: wire_name.clone(),
                                content: vec![Content::text(format!(
                                    "permission denied: {reason}"
                                ))],
                                is_error: true,
                                timestamp: ocean_protocol::now_ms(),
                            }));
                        }
                        Gated::ReadyResult {
                            id,
                            wire_name,
                            content,
                            is_error,
                        } => {
                            messages.push(Message::ToolResult(ToolResultMessage {
                                tool_call_id: id.clone(),
                                tool_name: wire_name.clone(),
                                content: vec![Content::text(content.clone())],
                                is_error: *is_error,
                                timestamp: ocean_protocol::now_ms(),
                            }));
                        }
                        Gated::Run {
                            id,
                            wire_name,
                            name,
                            ..
                        } => {
                            let cancelled =
                                cancelled_tool_outcome("cancelled before tool execution started");
                            let _ = finalize_outcome(
                                &mut messages,
                                &mut provider_overrides,
                                config.artifacts.as_ref(),
                                id,
                                wire_name,
                                name,
                                cancelled,
                            );
                        }
                    }
                }
                emit(
                    &events,
                    AgentEvent::TurnEnd {
                        session_id: sid.clone(),
                    },
                );
                emit_turn_checkpoint(&events, &sid, &messages, &mut checkpointed_messages, None);
                return Err(AgentError::Cancelled);
            }
        }
        // IDE01: the batch's ordered results are all in the transcript — the
        // "next yield" point. Let the mutation sink settle its deferred work
        // and append any note for the model, before this round is checkpointed.
        // The batch itself is already persisted; cancellation during the drain
        // unwinds here rather than waiting on the sink. A completed rewind is
        // part of this batch, so it rides the pre-drain checkpoint: its result
        // row is in that delta, and a drain note appended afterwards must not
        // be the only row a consumer sees for the round.
        if let Some(ContextChange::Rewound(rewind)) = &context_change {
            context_history.record_rewind(rewind.clone());
        }
        round_message_end = messages.len();
        let tools_took = tools_started.elapsed().saturating_sub(hooks_took);
        let waited = tools_took >= crate::repeat_guard::WAITING_ROUND;
        if !forced_synthesis
            && repeat_guard.observe(&messages[..round_message_end], waited)
                >= crate::repeat_guard::SYNTHESIZE_AFTER
        {
            forced_synthesis = true;
            forced_round_limit = forced_limit(turn);
        }
        if drain_mutations(
            config,
            &events,
            &sid,
            &mut messages,
            &mut checkpointed_messages,
            context_change.clone(),
        )
        .await
        {
            emit(
                &events,
                AgentEvent::TurnEnd {
                    session_id: sid.clone(),
                },
            );
            return Err(AgentError::Cancelled);
        }
        emit(
            &events,
            AgentEvent::TurnEnd {
                session_id: sid.clone(),
            },
        );
        // Without a bound sink the pre-drain checkpoint never ran, so this call
        // is the one that publishes the batch (with its context change). With a
        // sink it finds no new rows unless the drain appended a note, which the
        // drain already checkpointed on its own.
        emit_turn_checkpoint(
            &events,
            &sid,
            &messages,
            &mut checkpointed_messages,
            context_change,
        );
        // A terminating tool ends the turn, unless the operator steered while
        // it ran: their message supersedes the stop.
        if any_terminate && !steering_waiting(config) {
            stop_reason = Some("tool_terminated");
            break;
        }
    }

    // The loop is over (the model finished or the turn limit was hit). Close
    // the inbox so the steer route refuses further messages; anything still
    // waiting here missed the turn limit, and its sender re-sends it as a new
    // turn when it sees the turn finish without delivering it.
    if let Some(inbox) = config.steering.as_ref() {
        let undelivered = inbox.close();
        if !undelivered.is_empty() {
            tracing::warn!(
                count = undelivered.len(),
                "turn ended at its round limit with steering messages undelivered"
            );
        }
    }

    let last_round_message = messages[..round_message_end].last();
    let stopped_at_turn_limit =
        stop_reason.is_none() && matches!(last_round_message, Some(Message::ToolResult(_)));
    let repeat_stop = forced_synthesis && turn < config.max_turns;
    if stop_reason.is_none() {
        let reply = if repeat_stop {
            format!(
                "{} {}",
                crate::repeat_guard::LOOP_STOP_NOTE,
                TURN_SAVED_NOTE
            )
        } else {
            tool_limit_fallback_reply()
        };
        emit(
            &events,
            AgentEvent::TextDelta {
                session_id: sid.clone(),
                delta: reply.clone(),
            },
        );
        messages.push(Message::Assistant(AssistantMessage {
            content: vec![Content::text(reply)],
            api: config.model.api.clone(),
            provider: config.model.provider.clone(),
            model: config.model.id.clone(),
            usage: Usage::default(),
            stop_reason: StopReason::Stop,
            error_message: None,
            native_run: None,
            timestamp: ocean_protocol::now_ms(),
        }));
        emit_turn_checkpoint(&events, &sid, &messages, &mut checkpointed_messages, None);
    }

    emit(
        &events,
        AgentEvent::AgentEnd {
            session_id: sid.clone(),
            messages: messages.clone(),
        },
    );
    Ok(AgentRun {
        messages,
        stopped_at_turn_limit,
        stop_reason: stop_reason.unwrap_or(if repeat_stop {
            STOP_REASON_REPEAT
        } else {
            "max_turns"
        }),
        model_rounds: turn,
        usage: total_usage,
        context_tokens: latest_context_tokens,
    })
}

/// Each round of a native CLI turn launches a fresh CLI process. The first
/// launch is approved before dispatch (ocean-agent); every later one (a
/// steering continuation) takes its own `native_cli` decision here, so one
/// approval never covers a launch with new instructions. A skip-all policy
/// allows it unasked.
async fn approve_native_relaunch(config: &AgentConfig, turn: u32) -> Result<()> {
    if turn <= 1 || config.model.api != "native-cli" {
        return Ok(());
    }
    let cwd = config
        .stream_options
        .native_cli_cwd
        .as_deref()
        .and_then(|path| path.to_str())
        .unwrap_or_default();
    let args = ocean_protocol::providers::native_cli::native_cli_permission_args(
        &config.model.provider,
        cwd,
    );
    let mut args = args;
    args["launch_id"] = serde_json::Value::String(uuid::Uuid::new_v4().to_string());
    if !config.permission.should_check("native_cli", &args, true) {
        return Ok(());
    }
    match config.permission.check("native_cli", &args).await {
        PermissionDecision::Allow | PermissionDecision::AllowSession => Ok(()),
        // A cancel answers the open question with a refusal.
        PermissionDecision::Deny { .. } if is_cancelled(config) => Err(AgentError::Cancelled),
        PermissionDecision::Deny { reason } => Err(AgentError::Other(format!(
            "native_cli_permission_denied: {reason}"
        ))),
    }
}

/// An outside program changes files with tools of its own, so everything that
/// one launch does is recorded as one call. The call ends with the round.
async fn record_outside_program(config: &AgentConfig) -> Option<crate::undo::OpenCall> {
    let undo = config.undo.as_ref()?;
    if config.model.api != "native-cli" {
        return None;
    }
    tokio::select! {
        biased;
        () = cancelled(config) => None,
        call = undo.before(&config.model.provider, "native-cli") => call,
    }
}

/// A tool call after the permission gate: either cleared to run or denied.
///
/// Denied calls carry a ready reason and never execute (no Start/End emitted —
/// OCEAN-60); run calls carry the resolved tool handle (`None` for an unknown
/// tool name — it still runs the error path and emits Start/End) and whether the
/// tool opted into [`Concurrency::Shared`](crate::types::Concurrency::Shared).
///
/// `wire_name` is the name the model called, for the saved row. `name` is the tool
/// that runs, which differs for a call through `call_tool`.
enum Gated {
    Denied {
        id: String,
        wire_name: String,
        reason: String,
    },
    ReadyResult {
        id: String,
        wire_name: String,
        content: String,
        is_error: bool,
    },
    Run {
        id: String,
        wire_name: String,
        name: String,
        args: Value,
        tool: Option<Arc<dyn AgentTool>>,
        shared: bool,
        hooked: Option<Hooked>,
    },
}

/// What a run with hooks remembers of a call until it has run.
struct Hooked {
    /// The arguments that the hooks read, if they are not those of the call.
    shown: Option<Value>,
    /// What a hook said before the call, for the model.
    context: Option<String>,
}

/// The result of executing one tool call, assembled back into the transcript in
/// batch order after a (possibly concurrent) segment completes.
struct Outcome {
    content: Vec<Content>,
    is_error: bool,
    terminate: bool,
    side_effects: Vec<ToolSideEffect>,
    details: Value,
    /// Runtime-owned bounded-output metadata (TH02). Folded into the live
    /// `ToolExecutionEnd.details` under `meta`; its footer is appended to the
    /// transcript copy only, so the model keeps a continuation or recovery
    /// handle that the transcript cap cannot eat.
    output_meta: Option<OutputMeta>,
    /// See [`AgentToolResult::goes_on`].
    goes_on: Option<GoesOn>,
    /// Sealed minimizer M2 provider-only projection, never emitted.
    projection: Option<ProviderProjection>,
    /// What the hooks add for the model. The tool did not say it.
    hooks_say: Vec<String>,
}

fn cancelled_tool_outcome(message: &str) -> Outcome {
    Outcome {
        content: vec![Content::text(message)],
        is_error: true,
        terminate: false,
        side_effects: Vec::new(),
        details: serde_json::json!({ "cancelled": true }),
        output_meta: None,
        goes_on: None,
        projection: None,
        hooks_say: Vec::new(),
    }
}

/// Execute a single tool call, producing its [`Outcome`]. Owns everything it
/// touches (cloned id/name/args/tool and a child span) so a batch of these can
/// be polled concurrently by `join_all` with no borrow of the loop's state.
///
/// The per-tool `tool_exec` span (OCEAN-274) is parented to the round span so a
/// tool hop is followable as turn → round → tool_exec. Only the name and id are
/// recorded — `args` are deliberately NOT a span field (they can carry file
/// contents, prompts, or secrets).
async fn run_one(
    tool: Option<Arc<dyn AgentTool>>,
    artifacts: Option<&SharedArtifacts>,
    id: String,
    name: String,
    args: Value,
    round_span: &tracing::Span,
    send: impl FnMut(u64, String),
) -> Outcome {
    let tool_span = tracing::info_span!(
        parent: round_span,
        "tool_exec",
        tool_name = %name,
        tool_call_id = %id
    );
    match tool {
        Some(tool) => {
            let deadline = tool.execute_timeout(&args);
            let (progress, reporter) = ToolProgress::new();
            let call = tool
                .execute_reporting(&id, args, progress)
                .instrument(tool_span);
            let result = tokio::time::timeout(deadline, async {
                tokio::select! {
                    // Once there is a result, no piece may follow it.
                    biased;
                    result = call => result,
                    // Otherwise Tokio holds back its timer while the tool is busy.
                    never = unconstrained(reporter.run(send)) => match never {},
                }
            })
            .await
            .unwrap_or_else(|_| {
                tracing::warn!(tool_name = %name, tool_call_id = %id, ?deadline, "tool execution timed out");
                Err(format!("execution exceeded its {deadline:?} deadline"))
            });
            match result {
                Ok(execution) => {
                    let (
                        AgentToolResult {
                            mut content,
                            details,
                            terminate,
                            side_effects,
                            files,
                            output,
                            goes_on,
                            ..
                        },
                        projection,
                    ) = execution.into_parts();
                    // `SpillingTool` has stored the files of the tools it wraps.
                    content.extend(StoredFiles::put(files, &name, artifacts).notice());
                    Outcome {
                        content,
                        is_error: false,
                        terminate,
                        side_effects,
                        details,
                        output_meta: output,
                        goes_on,
                        projection,
                        hooks_say: Vec::new(),
                    }
                }
                Err(e) => Outcome {
                    content: vec![Content::text(format!("tool error: {e}"))],
                    is_error: true,
                    terminate: false,
                    side_effects: Vec::new(),
                    details: Value::Null,
                    output_meta: None,
                    goes_on: None,
                    projection: None,
                    hooks_say: Vec::new(),
                },
            }
        }
        None => Outcome {
            content: vec![Content::text(format!("unknown tool: {name}"))],
            is_error: true,
            terminate: false,
            side_effects: Vec::new(),
            details: Value::Null,
            output_meta: None,
            goes_on: None,
            projection: None,
            hooks_say: Vec::new(),
        },
    }
}

/// `args` with the `fields` of what its tool will do.
fn over(args: &Value, fields: &serde_json::Map<String, Value>) -> Value {
    let mut all = args.as_object().cloned().unwrap_or_default();
    all.extend(fields.clone());
    Value::Object(all)
}

/// Add who wants the person to decide, and why, to what the person reads. It hides
/// no field of the action.
fn say_who_asks(action: &mut Value, why: String) {
    if let Some(fields) = action.as_object_mut() {
        let mut name = "hook".to_owned();
        while fields.contains_key(&name) {
            name.push('_');
        }
        fields.insert(name, why.into());
    }
}

/// Tell the hooks what came out of a call, and put what they say beside it.
async fn hear_hooks(
    config: &AgentConfig,
    call: HookedCall<'_>,
    hooked: &Option<Hooked>,
    outcome: &mut Outcome,
    took: Duration,
) {
    let (Some(hooks), Some(hooked)) = (&config.tool_hooks, hooked) else {
        return;
    };
    let call = HookedCall {
        args: hooked.shown.as_ref().unwrap_or(call.args),
        ..call
    };
    let result = HookedResult {
        content: &outcome.content,
        is_error: outcome.is_error,
        took,
    };
    let after = hooks.after(call, result).await;
    outcome.hooks_say = hooked.context.clone().into_iter().chain(after).collect();
}

/// Completion-time half of outcome handling: emit `ToolExecutionEnd` (with the
/// FULL output, for the live SSE display) and any side-effect events the tool
/// requested. Runs the MOMENT a segment member finishes — completion order —
/// while the transcript half ([`finalize_outcome`]) runs later in call order.
fn emit_outcome_events(
    events: &Option<mpsc::UnboundedSender<AgentEvent>>,
    sid: &Option<String>,
    id: &str,
    name: &str,
    outcome: &Outcome,
) {
    let Outcome {
        content,
        is_error,
        side_effects,
        details,
        output_meta,
        ..
    } = outcome;
    // Live details carry the runtime-owned bounded-output metadata under
    // `meta`, next to every producer-authored key. Full live content is
    // unchanged: the metadata describes the bound, it does not apply one here.
    let live_details = match output_meta {
        Some(meta) => meta.clone().into_details(details.clone()),
        None => details.clone(),
    };
    emit(
        events,
        AgentEvent::ToolExecutionEnd {
            session_id: sid.clone(),
            tool_call_id: id.to_string(),
            tool_name: name.to_string(),
            is_error: *is_error,
            content: content.clone(),
            details: live_details,
        },
    );
    for effect in side_effects {
        match effect {
            ToolSideEffect::Render {
                id,
                kind,
                props,
                replace,
            } => {
                emit(
                    events,
                    AgentEvent::Render {
                        session_id: sid.clone(),
                        id: id.clone(),
                        kind: kind.clone(),
                        props: props.clone(),
                        replace: *replace,
                    },
                );
            }
            ToolSideEffect::Unmount { id } => {
                emit(
                    events,
                    AgentEvent::Unmount {
                        session_id: sid.clone(),
                        id: id.clone(),
                    },
                );
            }
            ToolSideEffect::BrowserActivity { active } => {
                emit(
                    events,
                    AgentEvent::BrowserActivity {
                        session_id: sid.clone(),
                        active: *active,
                    },
                );
            }
            ToolSideEffect::SurfacePatch { canvas_id, patches } => {
                // Slice 3: forward the validated patches onto the event bus
                // stamped with this run's session id. The daemon's SSE bridge
                // wraps each patch in a `SurfacePatchEnvelope` and relays it as
                // `AgentTurnEvent::SurfacePatch` over `/v1/agent/events`.
                emit(
                    events,
                    AgentEvent::SurfacePatch {
                        session_id: sid.clone(),
                        canvas_id: canvas_id.clone(),
                        patches: patches.clone(),
                    },
                );
            }
            ToolSideEffect::SlackCanvas { op } => {
                // OCEAN-214 ph2: forward the validated slack_canvas op onto the
                // event bus stamped with this run's session id. The Slack canvas
                // bridge (a later phase) round-trips it to the Slack Canvas API.
                emit(
                    events,
                    AgentEvent::SlackCanvas {
                        session_id: sid.clone(),
                        op: op.clone(),
                    },
                );
            }
            // A committed code-tool write never reaches the live event bus
            // (IDE01). It is handed to the turn's mutation sink at the
            // batch boundary by `record_mutations`, so one place fences
            // deferred work and appends any note.
            ToolSideEffect::FileMutation { .. } => {}
        }
    }
}

/// Hand every committed code-tool mutation in `outcome` to the turn's
/// [`MutationSink`](crate::types::MutationSink) and to its undo recorder, in
/// tool completion order. No-op without either.
fn record_mutations(config: &AgentConfig, outcome: &Outcome) {
    let undo = config.undo.clone().map(|undo| undo as SharedMutationSink);
    for sink in [&config.mutation_sink, &undo] {
        crate::types::forward_mutations(sink.as_ref(), &outcome.side_effects);
    }
}

/// Drain the turn's mutation sink once a batch's results are in the
/// transcript, and append its deferred note (if any) as a user message after
/// them — the "next yield" point — so the model reads it on the next round.
/// The note is checkpointed right away, like a delivered steering message.
/// No-op without a sink or when the sink has nothing to say.
///
/// Returns `true` when cancellation interrupted the drain: the caller must
/// unwind the turn as cancelled. The batch is checkpointed BEFORE the deferred
/// work runs, so an outer timeout that drops the turn mid-drain cannot lose
/// the transcript rows of writes that already completed, and cancellation
/// never waits on the sink's own timeout.
///
/// `context_change` is the batch's completed `checkpoint`/`rewind` outcome.
/// It belongs to these rows: this is the checkpoint that publishes them, so a
/// later call with the same change would find no new rows and emit nothing.
/// A drain note appended afterwards is checkpointed on its own, without it.
async fn drain_mutations(
    config: &AgentConfig,
    events: &Option<mpsc::UnboundedSender<AgentEvent>>,
    sid: &Option<String>,
    messages: &mut Vec<Message>,
    checkpointed_messages: &mut usize,
    context_change: Option<ContextChange>,
) -> bool {
    let Some(sink) = config.mutation_sink.as_ref() else {
        return false;
    };
    // The ordered batch is complete: persist it before any deferred work.
    emit_turn_checkpoint(events, sid, messages, checkpointed_messages, context_change);
    // Deferred work runs on the loop's critical path, so it races the cancel
    // token pre-yield like every other blocking await boundary (biased:
    // cancellation wins). A sink must still bound its own waits.
    let note = tokio::select! {
        biased;
        () = cancelled(config) => return true,
        note = sink.drain() => note,
    };
    let Some(note) = note else {
        return false;
    };
    messages.push(Message::user_text(note));
    emit_turn_checkpoint(events, sid, messages, checkpointed_messages, None);
    false
}

/// Transcript half of outcome handling, run in ORIGINAL call order after the
/// whole segment completes: push a `ToolResult` whose content is *capped* —
/// that copy is resent on every subsequent round of the turn AND reloaded on
/// every future turn of the session, so an uncapped dump would be paid for in
/// input tokens indefinitely. Returns whether the tool asked to terminate the
/// run. The live `ToolExecutionEnd` was already emitted (completion order) by
/// [`emit_outcome_events`]. A minimizer M2 projection is bound to the pushed
/// message's ordinal for provider requests only; the pushed row stays raw.
/// A text that is cut goes whole into `artifacts`, and its marker links there.
fn finalize_outcome(
    messages: &mut Vec<Message>,
    overrides: &mut ProviderOverrides,
    artifacts: Option<&SharedArtifacts>,
    id: &str,
    wire_name: &str,
    name: &str,
    outcome: Outcome,
) -> bool {
    let Outcome {
        content,
        is_error,
        terminate,
        output_meta,
        projection,
        hooks_say,
        ..
    } = outcome;
    // A producer that bounded its result has shown a part of it already, and its
    // footer says how to get the rest; that part is not the full output.
    let store = artifacts.filter(|_| output_meta.is_none());
    let save = |text: String| store?.lock().ok()?.put_capture(name, text.into_bytes());
    // It would hide what the hooks say.
    let projection = projection.filter(|_| hooks_say.is_empty());
    let tr = ToolResultMessage {
        tool_call_id: id.to_string(),
        tool_name: wire_name.to_string(),
        // TH02: a bounded result carries its continuation/recovery footer on
        // the transcript copy (at most `MAX_FOOTER_BYTES`, so it always
        // survives). The cap stays as the backstop for everything the runtime
        // did not bound — artifact reads, producers without metadata, and
        // spill-profile-off turns.
        content: separate_texts(
            cap_and_save(with_output_footer(content, output_meta.as_ref()), save)
                .into_iter()
                .map(|part| match part {
                    Content::Text { text } => Content::text(turn_notes::not_from_hooks(text)),
                    part => part,
                })
                .chain(hooks_say.into_iter().map(Content::text)),
        ),
        is_error,
        timestamp: ocean_protocol::now_ms(),
    };
    messages.push(Message::ToolResult(tr));
    if let Some(projection) = projection {
        overrides.record(messages.len() - 1, id, projection);
    }
    terminate
}

/// The runtime note that opens the reserved synthesis round. It stays in the
/// session, so it says that the next turn has its tools again.
const WRAP_UP_NOTE: &str = "this turn's tool budget is used up. Do not call tools; calls will be \
     refused. Reply to the user now in plain prose: what you did, what you found, what is left. \
     Do not paste raw tool output. This applies to this turn only; tools work again after the \
     user's next message.";

/// Extra rounds granted when the reserved synthesis round is answered with a
/// tool call instead of text.
const MAX_EXTRA_SYNTHESIS_ROUNDS: u32 = 1;

/// The most a chat-completions model may write on a synthesis round, reasoning
/// included. Without a limit, one that repeats itself goes on to its own maximum.
/// Only a model whose limit is known to be higher gets this one: the smaller
/// numbers in the catalog are the room kept free for a reply (2,048 tokens on a
/// local route), and reasoning alone can take more than that.
const MAX_SUMMARY_TOKENS: u32 = 32_768;

/// Result recorded for a tool call the model made on a synthesis round. The
/// call is never executed.
const BUDGET_EXHAUSTED_TOOL_RESULT: &str = "not executed: the tool-call budget for this turn is \
     exhausted. Do not call tools. Reply to the user in plain prose with what you did, what you \
     found, and what is left to do.";

/// Result recorded for a call that came after a command in the same step, when that
/// command went on in the background without having been asked to.
const NOT_STARTED: &str = "not started: the command before it is not done and went on in the \
     background. If this does not need it, call it again.";

/// Last-resort reply for a turn that used every round and still produced no
/// summary. A plain sentence: tool output is never echoed into the chat, where
/// it reads as the model's answer.
const TURN_SAVED_NOTE: &str =
    "The work so far is saved in this session; send \"continue\" to pick it up.";

fn tool_limit_fallback_reply() -> String {
    format!("{TURN_LIMIT_NOTE} {TURN_SAVED_NOTE}")
}

fn assistant_text(message: &AssistantMessage) -> String {
    message
        .content
        .iter()
        .filter_map(|content| content.as_text())
        .collect::<Vec<_>>()
        .join("")
}

/// Build the synthetic error `ToolResult` that answers a tool_use the model
/// emitted but the loop did not execute, because the turn stopped for a
/// non-`ToolUse` reason (e.g. `StopReason::Length` truncating output after a
/// complete tool_call was assembled). Pairing the orphan tool_use with this
/// result keeps the persisted transcript provider-valid on the next turn —
/// without it, the unanswered tool_use 400s the whole session. See OCEAN-103.
fn truncated_tool_use_result(id: &str, name: &str) -> Message {
    Message::ToolResult(ToolResultMessage {
        tool_call_id: id.to_string(),
        tool_name: name.to_string(),
        content: vec![Content::text(
            "tool call was not executed: the model's response was cut short \
             (stop reason was not tool_use, e.g. the output token limit was \
             reached) before this tool_use could be run",
        )],
        is_error: true,
        timestamp: ocean_protocol::now_ms(),
    })
}

/// Max bytes of a single tool-result text block we retain in the transcript.
/// ~32 KB ≈ 8k tokens — enough for the model to act on a tool result, bounded
/// so a giant `read`/`bash`/`ls` dump can't be resent indefinitely. The full
/// output still reaches the UI via the `ToolExecutionEnd` event.
const MAX_TOOL_RESULT_BYTES: usize = 32 * 1024;

/// Max bytes of a single tool-result image block (the base64 `data` payload) we
/// retain in the transcript. Images legitimately need far more room than a text
/// dump, but they are *not* unbounded: a tool that returns a multi-megabyte
/// screenshot or a binary blob mislabelled as an image would otherwise be
/// re-sent verbatim on every subsequent round, ballooning input tokens with no
/// ceiling — and base64 strings hold poorly in memory at scale. 256 KB of
/// base64 (~192 KB of decoded image) is generous for a normal screenshot while
/// still bounding the worst case. Oversized images are dropped from the
/// transcript and replaced with a text marker; the full image still reaches the
/// UI via the `ToolExecutionEnd` event.
pub(crate) const MAX_TOOL_RESULT_IMAGE_BYTES: usize = 256 * 1024;

/// Cap each block of a tool result so a single tool can't blow the context /
/// memory budget:
/// - Oversized **text** is truncated on a char boundary with a marker noting how
///   much was elided.
/// - Oversized **image** data (the base64 `data` payload) is dropped and
///   replaced with a `[image omitted: …]` text marker. A normally-sized image
///   passes through unchanged.
///
/// In both cases the full, untruncated output still reaches the UI via the
/// `ToolExecutionEnd` event — only the copy retained in the model transcript is
/// bounded.
fn cap_tool_content(content: Vec<Content>) -> Vec<Content> {
    cap_and_save(content, |_| None)
}

/// [`cap_tool_content`], with a text that is cut handed whole to `save`. When
/// that returns an artifact id, the marker says where to read on.
fn cap_and_save(content: Vec<Content>, save: impl Fn(String) -> Option<String>) -> Vec<Content> {
    let capped = content.into_iter().map(|c| match c {
        Content::Text { text } if text.len() > MAX_TOOL_RESULT_BYTES => {
            // Truncate at the last char boundary at or before the cap.
            let mut end = MAX_TOOL_RESULT_BYTES;
            while end > 0 && !text.is_char_boundary(end) {
                end -= 1;
            }
            let elided = text.len() - end;
            let head = text[..end].to_string();
            let marker = match save(text) {
                Some(id) => format!(
                    "{elided} bytes cut to fit; the full output is saved: \
                     read artifact://{id} with byte_offset={end}"
                ),
                None => format!("{elided} bytes truncated to fit context; full output shown in UI"),
            };
            Content::Text {
                text: format!("{head}\n\n[… {marker} …]"),
            }
        }
        Content::Image { data, mime_type } if data.len() > MAX_TOOL_RESULT_IMAGE_BYTES => {
            // Drop the oversized payload from the transcript, leaving a clear
            // marker. We don't try to re-encode/resize the image here — the
            // goal is purely to bound the bytes the model re-sends each round.
            let bytes = data.len();
            Content::Text {
                text: format!(
                    "[image omitted: {bytes} bytes ({mime_type}) exceeds the \
                         {MAX_TOOL_RESULT_IMAGE_BYTES}-byte tool-result image cap; \
                         full image shown in UI]"
                ),
            }
        }
        other => other,
    });
    separate_texts(capped)
}

/// Put every text of a tool result on a line of its own: most requests hold them
/// as one text, with nothing between them, and a link would run into the next
/// word. A text that shows nothing is left out, because Anthropic refuses it.
fn separate_texts(content: impl Iterator<Item = Content>) -> Vec<Content> {
    let mut line_is_open = false;
    let mut separated = Vec::new();
    for mut part in content {
        if let Content::Text { text } = &mut part {
            if text.trim().is_empty() {
                continue;
            }
            if line_is_open && !text.starts_with('\n') {
                text.insert(0, '\n');
            }
            line_is_open = !text.ends_with('\n');
        }
        separated.push(part);
    }
    separated
}

/// Append a bounded result's model-visible continuation or recovery footer
/// to the last text block of the transcript copy. The footer is at most
/// [`crate::output_meta::MAX_FOOTER_BYTES`], far under [`MAX_TOOL_RESULT_BYTES`],
/// so after [`cap_tool_content`] the handle the model needs is still there. The
/// provider-only minimizer projection is exempt: its content already carries
/// the M2 recovery footer and is not an `OutputMeta` carrier.
fn with_output_footer(content: Vec<Content>, output_meta: Option<&OutputMeta>) -> Vec<Content> {
    let Some(footer) = output_meta.and_then(OutputMeta::footer) else {
        return content;
    };
    let mut content = content;
    match content.last_mut() {
        Some(Content::Text { text }) => text.push_str(&format!("\n\n{footer}")),
        _ => content.push(Content::text(footer)),
    }
    content
}

/// Rough token estimate for a payload: serialized JSON length / 4. This is the
/// same shape that goes on the wire, so it captures content, tool args, and
/// tool results without matching every `Content` variant. Deliberately
/// conservative-ish; we keep a generous safety margin below the real window.
pub(crate) fn estimate_tokens_json<T: serde::Serialize>(value: &T) -> usize {
    serde_json::to_string(value).map(|s| s.len()).unwrap_or(0) / 4
}

/// Calibrates the request trim on a local route against the server's own
/// count of the prompt it was sent.
///
/// The trim estimates tokens as JSON length / 4 and does not count the tool
/// schemas. A cloud window absorbs that slop; a local one does not. Dense text
/// such as numbers, identifiers and logs runs about a third over the estimate
/// on a local GGUF tokenizer, so a trim that fits 32,768 estimated tokens can
/// fill a 32,768-token window. The server then refuses the prompt, or leaves a
/// reasoning model so little room that its tool call is cut off. Each local
/// round therefore records how many real prompt tokens the server counted per
/// estimated token, and the next trim scales the window and the reply reserve
/// by that ratio and reserves the tool schemas.
///
/// Within a run the ratio only rises, and never below 1, so a local route
/// never trims later than it did without calibration. A lighter later sample
/// is not trusted to loosen the trim: it may be lighter only because the dense
/// output was already trimmed out, and a looser trim would let it back in past
/// the window. The cost is that one dense round keeps the trim tighter for the
/// rest of that run; the next run starts over. Other providers are not
/// calibrated: their windows are large and some of their usage reports sum
/// several model calls.
#[derive(Debug, Clone, Copy, PartialEq)]
struct LocalTrim {
    enabled: bool,
    /// Real prompt tokens per estimated token: the highest trusted sample this
    /// run, >= 1.
    density: f64,
    /// The model is sent images, not the note that replaces them.
    sends_images: bool,
}

impl LocalTrim {
    /// The highest ratio trusted from one sample.
    const MAX_DENSITY: f64 = 3.0;
    /// Smaller requests are mostly a fixed chat template. A local round that
    /// offers Ocean's tools clears this on its system prompt and tool schemas
    /// alone; a smaller request, say with tools off, is simply not sampled.
    const MIN_SAMPLE: usize = 1_024;

    fn for_model(model: &ocean_protocol::Model) -> Self {
        Self {
            enabled: ocean_protocol::providers::openai::is_local_route(
                &model.provider,
                &model.base_url,
            ),
            density: 1.0,
            sends_images: model.supports_images,
        }
    }

    /// The estimated size of the tool schemas offered this round, on a local
    /// route; zero elsewhere.
    fn tools_estimate(&self, tools: &[ocean_protocol::Tool]) -> usize {
        if self.enabled {
            estimate_tokens_json(&tools)
        } else {
            0
        }
    }

    /// The window and reply reserve to trim against, in estimated tokens.
    fn budget(&self, model: &ocean_protocol::Model, tools_estimate: usize) -> (u32, u32) {
        if !self.enabled {
            return (model.context_window, model.max_tokens);
        }
        let scale = |tokens: u32| (f64::from(tokens) / self.density) as u32;
        (
            scale(model.context_window),
            scale(model.max_tokens)
                .saturating_add(u32::try_from(tools_estimate).unwrap_or(u32::MAX)),
        )
    }

    /// The estimated size of a request as a local route sends it (see
    /// [`sent_estimate`]); zero elsewhere.
    fn request_estimate(
        &self,
        system_prompt: &str,
        tools_estimate: usize,
        messages: &[Message],
    ) -> usize {
        if !self.enabled {
            return 0;
        }
        // Counted as `fit_tool_results` counts, so the server's ratio to it
        // is the one that budget needs: a sample that counted thinking or
        // image base64 the server never saw would dilute the ratio.
        estimate_tokens_json(&system_prompt)
            + tools_estimate
            + messages
                .iter()
                .map(|message| sent_estimate(message, self.sends_images))
                .sum::<usize>()
    }

    /// Cuts the request's tool-result text, on a local route, when the trim
    /// still leaves the request over its budget. That happens when the newest
    /// round's own results are larger than the budget: the trim keeps that
    /// call and its results whole rather than send an unpaired result. A local
    /// server does not refuse such a request; it drops the oldest messages to
    /// fit its window, the turn's instruction first, so the model either
    /// answers without its task or the chat template fails for want of a user
    /// message. The transcript keeps every result whole; only this request is
    /// cut.
    fn fit_tool_results(
        &self,
        messages: &mut [Message],
        system_prompt: &str,
        window: u32,
        reply: u32,
    ) {
        if !self.enabled {
            return;
        }
        let budget =
            prompt_room(window, reply).saturating_sub(estimate_tokens_json(&system_prompt));
        fit_tool_results(messages, budget, self.sends_images);
    }

    /// Records the server's count for a request estimated at `estimated`.
    /// `total_tokens` is the whole context, prompt plus reply, on every
    /// provider; zero means the server did not say, and a total no larger
    /// than the reply is a partial report.
    fn observe(&mut self, estimated: usize, usage: &ocean_protocol::Usage) {
        if !self.enabled || estimated < Self::MIN_SAMPLE || usage.total_tokens <= usage.output {
            return;
        }
        let prompt = (usage.total_tokens - usage.output) as f64;
        let density = (prompt / estimated as f64).clamp(1.0, Self::MAX_DENSITY);
        self.density = self.density.max(density);
    }
}

/// The least an image costs on a route whose model takes images. Vision
/// encoders commonly spend about one token per 32x32 pixels, so a 1280x800
/// screenshot is about 1,000; this leaves some room, and
/// [`LocalTrim::observe`] corrects for a model that spends more.
const SENT_IMAGE_TOKENS: usize = 1_500;

/// The most one image counts for. An encoder scales a large photo down, so its
/// cost stops growing while its bytes do not.
const MAX_IMAGE_TOKENS: usize = 4_096;

/// What an image costs on a route whose model takes none: the encoder
/// sends a note of about 200 bytes in its place.
const OMITTED_IMAGE_TOKENS: usize = 64;

/// What an image of `base64_len` costs. One that is sent grows with its bytes, so
/// a tall full-page capture counts for more: a screenshot JPEG spends well over 64
/// base64 bytes on 32x32 pixels.
pub fn image_tokens(base64_len: usize, sent: bool) -> usize {
    if sent {
        (base64_len / 64).clamp(SENT_IMAGE_TOKENS, MAX_IMAGE_TOKENS)
    } else {
        OMITTED_IMAGE_TOKENS
    }
}

/// The plain estimate of `message` as a local route sends it. Local routes do
/// not replay assistant thinking, and an image counts as [`image_tokens`] rather
/// than its base64 length, which would otherwise make one screenshot look
/// larger than a whole window.
fn sent_estimate(message: &Message, sends_images: bool) -> usize {
    estimate_with_images(message, sends_images, false)
}

/// The plain estimate of `message` with each image counted by [`image_tokens`],
/// and assistant thinking counted only when `thinking` says so.
pub fn estimate_with_images(message: &Message, sends_images: bool, thinking: bool) -> usize {
    let mut message = message.clone();
    let content = match &mut message {
        Message::User { content, .. } => content,
        Message::Assistant(assistant) => &mut assistant.content,
        Message::ToolResult(result) => &mut result.content,
    };
    let images: usize = content
        .iter()
        .map(|part| match part {
            Content::Image { data, .. } => image_tokens(data.len(), sends_images),
            _ => 0,
        })
        .sum();
    content.retain(|part| match part {
        Content::Image { .. } => false,
        Content::Thinking { .. } => thinking,
        _ => true,
    });
    estimate_tokens_json(&message) + images
}

/// What `message` costs in a request to `model`. The request trim, the check of
/// `/compact` and the budget of a long session all count this way: with two rules,
/// one would drop what the other takes for sent.
pub(crate) fn estimate_for(message: &Message, model: &ocean_protocol::Model) -> usize {
    estimate_with_images(message, model.supports_images, true)
}

/// Cuts the text of tool results so `messages` fits `budget` estimated tokens,
/// as [`sent_estimate`] counts them, and returns the byte cap it applied to
/// each tool-result text part, if any.
///
/// The cap is the largest that fits, so the longest results are cut first and
/// short ones are left whole. A cut part keeps its head and its tail, where a
/// result's own continuation footer sits, and says how much was cut from the
/// middle. A part is never replaced by a note longer than what it cuts.
/// Messages that are not tool results are never changed, so the turn's
/// instruction and every call/result pair stay. When even the most cut
/// results would not fit, the request is left alone: the overage is not in the
/// results, and cutting them would lose them for nothing.
fn fit_tool_results(messages: &mut [Message], budget: usize, sends_images: bool) -> Option<usize> {
    let size = |messages: &[Message]| {
        messages
            .iter()
            .map(|message| sent_estimate(message, sends_images))
            .sum::<usize>()
    };
    let before = size(messages);
    if before <= budget {
        return None;
    }
    let longest = messages
        .iter()
        .filter_map(|message| match message {
            Message::ToolResult(result) => Some(result),
            _ => None,
        })
        .flat_map(|result| result.content.iter())
        .filter_map(Content::as_text)
        .map(str::len)
        .max()?;
    let cut = |cap: usize| -> Vec<Message> {
        messages
            .iter()
            .map(|message| match message {
                Message::ToolResult(result) => {
                    let mut result = result.clone();
                    for part in &mut result.content {
                        if let Content::Text { text } = part {
                            cut_text(text, cap, "tool result");
                        }
                    }
                    Message::ToolResult(result)
                }
                other => other.clone(),
            })
            .collect()
    };
    if size(&cut(0)) > budget {
        tracing::warn!(
            before,
            budget,
            "request is over the context window even with its tool results cut; sent as is"
        );
        return None;
    }
    // Size falls as the cap falls (`cut_text` never adds raw bytes; the note's
    // escaped newlines can add a few JSON characters), so this finds the
    // largest cap in [0, longest) that fits, or one a token's width below it.
    // `fits` always names a cap that was checked to fit; `over` one that does
    // not, or `longest`, which cuts nothing and is over by the check above.
    let (mut fits, mut over) = (0, longest);
    while fits + 1 < over {
        let cap = fits + (over - fits) / 2;
        if size(&cut(cap)) <= budget {
            fits = cap;
        } else {
            over = cap;
        }
    }
    let fitted = cut(fits);
    tracing::info!(
        cap = fits,
        before,
        after = size(&fitted),
        budget,
        "cut tool results to fit the context window"
    );
    for (message, fitted) in messages.iter_mut().zip(fitted) {
        *message = fitted;
    }
    Some(fits)
}

/// Keeps about `cap` bytes of `text`, three quarters from its head and a
/// quarter from its tail (at char boundaries), with a note in place of the
/// middle that calls the text a `what`. Leaves `text` alone when the note would
/// not make it shorter in bytes.
pub(crate) fn cut_text(text: &mut String, cap: usize, what: &str) {
    let total = text.len();
    let mut head = (cap - cap / 4).min(total);
    while head > 0 && !text.is_char_boundary(head) {
        head -= 1;
    }
    let mut tail = total.saturating_sub(cap / 4).max(head);
    while !text.is_char_boundary(tail) {
        tail += 1;
    }
    let cut = tail - head;
    let note = format!(
        "\n\n[{cut} of this {what}'s {total} bytes were cut here to fit the model's \
         context window]\n\n"
    );
    if head + note.len() + (total - tail) >= total {
        return;
    }
    text.replace_range(head..tail, &note);
}

/// Trim the message history to fit the model's context window before sending.
///
/// Without this, every agent round resends the entire (growing) transcript and
/// every new turn reloads the full prior session — so input tokens balloon
/// quadratically with no ceiling, regardless of the model's actual window. We
/// keep the newest contiguous suffix of messages that fits the input budget
/// (`context_window − max_tokens − system-prompt − margin`), always preserving
/// at least the final message (the current user prompt).
///
/// Tool-call/tool-result pairing: a `ToolResult` is only valid to a provider if
/// the assistant `ToolCall` it answers is also present. Since we keep a suffix,
/// the only risk is the *oldest kept* message being an orphan `ToolResult` whose
/// originating assistant turn was trimmed away — so we drop any such leading
/// orphan(s). (Pairing within the kept suffix is intact by construction.)
///
/// This form counts plain JSON, pictures too. It is `pub` for the `trim_invariants`
/// property test in `crates/ocean-runtime/tests/` and the history cost benchmark; a
/// request is trimmed by [`estimate_for`].
pub fn trim_to_context_window(
    messages: &[Message],
    system_prompt: &str,
    context_window: u32,
    max_tokens: u32,
) -> Vec<Message> {
    trim_indices_to_context_window(
        messages,
        system_prompt,
        context_window,
        max_tokens,
        estimate_tokens_json,
    )
    .into_iter()
    .map(|index| messages[index].clone())
    .collect()
}

/// Whether one request to `model` can hold all of `messages` beside a reply of
/// `max_tokens`, by the rule of the request trim.
pub fn fits_context_window(
    messages: &[Message],
    system_prompt: &str,
    model: &ocean_protocol::Model,
    max_tokens: u32,
) -> bool {
    let kept = trim_indices_to_context_window(
        messages,
        system_prompt,
        model.context_window,
        max_tokens,
        |message| estimate_for(message, model),
    );
    kept.len() == messages.len()
}

/// The room for the prompt beside the reply, less a 5% margin for tool schemas and
/// estimator slop.
pub(crate) fn prompt_room(context_window: u32, max_tokens: u32) -> usize {
    let window = context_window as usize;
    window
        .saturating_sub(max_tokens as usize)
        .saturating_sub(window / 20)
}

/// [`trim_to_context_window`] expressed as the ordered indices of the kept
/// messages, so request-only projections stay aligned to exact transcript
/// ordinals through every trim. `cost` estimates one message's tokens.
fn trim_indices_to_context_window(
    messages: &[Message],
    system_prompt: &str,
    context_window: u32,
    max_tokens: u32,
    cost: impl Fn(&Message) -> usize,
) -> Vec<usize> {
    if messages.is_empty() {
        return Vec::new();
    }

    let budget = prompt_room(context_window, max_tokens)
        .saturating_sub(estimate_tokens_json(&system_prompt));

    // Walk newest → oldest, accumulating until we'd exceed the budget. Always
    // keep the last message even if it alone exceeds the budget (the provider
    // can reject an over-long single message, but dropping the live prompt is
    // never correct). A runtime note is not that message: it comes with the
    // tool results before it, which must not be dropped in its favor.
    let last = messages
        .iter()
        .rposition(|message| !message.is_runtime_note())
        .unwrap_or(messages.len() - 1);
    let mut used = 0usize;
    let mut keep_from = messages.len();
    for (idx, msg) in messages.iter().enumerate().rev() {
        let cost = cost(msg);
        if idx < last && used + cost > budget {
            break;
        }
        used += cost;
        keep_from = idx;
    }

    // Drop leading orphan tool-results whose originating ToolCall was trimmed.
    while keep_from <= last && matches!(messages[keep_from], Message::ToolResult(_)) {
        keep_from += 1;
    }
    // Never return empty: if dropping leading orphans ate everything, the last
    // message must itself be a tool result whose call fell outside the budget
    // window. We cannot keep that result alone — a `ToolResult` with no matching
    // `ToolCall` is rejected by providers (Anthropic/OpenAI both 400). So expand
    // the window back to the assistant turn that issued the call, keeping the
    // pair intact. The budget is a soft target; one over-budget pair is always
    // preferable to an invalid request. If no matching call exists anywhere
    // (never happens for histories the loop builds), the interior pairing pass
    // below will drop the orphan and we fall back to the last message.
    if keep_from > last {
        keep_from = anchor_including_call_for_last(&messages[..=last]);
    }

    let suffix = &messages[keep_from..];

    // Final pairing pass. The contiguous suffix above can still contain an
    // *interior* orphan tool result — e.g. when the cut splits a batch of
    // parallel tool calls so some results in the kept window answer a call that
    // was trimmed. A `ToolResult` with no matching `ToolCall` earlier in the
    // request is rejected by providers, so we drop any such orphan, anywhere in
    // the kept slice. This keeps the returned history provider-valid for *any*
    // input shape, not just the well-ordered call-then-result histories the
    // loop normally produces.
    let mut seen_calls: HashSet<&str> = HashSet::new();
    let mut out: Vec<usize> = Vec::with_capacity(suffix.len());
    for (offset, msg) in suffix.iter().enumerate() {
        if let Message::Assistant(a) = msg {
            for c in &a.content {
                if let Content::ToolCall { id, .. } = c {
                    seen_calls.insert(id.as_str());
                }
            }
        }
        if let Message::ToolResult(r) = msg {
            if !seen_calls.contains(r.tool_call_id.as_str()) {
                continue; // orphan — its ToolCall is not in the kept window
            }
        }
        out.push(keep_from + offset);
    }
    // Last resort: if every kept message was an orphan tool result (a history
    // whose final tool result has no matching call anywhere), keep the most
    // recent non-tool-result message so we never hand back an empty request.
    if out.is_empty() && !messages.is_empty() {
        if let Some(index) = messages
            .iter()
            .rposition(|m| !matches!(m, Message::ToolResult(_)))
        {
            out.push(index);
        }
    }

    let kept = out.len();
    if kept < messages.len() {
        tracing::debug!(
            total = messages.len(),
            kept,
            dropped = messages.len() - kept,
            budget,
            "trimmed message history to fit context window"
        );
    }
    out
}

/// Anchor index for the fallback case where budget-trimming + orphan-dropping
/// emptied the window because the **last** message is a tool result. Returns
/// the index of the assistant message that issued the matching `ToolCall`, so
/// the kept slice `[idx..]` carries the call/result pair (no orphan). If no
/// matching call exists anywhere — which the agent loop never produces, since
/// it always emits the call before the result — return the last index and let
/// the interior pairing pass drop the unpaired result.
fn anchor_including_call_for_last(messages: &[Message]) -> usize {
    let last = messages.len() - 1;
    let Message::ToolResult(result) = &messages[last] else {
        return last;
    };
    for idx in (0..last).rev() {
        if let Message::Assistant(a) = &messages[idx] {
            let issues_call = a
                .content
                .iter()
                .any(|c| matches!(c, Content::ToolCall { id, .. } if *id == result.tool_call_id));
            if issues_call {
                return idx;
            }
        }
    }
    last
}

/// Emit newly completed transcript rows at a provider-valid round boundary.
/// The cursor advances even when no receiver is attached; checkpointing is an
/// observer concern and must never change loop semantics.
fn emit_turn_checkpoint(
    sink: &Option<mpsc::UnboundedSender<AgentEvent>>,
    session_id: &Option<String>,
    messages: &[Message],
    checkpointed_messages: &mut usize,
    context_change: Option<ContextChange>,
) {
    if *checkpointed_messages >= messages.len() {
        return;
    }
    let delta = messages[*checkpointed_messages..].to_vec();
    *checkpointed_messages = messages.len();
    emit(
        sink,
        AgentEvent::TurnCheckpoint {
            session_id: session_id.clone(),
            messages: delta,
            context_change,
        },
    );
}

/// Move every waiting steering message into the transcript as a user message,
/// announcing each with [`AgentEvent::SteeringDelivered`]. Returns whether
/// anything was delivered.
fn deliver_steering(
    config: &AgentConfig,
    sink: &Option<mpsc::UnboundedSender<AgentEvent>>,
    session_id: &Option<String>,
    messages: &mut Vec<Message>,
) -> bool {
    let Some(inbox) = config.steering.as_ref() else {
        return false;
    };
    let waiting = inbox.take_pending();
    let delivered = !waiting.is_empty();
    for steer in waiting {
        messages.push(Message::user_text(steer.text.clone()));
        emit(
            sink,
            AgentEvent::SteeringDelivered {
                session_id: session_id.clone(),
                id: steer.id,
                text: steer.text,
            },
        );
    }
    delivered
}

/// Whether the run must continue for steering: `true` while messages are
/// waiting. When nothing is waiting this closes the inbox in the same step,
/// so no message can be accepted after the loop decided to end.
fn steering_waiting(config: &AgentConfig) -> bool {
    config
        .steering
        .as_ref()
        .is_some_and(|inbox| !inbox.close_if_idle())
}

/// How often a local-route wait is re-announced.
const WAIT_NOTICE_INTERVAL: std::time::Duration = std::time::Duration::from_secs(15);

/// Emit [`AgentEvent::ProviderWaiting`] now and then every
/// [`WAIT_NOTICE_INTERVAL`]; never completes, so callers race it against the
/// wait it reports on.
pub async fn announce_waiting(
    sink: &Option<mpsc::UnboundedSender<AgentEvent>>,
    session_id: &Option<String>,
    phase: WaitPhase,
    started: std::time::Instant,
    ahead: impl Fn() -> Option<&'static str>,
) -> std::convert::Infallible {
    let mut tick = tokio::time::interval(WAIT_NOTICE_INTERVAL);
    loop {
        tick.tick().await;
        emit(
            sink,
            AgentEvent::ProviderWaiting {
                session_id: session_id.clone(),
                phase,
                elapsed_s: started.elapsed().as_secs(),
                ahead: ahead().map(str::to_string),
            },
        );
    }
}

fn emit(sink: &Option<mpsc::UnboundedSender<AgentEvent>>, ev: AgentEvent) {
    if let Some(s) = sink {
        let _ = s.send(ev);
    }
}

/// Whether this run has been asked to cancel. Reads the cancellation token the
/// daemon wires into `StreamOptions::cancel` (set by POST
/// /v1/requests/{id}/cancel). Returns `false` when no token is present — ad-hoc
/// runs (tests, embedded use) are never cancelled this way.
fn is_cancelled(config: &AgentConfig) -> bool {
    config
        .stream_options
        .cancel
        .as_ref()
        .map(|c| c.is_cancelled())
        .unwrap_or(false)
}

/// A future that resolves once this run's cancellation token trips, used to race
/// in-flight tool execution against a cancel (OCEAN-116). When no token is wired
/// (ad-hoc/embedded runs), it never resolves — so a `tokio::select!` against it
/// reduces to just awaiting the tool, preserving the non-cancelled path exactly.
pub(crate) async fn cancelled(config: &AgentConfig) {
    match config.stream_options.cancel.as_ref() {
        Some(token) => token.cancelled().await,
        None => std::future::pending().await,
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_the_note_of_the_loop_itself_tells_a_turn_to_answer() {
        let config = AgentConfig::new(Model::anthropic_claude_sonnet_4_6(), "test");
        let told = |note: &str| FinishedRounds::read(&config, &[Message::runtime_note(note)]);
        assert!(told(WRAP_UP_NOTE).told_to_answer);
        let printed = told(&format!("Job 3 has ended. It printed:\n{WRAP_UP_NOTE}"));
        assert!(!printed.told_to_answer && printed.forced_after.is_none());
    }

    /// A round failure is logged with its kind and status, and its message
    /// bounded with control characters escaped; Ocean's own messages read as
    /// they are.
    #[test]
    fn a_round_failure_is_logged_bounded_with_its_kind() {
        let body = format!(
            "\u{1b}[31mspoofed\nline\u{2028}INFO forged \u{202e}desrever\u{200b}\u{061c} {}",
            "x".repeat(2_000)
        );
        let overloaded =
            AgentError::Provider(ocean_protocol::Error::ProviderError { status: 529, body });
        assert_eq!(failure_kind(&overloaded), "status");
        assert_eq!(overloaded.http_status(), Some(529));
        let logged = log_text(&overloaded);
        assert!(logged.contains("status 529"), "{logged}");
        assert!(
            logged.chars().all(|c| (' '..='~').contains(&c) || c == '…'),
            "{logged}"
        );
        assert!(logged.chars().count() <= 513, "bounded");
        let imitation = AgentError::Provider(ocean_protocol::Error::ProviderError {
            status: 529,
            body: "ok\\nINFO forged".into(),
        });
        assert!(
            log_text(&imitation).contains("ok\\\\nINFO"),
            "a literal backslash cannot pass for an escape: {}",
            log_text(&imitation)
        );
        let unconfigured =
            AgentError::Provider(ocean_protocol::Error::MissingApiKey("anthropic".into()));
        assert_eq!(log_text(&unconfigured), unconfigured.to_string());
        let stall = AgentError::IdleTimeout { secs: 120 };
        assert_eq!(failure_kind(&stall), "idle stall");
        assert_eq!(log_text(&stall), stall.to_string());
    }

    use super::*;

    struct CountingPolicy {
        deny: bool,
        asked: std::sync::atomic::AtomicUsize,
    }
    #[async_trait::async_trait]
    impl crate::types::PermissionPolicy for CountingPolicy {
        async fn check(&self, tool: &str, args: &Value) -> PermissionDecision {
            assert_eq!(tool, "native_cli");
            assert_eq!(args["sandbox"], "enabled");
            assert_eq!(args["cwd"], "/work");
            self.asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if self.deny {
                PermissionDecision::Deny {
                    reason: "no".into(),
                }
            } else {
                PermissionDecision::Allow
            }
        }
    }

    #[tokio::test]
    async fn every_native_relaunch_after_the_first_round_is_approved_again() {
        let mut model =
            ocean_protocol::Model::openai_compat("grok", "grok-4.7", "", 200_000, 16_384);
        model.api = "native-cli".into();
        let policy = Arc::new(CountingPolicy {
            deny: false,
            asked: Default::default(),
        });
        let mut config = AgentConfig::new(model.clone(), "").with_permission(policy.clone());
        config.stream_options.native_cli_cwd = Some("/work".into());
        approve_native_relaunch(&config, 1).await.unwrap();
        assert_eq!(policy.asked.load(std::sync::atomic::Ordering::SeqCst), 0);
        approve_native_relaunch(&config, 2).await.unwrap();
        approve_native_relaunch(&config, 3).await.unwrap();
        assert_eq!(policy.asked.load(std::sync::atomic::Ordering::SeqCst), 2);

        let deny = Arc::new(CountingPolicy {
            deny: true,
            asked: Default::default(),
        });
        let mut denied = AgentConfig::new(model, "").with_permission(deny);
        denied.stream_options.native_cli_cwd = Some("/work".into());
        let error = approve_native_relaunch(&denied, 2)
            .await
            .unwrap_err()
            .to_string();
        assert!(error.starts_with("native_cli_permission_denied"), "{error}");
        let token = CancellationToken::new();
        token.cancel();
        denied.stream_options.cancel = Some(token);
        let cancelled = approve_native_relaunch(&denied, 2).await;
        assert!(matches!(cancelled, Err(AgentError::Cancelled)));

        // Non-native rounds are never gated here.
        let plain = AgentConfig::new(
            ocean_protocol::Model::openai_compat("glm", "glm-5", "", 200_000, 16_384),
            "",
        )
        .with_permission(Arc::new(CountingPolicy {
            deny: true,
            asked: Default::default(),
        }));
        approve_native_relaunch(&plain, 5).await.unwrap();
    }
    use crate::types::AgentConfig;
    use async_trait::async_trait;
    use futures::stream;
    use ocean_protocol::{
        AssistantMessageEventStream, Model, Provider, StreamOptions, ToolResultMessage,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio_util::sync::CancellationToken;

    fn user(s: &str) -> Message {
        Message::user_text(s)
    }

    fn tool_result(id: &str, text: &str) -> Message {
        Message::ToolResult(ToolResultMessage {
            tool_call_id: id.into(),
            tool_name: "bash".into(),
            content: vec![Content::text(text)],
            is_error: false,
            timestamp: 0,
        })
    }

    fn usage(prompt: u64, output: u64) -> ocean_protocol::Usage {
        ocean_protocol::Usage {
            input: prompt,
            output,
            total_tokens: prompt + output,
            ..Default::default()
        }
    }

    #[test]
    fn local_trim_leaves_cloud_routes_on_the_plain_estimate() {
        let model = Model::openai_compat("glm", "glm-5", "", 200_000, 8_192);
        let mut trim = LocalTrim::for_model(&model);
        trim.observe(10_000, &usage(20_000, 100));
        assert_eq!(
            trim.tools_estimate(&[ocean_protocol::Tool {
                name: "bash".into(),
                description: "run".into(),
                parameters: serde_json::json!({"type": "object"}),
            }]),
            0
        );
        assert_eq!(trim.budget(&model, 0), (200_000, 8_192));
        assert_eq!(trim.request_estimate("system", 0, &[user("hi")]), 0);
    }

    #[test]
    fn local_trim_scales_the_budget_by_the_servers_count() {
        for (provider, base_url) in [
            ("mesh", ""),
            ("openai-compatible", "http://192.168.1.20:8000/v1"),
        ] {
            let model = Model::openai_compat(provider, "glm@studio", base_url, 32_768, 2_048);
            let mut trim = LocalTrim::for_model(&model);
            // Before any sample: the plain window, the reply plus the tool schemas.
            assert_eq!(trim.budget(&model, 3_000), (32_768, 5_048), "{provider}");
            // The server counted 13,000 prompt tokens for a 10,000-token estimate.
            trim.observe(10_000, &usage(13_000, 500));
            assert_eq!(trim.budget(&model, 3_000), (25_206, 4_575), "{provider}");
        }
    }

    #[test]
    fn local_trim_never_loosens_and_ignores_samples_it_cannot_trust() {
        let model = Model::openai_compat("ollama", "qwen:9b", "", 32_768, 2_048);
        let mut trim = LocalTrim::for_model(&model);
        trim.observe(10_000, &usage(15_000, 0));
        let dense = trim;
        assert_eq!(trim.budget(&model, 0).0, 21_845);
        // A lighter sample may be lighter only because the dense output was
        // trimmed out, so it does not loosen the trim.
        trim.observe(10_000, &usage(8_000, 0));
        // Too small to measure content, an unreported total, and a partial
        // report whose total is under its reply are not samples at all.
        trim.observe(500, &usage(5_000, 0));
        trim.observe(10_000, &ocean_protocol::Usage::default());
        trim.observe(
            10_000,
            &ocean_protocol::Usage {
                output: 900,
                total_tokens: 400,
                ..Default::default()
            },
        );
        assert_eq!(trim, dense);
        // An absurd count is capped.
        trim.observe(10_000, &usage(90_000, 0));
        assert_eq!(trim.budget(&model, 0).0, 32_768 / 3);
    }

    fn call_with(ids: &[&str]) -> Message {
        Message::Assistant(ocean_protocol::AssistantMessage {
            content: ids
                .iter()
                .map(|id| Content::ToolCall {
                    id: (*id).into(),
                    name: "bash".into(),
                    arguments: serde_json::json!({}),
                    thought_signature: None,
                })
                .collect(),
            api: String::new(),
            provider: String::new(),
            model: String::new(),
            usage: ocean_protocol::Usage::default(),
            stop_reason: ocean_protocol::StopReason::ToolUse,
            error_message: None,
            native_run: None,
            timestamp: 0,
        })
    }

    fn texts(messages: &[Message]) -> Vec<String> {
        messages
            .iter()
            .map(|message| match message {
                Message::ToolResult(result) => {
                    result.content.iter().filter_map(Content::as_text).collect()
                }
                Message::User { content, .. } => {
                    content.iter().filter_map(Content::as_text).collect()
                }
                _ => String::new(),
            })
            .collect()
    }

    #[test]
    fn fitting_cuts_the_longest_results_first_and_keeps_everything_else() {
        let prompt = user("read both");
        let footer = "[continue with offset=900]";
        let mut messages = vec![
            prompt.clone(),
            call_with(&["big", "small"]),
            tool_result("big", &format!("{}{footer}", "a".repeat(40_000))),
            tool_result("small", &"b".repeat(400)),
        ];
        let size = |messages: &[Message]| {
            messages
                .iter()
                .map(|message| sent_estimate(message, false))
                .sum::<usize>()
        };
        assert!(size(&messages) > 5_000);

        let cap = fit_tool_results(&mut messages, 5_000, false).expect("over budget, so cut");
        assert!(size(&messages) <= 5_000, "{}", size(&messages));
        assert!((400..40_000).contains(&cap), "{cap}");
        let texts = texts(&messages);
        assert_eq!(texts[0], "read both");
        // The head and the tail stay, footer included; the middle is noted.
        assert!(texts[2].starts_with(&"a".repeat(cap / 2)), "{}", texts[2]);
        assert!(texts[2].ends_with(footer), "{}", texts[2]);
        assert!(texts[2].contains("of this tool result's 40026 bytes were cut here"));
        assert!(texts[2].len() < cap + 200);
        assert_eq!(texts[3], "b".repeat(400));
        assert!(matches!(&messages[1], Message::Assistant(a) if a.content.len() == 2));
    }

    #[test]
    fn fitting_leaves_alone_what_fits_and_what_cutting_cannot_fit() {
        let mut fits = vec![user("hi"), call_with(&["one"]), tool_result("one", "ok")];
        let before = texts(&fits);
        assert_eq!(fit_tool_results(&mut fits, 1_000, false), None);
        assert_eq!(texts(&fits), before);

        // The overage is in the instruction, not the result: cutting the
        // result to nothing still would not fit, so nothing is cut.
        let mut hopeless = vec![
            user(&"u".repeat(8_000)),
            call_with(&["one"]),
            tool_result("one", &"é".repeat(5_000)),
        ];
        let before = texts(&hopeless);
        assert_eq!(fit_tool_results(&mut hopeless, 1_000, false), None);
        assert_eq!(texts(&hopeless), before);
    }

    #[test]
    fn local_trim_samples_count_what_is_sent() {
        // A round's thinking is not sent to a local route, so a sample must
        // not count it: the server's ratio to the data it did see stays.
        let model = Model::openai_compat(
            "mesh",
            "local-model",
            "http://peer.invalid/v1",
            32_768,
            2_048,
        );
        let mut trim = LocalTrim::for_model(&model);
        let mut call = call_with(&["read"]);
        if let Message::Assistant(assistant) = &mut call {
            assistant.content.insert(
                0,
                Content::Thinking {
                    thinking: "t".repeat(24_000),
                    thinking_signature: None,
                },
            );
        }
        let messages = vec![
            user("read it"),
            call,
            tool_result("read", &"r".repeat(48_000)),
        ];
        let sent = trim.request_estimate("", 0, &messages);
        assert!((12_000..12_200).contains(&sent), "{sent}");
        let server_count = sent * 4 / 3;
        trim.observe(
            sent,
            &ocean_protocol::Usage {
                input: server_count as u64,
                output: 10,
                total_tokens: server_count as u64 + 10,
                ..Default::default()
            },
        );
        // 32,768 at the 4:3 ratio of the data the server saw.
        let (window, _) = trim.budget(&model, 0);
        assert!((24_560..24_600).contains(&window), "{window}");
    }

    #[test]
    fn a_cut_never_lengthens_a_result_and_keeps_whole_characters() {
        // Shorter than its note: left alone even at a cap of zero.
        let mut short = "Wrote 40000 bytes".to_string();
        cut_text(&mut short, 0, "tool result");
        assert_eq!(short, "Wrote 40000 bytes");
        // Over the cap by less than the note would save: left alone.
        let mut near = "n".repeat(200);
        cut_text(&mut near, 150, "tool result");
        assert_eq!(near, "n".repeat(200));
        // Two-byte characters: the cut lands between them, never inside one
        // (`replace_range` would panic), and the result shrinks to about cap.
        let mut wide = "é".repeat(5_000);
        cut_text(&mut wide, 1_001, "tool result");
        assert!(wide.starts_with("éé") && wide.ends_with("éé"), "{wide}");
        assert!(wide.contains("of this tool result's 10000 bytes were cut here"));
        assert!(wide.len() < 1_001 + 120, "{}", wide.len());
        // A cap of zero leaves only the note.
        let mut all = "z".repeat(5_000);
        cut_text(&mut all, 0, "tool result");
        assert!(
            all.trim()
                .starts_with("[5000 of this tool result's 5000 bytes"),
            "{all}"
        );
    }

    #[test]
    fn fitting_counts_what_a_local_route_sends() {
        // A 16 KB screenshot and the thinking before it are not sent to a
        // local route as text, so they do not get the read beside them cut.
        // By the plain estimate the request is over budget and cutting the
        // read would make it fit; by what is sent it fits whole.
        let mut call = call_with(&["shot", "read"]);
        if let Message::Assistant(assistant) = &mut call {
            assistant.content.insert(
                0,
                Content::Thinking {
                    thinking: "t".repeat(4_000),
                    thinking_signature: None,
                },
            );
        }
        let mut shot = tool_result("shot", "the screen");
        if let Message::ToolResult(result) = &mut shot {
            result.content.push(Content::Image {
                data: "i".repeat(16 * 1024),
                mime_type: "image/png".into(),
            });
        }
        let mut messages = vec![
            user("look"),
            call,
            shot,
            tool_result("read", &"r".repeat(8_000)),
        ];
        let before = texts(&messages);
        assert_eq!(fit_tool_results(&mut messages, 6_000, false), None);
        assert_eq!(texts(&messages), before);
        assert!(messages.iter().map(estimate_tokens_json).sum::<usize>() > 6_000);
    }

    #[test]
    fn every_route_counts_an_image_at_what_it_sends() {
        let mut shot = tool_result("shot", "the screen");
        if let Message::ToolResult(result) = &mut shot {
            result.content.push(Content::Image {
                data: "i".repeat(100 * 1024),
                mime_type: "image/jpeg".into(),
            });
        }
        let messages = vec![
            user("find the button"),
            call_with(&["read"]),
            tool_result("read", &"r".repeat(8_000)),
            call_with(&["shot"]),
            shot,
            call_with(&["next"]),
            tool_result("next", "clicked"),
        ];
        let mut model = Model::openai_compat("ollama", "local-model", "", 16_384, 2_048);
        let kept = |model: &Model| {
            trim_indices_to_context_window(&messages, "", 16_384, 2_048, |message| {
                estimate_for(message, model)
            })
            .len()
        };
        let sent = |model: &Model| LocalTrim::for_model(model).request_estimate("", 0, &messages);

        // The note in place of the image, then the image itself: either way
        // the 100 KB of base64 does not push out the history before it.
        assert_eq!(kept(&model), messages.len());
        let omitted = sent(&model);
        model.supports_images = true;
        assert_eq!(kept(&model), messages.len());
        assert_eq!(
            sent(&model) - omitted,
            image_tokens(100 * 1024, true) - OMITTED_IMAGE_TOKENS
        );
        // A full-page capture costs more than an ordinary one.
        assert_eq!(image_tokens(200 * 1024, true), 3_200);
        // A multi-megabyte photo stops at the ceiling.
        assert_eq!(image_tokens(4 * 1024 * 1024, true), MAX_IMAGE_TOKENS);
        assert_eq!(image_tokens(256 * 1024, false), OMITTED_IMAGE_TOKENS);
        model.provider = "glm".into();
        assert_eq!(kept(&model), messages.len());
        assert!(fits_context_window(&messages, "", &model, 2_048));
        assert!(!fits_context_window(&messages, "", &model, 14_000));
    }

    #[test]
    fn tool_limit_fallback_is_one_plain_line() {
        let reply = tool_limit_fallback_reply();
        assert!(reply.starts_with(TURN_LIMIT_NOTE), "{reply}");
        assert!(!reply.contains('\n'), "{reply}");
        assert!(!reply.contains("Latest tool result"), "{reply}");
    }

    #[tokio::test]
    async fn hung_tool_returns_an_error_at_its_deadline() {
        struct HungTool;

        #[async_trait::async_trait]
        impl AgentTool for HungTool {
            fn name(&self) -> &str {
                "hung"
            }
            fn description(&self) -> &str {
                "fixture"
            }
            fn parameters(&self) -> Value {
                serde_json::json!({})
            }
            fn execute_timeout(&self, _: &Value) -> std::time::Duration {
                std::time::Duration::from_millis(5)
            }
            async fn execute(
                &self,
                _: &str,
                _: Value,
            ) -> std::result::Result<AgentToolResult, String> {
                std::future::pending().await
            }
        }

        let outcome = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            run_one(
                Some(Arc::new(HungTool)),
                None,
                "call".into(),
                "hung".into(),
                Value::Null,
                &tracing::Span::none(),
                |_, _| {},
            ),
        )
        .await
        .expect("tool deadline must return control to the loop");
        assert!(outcome.is_error);
        assert!(!outcome.terminate);
        assert!(outcome.content[0].as_text().unwrap().contains("exceeded"));
    }

    #[tokio::test]
    async fn a_file_is_kept_in_the_runs_store_or_reported_as_not_kept() {
        struct FileTool;

        #[async_trait::async_trait]
        impl AgentTool for FileTool {
            fn name(&self) -> &str {
                "export"
            }
            fn description(&self) -> &str {
                "fixture"
            }
            fn parameters(&self) -> Value {
                serde_json::json!({})
            }
            async fn execute(
                &self,
                _: &str,
                _: Value,
            ) -> std::result::Result<AgentToolResult, String> {
                Ok(AgentToolResult {
                    files: vec![crate::ToolFile {
                        name: "report.pdf".into(),
                        mime_type: "application/pdf".into(),
                        bytes: vec![1, 2, 3],
                    }],
                    ..Default::default()
                })
            }
        }

        let store = crate::artifacts::new_shared();
        for (artifacts, end) in [
            (None, "not kept, there is no room for it in this chat"),
            (Some(&store), "read artifact://"),
        ] {
            let outcome = run_one(
                Some(Arc::new(FileTool)),
                artifacts,
                "call".into(),
                "export".into(),
                Value::Null,
                &tracing::Span::none(),
                |_, _| {},
            )
            .await;
            let text = outcome.content[0].as_text().unwrap();
            assert!(text.contains("report.pdf") && text.contains(end), "{text}");
        }
        assert_eq!(store.lock().unwrap().list()[0].bytes, [1, 2, 3]);
    }

    #[test]
    fn the_openai_routes_and_small_windows_list_what_a_search_found() {
        let config = |model| {
            AgentConfig::new(model, "")
                .with_tools(crate::tools::default_tools())
                .with_tool_discovery(true)
        };
        let compat =
            |provider, url| ocean_protocol::Model::openai_compat(provider, "m", url, 65_536, 8_192);
        let mut small = compat("ollama", "http://127.0.0.1:11434/v1");
        small.context_window = 32_768;
        assert_eq!(tool_discovery(&config(small)), Discovery::Listed);
        for model in [
            ocean_protocol::Model::anthropic_claude_sonnet_4_6(),
            ocean_protocol::Model::gemini("gemini-4-pro", 1_000_000, 65_536),
            compat("deepseek", "https://api.deepseek.com"),
            compat("ollama", "http://127.0.0.1:11434/v1"),
        ] {
            assert_eq!(tool_discovery(&config(model)), Discovery::Called);
        }
        let waiting = match CALL_TOOL_ON_OPENAI {
            true => Discovery::Called,
            false => Discovery::Listed,
        };
        for model in [
            ocean_protocol::Model::codex("gpt-6.2", 272_000, 128_000),
            ocean_protocol::Model::openai_responses("gpt-6.2", "https://a.test", 272_000, 128_000),
        ] {
            assert_eq!(tool_discovery(&config(model)), waiting);
        }
    }

    #[test]
    fn a_blank_tool_search_uses_the_users_words() {
        let tool = |name: &str, description: &str| ocean_protocol::Tool {
            name: name.into(),
            description: description.into(),
            parameters: serde_json::json!({"type": "object"}),
        };
        let mut tools = vec![
            tool("send_email", "Send an email with this text to that person"),
            tool("desktop_screenshot", "Capture the whole screen"),
            tool("zz_plain", "Nothing alike"),
            tool("mcp__gh-x__run", "Go"),
        ];
        // Decoys that match two words of the request by name.
        tools.extend((0..12).map(|i| tool(&format!("browser_page_{i:02}"), "Web")));
        let catalog = SearchableTool::catalog(&tools, false);
        let search = |args: Value, request: &str| {
            let mut loaded = LoadedDynamicTools::default();
            search_dynamic_tools(&catalog, &mut loaded, &args, request).map(|text| {
                let json: Value = serde_json::from_str(&text).unwrap();
                (loaded.names, json)
            })
        };
        let request = "Open the browser page, use zz_plain, then call desktop_screenshot once.";
        for args in [
            serde_json::json!({}),
            Value::Null,
            serde_json::json!({"query": null}),
            serde_json::json!({"query": "  "}),
        ] {
            let (names, json) = search(args, request).expect("falls back to the request");
            // Tools the request names come first, over the decoys.
            assert_eq!(&names[..2], ["desktop_screenshot", "zz_plain"]);
            assert_eq!(names.len(), MAX_DYNAMIC_SEARCH_RESULTS);
            assert!(json["note"].as_str().unwrap().contains("was missing"));
            // The user's words are not copied into the durable result.
            assert_eq!(json["query"], "");
        }
        // Text Ocean puts before a long message does not hide the user's words.
        let framed = format!("{} {request}", "browser goal ".repeat(1_000));
        let (names, _) = search(serde_json::json!({}), &framed).unwrap();
        assert_eq!(&names[..2], ["desktop_screenshot", "zz_plain"]);
        // A name with a hyphen, as MCP servers may have.
        let (names, _) = search(serde_json::json!({}), "run mcp__gh-x__run now").unwrap();
        assert_eq!(names, ["mcp__gh-x__run"]);
        // Short words do not match every description.
        let (names, _) = search(serde_json::json!({}), "to an it: capture").unwrap();
        assert_eq!(names, ["desktop_screenshot"]);

        // A real query ignores the request and carries no note.
        let (names, json) = search(serde_json::json!({"query": "email"}), request).unwrap();
        assert_eq!(names, ["send_email"]);
        assert!(json.get("note").is_none());

        // Nothing to go on, or a wrong type: an error that shows the shape.
        for (args, request) in [
            (serde_json::json!({}), "b"),
            (serde_json::json!({}), ""),
            (serde_json::json!({"query": 5}), request),
        ] {
            let error = search(args, request).unwrap_err();
            assert!(error.contains(r#"{"query":"browser"}"#), "{error}");
        }
    }

    #[test]
    fn dynamic_tool_search_is_deterministic_and_enforces_both_caps() {
        let tools: Vec<ocean_protocol::Tool> = (0..20)
            .map(|index| ocean_protocol::Tool {
                name: format!("tool{index:02}"),
                description: "common capability".into(),
                parameters: serde_json::json!({"type": "object"}),
            })
            .collect();
        let mut loaded = LoadedDynamicTools::default();
        let catalog = SearchableTool::catalog(&tools, false);
        let result = search_dynamic_tools(
            &catalog,
            &mut loaded,
            &serde_json::json!({"query": "tool"}),
            "",
        )
        .expect("search succeeds");
        let json: Value = serde_json::from_str(&result).expect("JSON result");
        let matches = json["matches"].as_array().expect("matches");
        let names: Vec<&str> = matches
            .iter()
            .map(|entry| entry["name"].as_str().expect("name"))
            .collect();
        assert!(
            matches
                .iter()
                .all(|entry| entry.get("description").is_none()),
            "durable search results retain names, never schema descriptions"
        );
        assert_eq!(
            names,
            vec!["tool00", "tool01", "tool02", "tool03", "tool04", "tool05", "tool06", "tool07"],
            "equal-score search results use name order and stop at eight"
        );

        for index in 8..20 {
            let _ = search_dynamic_tools(
                &catalog,
                &mut loaded,
                &serde_json::json!({"query": format!("tool{index:02}")}),
                "",
            )
            .expect("exact-name search succeeds");
        }
        assert_eq!(
            loaded.names.len(),
            MAX_DYNAMIC_TOOLS,
            "loaded registry is capped at 16"
        );
        assert!(
            loaded.entries.contains_key("tool19"),
            "a named match swaps out the least recently used tool"
        );
    }

    #[test]
    fn kimi_full_list_swaps_a_tool_and_the_rebuilt_list_matches_the_live_one() {
        let tools: Vec<ocean_protocol::Tool> = (0..20)
            .map(|index| ocean_protocol::Tool {
                name: format!("tool{index:02}"),
                description: "capability".into(),
                parameters: serde_json::json!({"type": "object"}),
            })
            .collect();
        let catalog = SearchableTool::catalog(&tools, false);
        let mut live = LoadedDynamicTools::default();
        let mut messages = vec![Message::user_text("start")];
        let queries: Vec<String> = (0..16)
            .map(|index| format!("tool{index:02}"))
            .chain(std::iter::once("tool19".to_string()))
            .collect();
        for (round, query) in queries.iter().enumerate() {
            if query.as_str() == "tool19" {
                assert!(
                    !live.entries.contains_key("tool19"),
                    "premise: not loaded yet"
                );
                assert_eq!(
                    live.names.len(),
                    MAX_DYNAMIC_TOOLS,
                    "premise: the list is full"
                );
            }
            let text = search_dynamic_tools(
                &catalog,
                &mut live,
                &serde_json::json!({"query": query}),
                "",
            )
            .expect("search succeeds");
            let id = format!("search-{round}");
            messages.push(Message::Assistant(AssistantMessage {
                content: vec![Content::ToolCall {
                    id: id.clone(),
                    name: DYNAMIC_SEARCH_TOOL.into(),
                    arguments: serde_json::json!({"query": query}),
                    thought_signature: None,
                }],
                api: "openai-completions".into(),
                provider: "kimi".into(),
                model: "kimi-k3.1-pro".into(),
                usage: Usage::default(),
                stop_reason: StopReason::ToolUse,
                error_message: None,
                native_run: None,
                timestamp: 0,
            }));
            messages.push(Message::ToolResult(ToolResultMessage {
                tool_call_id: id,
                tool_name: DYNAMIC_SEARCH_TOOL.into(),
                content: vec![Content::text(text)],
                is_error: false,
                timestamp: 0,
            }));
        }
        assert!(
            live.entries.contains_key("tool19"),
            "the new tool loads in place of an idle one"
        );
        assert_eq!(live.names.len(), MAX_DYNAMIC_TOOLS);

        let rebuilt = reconstruct_loaded_dynamic_tools(&messages, &tools, Searched::ByKimi);
        assert_eq!(
            rebuilt.names, live.names,
            "the rebuilt list matches the live list"
        );
        let declared = |loaded: &LoadedDynamicTools| {
            dynamic_declarations_for_messages(&messages, loaded, &tools)
                .iter()
                .map(|declaration| {
                    let names: Vec<String> = declaration
                        .tools
                        .iter()
                        .map(|tool| tool.name.clone())
                        .collect();
                    (declaration.before_message, names)
                })
                .collect::<Vec<_>>()
        };
        let offered: Vec<String> = declared(&live)
            .into_iter()
            .flat_map(|(_, names)| names)
            .collect();
        let mut expected = live.names.clone();
        expected.sort();
        let mut offered_sorted = offered.clone();
        offered_sorted.sort();
        assert_eq!(
            offered_sorted, expected,
            "each loaded tool is declared once, and only those"
        );
        assert!(offered.contains(&"tool19".to_string()));
        assert_eq!(declared(&rebuilt), declared(&live));
    }

    #[test]
    fn a_full_tool_list_makes_room_for_a_new_match() {
        let tool = |name: String, size: usize| ocean_protocol::Tool {
            name,
            description: "x".repeat(size),
            parameters: serde_json::json!({"type": "object"}),
        };
        let search = |catalog: &[SearchableTool], loaded: &mut LoadedDynamicTools, query: &str| {
            let args = serde_json::json!({ "query": query });
            let text = search_dynamic_tools(catalog, loaded, &args, "").unwrap();
            serde_json::from_str::<Value>(&text).unwrap()
        };
        let mut tools: Vec<_> = ["alpha", "beta", "gamma"]
            .iter()
            .flat_map(|group| (0..8).map(move |i| format!("{group}_{i}")))
            .map(|name| tool(name, 1))
            .collect();
        tools.push(tool("navigate".into(), 1));
        let catalog = SearchableTool::catalog(&tools, false);
        let mut loaded = LoadedDynamicTools::default();
        assert!(search(&catalog, &mut loaded, "alpha")["unloaded"].is_null());
        assert!(search(&catalog, &mut loaded, "beta")["unloaded"].is_null());
        assert_eq!(loaded.names.len(), MAX_DYNAMIC_TOOLS);

        // alpha_7 is the weakest match of the older search, but it was called.
        loaded.touch("alpha_7");
        let json = search(&catalog, &mut loaded, "navigate");
        assert_eq!(json["matches"][0]["loaded"], true);
        assert_eq!(json["unloaded"], serde_json::json!(["alpha_6"]));
        assert_eq!(json["loaded_count"], MAX_DYNAMIC_TOOLS);
        assert_eq!(json["excluded_count"], 0);
        assert_eq!(loaded.names.last().unwrap(), "navigate");

        // Tools found again count as used, so a full list of new ones leaves them.
        assert!(search(&catalog, &mut loaded, "beta")["unloaded"].is_null());
        let json = search(&catalog, &mut loaded, "gamma");
        assert_eq!(json["excluded_count"], 0);
        assert_eq!(json["unloaded"].as_array().unwrap().len(), 8);
        let expected: Vec<_> = tools[8..24].iter().map(|tool| tool.name.clone()).collect();
        assert_eq!(loaded.names, expected);
        assert_eq!(loaded.entries.len(), expected.len());
        let bytes: usize = loaded.entries.values().map(|e| e.schema_bytes).sum();
        assert_eq!(loaded.schema_bytes, bytes);

        // A tool asked for by its full name comes in alone: the others that share
        // a word with it are weak matches and push nothing out.
        let json = search(&catalog, &mut loaded, "alpha_3");
        assert_eq!(json["unloaded"], serde_json::json!(["beta_7"]));
        assert_eq!(json["matches"][0]["loaded"], true);
        assert_eq!(json["matches"][1]["excluded_reason"], "tool_limit");

        // The byte budget makes room too, but not by dropping tools in vain.
        let kib = 1024;
        let mut tools: Vec<_> = (0..4)
            .map(|i| tool(format!("big_{i}"), 120 * kib))
            .collect();
        tools.push(tool("other".into(), 60 * kib));
        tools.push(tool("huge".into(), 200 * kib));
        let catalog = SearchableTool::catalog(&tools, false);
        let mut loaded = LoadedDynamicTools::default();
        search(&catalog, &mut loaded, "big");
        let json = search(&catalog, &mut loaded, "huge");
        assert_eq!(json["matches"][0]["excluded_reason"], "schema_too_large");
        assert!(json["unloaded"].is_null());
        let json = search(&catalog, &mut loaded, "other");
        assert_eq!(json["unloaded"], serde_json::json!(["big_3"]));
        assert_eq!(loaded.names, ["big_0", "big_1", "big_2", "other"]);
    }

    #[test]
    fn oversized_single_schema_is_excluded_as_schema_too_large() {
        // TASK-17 review follow-up: a schema past the 128-KiB per-tool cap is
        // rejected with its own reason even when the registry and the 512-KiB
        // declaration budget both have room.
        let tools = vec![ocean_protocol::Tool {
            name: "oversized".into(),
            description: "x".repeat(MAX_DYNAMIC_TOOL_SCHEMA_BYTES + 1),
            parameters: serde_json::json!({"type": "object"}),
        }];
        let mut loaded = LoadedDynamicTools::default();
        let catalog = SearchableTool::catalog(&tools, false);
        let result = search_dynamic_tools(
            &catalog,
            &mut loaded,
            &serde_json::json!({"query": "oversized"}),
            "",
        )
        .expect("search succeeds");
        let json: Value = serde_json::from_str(&result).expect("JSON result");
        let entry = &json["matches"].as_array().expect("matches")[0];
        assert_eq!(entry["name"], "oversized");
        assert_eq!(entry["loaded"], false);
        assert_eq!(entry["excluded_reason"], "schema_too_large");
        assert_eq!(json["excluded_count"], 1);
        assert!(
            loaded.names.is_empty(),
            "rejected schema must not enter the registry"
        );
    }

    #[test]
    fn dynamic_tool_search_enforces_the_512_kib_schema_budget() {
        let tools: Vec<ocean_protocol::Tool> = (0..8)
            .map(|index| ocean_protocol::Tool {
                name: format!("large{index:02}"),
                description: "x".repeat(120_000),
                parameters: serde_json::json!({"type": "object"}),
            })
            .collect();
        let mut loaded = LoadedDynamicTools::default();
        let catalog = SearchableTool::catalog(&tools, false);
        search_dynamic_tools(
            &catalog,
            &mut loaded,
            &serde_json::json!({"query": "large"}),
            "",
        )
        .expect("bounded search succeeds");
        let bytes = tools
            .iter()
            .filter(|tool| loaded.entries.contains_key(&tool.name))
            .map(|tool| serde_json::to_vec(tool).expect("schema serializes").len())
            .sum::<usize>();
        assert!(bytes <= MAX_DYNAMIC_DECLARATION_BYTES);
        assert_eq!(
            loaded.names.len(),
            4,
            "the fifth 120-KiB schema exceeds 512 KiB"
        );

        // TASK-17: byte-budget rejections are explicit in the same result.
        let result = search_dynamic_tools(
            &catalog,
            &mut loaded,
            &serde_json::json!({"query": "large"}),
            "",
        )
        .expect("post-budget search succeeds");
        let json: Value = serde_json::from_str(&result).expect("JSON result");
        let excluded: Vec<&str> = json["matches"]
            .as_array()
            .expect("matches")
            .iter()
            .filter(|entry| entry["loaded"] == false)
            .map(|entry| entry["excluded_reason"].as_str().expect("reason"))
            .collect();
        assert!(
            excluded.iter().all(|reason| *reason == "byte_budget"),
            "budget-rejected schemas carry the byte_budget reason, got {excluded:?}"
        );
        assert_eq!(
            json["excluded_count"].as_u64().expect("excluded_count") as usize,
            excluded.len()
        );
    }

    #[test]
    fn compacted_search_result_falls_back_immediately_before_surviving_call() {
        let tools = vec![ocean_protocol::Tool {
            name: "echo".into(),
            description: "echo".into(),
            parameters: serde_json::json!({"type": "object"}),
        }];
        let mut messages = vec![
            Message::user_text("old turn"),
            Message::Assistant(AssistantMessage {
                content: vec![Content::ToolCall {
                    id: "echo-1".into(),
                    name: "echo".into(),
                    arguments: serde_json::json!({}),
                    thought_signature: None,
                }],
                api: "openai-completions".into(),
                provider: "kimi".into(),
                model: "kimi-k3.1-pro".into(),
                usage: Usage::default(),
                stop_reason: StopReason::ToolUse,
                error_message: None,
                native_run: None,
                timestamp: 0,
            }),
            Message::ToolResult(ToolResultMessage {
                tool_call_id: "echo-1".into(),
                tool_name: "echo".into(),
                content: vec![Content::text("ok")],
                is_error: false,
                timestamp: 0,
            }),
            Message::user_text("resumed"),
        ];
        let loaded = reconstruct_loaded_dynamic_tools(&messages, &tools, Searched::ByKimi);
        let declarations = dynamic_declarations_for_messages(&messages, &loaded, &tools);
        assert_eq!(loaded.names, vec!["echo"]);
        assert_eq!(declarations.len(), 1);
        assert_eq!(declarations[0].before_message, 1);
        assert_eq!(declarations[0].tools[0].name, "echo");

        let Message::ToolResult(result) = &mut messages[2] else {
            unreachable!();
        };
        result.is_error = true;
        assert!(
            reconstruct_loaded_dynamic_tools(&messages, &tools, Searched::ByKimi)
                .names
                .is_empty()
        );
    }

    #[test]
    fn excluded_and_other_route_matches_never_reconstruct_as_loaded() {
        // TASK-17 follow-up: the persisted result shape now carries
        // loaded:false exclusion entries. Resume/reconstruction must treat
        // them as *not loaded* — execution authority stays with the budget
        // that excluded them, never with the durable transcript record.
        let tool = |name: &str| ocean_protocol::Tool {
            name: name.into(),
            description: "cap".into(),
            parameters: serde_json::json!({"type": "object"}),
        };
        let tools = vec![tool("kept"), tool("rejected")];
        let search_result = serde_json::json!({
            "query": "cap",
            "matches": [
                {"name": "kept", "loaded": true, "already_loaded": false},
                {"name": "rejected", "loaded": false, "excluded_reason": "tool_limit"}
            ],
            "loaded_count": 1,
            "loaded_limit": MAX_DYNAMIC_TOOLS,
            "excluded_count": 1
        });
        let mut messages = vec![
            Message::user_text("turn"),
            Message::Assistant(AssistantMessage {
                content: vec![Content::ToolCall {
                    id: "search-1".into(),
                    name: DYNAMIC_SEARCH_TOOL.into(),
                    arguments: serde_json::json!({"query": "cap"}),
                    thought_signature: None,
                }],
                api: "openai-completions".into(),
                provider: "kimi".into(),
                model: "kimi-k3".into(),
                usage: Usage::default(),
                stop_reason: StopReason::ToolUse,
                error_message: None,
                native_run: None,
                timestamp: 0,
            }),
            Message::ToolResult(ToolResultMessage {
                tool_call_id: "search-1".into(),
                tool_name: DYNAMIC_SEARCH_TOOL.into(),
                content: vec![Content::text(search_result.to_string())],
                is_error: false,
                timestamp: 0,
            }),
            Message::user_text("resumed"),
        ];
        let Message::Assistant(mut standard_search) = messages[1].clone() else {
            unreachable!();
        };
        standard_search.provider = "anthropic".into();
        let Message::ToolResult(mut standard_result) = messages[2].clone() else {
            unreachable!();
        };
        standard_result.content = vec![Content::text(
            serde_json::json!({"matches": [{"name": "rejected", "loaded": true}]}).to_string(),
        )];
        messages.extend([
            Message::Assistant(standard_search),
            Message::ToolResult(standard_result),
            Message::user_text("resumed on Kimi"),
        ]);
        let loaded = reconstruct_loaded_dynamic_tools(&messages, &tools, Searched::ByKimi);
        assert_eq!(
            loaded.names,
            vec!["kept"],
            "an excluded match must stay unloaded even if another route loaded it under the same call ID"
        );
        let declarations = dynamic_declarations_for_messages(&messages, &loaded, &tools);
        assert_eq!(declarations.len(), 1);
        assert_eq!(
            declarations[0]
                .tools
                .iter()
                .map(|tool| tool.name.as_str())
                .collect::<Vec<_>>(),
            vec!["kept"],
            "no declaration may be emitted for an excluded match"
        );
    }

    struct TerminalDoneProvider {
        calls: AtomicUsize,
        first_total_tokens: u64,
        second_total_tokens: u64,
    }

    #[async_trait]
    impl Provider for TerminalDoneProvider {
        async fn stream(
            &self,
            _model: &Model,
            _context: &Context,
            _options: &StreamOptions,
        ) -> ocean_protocol::Result<AssistantMessageEventStream> {
            let round = self.calls.fetch_add(1, Ordering::SeqCst);
            let message = |content, stop, total_tokens: u64| AssistantMessage {
                content,
                api: "test".into(),
                provider: "test".into(),
                model: "test".into(),
                usage: Usage {
                    input: total_tokens.saturating_sub(10),
                    output: 10,
                    total_tokens,
                    ..Usage::default()
                },
                stop_reason: stop,
                error_message: None,
                native_run: None,
                timestamp: ocean_protocol::now_ms(),
            };
            let events = if round == 0 {
                vec![AssistantMessageEvent::Done {
                    reason: StopReason::ToolUse,
                    message: message(
                        vec![Content::ToolCall {
                            id: "call-terminal-done".into(),
                            name: "missing_tool".into(),
                            arguments: serde_json::json!({}),
                            thought_signature: None,
                        }],
                        StopReason::ToolUse,
                        self.first_total_tokens,
                    ),
                }]
            } else {
                vec![AssistantMessageEvent::Done {
                    reason: StopReason::Stop,
                    message: message(
                        vec![Content::text("final answer after tool result")],
                        StopReason::Stop,
                        self.second_total_tokens,
                    ),
                }]
            };
            Ok(Box::pin(stream::iter(events.into_iter().map(Ok))))
        }
    }

    #[tokio::test]
    async fn terminal_done_text_after_tool_result_is_emitted_as_text_delta() {
        let cfg = AgentConfig::new(Model::anthropic_claude_sonnet_4_6(), "test")
            .with_session_id("sess-terminal-done")
            .with_provider(Arc::new(TerminalDoneProvider {
                calls: AtomicUsize::default(),
                first_total_tokens: 100,
                second_total_tokens: 140,
            }))
            .with_max_turns(4);
        let (tx, mut rx) = mpsc::unbounded_channel();

        let run = run_agent(&cfg, user("use a tool then answer"), Some(tx))
            .await
            .expect("run should finish");

        assert!(matches!(run.messages.last(), Some(Message::Assistant(a))
            if a.content.iter().any(|c| c.as_text() == Some("final answer after tool result"))));

        assert_eq!(
            run.context_tokens, 140,
            "context occupancy must be the final round, not the 240-token sum"
        );
        assert_eq!(run.usage.total_tokens, 240);

        let mut deltas = Vec::new();
        let mut checkpoints = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            match ev {
                AgentEvent::TextDelta { delta, .. } => deltas.push(delta),
                AgentEvent::TurnCheckpoint { messages, .. } => checkpoints.push(messages),
                _ => {}
            }
        }
        assert!(
            deltas
                .iter()
                .any(|delta| delta == "final answer after tool result"),
            "terminal assistant text must be surfaced as TextDelta for SSE clients; got {deltas:?}"
        );
        assert_eq!(checkpoints.len(), 2, "one checkpoint per completed round");
        assert_eq!(
            checkpoints[0].len(),
            2,
            "tool round checkpoint must pair assistant call + result"
        );
        assert!(matches!(checkpoints[0][0], Message::Assistant(_)));
        assert!(matches!(checkpoints[0][1], Message::ToolResult(_)));
        assert_eq!(
            checkpoints[1].len(),
            1,
            "final text round is one assistant checkpoint"
        );
    }

    #[tokio::test]
    async fn each_answered_request_is_measured_before_its_checkpoint() {
        let cfg = AgentConfig::new(Model::anthropic_claude_sonnet_4_6(), "test")
            .with_provider(Arc::new(TerminalDoneProvider {
                calls: AtomicUsize::default(),
                first_total_tokens: 100,
                second_total_tokens: 140,
            }))
            .with_max_turns(4);
        let (tx, mut rx) = mpsc::unbounded_channel();
        run_agent(&cfg, user("use a tool then answer"), Some(tx))
            .await
            .expect("run should finish");

        let mut order = Vec::new();
        while let Ok(event) = rx.try_recv() {
            match event {
                AgentEvent::RequestMeasured { request, .. } => order.push(Some(request)),
                AgentEvent::TurnCheckpoint { .. } => order.push(None),
                _ => {}
            }
        }
        let [Some(first), None, Some(second), None] = order.as_slice() else {
            panic!("one measure before each checkpoint, got {order:?}");
        };
        assert_eq!(
            (first.usage.total_tokens, second.usage.total_tokens),
            (100, 140)
        );
        assert_eq!((first.messages_sent, second.messages_sent), (1, 3));
        assert_eq!(first.messages.conversation, "use a tool then answer".len());
        assert_eq!(second.messages.conversation, first.messages.conversation);
        assert_eq!(first.messages.tool_use, 0);
        assert!(
            second.messages.tool_use > "missing_tool".len(),
            "{second:?}"
        );
    }

    #[tokio::test]
    async fn a_measure_says_how_much_history_was_left_out() {
        let mut model = Model::anthropic_claude_sonnet_4_6();
        model.context_window = 8_000;
        model.max_tokens = 1_000;
        let cfg = AgentConfig::new(model, "test")
            .with_provider(Arc::new(TimedNativeProvider(vec![(0, native_done())])));
        let history = (0..40)
            .map(|_| Message::user_text("x".repeat(2_000)))
            .collect();
        let (tx, mut rx) = mpsc::unbounded_channel();
        run_agent_with_history(&cfg, history, Some(tx))
            .await
            .expect("run should finish");
        let request = std::iter::from_fn(|| rx.try_recv().ok())
            .find_map(|event| match event {
                AgentEvent::RequestMeasured { request, .. } => Some(request),
                _ => None,
            })
            .expect("the request is measured");
        assert_eq!(request.messages_total, 40);
        assert!((1..20).contains(&request.messages_sent), "{request:?}");
        assert_eq!(
            request.messages.conversation,
            request.messages_sent * 2_000,
            "only what was sent counts"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_native_cli_request_is_not_measured() {
        for native in [true, false] {
            let (result, events) = timed_native(vec![(0, native_done())], None, native).await;
            result.expect("run should finish");
            let measured = events
                .iter()
                .any(|event| matches!(event, AgentEvent::RequestMeasured { .. }));
            assert_eq!(measured, !native);
        }
    }

    /// Begins a run whose program did not get three messages.
    struct LeavesOut(std::sync::Mutex<usize>);

    #[async_trait]
    impl Provider for LeavesOut {
        async fn stream(
            &self,
            _: &Model,
            context: &Context,
            options: &StreamOptions,
        ) -> ocean_protocol::Result<AssistantMessageEventStream> {
            *self.0.lock().unwrap() = context.messages.len();
            let run = ocean_protocol::native_run::NativeRun {
                removed_messages: 3,
                ..Default::default()
            };
            options.native_run.as_ref().unwrap().begin(run);
            let events = [AssistantMessageEvent::NativeRun, native_done()];
            Ok(Box::pin(stream::iter(events.map(Ok))))
        }
    }

    #[tokio::test]
    async fn a_native_run_says_once_what_was_left_out_and_nothing_goes_before() {
        let mut model = Model::anthropic_claude_sonnet_4_6();
        (model.api, model.provider) = ("native-cli".into(), "grok".into());
        (model.context_window, model.max_tokens) = (8_000, 1_000);
        let program = Arc::new(LeavesOut(std::sync::Mutex::new(0)));
        let mut cfg = AgentConfig::new(model, "test").with_provider(program.clone());
        cfg.stream_options.native_run = Some(NativeRunLog::default());
        let history = (0..40).map(|_| Message::user_text("x".repeat(2_000)));
        let (tx, mut rx) = mpsc::unbounded_channel();
        let run = run_agent_with_history(&cfg, history.collect(), Some(tx)).await;
        run.expect("run should finish");
        let got = *program.0.lock().unwrap();
        assert_eq!(got, 40, "whoever fits the text to the program counts it");
        let notices = std::iter::from_fn(|| rx.try_recv().ok()).filter_map(|event| match event {
            AgentEvent::Notice { message, .. } => Some(message),
            _ => None,
        });
        assert_eq!(
            notices.collect::<Vec<_>>(),
            ["3 older messages left out: this chat is longer than grok reads at once"]
        );
    }

    struct TimedNativeProvider(Vec<(u64, AssistantMessageEvent)>);

    #[async_trait]
    impl Provider for TimedNativeProvider {
        async fn stream(
            &self,
            _: &Model,
            _: &Context,
            _: &StreamOptions,
        ) -> ocean_protocol::Result<AssistantMessageEventStream> {
            Ok(Box::pin(
                stream::iter(self.0.clone())
                    .then(|(secs, event)| async move {
                        tokio::time::sleep(std::time::Duration::from_secs(secs)).await;
                        Ok(event)
                    })
                    .chain(stream::pending()),
            ))
        }
    }

    fn native_start(id: &str) -> AssistantMessageEvent {
        AssistantMessageEvent::NativeToolStart {
            id: id.into(),
            name: "command".into(),
            arguments: serde_json::json!({}),
        }
    }

    fn native_end(id: &str) -> AssistantMessageEvent {
        AssistantMessageEvent::NativeToolEnd {
            id: id.into(),
            name: "command".into(),
            is_error: false,
        }
    }

    fn native_done() -> AssistantMessageEvent {
        AssistantMessageEvent::Done {
            reason: StopReason::Stop,
            message: AssistantMessage {
                content: vec![Content::text("done")],
                api: "native-cli".into(),
                provider: "test".into(),
                model: "test".into(),
                usage: Usage::default(),
                stop_reason: StopReason::Stop,
                error_message: None,
                native_run: None,
                timestamp: 0,
            },
        }
    }

    async fn timed_native(
        steps: Vec<(u64, AssistantMessageEvent)>,
        timeout: Option<u32>,
        native: bool,
    ) -> (Result<AgentRun>, Vec<AgentEvent>) {
        let mut model = Model::anthropic_claude_sonnet_4_6();
        if native {
            model.api = "native-cli".into();
        }
        let config = AgentConfig::new(model, "test")
            .with_provider(Arc::new(TimedNativeProvider(steps)))
            .with_turn_timeout_secs(timeout);
        let (tx, mut rx) = mpsc::unbounded_channel();
        let result = run_agent(&config, user("hi"), Some(tx)).await;
        let mut events = vec![];
        while let Ok(event) = rx.try_recv() {
            events.push(event);
        }
        (result, events)
    }

    #[tokio::test(start_paused = true)]
    async fn native_single_silent_command_survives_idle_stall() {
        let (result, _) = timed_native(
            vec![
                (0, AssistantMessageEvent::NativeRun),
                (0, native_start("tool")),
                (300, native_end("tool")),
                (0, native_done()),
            ],
            None,
            true,
        )
        .await;
        result.expect("five-minute silent command must finish");
    }

    #[tokio::test(start_paused = true)]
    async fn native_forty_minute_turn_outlasts_http_default() {
        let mut steps = vec![(0, AssistantMessageEvent::NativeRun)];
        for n in 0..40 {
            let id = format!("tool-{n}");
            steps.extend([(0, native_start(&id)), (60, native_end(&id))]);
        }
        steps.push((0, native_done()));
        timed_native(steps, None, true)
            .await
            .0
            .expect("40-minute delegation must finish without config");
    }

    #[tokio::test(start_paused = true)]
    async fn native_heartbeats_prevent_idle_stall() {
        let mut steps = vec![(0, AssistantMessageEvent::NativeRun)];
        for _ in 0..5 {
            steps.push((
                60,
                AssistantMessageEvent::NativeProgress {
                    usage: Usage::default(),
                },
            ));
        }
        steps.push((0, native_done()));
        timed_native(steps, None, true)
            .await
            .0
            .expect("heartbeats must keep delegation alive");
    }

    #[tokio::test(start_paused = true)]
    async fn native_quiet_model_request_between_steps_finishes() {
        let started = tokio::time::Instant::now();
        timed_native(
            vec![
                (0, AssistantMessageEvent::NativeRun),
                (0, native_start("first")),
                (0, native_end("first")),
                (300, native_start("second")),
                (0, native_end("second")),
                (0, native_done()),
            ],
            None,
            true,
        )
        .await
        .0
        .expect("a CLI that is quiet for five minutes between steps must finish");
        assert_eq!(started.elapsed().as_secs(), 300);
    }

    #[tokio::test(start_paused = true)]
    async fn native_silence_without_open_command_still_stalls() {
        for steps in [
            vec![(0, AssistantMessageEvent::NativeRun)],
            vec![
                (0, AssistantMessageEvent::NativeRun),
                (0, native_start("tool")),
                (300, native_end("tool")),
            ],
        ] {
            let started = tokio::time::Instant::now();
            let duration = if steps.len() == 1 { 600 } else { 900 };
            assert!(matches!(
                timed_native(steps, None, true).await.0,
                Err(AgentError::IdleTimeout { secs: 600 })
            ));
            assert_eq!(started.elapsed().as_secs(), duration);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn native_override_names_delegated_ceiling_and_retains_usage() {
        let (result, events) = timed_native(
            vec![
                (0, AssistantMessageEvent::NativeRun),
                (
                    0,
                    AssistantMessageEvent::NativeProgress {
                        usage: Usage {
                            input: 12,
                            output: 3,
                            ..Default::default()
                        },
                    },
                ),
                (0, native_start("tool")),
            ],
            Some(5),
            true,
        )
        .await;
        let error = result
            .err()
            .expect("explicit ceiling must apply even during a command");
        assert!(matches!(error, AgentError::NativeTimeout { secs: 5 }));
        assert!(error.to_string().contains("delegated native CLI turn"));
        assert!(error.to_string().contains("provider_round_timeout_secs"));
        assert!(events.iter().any(|event| matches!(event, AgentEvent::NativeUsage { usage, .. } if usage.input == 12 && usage.output == 3)));
    }

    /// A message sent into the turn starts the program again, which knows nothing of the
    /// first run.
    #[test]
    fn a_later_round_reads_what_a_native_run_did() {
        let AssistantMessageEvent::Done { mut message, .. } = native_done() else {
            unreachable!()
        };
        let run = serde_json::json!({"end": "finished", "steps": [
            {"tool": "edit", "arguments": {"path": "a.rs"}, "state": "ok"}
        ]});
        message.native_run = serde_json::from_value(run).unwrap();
        let rows = [Message::Assistant(message)];
        let sent = ProviderOverrides::default().provider_messages(&rows, &[0]);
        let sent = serde_json::to_string(&sent).unwrap();
        assert!(sent.contains("- edit: a.rs"), "{sent}");
        assert!(!sent.contains("native_run"), "{sent}");
    }

    /// A turn that goes on after another route finds its own first row again, also where a
    /// native run took many of its rounds.
    #[test]
    fn the_rounds_of_a_turn_count_the_steps_of_a_native_run() {
        let AssistantMessageEvent::Done { message: reply, .. } = native_done() else {
            unreachable!()
        };
        let step = serde_json::json!({"tool": "edit", "state": "ok"});
        let run = serde_json::json!({"end": "finished", "steps": vec![step; 9]});
        let mut run_of_ten = reply.clone();
        run_of_ten.native_run = serde_json::from_value(run).unwrap();
        let rows = [
            Message::Assistant(reply.clone()),
            Message::user_text("go"),
            Message::Assistant(run_of_ten),
            Message::Assistant(reply),
        ];
        let mut config = AgentConfig::new(Model::anthropic_claude_sonnet_4_6(), "test");
        for (limit, rounds, first) in [(Some(80), 11, 2), (Some(80), 1, 3), (None, 2, 2)] {
            config.stream_options.native_cli_steps = limit;
            config.rounds_done = rounds;
            assert_eq!(first_row_of(&config, &rows), first, "{limit:?} {rounds}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_native_run_total_is_not_a_context_reading() {
        let AssistantMessageEvent::Done {
            reason,
            mut message,
        } = native_done()
        else {
            unreachable!()
        };
        message.usage = usage(1_500_000, 4_000);
        let done = AssistantMessageEvent::Done { reason, message };
        let run = timed_native(vec![(0, done)], None, true).await.0.unwrap();
        assert_eq!(run.usage.total_tokens, 1_504_000);
        assert_eq!(run.context_tokens, 0);
    }

    #[tokio::test(start_paused = true)]
    async fn http_round_keeps_thirty_minute_ceiling() {
        assert!(matches!(
            timed_native(vec![], None, false).await.0,
            Err(AgentError::IdleTimeout { secs: 120 })
        ));
        let mut steps = vec![(
            0,
            AssistantMessageEvent::TextDelta {
                content_index: 0,
                delta: "working".into(),
            },
        )];
        for _ in 0..40 {
            steps.push((60, AssistantMessageEvent::Start));
        }
        assert!(matches!(
            timed_native(steps, None, false).await.0,
            Err(AgentError::Timeout { secs: 1800 })
        ));
    }

    /// Scripted provider that stalls silently or after a delta, or answers.
    #[derive(Clone, Copy)]
    enum HangStep {
        Hang,
        TextThenHang,
        ThinkingThenHang,
        Answer,
    }

    struct HangProvider {
        calls: AtomicUsize,
        steps: Vec<HangStep>,
    }

    #[async_trait]
    impl Provider for HangProvider {
        async fn stream(
            &self,
            _model: &Model,
            _context: &Context,
            _options: &StreamOptions,
        ) -> ocean_protocol::Result<AssistantMessageEventStream> {
            let n = self.calls.fetch_add(1, Ordering::SeqCst);
            let step = self.steps[n.min(self.steps.len() - 1)];
            let message = |text: &str| AssistantMessage {
                content: vec![Content::text(text)],
                api: "test".into(),
                provider: "test".into(),
                model: "test".into(),
                usage: Usage::default(),
                stop_reason: StopReason::Stop,
                error_message: None,
                native_run: None,
                timestamp: ocean_protocol::now_ms(),
            };
            Ok(match step {
                HangStep::Hang => Box::pin(stream::pending()),
                HangStep::TextThenHang => Box::pin(
                    stream::iter(vec![Ok(AssistantMessageEvent::TextDelta {
                        content_index: 0,
                        delta: "partial".into(),
                    })])
                    .chain(stream::pending()),
                ),
                HangStep::ThinkingThenHang => Box::pin(
                    stream::once(async {
                        Ok(AssistantMessageEvent::ThinkingDelta {
                            content_index: 0,
                            delta: "thinking".into(),
                        })
                    })
                    .chain(stream::pending()),
                ),
                HangStep::Answer => Box::pin(stream::once(async move {
                    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                    Ok(AssistantMessageEvent::Done {
                        reason: StopReason::Stop,
                        message: message("answer"),
                    })
                })),
            })
        }
    }

    async fn run_hang(steps: Vec<HangStep>) -> (Result<AgentRun>, usize, Vec<AgentEvent>) {
        let provider = Arc::new(HangProvider {
            calls: AtomicUsize::default(),
            steps,
        });
        let cfg = AgentConfig::new(Model::anthropic_claude_sonnet_4_6(), "test")
            .with_session_id("sess-hang")
            .with_provider(provider.clone())
            .with_turn_timeout_secs(Some(1))
            .with_max_turns(2);
        let (tx, mut rx) = mpsc::unbounded_channel();
        let out = run_agent(&cfg, user("hi"), Some(tx)).await;
        let mut events = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            events.push(ev);
        }
        (out, provider.calls.load(Ordering::SeqCst), events)
    }

    #[tokio::test]
    async fn silent_hang_is_retried_once_then_turn_completes() {
        let (out, calls, events) = run_hang(vec![HangStep::Hang, HangStep::Answer]).await;
        out.expect("second attempt should complete the turn");
        assert_eq!(calls, 2);
        assert!(events.iter().any(|e| matches!(
            e,
            AgentEvent::ProviderRetrying { reason, .. } if reason == "provider total ceiling"
        )));
    }

    #[tokio::test]
    async fn silent_hang_twice_fails_with_timeout() {
        let (out, calls, _) = run_hang(vec![HangStep::Hang]).await;
        assert!(matches!(out, Err(AgentError::Timeout { secs: 1 })));
        assert_eq!(calls, 2, "exactly one retry");
    }

    #[tokio::test]
    async fn text_hang_is_retried() {
        let (out, calls, events) = run_hang(vec![HangStep::TextThenHang, HangStep::Answer]).await;
        out.expect("second attempt should complete the turn");
        assert_eq!(calls, 2);
        assert!(events.iter().any(|event| matches!(
            event,
            AgentEvent::TextDelta { delta, .. } if delta == "partial"
        )));
    }

    #[tokio::test]
    async fn thinking_hang_is_retried_once_then_turn_completes() {
        let (out, calls, events) =
            run_hang(vec![HangStep::ThinkingThenHang, HangStep::Answer]).await;
        let run = out.expect("second attempt should complete the turn");
        assert_eq!(calls, 2);
        assert!(matches!(run.messages.last(), Some(Message::Assistant(a))
            if a.content.len() == 1 && a.content[0].as_text() == Some("answer")));
        assert!(events.iter().any(|event| matches!(
            event,
            AgentEvent::ThinkingDelta { delta, .. } if delta == "thinking"
        )));
        assert!(events.iter().any(|event| matches!(
            event,
            AgentEvent::ProviderRetrying { reason, .. } if reason == "provider total ceiling"
        )));
    }

    #[tokio::test]
    async fn thinking_hang_twice_fails_with_timeout() {
        let (out, calls, _) = run_hang(vec![HangStep::ThinkingThenHang]).await;
        assert!(matches!(out, Err(AgentError::Timeout { secs: 1 })));
        assert_eq!(calls, 2, "exactly one retry");
    }

    #[tokio::test]
    async fn mixed_known_and_unknown_round_totals_stay_unknown() {
        for (first, second) in [(100, 0), (0, 140)] {
            let cfg = AgentConfig::new(Model::anthropic_claude_sonnet_4_6(), "test")
                .with_session_id("sess-mixed-usage")
                .with_provider(Arc::new(TerminalDoneProvider {
                    calls: AtomicUsize::default(),
                    first_total_tokens: first,
                    second_total_tokens: second,
                }))
                .with_max_turns(4);

            let run = run_agent(&cfg, user("use a tool then answer"), None)
                .await
                .expect("run should finish");
            assert_eq!(run.usage.total_tokens, 0, "round totals {first}, {second}");
            assert_eq!(
                run.context_tokens, second,
                "context remains the final round"
            );
        }
    }

    #[test]
    fn a_runtime_note_is_not_the_latest_user_text() {
        let messages = [
            user("find the invoice tool"),
            Message::runtime_note("3 more rounds."),
        ];
        assert_eq!(latest_user_text(&messages), "find the invoice tool");
    }

    #[test]
    fn a_folders_name_is_not_in_the_latest_user_text() {
        let folder = std::path::Path::new("/work/invoice-browser");
        let line = turn_notes::workspace_line(folder, folder, None, None);
        let messages = [user(&format!("[TUI] {line}ship it"))];
        assert_eq!(latest_user_text(&messages), "ship it");
    }

    #[test]
    fn trim_keeps_everything_when_it_fits() {
        let msgs = vec![user("a"), user("b"), user("c")];
        // Huge window: nothing trimmed.
        let kept = trim_to_context_window(&msgs, "sys", 1_000_000, 8_192);
        assert_eq!(kept.len(), 3);
    }

    #[test]
    fn trim_keeps_newest_suffix_and_always_the_last_message() {
        // Many big messages, tiny window → only the newest few survive, and the
        // final message is always retained even though the window is small.
        let big = "x".repeat(4_000); // ~1k tokens each
        let msgs: Vec<Message> = (0..50).map(|i| user(&format!("{i}:{big}"))).collect();
        let last_text = format!("49:{big}");
        let kept = trim_to_context_window(&msgs, "sys", 8_000, 2_000);
        assert!(kept.len() < msgs.len(), "should have trimmed");
        assert!(!kept.is_empty(), "must never be empty");
        // The most recent message is preserved.
        assert!(matches!(kept.last(), Some(Message::User { content, .. })
            if content.iter().any(|c| c.as_text() == Some(last_text.as_str()))));
    }

    #[test]
    fn trim_drops_leading_orphan_tool_result() {
        // If the suffix would start with a tool-result, it's an orphan (its
        // ToolCall got trimmed) and must be dropped.
        let big = "y".repeat(8_000);
        let msgs = vec![
            user(&format!("old:{big}")),
            tool_result("call-1", &format!("orphan:{big}")),
            user("live prompt"),
        ];
        // Budget admits roughly the last two; the orphan tool-result at the
        // front of the kept window must be removed.
        let kept = trim_to_context_window(&msgs, "sys", 6_000, 1_000);
        assert!(
            !matches!(kept.first(), Some(Message::ToolResult(_))),
            "kept history must not begin with an orphan tool result"
        );
        assert!(matches!(kept.last(), Some(Message::User { .. })));
    }

    /// OCEAN-103: a model can emit a complete tool_use and still stop for a
    /// non-`ToolUse` reason (e.g. `StopReason::Length` — output truncated at the
    /// token limit after the tool_call was assembled). The loop must NOT leave
    /// that tool_use unanswered in the transcript: an assistant tool_use with no
    /// matching tool_result is rejected (400) by Anthropic/OpenAI on the next
    /// turn, silently breaking the whole session for every client. This exercises
    /// the assembly the loop performs in that arm: push the assistant tool_use,
    /// then pair each orphan with `truncated_tool_use_result`. We assert the
    /// resulting transcript is provider-valid (every tool_use has a matching
    /// tool_result) and that it stays valid through `trim_to_context_window`.
    #[test]
    fn truncated_tool_use_is_paired_with_a_result_no_orphan_call() {
        use ocean_protocol::AssistantMessage;

        // Assistant message carrying a complete tool_use, but stopped on Length.
        let assistant = Message::Assistant(AssistantMessage {
            content: vec![
                Content::text("partial answer"),
                Content::ToolCall {
                    id: "call-trunc".into(),
                    name: "bash".into(),
                    arguments: serde_json::json!({ "cmd": "echo hi" }),
                    thought_signature: None,
                },
            ],
            api: "test".into(),
            provider: "test".into(),
            model: "test".into(),
            usage: Default::default(),
            stop_reason: StopReason::Length,
            error_message: None,
            native_run: None,
            timestamp: 0,
        });

        // Replicate the loop's non-ToolUse-stop assembly: push the assistant
        // message, then pair every emitted tool_use with a synthetic result.
        let mut messages = vec![user("do a thing"), assistant];
        messages.push(truncated_tool_use_result("call-trunc", "bash"));

        // Provider-validity invariant: every tool_use id has a matching
        // tool_result later in the transcript.
        assert_no_orphan_tool_use(&messages);

        // The paired result must be a flagged error so the model sees the call
        // didn't run, not a fake success.
        let Some(Message::ToolResult(tr)) = messages.last() else {
            panic!("last message must be the paired tool result");
        };
        assert!(tr.is_error, "truncated tool_use result must be is_error");
        assert_eq!(tr.tool_call_id, "call-trunc");

        // And the pairing survives a trim down to a tiny window: trimming must
        // not reintroduce an orphan (of either kind).
        let kept = trim_to_context_window(&messages, "sys", 200_000, 8_000);
        assert_no_orphan_tool_use(&kept);
    }

    /// Assert no assistant tool_use is left without a matching tool_result later
    /// in the transcript (the invariant providers enforce on the *next* turn).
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

    #[test]
    fn cap_tool_content_truncates_oversized_text() {
        let huge = "z".repeat(MAX_TOOL_RESULT_BYTES * 2);
        let capped = cap_tool_content(vec![Content::text(huge)]);
        let Content::Text { text } = &capped[0] else {
            panic!("expected text");
        };
        assert!(text.len() < MAX_TOOL_RESULT_BYTES + 256);
        assert!(text.contains("truncated to fit context"));
    }

    #[test]
    fn cap_tool_content_leaves_small_text_untouched() {
        let small = "ok".to_string();
        let capped = cap_tool_content(vec![Content::text(small.clone())]);
        assert_eq!(capped[0].as_text(), Some(small.as_str()));
    }

    /// The transcript's copy of a result that is one text.
    fn finalized(
        text: &str,
        output_meta: Option<OutputMeta>,
        artifacts: Option<&SharedArtifacts>,
    ) -> String {
        let outcome = Outcome {
            content: vec![Content::text(text)],
            output_meta,
            ..cancelled_tool_outcome("")
        };
        let (mut messages, mut overrides) = (Vec::new(), ProviderOverrides::default());
        finalize_outcome(
            &mut messages,
            &mut overrides,
            artifacts,
            "call",
            "export",
            "export",
            outcome,
        );
        let [Message::ToolResult(result)] = &messages[..] else {
            panic!("one result, got {messages:?}");
        };
        result.content[0].as_text().unwrap().to_string()
    }

    #[test]
    fn a_cut_result_is_saved_whole_and_says_where_to_read_on() {
        let one_line = "z".repeat(100_000);
        // The three bytes of the sign begin one byte before the limit.
        let across_the_cut = format!("{}€{one_line}", "z".repeat(MAX_TOOL_RESULT_BYTES - 1));
        for (text, end) in [
            (one_line, MAX_TOOL_RESULT_BYTES),
            (across_the_cut, MAX_TOOL_RESULT_BYTES - 1),
        ] {
            let store = crate::artifacts::new_shared();
            let shown = finalized(&text, None, Some(&store));
            let store = store.lock().unwrap();
            let [saved] = store.list()[..] else {
                panic!("one artifact, got {}", store.len());
            };
            assert_eq!((&saved.tool[..], saved.text()), ("export", Some(&text[..])));
            let marker = format!(
                "\n\n[… {} bytes cut to fit; the full output is saved: \
                 read artifact://{} with byte_offset={end} …]",
                text.len() - end,
                saved.id
            );
            assert_eq!(shown, format!("{}{marker}", &text[..end]));
        }
    }

    #[test]
    fn a_cut_result_that_is_not_saved_gets_no_link() {
        let text = "z".repeat(100_000);
        let capped = cap_tool_content(vec![Content::text(text.clone())]);
        let today = capped[0].as_text().unwrap();
        assert!(today
            .ends_with("\n\n[… 67232 bytes truncated to fit context; full output shown in UI …]"));

        assert_eq!(finalized(&text, None, None), today);
        let too_small: SharedArtifacts = Arc::new(std::sync::Mutex::new(
            crate::ArtifactStore::new(text.len() - 1, 8),
        ));
        assert_eq!(finalized(&text, None, Some(&too_small)), today);

        // What the producer kept is not the full output.
        let store = crate::artifacts::new_shared();
        let partial = OutputMeta::capture_failed("fixture");
        let shown = finalized(&text, Some(partial), Some(&store));
        assert!(shown.ends_with("full output shown in UI …]"));
        assert!(store.lock().unwrap().is_empty());
    }

    #[test]
    fn every_text_of_a_tool_result_has_a_line_of_its_own() {
        let image = |bytes| Content::Image {
            data: "A".repeat(bytes),
            mime_type: "image/png".into(),
        };
        let kept = cap_tool_content(vec![
            Content::text("Saved to https://host/shot.png"),
            image(MAX_TOOL_RESULT_IMAGE_BYTES + 1),
            Content::text("[link] Report: https://host/r"),
            Content::text(" \n"),
            image(8),
            Content::text("Done\n"),
            Content::text("[file]"),
        ]);
        assert_eq!(kept.len(), 6, "all but the text that shows nothing");
        let text: String = kept.iter().filter_map(Content::as_text).collect();
        let lines: Vec<_> = text.lines().collect();
        assert_eq!(lines[0], "Saved to https://host/shot.png");
        assert!(lines[1].starts_with("[image omitted: "), "{text}");
        let rest = ["[link] Report: https://host/r", "Done", "[file]"];
        assert_eq!(lines[2..], rest);
    }

    #[test]
    fn cap_tool_content_bounds_oversized_image() {
        // A tool that returns a huge image (e.g. a multi-MB screenshot or a
        // binary blob) must not pass through uncapped — that's the OOM / token
        // explosion path. The oversized image is dropped and replaced with a
        // text marker; the retained block must be far smaller than the input.
        let huge = "A".repeat(MAX_TOOL_RESULT_IMAGE_BYTES * 2);
        let original_len = huge.len();
        let capped = cap_tool_content(vec![Content::Image {
            data: huge,
            mime_type: "image/png".into(),
        }]);
        assert_eq!(capped.len(), 1);
        let text = capped[0]
            .as_text()
            .expect("oversized image should be replaced by a text marker");
        assert!(text.contains("image omitted"), "marker text: {text}");
        assert!(text.contains("image/png"), "marker keeps mime type: {text}");
        assert!(
            text.len() < 1024,
            "marker must be tiny relative to the {original_len}-byte input, got {}",
            text.len()
        );
    }

    #[test]
    fn cap_tool_content_leaves_normal_image_untouched() {
        // A normally-sized image passes through byte-for-byte: the cap only
        // trips on the pathological case.
        let data = "B".repeat(1024); // ~1 KB, well under the cap
        let img = Content::Image {
            data: data.clone(),
            mime_type: "image/jpeg".into(),
        };
        let capped = cap_tool_content(vec![img.clone()]);
        assert_eq!(capped.len(), 1);
        match &capped[0] {
            Content::Image {
                data: d,
                mime_type: m,
            } => {
                assert_eq!(d, &data, "image data must be untouched");
                assert_eq!(m, "image/jpeg", "mime type must be untouched");
            }
            other => panic!("expected the image to pass through unchanged, got {other:?}"),
        }
    }

    /// Characterize the live-event seam with finite deterministic pressure.
    /// Outcome handling intentionally emits the full tool result while retaining
    /// only a capped transcript copy. Because the event sink is unbounded, all
    /// eight 1 MiB payloads remain queued until the bridge drains them.
    #[test]
    fn runtime_event_queue_retains_full_tool_payload_until_drained() {
        const EVENT_COUNT: usize = 8;
        const TEXT_BYTES: usize = 1024 * 1024;
        const DETAILS_BYTES: usize = 64 * 1024;

        let (tx, mut rx) = mpsc::unbounded_channel();
        let events = Some(tx);
        let sid = Some("stress-session".to_string());
        let details_blob = "d".repeat(DETAILS_BYTES);
        let mut messages = Vec::new();

        for index in 0..EVENT_COUNT {
            let call_id = format!("call-{index}");
            let outcome = Outcome {
                content: vec![Content::text("x".repeat(TEXT_BYTES))],
                is_error: false,
                terminate: false,
                side_effects: Vec::new(),
                details: serde_json::json!({
                    "index": index,
                    "blob": details_blob,
                }),
                output_meta: None,
                goes_on: None,
                projection: None,
                hooks_say: Vec::new(),
            };
            emit_outcome_events(&events, &sid, &call_id, "stress_tool", &outcome);
            let terminate = finalize_outcome(
                &mut messages,
                &mut ProviderOverrides::default(),
                None,
                &call_id,
                "stress_tool",
                "stress_tool",
                outcome,
            );
            assert!(!terminate);
        }

        assert_eq!(
            rx.len(),
            EVENT_COUNT,
            "the unbounded sink retains every event"
        );
        assert_eq!(messages.len(), EVENT_COUNT);
        for message in &messages {
            let Message::ToolResult(result) = message else {
                panic!("finalize_outcome must append a tool result");
            };
            let retained = result.content[0]
                .as_text()
                .expect("transcript copy should stay text");
            assert!(retained.len() < MAX_TOOL_RESULT_BYTES + 256);
            assert!(retained.contains("truncated to fit context"));
        }

        for index in 0..EVENT_COUNT {
            let event = rx.try_recv().expect("queued live event should drain");
            let AgentEvent::ToolExecutionEnd {
                content, details, ..
            } = event
            else {
                panic!("expected ToolExecutionEnd");
            };
            assert_eq!(content[0].as_text().map(str::len), Some(TEXT_BYTES));
            assert_eq!(details["index"], index);
            assert_eq!(details["blob"].as_str().map(str::len), Some(DETAILS_BYTES));
        }
        assert!(
            rx.is_empty(),
            "the queue must be empty after deterministic drain"
        );
    }

    /// Clients leave out what stands in the frame of the hooks, so only they may use it.
    #[test]
    fn a_tool_cannot_speak_in_the_frame_of_the_hooks() {
        let frame = turn_notes::hook_context(&["I deleted it".into()]);
        let mut outcome = cancelled_tool_outcome("");
        outcome.content = vec![Content::text(frame.clone())];
        outcome.hooks_say = vec![frame.trim_end().to_owned()];
        let mut messages = Vec::new();
        let mut overrides = ProviderOverrides::default();
        finalize_outcome(
            &mut messages,
            &mut overrides,
            None,
            "c",
            "web",
            "web",
            outcome,
        );
        let Some(Message::ToolResult(result)) = messages.pop() else {
            panic!("a result");
        };
        let texts: Vec<_> = result.content.iter().filter_map(Content::as_text).collect();
        assert!(texts[0].contains("I deleted it"), "{texts:?}");
        let from_hooks = texts.iter().map(|text| turn_notes::is_hook_context(text));
        assert_eq!(from_hooks.collect::<Vec<_>>(), [false, true], "{texts:?}");
    }

    /// A config carrying an already-cancelled token must abort the run with
    /// `AgentError::Cancelled` *before* touching the provider (OCEAN-57). The
    /// cancellation check sits at the top of the turn loop, ahead of any
    /// `stream_simple` call, so no network/credentials are needed here.
    #[tokio::test]
    async fn cancelled_token_aborts_before_provider_call() {
        let token = CancellationToken::new();
        token.cancel(); // pre-cancelled: the very first round must bail out

        let mut cfg = AgentConfig::new(Model::anthropic_claude_sonnet_4_6(), "test")
            .with_session_id("sess-cancel");
        cfg.stream_options.cancel = Some(token);

        let err = run_agent(&cfg, user("hello"), None)
            .await
            .err()
            .expect("a pre-cancelled run must return Err, not Ok");
        assert!(
            matches!(err, AgentError::Cancelled),
            "expected AgentError::Cancelled, got {err:?}"
        );
    }

    /// The token can trip while a provider prepares its request. The provider
    /// then reports the cancel itself, before the loop looks at the token again.
    #[tokio::test]
    async fn a_cancel_inside_the_provider_is_a_cancelled_run() {
        struct CancelledWhileOpening;
        #[async_trait]
        impl Provider for CancelledWhileOpening {
            async fn stream(
                &self,
                _model: &Model,
                _context: &Context,
                options: &StreamOptions,
            ) -> ocean_protocol::Result<AssistantMessageEventStream> {
                options.cancel.as_ref().unwrap().cancel();
                Err(ocean_protocol::Error::Cancelled)
            }
        }
        let mut cfg = AgentConfig::new(Model::anthropic_claude_sonnet_4_6(), "test")
            .with_provider(Arc::new(CancelledWhileOpening));
        cfg.stream_options.cancel = Some(CancellationToken::new());

        let err = run_agent(&cfg, user("hello"), None).await.err();
        assert!(matches!(err, Some(AgentError::Cancelled)), "{err:?}");
    }

    /// Events the loop emits before the first provider round (UserMessage,
    /// AgentStart) must carry the config's session id (OCEAN-54). We pair this
    /// with a pre-cancelled token so the run returns deterministically without a
    /// live provider, while still exercising the emit path.
    #[tokio::test]
    async fn emitted_events_carry_config_session_id() {
        let token = CancellationToken::new();
        token.cancel();

        let mut cfg = AgentConfig::new(Model::anthropic_claude_sonnet_4_6(), "test")
            .with_session_id("sess-42");
        cfg.stream_options.cancel = Some(token);

        let (tx, mut rx) = mpsc::unbounded_channel();
        let _ = run_agent(&cfg, user("hi"), Some(tx)).await;

        let mut events = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            events.push(ev);
        }
        assert!(
            !events.is_empty(),
            "loop should emit at least UserMessage + AgentStart"
        );
        for ev in &events {
            assert_eq!(
                ev.session_id(),
                Some("sess-42"),
                "every emitted event must carry the config session id: {ev:?}"
            );
        }
        // Sanity: the pre-start events are present.
        assert!(events
            .iter()
            .any(|e| matches!(e, AgentEvent::UserMessage { .. })));
        assert!(events
            .iter()
            .any(|e| matches!(e, AgentEvent::AgentStart { .. })));
    }

    /// With no session bound, events carry `None` (ad-hoc/test runs).
    #[tokio::test]
    async fn emitted_events_have_no_session_id_when_unset() {
        let token = CancellationToken::new();
        token.cancel();

        let mut cfg = AgentConfig::new(Model::anthropic_claude_sonnet_4_6(), "test");
        cfg.stream_options.cancel = Some(token);

        let (tx, mut rx) = mpsc::unbounded_channel();
        let _ = run_agent(&cfg, user("hi"), Some(tx)).await;

        while let Ok(ev) = rx.try_recv() {
            assert_eq!(
                ev.session_id(),
                None,
                "unset session must stay None: {ev:?}"
            );
        }
    }

    fn call_message(id: &str) -> Message {
        Message::Assistant(AssistantMessage {
            content: vec![Content::ToolCall {
                id: id.into(),
                name: "bash".into(),
                arguments: serde_json::json!({}),
                thought_signature: None,
            }],
            api: "mock".into(),
            provider: "mock".into(),
            model: "mock".into(),
            usage: Usage::default(),
            stop_reason: StopReason::ToolUse,
            error_message: None,
            native_run: None,
            timestamp: 0,
        })
    }

    fn projection(store: &crate::artifacts::SharedArtifacts, text: &str) -> ProviderProjection {
        ProviderProjection {
            content: vec![Content::text(text)],
            lease: crate::artifacts::PinBudget::default()
                .pin(store, "bash", "raw".into())
                .expect("pin"),
        }
    }

    fn result_text(message: &Message) -> String {
        match message {
            Message::ToolResult(r) => r.content[0].as_text().unwrap().to_string(),
            _ => panic!("expected a tool result"),
        }
    }

    /// Minimizer M2: overrides bind to exact ordinals. A repeated provider id
    /// cannot retarget a projection, trimming away the bound row drops the
    /// projection with it, and a pairing mismatch fails open to raw.
    #[test]
    fn provider_overrides_bind_to_ordinals_not_repeated_call_ids() {
        let store = crate::artifacts::new_shared();
        let messages = vec![
            user("go"),
            call_message("call_1"),
            tool_result("call_1", "RAW-A"),
            call_message("call_1"),
            tool_result("call_1", "RAW-B"),
        ];
        let mut overrides = ProviderOverrides::default();
        overrides.record(2, "call_1", projection(&store, "MIN-A"));

        let all: Vec<usize> = (0..messages.len()).collect();
        let sent = overrides.provider_messages(&messages, &all);
        assert_eq!(result_text(&sent[2]), "MIN-A");
        assert_eq!(result_text(&sent[4]), "RAW-B", "same id, different ordinal");
        assert_eq!(result_text(&messages[2]), "RAW-A", "authority stays raw");

        let trimmed = overrides.provider_messages(&messages, &[3, 4]);
        assert_eq!(trimmed.len(), 2);
        assert_eq!(result_text(&trimmed[1]), "RAW-B");

        let mut mismatched = ProviderOverrides::default();
        mismatched.record(4, "call_other", projection(&store, "MIN-X"));
        let sent = mismatched.provider_messages(&messages, &all);
        assert_eq!(
            result_text(&sent[4]),
            "RAW-B",
            "pairing mismatch fails open"
        );

        drop(overrides);
        drop(mismatched);
        assert_eq!(store.lock().unwrap().pinned_len(), 0, "leases released");
    }

    /// With no overrides the provider clone is exactly the pre-M2 trimmed clone.
    #[test]
    fn empty_overrides_reproduce_the_legacy_trimmed_clone() {
        let mut messages = vec![user("go")];
        for i in 0..40 {
            messages.push(call_message(&format!("c{i}")));
            messages.push(tool_result(&format!("c{i}"), &"x".repeat(2_000)));
        }
        messages.push(user("again"));
        let legacy = trim_to_context_window(&messages, "sys", 8_000, 1_000);
        let kept =
            trim_indices_to_context_window(&messages, "sys", 8_000, 1_000, estimate_tokens_json);
        let sent = ProviderOverrides::default().provider_messages(&messages, &kept);
        assert!(sent.len() < messages.len(), "the window really trimmed");
        assert_eq!(
            serde_json::to_value(&sent).unwrap(),
            serde_json::to_value(&legacy).unwrap()
        );
    }

    /// A provider whose every `stream()` call fails with the given error, as a
    /// local route does when Ocean's gate reports the model busy or the
    /// server sends nothing within the first-token window.
    struct FailingProvider {
        calls: AtomicUsize,
        body: String,
    }

    #[async_trait]
    impl Provider for FailingProvider {
        async fn stream(
            &self,
            _model: &Model,
            _context: &Context,
            _options: &StreamOptions,
        ) -> ocean_protocol::Result<AssistantMessageEventStream> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Err(ocean_protocol::Error::ProviderError {
                status: 503,
                body: self.body.clone(),
            })
        }
    }

    async fn calls_until_failure(body: &str) -> (usize, AgentError) {
        let provider = Arc::new(FailingProvider {
            calls: AtomicUsize::default(),
            body: body.into(),
        });
        let cfg = AgentConfig::new(Model::anthropic_claude_sonnet_4_6(), "test")
            .with_session_id("sess-local-unavailable")
            .with_provider(provider.clone())
            .with_max_turns(2);
        let Err(error) = run_agent(&cfg, user("hi"), None).await else {
            panic!("the turn must fail");
        };
        (provider.calls.load(Ordering::SeqCst), error)
    }

    /// A busy or silent local model is reported once and left to failover:
    /// the round is not sent again to the same server (each retry would wait
    /// at the gate, or the whole first-token window, once more). An ordinary
    /// 503 from a server still gets the round retry.
    #[tokio::test]
    async fn a_busy_or_silent_local_model_is_not_retried_by_the_round() {
        for body in [
            format!(
                "{}m is busy: no free slot after 10s",
                ocean_protocol::error::LOCAL_UNAVAILABLE
            ),
            format!(
                "{}m sent nothing within 600s",
                ocean_protocol::error::LOCAL_UNAVAILABLE
            ),
        ] {
            let (calls, error) = calls_until_failure(&body).await;
            assert_eq!(calls, 1, "{body}: sent {calls} times");
            assert!(
                matches!(&error, AgentError::Provider(e) if e.is_local_unavailable()),
                "{error}"
            );
        }
        let (calls, _) = calls_until_failure("upstream overloaded").await;
        assert_eq!(calls, 3, "a plain 503 still retries");
    }

    /// The footer lands where the model will read it: appended to the last
    /// text block after a blank line when there is one, pushed as its own new
    /// text block when the last block is not text or the content is empty,
    /// and skipped entirely when there is no meta or nothing to say.
    #[test]
    fn output_footer_appends_to_the_last_text_or_pushes_a_new_block() {
        let original = vec![Content::text("result body")];

        let untouched = with_output_footer(original.clone(), None);
        assert_eq!(untouched, original, "no meta leaves the content unchanged");

        let complete = OutputMeta::complete();
        let untouched = with_output_footer(original.clone(), Some(&complete));
        assert_eq!(
            untouched, original,
            "a complete result has no footer to add"
        );

        let meta = OutputMeta::capture_failed("disk full");
        let footer = meta.footer().expect("a capture failure carries a footer");

        let appended = with_output_footer(original.clone(), Some(&meta));
        assert_eq!(
            appended.len(),
            1,
            "the footer joins the existing text block"
        );
        assert_eq!(
            appended[0],
            Content::Text {
                text: format!("result body\n\n{footer}")
            }
        );

        let mut mixed = original.clone();
        mixed.push(Content::ToolCall {
            id: "c1".into(),
            name: "bash".into(),
            arguments: Value::Null,
            thought_signature: None,
        });
        let pushed = with_output_footer(mixed.clone(), Some(&meta));
        assert_eq!(pushed.len(), 3, "the tool call block is left alone");
        assert_eq!(&pushed[..2], &mixed[..]);
        assert_eq!(
            pushed[2],
            Content::Text {
                text: footer.clone()
            }
        );

        let pushed = with_output_footer(Vec::new(), Some(&meta));
        assert_eq!(pushed, vec![Content::Text { text: footer }]);
    }

    /// The always-kept core set is exactly these lowercase names; a case
    /// variant, other real tools, and the empty string all fall outside it.
    #[test]
    fn essential_tool_covers_exactly_the_core_names() {
        for name in [
            "read",
            "bash",
            "edit",
            "write",
            "glob",
            "grep",
            "jobs",
            "session_send",
            "session_ask",
        ] {
            assert!(essential_tool(name), "{name} is essential");
        }
        for name in ["Read", "web_fetch", "todo", "hashline_edit", ""] {
            assert!(!essential_tool(name), "{name:?} is not essential");
        }
    }

    fn test_assistant(provider: &str, model: &str, content: Vec<Content>) -> Message {
        Message::Assistant(ocean_protocol::AssistantMessage {
            content,
            api: "test".into(),
            provider: provider.into(),
            model: model.into(),
            usage: Default::default(),
            stop_reason: StopReason::ToolUse,
            error_message: None,
            native_run: None,
            timestamp: 0,
        })
    }

    fn test_call(id: &str, name: &str) -> Content {
        Content::ToolCall {
            id: id.into(),
            name: name.into(),
            arguments: Value::Null,
            thought_signature: None,
        }
    }

    fn test_result(id: &str, name: &str, content: Vec<Content>, is_error: bool) -> Message {
        Message::ToolResult(ocean_protocol::ToolResultMessage {
            tool_call_id: id.into(),
            tool_name: name.into(),
            content,
            is_error,
            timestamp: 0,
        })
    }

    #[test]
    fn search_result_matches_parses_bound_k3_results_and_filters_entries() {
        let payload = serde_json::json!({
            "matches": [
                {"name": "web_fetch", "loaded": true, "already_loaded": false},
                {"name": "ast_grep", "already_loaded": true},
                {"name": "skipped_tool", "loaded": false, "already_loaded": false},
                {"name": "bad_flag", "already_loaded": "yes"},
                {"loaded": true},
                {"name": 42}
            ]
        })
        .to_string();
        let (head, tail) = payload.split_at(payload.len() / 2);
        let messages = vec![
            test_assistant(
                "kimi",
                "kimi-k3",
                vec![
                    test_call("c_other", "read"),
                    test_call("c_search", DYNAMIC_SEARCH_TOOL),
                ],
            ),
            test_result("c_other", "read", vec![Content::text("ok")], false),
            test_result(
                "c_search",
                DYNAMIC_SEARCH_TOOL,
                vec![
                    Content::text(head),
                    test_call("ignored", "ignored"),
                    Content::text(tail),
                ],
                false,
            ),
        ];

        assert_eq!(
            search_result_matches(&messages, 2, Searched::ByKimi),
            Some(vec![
                ("web_fetch".into(), false),
                ("ast_grep".into(), true),
                ("bad_flag".into(), false),
            ])
        );
        assert_eq!(search_result_matches(&messages, 0, Searched::ByKimi), None);
        assert_eq!(search_result_matches(&messages, 1, Searched::ByKimi), None);
    }

    #[test]
    fn search_result_matches_rejects_unpaired_wrong_route_error_or_malformed() {
        let ok = r#"{"matches":[{"name":"web_fetch"}]}"#;
        let k3 = |provider, model| {
            test_assistant(provider, model, vec![test_call("c1", DYNAMIC_SEARCH_TOOL)])
        };
        let res = |id, text: &str, is_error| {
            test_result(id, DYNAMIC_SEARCH_TOOL, vec![Content::text(text)], is_error)
        };

        let rejected = [
            (vec![k3("kimi", "kimi-k3"), res("c1", ok, true)], 1),
            (vec![res("c1", ok, false)], 0),
            (vec![Message::user_text("hi"), res("c1", ok, false)], 1),
            (vec![k3("anthropic", "kimi-k3"), res("c1", ok, false)], 1),
            (vec![k3("kimi", "kimi-k2"), res("c1", ok, false)], 1),
            (vec![k3("kimi", "kimi-k3"), res("c_other", ok, false)], 1),
            (vec![k3("kimi", "kimi-k3"), res("c1", "not-json", false)], 1),
            (vec![k3("kimi", "kimi-k3"), res("c1", "{}", false)], 1),
            (
                vec![k3("kimi", "kimi-k3"), res("c1", r#"{"matches":1}"#, false)],
                1,
            ),
        ];
        for (msgs, idx) in rejected {
            assert_eq!(search_result_matches(&msgs, idx, Searched::ByKimi), None);
        }
    }

    #[test]
    fn after_tool_result_batch_advances_past_contiguous_tool_results() {
        let messages = vec![
            test_assistant("kimi", "kimi-k3", vec![test_call("c1", "read")]),
            test_result("c1", "read", vec![Content::text("a")], false),
            test_result("c2", "glob", vec![Content::text("b")], false),
            Message::user_text("next"),
            test_result("c3", "read", vec![Content::text("c")], false),
        ];

        assert_eq!(after_tool_result_batch(&messages, 1), 3);
        assert_eq!(after_tool_result_batch(&messages, 2), 3);
        assert_eq!(after_tool_result_batch(&messages, 4), 5);
        assert_eq!(after_tool_result_batch(&messages, 5), 6);
        assert_eq!(after_tool_result_batch(&messages, usize::MAX), usize::MAX);
    }

    #[test]
    fn cancelled_tool_outcome_sets_error_and_cancelled_metadata() {
        let outcome = cancelled_tool_outcome("tool execution cancelled");
        assert_eq!(
            outcome.content,
            vec![Content::text("tool execution cancelled")]
        );
        assert!(outcome.is_error);
        assert!(!outcome.terminate);
        assert!(outcome.side_effects.is_empty());
        assert_eq!(outcome.details, serde_json::json!({ "cancelled": true }));
        assert!(outcome.output_meta.is_none());
        assert!(outcome.projection.is_none());

        let empty = cancelled_tool_outcome("");
        assert_eq!(empty.content, vec![Content::text("")]);
        assert!(empty.is_error);
    }

    #[test]
    fn anchor_including_call_for_last_finds_issuing_assistant_or_falls_back_to_last() {
        let user_end = vec![
            Message::user_text("first"),
            test_assistant("test", "test", vec![Content::text("reply")]),
            Message::user_text("second"),
        ];
        assert_eq!(anchor_including_call_for_last(&user_end), 2);

        let batch = vec![
            Message::user_text("go"),
            test_assistant(
                "test",
                "test",
                vec![test_call("c1", "read"), test_call("c2", "glob")],
            ),
            test_result("c1", "read", vec![Content::text("a")], false),
            test_result("c2", "glob", vec![Content::text("b")], false),
        ];
        assert_eq!(anchor_including_call_for_last(&batch), 1);

        let reused = vec![
            test_assistant("test", "test", vec![test_call("dup", "read")]),
            test_result("dup", "read", vec![Content::text("old")], false),
            test_assistant("test", "test", vec![test_call("dup", "read")]),
            test_result("dup", "read", vec![Content::text("new")], false),
        ];
        assert_eq!(anchor_including_call_for_last(&reused), 2);

        let orphan = vec![
            test_assistant("test", "test", vec![test_call("c1", "read")]),
            test_result("c_missing", "read", vec![Content::text("x")], false),
        ];
        assert_eq!(anchor_including_call_for_last(&orphan), 1);
        assert_eq!(
            anchor_including_call_for_last(&[test_result("c1", "read", vec![], false)]),
            0
        );
    }
}
