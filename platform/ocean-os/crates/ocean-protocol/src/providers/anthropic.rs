//! Anthropic Messages API provider — streaming via Server-Sent Events.
//!
//! Mirrors `packages/ai/src/providers/anthropic.ts` from the upstream TS.
//! Emits `text_delta`, `thinking_delta`, and `toolcall_delta` events as data
//! arrives. Tool-call input JSON is assembled across `input_json_delta`
//! events and parsed at `content_block_stop` time.

use std::collections::BTreeMap;

use async_stream::stream;
use async_trait::async_trait;
use eventsource_stream::{EventStreamError, Eventsource};
use futures::StreamExt;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::error::{Error, Result};
use crate::failure::in_stream_error;
use crate::providers::{five_step_effort, stable_session_id, three_step_effort, Provider};
use crate::retry::{
    classify_response, parse_retry_after, provider_error_body, with_retry_observed, Attempt,
};
use crate::stream::AssistantMessageEventStream;
use crate::types::{
    now_ms, AssistantMessage, AssistantMessageEvent, AuthMethod, Content, Context, Message, Model,
    StopReason, StreamOptions, ThinkingLevel, Usage,
};

const ANTHROPIC_VERSION: &str = "2023-06-01";

/// Beta flag REQUIRED on every OAuth-bearer request: Anthropic rejects
/// `sk-ant-oat01` access tokens (Claude Code plan OAuth) unless the request
/// carries `anthropic-beta: oauth-2025-04-20`. API-key requests never send it
/// (their wire shape is unchanged). Mirrors OMP's `claudeCode*BetaDefaults`.
const ANTHROPIC_OAUTH_BETA: &str = "oauth-2025-04-20";
/// Lets a request set `thinking.block_binding`, and adds
/// `input_transformations` to responses.
const ANTHROPIC_BINDING_BETA: &str = "thinking-binding-controls-2026-08-01";

/// The Claude Code identity line that must OPEN the system prompt on OAuth
/// requests — the other half of the OAuth fingerprint (Anthropic validates
/// oat01-token requests look like Claude Code). Exact string mirrored from
/// OMP's `claudeCodeSystemInstruction`.
const CLAUDE_CODE_SYSTEM_INSTRUCTION: &str =
    "You are a Claude agent, built on Anthropic's Claude Agent SDK.";

#[derive(Deserialize, Debug)]
#[serde(tag = "type")]
enum SseEvent {
    #[serde(rename = "message_start")]
    MessageStart { message: MessageStartPayload },
    #[serde(rename = "content_block_start")]
    ContentBlockStart {
        index: usize,
        content_block: BlockStart,
    },
    #[serde(rename = "content_block_delta")]
    ContentBlockDelta { index: usize, delta: BlockDelta },
    #[serde(rename = "content_block_stop")]
    ContentBlockStop { index: usize },
    #[serde(rename = "message_delta")]
    MessageDelta {
        delta: MessageDeltaPayload,
        #[serde(default)]
        usage: Option<UsageDelta>,
    },
    #[serde(rename = "message_stop")]
    MessageStop,
    #[serde(rename = "ping")]
    Ping,
    #[serde(rename = "error")]
    Error { error: ErrorBody },
    #[serde(other)]
    Other,
}

#[derive(Deserialize, Debug)]
struct MessageStartPayload {
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    usage: Option<UsageDelta>,
    /// What the API changed in the request before the model saw it, under the
    /// binding-controls beta: a dropped or tolerated thinking block, with its
    /// path and reason. Absent without the beta.
    #[serde(default)]
    input_transformations: Vec<Value>,
}

/// Credentials whose account has rejected a replayed thinking block. Later
/// requests on them ask for the drop up front, instead of paying a 400 and a
/// retry on every edited turn. Keyed by a hash of the secret; the secret is
/// never stored. Process-wide, so it lasts as long as the daemon.
fn enforced_credentials() -> &'static std::sync::Mutex<std::collections::HashSet<u64>> {
    static ENFORCED: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<u64>>> =
        std::sync::OnceLock::new();
    ENFORCED.get_or_init(Default::default)
}

fn credential_key(secret: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    secret.hash(&mut hasher);
    hasher.finish()
}

fn binding_enforced(key: u64) -> bool {
    enforced_credentials()
        .lock()
        .map(|set| set.contains(&key))
        .unwrap_or(false)
}

fn remember_binding_enforced(key: u64) {
    if let Ok(mut set) = enforced_credentials().lock() {
        set.insert(key);
    }
}

/// True when a 400 body is the API refusing a replayed thinking block whose
/// history changed. The message names the control that would have dropped it.
fn names_binding_mismatch(body: &str) -> bool {
    body.contains("bound to a different conversation")
        || body.contains("prefix_mismatch_behavior")
        || body.contains("block_binding")
}

/// Ask the API to drop a mismatched thinking block for this request rather
/// than reject it. The control rides on `thinking`; `between_tools` takes no
/// extra field and a body without a thinking object has nothing to carry it,
/// so those return `false` and the caller falls back to stripping.
fn request_block_drop(body: &mut Value) -> bool {
    let Some(thinking) = body.get_mut("thinking").and_then(Value::as_object_mut) else {
        return false;
    };
    if thinking.get("type").and_then(Value::as_str) != Some("adaptive") {
        return false;
    }
    thinking.insert(
        "block_binding".into(),
        json!({"prefix_mismatch_behavior": "drop_block"}),
    );
    true
}

/// The recovery that needs no control: remove every thinking block from the
/// history so the request can be answered without the reasoning they carried.
/// Text and tool blocks stay; an assistant message that held only thinking is
/// dropped whole, since the API rejects empty content. Returns whether
/// anything was removed.
fn strip_thinking_blocks(body: &mut Value) -> bool {
    let mut removed = false;
    if let Some(messages) = body.get_mut("messages").and_then(Value::as_array_mut) {
        for message in messages.iter_mut() {
            if let Some(content) = message.get_mut("content").and_then(Value::as_array_mut) {
                let before = content.len();
                content.retain(|block| {
                    !matches!(
                        block.get("type").and_then(Value::as_str),
                        Some("thinking") | Some("redacted_thinking")
                    )
                });
                removed |= content.len() != before;
            }
        }
        messages.retain(|message| {
            !(message.get("role").and_then(Value::as_str) == Some("assistant")
                && message
                    .get("content")
                    .and_then(Value::as_array)
                    .is_some_and(Vec::is_empty))
        });
    }
    removed
}

/// Log each thinking block the API dropped or let through after it failed a
/// binding check, so a history edit shows up in the daemon log rather than
/// as silently weaker reasoning. The entries are opaque beyond their `type`,
/// `path` and `reason`; anything else is left as it is.
fn note_input_transformations(model: &str, transformations: &[Value]) {
    for entry in transformations {
        let kind = entry.get("type").and_then(Value::as_str).unwrap_or("");
        let path = entry.get("path").and_then(Value::as_str).unwrap_or("");
        let reason = entry.get("reason").and_then(Value::as_str).unwrap_or("");
        match kind {
            "thinking_dropped" | "thinking_mismatch_allowed" => tracing::warn!(
                model,
                kind,
                path,
                reason,
                "the API altered a replayed thinking block: the history before it changed since it was produced"
            ),
            _ => tracing::debug!(model, kind, path, reason, "input transformation"),
        }
    }
}

/// Whether a model checks a replayed thinking block against the conversation
/// that produced it (system prompt, tool set, every earlier message). Claude
/// models do since Fable 5.1, so one that this build does not know does too.
/// When that history has changed, Fable 5.2, Opus 5.6 and Sonnet 5.6 reject the
/// request, and the other models may let the block through instead. Ocean
/// changes it between requests: the system prompt carries the git branch and
/// commit and is rebuilt every turn, the final round of a turn appends a budget
/// notice to it and withdraws the tools, the oldest messages are dropped when
/// the window fills, and recent memories and re-read instructions move it too.
///
/// Where the API lets the block through, the model keeps that reasoning. On the
/// subscription route the binding beta alone already makes the API drop such a
/// block (observed live, 2026-10-06), so neither the beta nor the drop control
/// is sent until a replay was rejected on this credential (see
/// `binding_enforced`); from then on both are sent up front. Sending them
/// unconditionally would discard reasoning on every edited turn where nothing
/// rejects it.
fn runs_prefix_binding_check(id: &str) -> bool {
    id.starts_with("claude-")
        && !matches!(
            id,
            "claude-fable-5"
                | "claude-opus-5"
                | "claude-sonnet-5"
                | "claude-opus-4-8"
                | "claude-opus-4-7"
                | "claude-sonnet-4-6"
                | "claude-haiku-4-5"
        )
}

#[derive(Deserialize, Debug)]
#[serde(tag = "type")]
enum BlockStart {
    #[serde(rename = "text")]
    Text {},
    #[serde(rename = "thinking")]
    Thinking {},
    #[serde(rename = "tool_use")]
    ToolUse { id: String, name: String },
    #[serde(other)]
    Other,
}

#[derive(Deserialize, Debug)]
#[serde(tag = "type")]
enum BlockDelta {
    #[serde(rename = "text_delta")]
    TextDelta { text: String },
    #[serde(rename = "thinking_delta")]
    ThinkingDelta { thinking: String },
    #[serde(rename = "input_json_delta")]
    InputJsonDelta { partial_json: String },
    #[serde(rename = "signature_delta")]
    SignatureDelta { signature: String },
    #[serde(other)]
    Other,
}

#[derive(Deserialize, Debug, Default)]
struct MessageDeltaPayload {
    #[serde(default)]
    stop_reason: Option<String>,
    /// Why a safety classifier declined the request.
    #[serde(default)]
    stop_details: Value,
}

/// Usage as it appears on `message_start` and `message_delta`. The API types
/// the input-side and cache fields as nullable, and Anthropic-compatible
/// endpoints do send `null`. `#[serde(default)]` covers only a missing key, so
/// an explicit `null` used to fail the whole frame, and a dropped
/// `message_delta` frame takes the turn's `stop_reason` with it.
#[derive(Deserialize, Debug, Default)]
struct UsageDelta {
    #[serde(default, deserialize_with = "null_as_zero")]
    input_tokens: u64,
    #[serde(default, deserialize_with = "null_as_zero")]
    output_tokens: u64,
    #[serde(default, deserialize_with = "null_as_zero")]
    cache_read_input_tokens: u64,
    #[serde(default, deserialize_with = "null_as_zero")]
    cache_creation_input_tokens: u64,
}

fn null_as_zero<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<u64, D::Error> {
    Ok(Option::<u64>::deserialize(deserializer)?.unwrap_or(0))
}

/// Fold a `message_delta` usage report into the running usage. The report is
/// cumulative for the whole message, so it replaces rather than adds; the
/// input-side fields are absent or zero on older API versions and must not
/// erase what `message_start` reported.
fn apply_message_delta_usage(usage: &mut Usage, delta: &UsageDelta) {
    usage.output = usage.output.max(delta.output_tokens);
    if delta.input_tokens > 0 {
        usage.input = delta.input_tokens;
    }
    if delta.cache_read_input_tokens > 0 {
        usage.cache_read = delta.cache_read_input_tokens;
    }
    if delta.cache_creation_input_tokens > 0 {
        usage.cache_write = delta.cache_creation_input_tokens;
    }
}

#[derive(Deserialize, Debug)]
struct ErrorBody {
    #[serde(rename = "type")]
    kind: String,
    message: String,
}

pub struct AnthropicProvider {
    client: reqwest::Client,
}

impl AnthropicProvider {
    pub fn new() -> Self {
        // OCEAN-221: streaming SSE client with connect + idle (read) timeouts
        // and NO total request timeout, so long completions are never cut off.
        // (The shared builder also applies the pool_max_idle_per_host(4) that
        // this provider previously set on its own.)
        Self {
            client: crate::http::streaming_client(),
        }
    }
}

impl Default for AnthropicProvider {
    fn default() -> Self {
        Self::new()
    }
}

fn convert_messages(messages: &[Message]) -> Vec<Value> {
    let mut out = Vec::with_capacity(messages.len());
    for m in messages {
        match m {
            Message::User { content, .. } => {
                let blocks = content
                    .iter()
                    .filter_map(content_to_block)
                    .collect::<Vec<_>>();
                if !blocks.is_empty() {
                    out.push(json!({"role": "user", "content": blocks}));
                }
            }
            Message::Assistant(a) => {
                let blocks = a
                    .content
                    .iter()
                    .filter_map(content_to_block)
                    .collect::<Vec<_>>();
                if !blocks.is_empty() {
                    out.push(json!({"role": "assistant", "content": blocks}));
                }
            }
            Message::ToolResult(tr) => {
                // Empty text blocks are invalid INSIDE tool_result content
                // too, so filter them; a tool that produced no output omits
                // `content` entirely (the field is optional for tool_result).
                let body: Vec<Value> = tr
                    .content
                    .iter()
                    .filter_map(|c| match c {
                        Content::Text { text } if !text.is_empty() => {
                            Some(json!({"type": "text", "text": text}))
                        }
                        Content::Image { data, mime_type } => Some(json!({
                            "type": "image",
                            "source": {"type": "base64", "media_type": mime_type, "data": data}
                        })),
                        _ => None,
                    })
                    .collect();
                let mut result = json!({
                    "type": "tool_result",
                    "tool_use_id": tr.tool_call_id,
                    "is_error": tr.is_error,
                });
                if !body.is_empty() {
                    result["content"] = json!(body);
                }
                out.push(json!({"role": "user", "content": [result]}));
            }
        }
    }
    out
}

fn content_to_block(c: &Content) -> Option<Value> {
    match c {
        // Anthropic rejects empty text blocks outright ("text content blocks
        // must be non-empty"), and models with interleaved thinking (opus-5)
        // can close a streamed text block with zero deltas, leaving an empty
        // Content::Text in stored history. Drop them at the replay boundary so
        // both fresh turns and already-persisted sessions stay valid.
        Content::Text { text } if text.is_empty() => None,
        Content::Text { text } => Some(json!({"type": "text", "text": text})),
        Content::Thinking {
            thinking,
            thinking_signature: Some(signature),
        } if !signature.is_empty()
            && !signature.starts_with(crate::providers::codex::REASONING_ITEM_MARKER) =>
        {
            Some(json!({
                "type": "thinking",
                "thinking": thinking,
                "signature": signature,
            }))
        }
        // Anthropic accepts replayed thinking only with its opaque signature.
        // Other providers legitimately produce unsigned reasoning in Ocean's
        // shared history shape — and Codex stores its encrypted reasoning items
        // behind REASONING_ITEM_MARKER, which is not an Anthropic signature.
        // Forwarding either creates an invalid request, while converting to
        // text would leak hidden chain-of-thought.
        Content::Thinking { .. } => None,
        Content::Image { data, mime_type } => Some(json!({
            "type": "image",
            "source": {"type": "base64", "media_type": mime_type, "data": data}
        })),
        Content::ToolCall {
            id,
            name,
            arguments,
            ..
        } => Some(json!({
            "type": "tool_use",
            "id": id,
            "name": name,
            "input": arguments,
        })),
    }
}

fn thinking_budget(level: ThinkingLevel) -> Option<u32> {
    match level {
        ThinkingLevel::Off => None,
        ThinkingLevel::Minimal => Some(1024),
        ThinkingLevel::Low => Some(2048),
        ThinkingLevel::Medium => Some(8192),
        ThinkingLevel::High => Some(16384),
        ThinkingLevel::Xhigh | ThinkingLevel::Max => Some(24576),
    }
}

/// Total token footprint for an Anthropic turn (OCEAN-188).
///
/// Anthropic reports cache tokens SEPARATELY from `input_tokens`:
/// `input_tokens` is the non-cached input only, while
/// `cache_creation_input_tokens` (cache_write) and `cache_read_input_tokens`
/// (cache_read) are reported alongside it and are NOT included in it. The full
/// footprint that hit the model is therefore input + output + cache_write +
/// cache_read. This keeps Anthropic consistent with the other providers, whose
/// reported totals already fold cache-read tokens into the prompt/input figure.
fn total_tokens(u: &crate::types::Usage) -> u64 {
    u.input + u.output + u.cache_write + u.cache_read
}

/// Map an Anthropic `stop_reason` string to our internal [`StopReason`],
/// mirroring `map_finish_reason` in `openai.rs`. `tool_use` means the model
/// wants a tool call; a full token budget or context window is a length
/// truncation; `end_turn` and `stop_sequence` are clean stops. Anything else
/// (e.g. `pause_turn` or an unrecognized value) falls through to a clean
/// `Stop`. A `refusal` never gets here: it ends the stream as an error.
fn map_stop_reason(reason: &str) -> StopReason {
    match reason {
        "tool_use" => StopReason::ToolUse,
        "max_tokens" | "model_context_window_exceeded" => StopReason::Length,
        "end_turn" | "stop_sequence" => StopReason::Stop,
        _ => StopReason::Stop,
    }
}

/// True for the Anthropic Messages family. Prompt caching via `cache_control`
/// breakpoints is an Anthropic-only feature, so we gate emission on the model's
/// API string. Any non-Anthropic backend routed through this provider (none
/// today, but the gate keeps the contract explicit and test-checkable) gets a
/// body with no `cache_control` markers.
fn is_anthropic_family(model: &Model) -> bool {
    model.api == "anthropic-messages" || model.provider == "anthropic"
}

const EPHEMERAL: &str = "ephemeral";

fn cache_control() -> Value {
    json!({"type": EPHEMERAL})
}

fn build_body(model: &Model, context: &Context, options: &StreamOptions) -> Value {
    let cache = is_anthropic_family(model);
    let max_tokens = options.max_tokens.unwrap_or(model.max_tokens);

    let mut body = json!({
        "model": model.id,
        "max_tokens": max_tokens,
        "messages": convert_messages(&context.messages),
        "stream": true,
    });

    // OCEAN-159: emit Anthropic prompt-caching breakpoints.
    //
    // Anthropic reads the cache prefix in a fixed order — tools, then system,
    // then messages — and a `cache_control` marker caches everything up to and
    // including the block it sits on. The API allows at most 4 breakpoints. We
    // place at most 3, on the *last* block of each region so the whole region
    // caches:
    //   1. last tool definition  -> caches every tool schema
    //   2. last system block     -> caches the system prompt
    //   3. the newest message    -> caches the whole conversation so far
    // Each round then writes only what it added and the next round reads it
    // back, instead of re-billing the full prompt. This is what makes
    // usage.cache_read non-zero on Anthropic at all.

    // OAuth-bearer (Claude Code plan) requests must LOOK like Claude Code:
    // Anthropic validates that oat01-token requests open their system prompt
    // with the Claude Code identity line (paired with the `anthropic-beta:
    // oauth-2025-04-20` header set in `apply_auth`) and 401s anything else.
    // The real system prompt rides as a SECOND block, so the identity block
    // stays byte-stable across turns and the cache breakpoint keeps sitting on
    // the LAST block of the stable system region. API-key requests keep the
    // pre-existing single-block shape untouched.
    if options.auth == AuthMethod::Bearer {
        let mut blocks = vec![json!({
            "type": "text",
            "text": CLAUDE_CODE_SYSTEM_INSTRUCTION,
        })];
        if let Some(sp) = &context.system_prompt {
            if cache {
                blocks.push(json!({
                    "type": "text",
                    "text": sp,
                    "cache_control": cache_control(),
                }));
            } else {
                blocks.push(json!({"type": "text", "text": sp}));
            }
        } else if cache {
            blocks[0]["cache_control"] = cache_control();
        }
        body["system"] = json!(blocks);
    } else if let Some(sp) = &context.system_prompt {
        if cache {
            // Convert the system prompt to a single text block carrying the
            // cache breakpoint (a bare string cannot hold cache_control).
            body["system"] = json!([{
                "type": "text",
                "text": sp,
                "cache_control": cache_control(),
            }]);
        } else {
            body["system"] = json!(sp);
        }
    }
    let kimi = model.provider == "kimi-coding";
    if let Some(session_id) = stable_session_id(options).filter(|_| kimi) {
        // Routes the requests of a chat to the server that holds its cached
        // prompt.
        body["metadata"] = json!({"user_id": session_id});
    }
    let id = model.id.as_str();
    // These take a thinking budget. Every later Claude model is on adaptive
    // thinking and answers a budget or a temperature with a 400.
    let budgeted = matches!(id, "claude-haiku-4-5" | "claude-sonnet-4-6");
    if let Some(t) = options.temperature.filter(|_| budgeted) {
        body["temperature"] = json!(t);
    }
    if kimi {
        // An effort instead of a thinking budget, except on K2.7 Code
        // Highspeed, which has neither. Off is the lowest: with thinking
        // disabled the plan refuses the request or hands it to an older model.
        if let Some(level) = options
            .reasoning
            .filter(|_| id != "kimi-for-coding-highspeed")
        {
            body["output_config"] = json!({"effort": three_step_effort(level)});
        }
    } else if budgeted {
        if let Some(budget) = options.reasoning.and_then(thinking_budget) {
            // Anthropic requires budget_tokens >= 1024 and strictly below
            // max_tokens. Preserve the caller's output cap by shrinking the
            // thinking budget rather than raising max_tokens past that cap.
            if max_tokens > 1024 {
                let budget = budget.min(max_tokens - 1);
                body["thinking"] = json!({"type": "enabled", "budget_tokens": budget});
            }
        }
    } else {
        // Opus 4.8/4.7 run without thinking unless asked; the rest of the
        // family thinks by default. With no level chosen each keeps its own
        // default.
        let off_by_default = matches!(id, "claude-opus-4-8" | "claude-opus-4-7");
        // Where Off is sent as `disabled`. Opus 5 accepts it too, but with
        // thinking disabled it can write a tool call into its visible text
        // instead of a `tool_use` block: the turn succeeds, the tool never
        // runs, and the text pollutes later rounds. In a tool loop Off is low
        // effort there. Haiku 5.5 accepts `disabled` (verified live
        // 2026-11-13); Fable 5.2 rejects it like Fable 5.1.
        let can_disable = off_by_default || matches!(id, "claude-sonnet-5" | "claude-haiku-5-5");
        match options.reasoning {
            None if off_by_default => {}
            Some(ThinkingLevel::Off) if can_disable => {
                body["thinking"] = json!({"type": "disabled"});
            }
            level => {
                body["thinking"] = if level == Some(ThinkingLevel::Off) && id == "claude-sonnet-5-5"
                {
                    // `between_tools` accepts no other field.
                    json!({"type": "between_tools"})
                } else {
                    // These models stream empty thinking text unless a
                    // summary is requested, which leaves every client's
                    // reasoning view blank. `display` changes visibility
                    // only; thinking is billed the same.
                    json!({"type": "adaptive", "display": "summarized"})
                };
                if let Some(level) = level {
                    body["output_config"] = json!({"effort": five_step_effort(level)});
                }
            }
        }
    }
    if !context.tools.is_empty() {
        let last = context.tools.len() - 1;
        let tools: Vec<Value> = context
            .tools
            .iter()
            .enumerate()
            .map(|(i, t)| {
                let mut v = json!({
                    "name": t.name,
                    "description": t.description,
                    "input_schema": t.parameters,
                });
                // Breakpoint on the last tool caches the whole tool-definition
                // prefix (tools are read before system/messages).
                if cache && i == last {
                    v["cache_control"] = cache_control();
                }
                v
            })
            .collect();
        body["tools"] = json!(tools);
    }

    // Rolling message breakpoint: mark the last cacheable block of the newest
    // message, so this request writes its own tail and the next one reads it.
    // Marking an older message bills the newest one at the full input price
    // now and as a cache write one round later. The entry the previous request
    // wrote is found by Anthropic's look-back from this marker (20 positions; a
    // run of tool calls or of tool results counts as one), so a second message
    // marker is not needed.
    //
    // cache_control may not sit on thinking blocks, and empty text never gets
    // past `convert_messages`. A message that holds only thinking has nothing
    // to mark, so the search continues into the message before it.
    //
    // A lone message without a session is a one-shot request. No later request
    // repeats it, so a marker would only bill it at the cache-write price.
    let one_shot =
        options.session_id.is_none() && body["messages"].as_array().is_some_and(|m| m.len() == 1);
    if cache && !one_shot {
        let newest_cacheable = body["messages"]
            .as_array_mut()
            .into_iter()
            .flatten()
            .rev()
            .filter_map(|message| message.get_mut("content").and_then(Value::as_array_mut))
            .flat_map(|content| content.iter_mut().rev())
            .find(|block| {
                !matches!(
                    block.get("type").and_then(Value::as_str),
                    Some("thinking") | Some("redacted_thinking")
                )
            });
        if let Some(block) = newest_cacheable {
            block["cache_control"] = cache_control();
        }
    }

    body
}

#[derive(Default)]
struct BlockState {
    kind: BlockKind,
    text_buf: String,
    json_buf: String,
    tool_id: String,
    tool_name: String,
    signature: Option<String>,
}

#[derive(Default, PartialEq, Eq, Clone, Copy)]
enum BlockKind {
    #[default]
    Unknown,
    Text,
    Thinking,
    ToolUse,
}

/// The key for a request. The one in the environment is Anthropic's: the Kimi
/// Code plan shares this adapter, and a fallback there would send Kimi another
/// vendor's secret.
fn resolve_api_key(
    provider: &str,
    explicit: Option<&str>,
    anthropic_env: Option<String>,
) -> Result<String> {
    explicit
        .map(str::to_string)
        .or_else(|| anthropic_env.filter(|_| provider == "anthropic"))
        .ok_or_else(|| Error::MissingApiKey(provider.to_string()))
}

/// Apply the chosen auth method to an Anthropic request builder.
///
/// `ApiKey` (the default, and the historical Anthropic convention) sets
/// `x-api-key: <secret>`. `Bearer` uses `reqwest`'s `bearer_auth`, which sets
/// `authorization: Bearer <secret>` and does NOT set `x-api-key` — the OAuth
/// path used when the credential is an access token (Claude Code plan OAuth)
/// rather than an API key. Bearer ALSO sends the mandatory
/// `anthropic-beta: oauth-2025-04-20` flag: Anthropic rejects oat01 bearers
/// without it, and API-key requests must not grow new headers.
///
/// Extracted from the retry closure so the wire shape is directly testable
/// without an HTTP round-trip; `AnthropicProvider::stream` delegates here.
fn apply_auth(
    req: reqwest::RequestBuilder,
    method: AuthMethod,
    secret: &str,
) -> reqwest::RequestBuilder {
    match method {
        AuthMethod::ApiKey => req.header("x-api-key", secret),
        AuthMethod::Bearer => req.bearer_auth(secret),
    }
}

/// The one `anthropic-beta` value a request needs: the OAuth beta for a
/// bearer token (Anthropic rejects oat01 tokens without it), and the
/// binding-controls beta when the body asks for a mismatched thinking block
/// to be dropped (`thinking.block_binding`), which the API accepts only under
/// that beta. `None` when neither applies. Composed once so the header is
/// never sent twice.
fn beta_header(body: &Value, method: AuthMethod) -> Option<String> {
    let mut betas = Vec::new();
    if method == AuthMethod::Bearer {
        betas.push(ANTHROPIC_OAUTH_BETA);
    }
    if body["thinking"].get("block_binding").is_some() {
        betas.push(ANTHROPIC_BINDING_BETA);
    }
    (!betas.is_empty()).then(|| betas.join(","))
}

/// Authorize a request and give it its beta header: the one place both are
/// applied, so a request can be built and inspected the way it is sent.
fn authorize(
    req: reqwest::RequestBuilder,
    method: AuthMethod,
    secret: &str,
    body: &Value,
) -> reqwest::RequestBuilder {
    let req = apply_auth(req, method, secret);
    match beta_header(body, method) {
        Some(beta) => req.header("anthropic-beta", beta),
        None => req,
    }
}

#[async_trait]
impl Provider for AnthropicProvider {
    async fn stream(
        &self,
        model: &Model,
        context: &Context,
        options: &StreamOptions,
    ) -> Result<AssistantMessageEventStream> {
        let api_key = resolve_api_key(
            &model.provider,
            options.api_key.as_deref(),
            std::env::var("ANTHROPIC_API_KEY").ok(),
        )?;
        let base_url = options
            .base_url
            .clone()
            .unwrap_or_else(|| model.base_url.clone());
        let url = format!("{}/v1/messages", base_url.trim_end_matches('/'));
        let mut body = build_body(model, context, options);
        let checks_bindings = runs_prefix_binding_check(&model.id);
        let credential = credential_key(&api_key);
        // An account known to reject replayed blocks gets the recovery up
        // front: the drop control, or the strip where the thinking shape can
        // carry no control. Every other account sends main's exact request.
        let dropping = checks_bindings && binding_enforced(credential);
        if dropping && !request_block_drop(&mut body) {
            strip_thinking_blocks(&mut body);
        }
        let cancel = options.cancel.clone();
        let extra_headers: BTreeMap<String, String> = options.headers.clone();
        let auth = options.auth;

        let send = |body: Value| {
            // Each attempt is captured as sent, so a capture shows the control
            // or the stripped history a recovery actually carried.
            crate::prompt_capture::capture_request_body(
                &model.api,
                &model.provider,
                &model.id,
                &body,
            );
            let client = self.client.clone();
            let url = url.clone();
            let api_key = api_key.clone();
            let extra_headers = extra_headers.clone();
            with_retry_observed(
                options.effective_retry_config(),
                cancel.as_ref(),
                options.retry_observer.as_ref(),
                move |_attempt| {
                    let client = client.clone();
                    let url = url.clone();
                    let api_key = api_key.clone();
                    let body = body.clone();
                    let extra_headers = extra_headers.clone();
                    async move {
                        let mut req = client
                            .post(&url)
                            .header("anthropic-version", ANTHROPIC_VERSION)
                            .header("accept", "text/event-stream")
                            .header("content-type", "application/json");
                        req = authorize(req, auth, &api_key, &body);
                        for (k, v) in extra_headers {
                            req = req.header(k, v);
                        }
                        let r = match req.json(&body).send().await {
                            Ok(r) => r,
                            Err(e) => {
                                return if e.is_timeout() || e.is_connect() {
                                    Attempt::Retry {
                                        error: Error::from(e),
                                        retry_after: None,
                                    }
                                } else {
                                    Attempt::Fatal(Error::from(e))
                                }
                            }
                        };
                        let status = r.status();
                        if status.is_success() {
                            return Attempt::Ok(r);
                        }
                        let retry_after = r
                            .headers()
                            .get("retry-after")
                            .and_then(|v| v.to_str().ok())
                            .and_then(parse_retry_after);
                        let body = r.text().await.unwrap_or_default();
                        let err = Error::ProviderError {
                            status: status.as_u16(),
                            body,
                        };
                        match classify_response(status.as_u16(), provider_error_body(&err)) {
                            Some(_) => Attempt::Retry {
                                error: err,
                                retry_after,
                            },
                            None => Attempt::Fatal(err),
                        }
                    }
                },
            )
        };

        let resp = match send(body.clone()).await {
            // The account rejects a replayed thinking block whose history
            // changed. The 400 is decided before any output, so one retry is
            // side-effect free: ask for the block to be dropped, or when the
            // thinking shape cannot carry that control, strip the blocks. The
            // credential is remembered so later requests ask up front.
            Err(Error::ProviderError {
                status: 400,
                body: text,
            }) if checks_bindings && !dropping && names_binding_mismatch(&text) => {
                remember_binding_enforced(credential);
                let recovered = request_block_drop(&mut body) || strip_thinking_blocks(&mut body);
                if !recovered {
                    return Err(Error::ProviderError {
                        status: 400,
                        body: text,
                    });
                }
                tracing::warn!(
                    model = %model.id,
                    "the account rejects a replayed thinking block whose history changed; retrying with the block dropped, and asking for that up front from now on"
                );
                send(body.clone()).await?
            }
            other => other?,
        };

        let api = model.api.clone();
        let provider = model.provider.clone();
        let model_id = model.id.clone();
        let cancel_for_stream = cancel.clone();

        let s = stream! {
            yield Ok(AssistantMessageEvent::Start);

            let byte_stream = resp.bytes_stream();
            let mut sse = byte_stream.eventsource();

            let mut blocks: std::collections::HashMap<usize, BlockState> = std::collections::HashMap::new();
            let mut order: Vec<usize> = Vec::new();
            let mut stop = StopReason::Stop;
            // The protocol's terminal marker. A stream that ends without it was
            // cut off by the transport, not completed by the API — see
            // `unterminated_stream_error`.
            let mut saw_terminal = false;
            let mut usage = Usage::default();
            let mut response_model: Option<String> = None;
            // The message of a turn that ends with `text` instead of a reply.
            let failed = |response_model: &Option<String>, usage: &Usage, text: String| {
                AssistantMessage {
                    content: vec![],
                    api: api.clone(),
                    provider: provider.clone(),
                    model: response_model.clone().unwrap_or_else(|| model_id.clone()),
                    usage: usage.clone(),
                    stop_reason: StopReason::Error,
                    error_message: Some(text),
                    timestamp: now_ms(),
                }
            };

            while let Some(ev) = sse.next().await {
                if let Some(c) = &cancel_for_stream {
                    if c.is_cancelled() {
                        yield Err(Error::Cancelled);
                        return;
                    }
                }
                let ev = match ev {
                    Ok(e) => e,
                    Err(EventStreamError::Transport(e)) => {
                        yield Err(Error::from(e));
                        return;
                    }
                    Err(e) => {
                        yield Err(Error::InvalidResponse(format!("sse: {e}")));
                        return;
                    }
                };
                if ev.data.is_empty() {
                    continue;
                }
                let parsed: SseEvent = match serde_json::from_str(&ev.data) {
                    Ok(p) => p,
                    Err(e) => {
                        // An SSE data frame we couldn't parse. Skip to stay
                        // resilient, but log it (OCEAN-101) so a malformed frame
                        // isn't an invisible black hole.
                        tracing::warn!(error = %e, "skipping unparseable Anthropic SSE frame");
                        continue;
                    }
                };
                match parsed {
                    SseEvent::Ping | SseEvent::Other => {}
                    SseEvent::MessageStart { message } => {
                        // The envelope's non-content fields, for diagnosing
                        // what the API did to the request (no message text).
                        tracing::debug!(frame = %ev.data.chars().take(2048).collect::<String>(), "anthropic message_start");
                        if let Some(m) = message.model { response_model = Some(m); }
                        note_input_transformations(&model_id, &message.input_transformations);
                        if let Some(u) = message.usage {
                            usage.input += u.input_tokens;
                            usage.cache_read += u.cache_read_input_tokens;
                            usage.cache_write += u.cache_creation_input_tokens;
                        }
                    }
                    SseEvent::ContentBlockStart { index, content_block } => {
                        let st = blocks.entry(index).or_default();
                        order.push(index);
                        match content_block {
                            BlockStart::Text {} => {
                                st.kind = BlockKind::Text;
                                yield Ok(AssistantMessageEvent::TextStart { content_index: index });
                            }
                            BlockStart::Thinking {} => {
                                st.kind = BlockKind::Thinking;
                                yield Ok(AssistantMessageEvent::ThinkingStart { content_index: index });
                            }
                            BlockStart::ToolUse { id, name } => {
                                st.kind = BlockKind::ToolUse;
                                st.tool_id = id.clone();
                                st.tool_name = name.clone();
                                yield Ok(AssistantMessageEvent::ToolCallStart {
                                    content_index: index,
                                    id,
                                    name,
                                });
                            }
                            BlockStart::Other => {
                                // Unmapped block kind (redacted_thinking,
                                // server_tool_use, web_search_result, image
                                // output, …). We have no Content variant for it,
                                // but log so the drop is visible instead of
                                // silent (OCEAN-101).
                                tracing::warn!(
                                    content_index = index,
                                    "Anthropic content_block_start of an unmapped kind; its content will be dropped"
                                );
                            }
                        }
                    }
                    SseEvent::ContentBlockDelta { index, delta } => {
                        let st = blocks.entry(index).or_default();
                        match delta {
                            BlockDelta::TextDelta { text } => {
                                st.text_buf.push_str(&text);
                                yield Ok(AssistantMessageEvent::TextDelta { content_index: index, delta: text });
                            }
                            BlockDelta::ThinkingDelta { thinking } => {
                                st.text_buf.push_str(&thinking);
                                yield Ok(AssistantMessageEvent::ThinkingDelta { content_index: index, delta: thinking });
                            }
                            BlockDelta::InputJsonDelta { partial_json } => {
                                st.json_buf.push_str(&partial_json);
                                yield Ok(AssistantMessageEvent::ToolCallDelta { content_index: index, delta: partial_json });
                            }
                            BlockDelta::SignatureDelta { signature } => {
                                st.signature = Some(signature);
                            }
                            BlockDelta::Other => {
                                tracing::warn!(
                                    content_index = index,
                                    "Anthropic content_block_delta of an unmapped kind; dropping its delta"
                                );
                            }
                        }
                    }
                    SseEvent::ContentBlockStop { index } => {
                        if let Some(st) = blocks.get(&index) {
                            match st.kind {
                                BlockKind::Text => {
                                    yield Ok(AssistantMessageEvent::TextEnd { content_index: index, content: st.text_buf.clone() });
                                }
                                BlockKind::Thinking => {
                                    yield Ok(AssistantMessageEvent::ThinkingEnd { content_index: index, content: st.text_buf.clone() });
                                }
                                BlockKind::ToolUse => {
                                    // Malformed input fails closed (refused by the runtime), never `{}`.
                                    let args: Value = crate::tool_args::finalize_tool_arguments(&st.json_buf);
                                    yield Ok(AssistantMessageEvent::ToolCallEnd {
                                        content_index: index,
                                        id: st.tool_id.clone(),
                                        name: st.tool_name.clone(),
                                        arguments: args,
                                    });
                                }
                                BlockKind::Unknown => {}
                            }
                        }
                    }
                    SseEvent::MessageDelta { delta, usage: maybe_usage } => {
                        if let Some(u) = maybe_usage {
                            apply_message_delta_usage(&mut usage, &u);
                        }
                        if delta.stop_reason.as_deref() == Some("refusal") {
                            // A safety classifier declined, perhaps partway:
                            // whatever arrived is to be discarded, complete
                            // tool calls included.
                            let text = delta.stop_details["explanation"]
                                .as_str()
                                .unwrap_or("Claude declined to answer this request");
                            usage.total_tokens = total_tokens(&usage);
                            let error = failed(&response_model, &usage, text.to_string());
                            yield Ok(AssistantMessageEvent::Error { reason: StopReason::Error, error });
                            return;
                        }
                        if let Some(reason) = delta.stop_reason {
                            stop = map_stop_reason(reason.as_str());
                        }
                        saw_terminal = true;
                    }
                    SseEvent::MessageStop => {
                        saw_terminal = true;
                    }
                    SseEvent::Error { error } => {
                        // Anthropic can report availability failures inside
                        // an HTTP-200 SSE stream. Caller/content and unknown
                        // errors remain terminal message events.
                        let sent = json!({"type": error.kind, "message": error.message});
                        if let Some(error) = in_stream_error(&sent) {
                            yield Err(error);
                            return;
                        }
                        let err_msg = format!("{}: {}", error.kind, error.message);
                        usage.total_tokens = total_tokens(&usage);
                        let error = failed(&response_model, &usage, err_msg);
                        yield Ok(AssistantMessageEvent::Error { reason: StopReason::Error, error });
                        return;
                    }
                }
            }

            // OCEAN-188: Anthropic reports `cache_creation_input_tokens` (->
            // cache_write) and `cache_read_input_tokens` (-> cache_read) as
            // fields SEPARATE from `input_tokens` — `input_tokens` counts only
            // the non-cached input. So input + output alone under-counts the
            // total whenever prompt caching is active (the cache footprint goes
            // invisible in the HUD). The true model footprint includes both
            // cache buckets. This also matches every other provider's
            // convention, where cache-read tokens are already folded into the
            // provider-reported total (OpenAI/Gemini: cached_tokens ⊆
            // prompt/total; Codex: cached ⊆ input ⊆ total).
            usage.total_tokens = total_tokens(&usage);

            // The stream ended without `message_stop` (or a `message_delta`
            // stop_reason): the API never finished the message. Report a
            // transport-class error rather than a clean completion — truncated
            // text must not be persisted as a finished assistant turn.
            if !saw_terminal {
                yield Err(super::unterminated_stream_error("Anthropic", "message_stop"));
                return;
            }

            let mut out_content = Vec::with_capacity(order.len());
            for idx in &order {
                if let Some(st) = blocks.get(idx) {
                    match st.kind {
                        BlockKind::Text => out_content.push(Content::Text { text: st.text_buf.clone() }),
                        BlockKind::Thinking => out_content.push(Content::Thinking {
                            thinking: st.text_buf.clone(),
                            thinking_signature: st.signature.clone(),
                        }),
                        BlockKind::ToolUse => {
                            // Malformed input fails closed (refused by the runtime), never `{}`.
                            let args: Value = crate::tool_args::finalize_tool_arguments(&st.json_buf);
                            out_content.push(Content::ToolCall {
                                id: st.tool_id.clone(),
                                name: st.tool_name.clone(),
                                arguments: args,
                                thought_signature: None,
                            });
                        }
                        BlockKind::Unknown => {}
                    }
                }
            }
            let message = AssistantMessage {
                content: out_content,
                api,
                provider,
                model: response_model.unwrap_or(model_id),
                usage,
                stop_reason: stop,
                error_message: None,
                timestamp: now_ms(),
            };
            yield Ok(AssistantMessageEvent::Done { reason: stop, message });
        };

        Ok(s.boxed())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{Context, Message, Tool, Usage};

    fn anthropic_model() -> Model {
        Model::anthropic_claude_sonnet_4_6()
    }

    #[test]
    fn is_anthropic_family_matches_api_or_provider() {
        let mut model = non_anthropic_model();
        assert!(!is_anthropic_family(&model));

        model.api = "anthropic-messages".into();
        assert!(is_anthropic_family(&model));

        model.api = "openai-completions".into();
        model.provider = "anthropic".into();
        assert!(is_anthropic_family(&model));
    }

    #[tokio::test]
    async fn transient_sse_errors_keep_their_availability_class() {
        use std::io::{Read, Write};

        for (kind, expected_status) in [
            ("rate_limit_error", Some(429)),
            ("api_error", Some(500)),
            ("timeout_error", Some(504)),
            ("overloaded_error", Some(529)),
            ("invalid_request_error", None),
        ] {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let address = listener.local_addr().unwrap();
            let data = json!({"type": "error", "error": {"type": kind, "message": "fixture"}});
            let server = std::thread::spawn(move || {
                let (mut socket, _) = listener.accept().unwrap();
                let mut request = [0; 8192];
                assert!(socket.read(&mut request).unwrap() > 0);
                let body = format!("event: error\ndata: {data}\n\n");
                write!(socket, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body).unwrap();
            });
            let options = StreamOptions {
                api_key: Some("test-key".into()),
                base_url: Some(format!("http://{address}")),
                ..Default::default()
            };
            let events: Vec<_> = AnthropicProvider::new()
                .stream(&anthropic_model(), &Context::default(), &options)
                .await
                .unwrap()
                .collect()
                .await;
            server.join().unwrap();
            assert!(matches!(
                events.first(),
                Some(Ok(AssistantMessageEvent::Start))
            ));
            match (events.into_iter().nth(1).unwrap(), expected_status) {
                (Err(Error::ProviderError { status, body }), Some(expected)) => {
                    assert_eq!(status, expected, "{kind}");
                    assert!(body.contains(kind), "{kind}: {body}");
                }
                (Ok(AssistantMessageEvent::Error { error, .. }), None) => {
                    assert_eq!(
                        error.error_message.as_deref(),
                        Some("invalid_request_error: fixture")
                    );
                }
                (actual, expected) => panic!("{kind}: expected {expected:?}, got {actual:?}"),
            }
        }
    }

    /// A call cut off mid-argument, sent through the whole stream path: it ends
    /// marked invalid (so the runtime refuses it), never as an empty object.
    #[tokio::test]
    async fn malformed_input_json_delta_fails_closed_through_the_stream() {
        use std::io::{Read, Write};

        let body: String = [
            json!({"type": "message_start", "message": {"id": "m", "type": "message", "role": "assistant", "content": [], "model": "fixture", "usage": {"input_tokens": 1, "output_tokens": 1}}}),
            json!({"type": "content_block_start", "index": 0, "content_block": {"type": "tool_use", "id": "call_1", "name": "read", "input": {}}}),
            json!({"type": "content_block_delta", "index": 0, "delta": {"type": "input_json_delta", "partial_json": "{\"path\": \"SECRET"}}),
            json!({"type": "content_block_stop", "index": 0}),
            json!({"type": "message_delta", "delta": {"stop_reason": "tool_use"}, "usage": {"output_tokens": 2}}),
            json!({"type": "message_stop"}),
        ]
        .iter()
        .map(|event| format!("event: {}\ndata: {event}\n\n", event["type"].as_str().unwrap()))
        .collect();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            let mut request = [0; 8192];
            assert!(socket.read(&mut request).unwrap() > 0);
            write!(socket, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body).unwrap();
        });
        let options = StreamOptions {
            api_key: Some("test-key".into()),
            base_url: Some(format!("http://{address}")),
            ..Default::default()
        };
        let events: Vec<_> = AnthropicProvider::new()
            .stream(&anthropic_model(), &Context::default(), &options)
            .await
            .unwrap()
            .collect()
            .await;
        server.join().unwrap();
        let ended = events
            .iter()
            .find_map(|event| match event {
                Ok(AssistantMessageEvent::ToolCallEnd { arguments, .. }) => Some(arguments.clone()),
                _ => None,
            })
            .expect("the call is kept, not dropped");
        assert!(crate::tool_args::invalid_tool_arguments_message(&ended).is_some());
        assert_ne!(ended, json!({}));
        assert!(!ended.to_string().contains("SECRET"));
        let Some(Ok(AssistantMessageEvent::Done { message, .. })) = events.last() else {
            panic!("no final message: {events:?}");
        };
        assert!(message.content.iter().any(|content| matches!(
            content,
            Content::ToolCall { arguments, .. } if *arguments == ended
        )));
    }

    /// After a switch to this provider, a refused call replays as valid history.
    #[test]
    fn marker_replays_as_a_json_object_tool_use_input() {
        let marker = crate::tool_args::finalize_tool_arguments("{\"path\": \"a");
        let context = Context {
            messages: refused_call_history(&marker),
            ..Default::default()
        };
        let messages = convert_messages(&context.messages);
        let input = messages
            .iter()
            .flat_map(|message| message["content"].as_array().into_iter().flatten())
            .find(|block| block["type"] == "tool_use")
            .map(|block| block["input"].clone())
            .expect("the call is replayed");
        assert!(input.is_object());
        assert_eq!(input, marker);
        let body = build_body(&anthropic_model(), &context, &StreamOptions::default());
        assert!(serde_json::to_string(&body).is_ok());
    }

    fn refused_call_history(marker: &Value) -> Vec<Message> {
        vec![
            Message::user_text("read a"),
            Message::Assistant(AssistantMessage {
                content: vec![Content::ToolCall {
                    id: "call_1".into(),
                    name: "read".into(),
                    arguments: marker.clone(),
                    thought_signature: None,
                }],
                api: "openai-completions".into(),
                provider: "ollama".into(),
                model: "fixture".into(),
                usage: Usage::default(),
                stop_reason: StopReason::ToolUse,
                error_message: None,
                timestamp: now_ms(),
            }),
            Message::ToolResult(crate::types::ToolResultMessage {
                tool_call_id: "call_1".into(),
                tool_name: "read".into(),
                content: vec![Content::text("tool not run")],
                is_error: true,
                timestamp: now_ms(),
            }),
        ]
    }

    #[test]
    fn current_claude_models_use_adaptive_effort_without_budget() {
        let summarized = json!({"type":"adaptive","display":"summarized"});
        for id in [
            "claude-fable-5-1",
            "claude-opus-5-5",
            "claude-opus-5",
            "claude-sonnet-5",
            "claude-opus-4-8",
            "claude-opus-4-7",
        ] {
            let mut model = anthropic_model();
            model.id = id.into();
            // Off is `disabled` only where that is both accepted and safe in a
            // tool loop. Opus 5 accepts it but then writes tool calls as text.
            let off_disables = matches!(
                id,
                "claude-sonnet-5" | "claude-opus-4-8" | "claude-opus-4-7"
            );
            for (level, expected) in [
                (ThinkingLevel::Off, "low"),
                (ThinkingLevel::Medium, "medium"),
                (ThinkingLevel::Xhigh, "xhigh"),
                (ThinkingLevel::Max, "max"),
            ] {
                let options = StreamOptions {
                    reasoning: Some(level),
                    temperature: Some(1.0),
                    ..Default::default()
                };
                let body = build_body(&model, &Context::default(), &options);
                if level == ThinkingLevel::Off && off_disables {
                    assert_eq!(body["thinking"], json!({"type":"disabled"}), "{id}");
                    assert!(body.get("output_config").is_none());
                } else {
                    assert_eq!(body["thinking"], summarized, "{id}");
                    assert_eq!(body["output_config"]["effort"], expected, "{id}");
                }
                // Sampling parameters are a 400 on every one of these models,
                // with thinking on or off.
                assert!(body.get("temperature").is_none(), "{id}");
                assert!(body["thinking"].get("budget_tokens").is_none(), "{id}");
            }

            // No level chosen: each model keeps its own provider default.
            // Opus 4.8/4.7 do not think unless asked, so nothing is sent.
            let options = StreamOptions {
                temperature: Some(1.0),
                ..Default::default()
            };
            let body = build_body(&model, &Context::default(), &options);
            if matches!(id, "claude-opus-4-8" | "claude-opus-4-7") {
                assert!(body.get("thinking").is_none(), "{id}");
            } else {
                assert_eq!(body["thinking"], summarized, "{id}");
            }
            assert!(body.get("output_config").is_none(), "{id}");
            assert!(body.get("temperature").is_none(), "{id}");
        }
    }

    #[test]
    fn budget_models_keep_enabled_thinking_and_never_request_a_display() {
        for model in [
            Model::claude("claude-haiku-4-5", 200_000, 64_000),
            Model::anthropic_claude_sonnet_4_6(),
        ] {
            let body = build_body(
                &model,
                &Context::default(),
                &StreamOptions {
                    reasoning: Some(ThinkingLevel::Medium),
                    ..Default::default()
                },
            );
            assert_eq!(body["thinking"]["type"], "enabled", "{}", model.id);
            assert!(body["thinking"].get("display").is_none(), "{}", model.id);
            assert!(body.get("output_config").is_none(), "{}", model.id);

            for reasoning in [Some(ThinkingLevel::Off), None] {
                let body = build_body(
                    &model,
                    &Context::default(),
                    &StreamOptions {
                        reasoning,
                        ..Default::default()
                    },
                );
                assert!(body.get("thinking").is_none(), "{}", model.id);
            }
        }
    }

    #[test]
    fn sonnet_5_5_off_uses_between_tools_and_other_efforts_use_adaptive() {
        let adaptive = json!({"type":"adaptive","display":"summarized"});
        let model = Model::claude("claude-sonnet-5-5", 1_000_000, 128_000);
        for (level, effort) in [
            (ThinkingLevel::Off, "low"),
            (ThinkingLevel::Minimal, "low"),
            (ThinkingLevel::Low, "low"),
            (ThinkingLevel::High, "high"),
            (ThinkingLevel::Xhigh, "xhigh"),
            (ThinkingLevel::Max, "max"),
        ] {
            let options = StreamOptions {
                reasoning: Some(level),
                temperature: Some(0.5),
                ..Default::default()
            };
            let body = build_body(&model, &Context::default(), &options);
            if level == ThinkingLevel::Off {
                // Any field beside `type` is a 400 with `between_tools`.
                assert_eq!(body["thinking"], json!({"type":"between_tools"}));
            } else {
                assert_eq!(body["thinking"], adaptive);
            }
            assert_eq!(body["output_config"]["effort"], effort);
            assert!(body.get("temperature").is_none());
        }
        let body = build_body(&model, &Context::default(), &StreamOptions::default());
        assert_eq!(body["thinking"], adaptive);
    }

    #[test]
    fn a_claude_model_this_build_does_not_know_is_a_newer_one() {
        let mut model = anthropic_model();
        model.id = "claude-opus-6".into();
        let options = StreamOptions {
            reasoning: Some(ThinkingLevel::High),
            temperature: Some(0.5),
            ..Default::default()
        };
        let body = build_body(&model, &Context::default(), &options);
        assert_eq!(body["thinking"]["type"], "adaptive");
        assert_eq!(body["output_config"]["effort"], "high");
        assert!(body.get("temperature").is_none());
    }

    #[test]
    fn every_offered_effort_changes_the_request() {
        super::super::assert_offered_efforts_differ(
            &["claude-code", "anthropic", "kimi-coding"],
            build_body,
        );
    }

    /// Kimi's plan takes `low`, `high` or `max` as `output_config.effort`. It
    /// knows no thinking budget, and with thinking disabled it refuses the
    /// request or answers with an older model.
    #[test]
    fn kimi_code_takes_an_effort_and_a_cache_key() {
        let mut kimi = Model::kimi_coding(
            "k3.1-pro",
            "https://api.kimi.com/coding",
            1_048_576,
            131_072,
        );
        for (level, effort) in [
            (ThinkingLevel::Off, "low"),
            (ThinkingLevel::Low, "low"),
            (ThinkingLevel::Medium, "high"),
            (ThinkingLevel::High, "high"),
            (ThinkingLevel::Xhigh, "max"),
            (ThinkingLevel::Max, "max"),
        ] {
            let options = StreamOptions {
                reasoning: Some(level),
                temperature: Some(0.5),
                session_id: Some("session-1".into()),
                ..Default::default()
            };
            let body = build_body(&kimi, &Context::default(), &options);
            assert_eq!(
                body["output_config"],
                json!({"effort": effort}),
                "{level:?}"
            );
            assert_eq!(body["metadata"], json!({"user_id": "session-1"}));
            assert!(body.get("thinking").is_none(), "{body}");
            assert!(body.get("temperature").is_none(), "{body}");
        }

        let options = StreamOptions {
            reasoning: Some(ThinkingLevel::High),
            ..Default::default()
        };
        // K2.7 Code Highspeed has no effort to set.
        kimi.id = "kimi-for-coding-highspeed".into();
        let body = build_body(&kimi, &Context::default(), &options);
        assert!(body.get("output_config").is_none(), "{body}");
        assert!(body.get("thinking").is_none(), "{body}");

        // Anthropic gets neither field for it.
        let options = StreamOptions {
            session_id: Some("session-1".into()),
            ..options
        };
        let body = build_body(&anthropic_model(), &Context::default(), &options);
        assert!(body.get("metadata").is_none(), "{body}");
        assert!(body["thinking"].get("budget_tokens").is_some(), "{body}");
    }

    #[test]
    fn haiku_high_thinking_budget_stays_below_max_tokens() {
        let options = StreamOptions {
            reasoning: Some(ThinkingLevel::High),
            max_tokens: Some(8192),
            ..Default::default()
        };
        let body = build_body(
            &Model::claude("claude-haiku-4-5", 200_000, 64_000),
            &Context::default(),
            &options,
        );

        let max_tokens = body["max_tokens"].as_u64().expect("max_tokens");
        let budget = body["thinking"]["budget_tokens"]
            .as_u64()
            .expect("thinking budget");
        assert!(
            budget < max_tokens,
            "Anthropic requires thinking.budget_tokens < max_tokens: {body}"
        );
    }

    // A non-Anthropic model routed through this provider's build_body — used to
    // prove cache_control is gated to the Anthropic family only.
    fn non_anthropic_model() -> Model {
        let mut m = Model::anthropic_claude_sonnet_4_6();
        m.api = "openai-completions".into();
        m.provider = "openai".into();
        m
    }

    fn tool(name: &str) -> Tool {
        Tool {
            name: name.into(),
            description: format!("{name} tool"),
            parameters: json!({"type": "object", "properties": {}}),
        }
    }

    fn ctx_with_history() -> Context {
        Context {
            system_prompt: Some("You are a helpful assistant.".into()),
            messages: vec![
                Message::user_text("first turn"),
                Message::user_text("second turn"),
                Message::user_text("newest turn"),
            ],
            tools: vec![tool("read_file"), tool("write_file")],
            dynamic_tool_declarations: Vec::new(),
            tool_choice: crate::types::ToolChoice::Auto,
        }
    }

    /// Options of a request that belongs to an agent session.
    fn session_options() -> StreamOptions {
        StreamOptions {
            session_id: Some("session-1".into()),
            ..Default::default()
        }
    }

    /// Every message block that carries a cache marker, as
    /// `(message index, block index)`.
    fn marked_message_blocks(body: &Value) -> Vec<(usize, usize)> {
        let mut marked = Vec::new();
        for (m, message) in body["messages"].as_array().unwrap().iter().enumerate() {
            for (b, block) in message["content"].as_array().unwrap().iter().enumerate() {
                if block.get("cache_control").is_some() {
                    assert_eq!(block["cache_control"], json!({"type": "ephemeral"}));
                    marked.push((m, b));
                }
            }
        }
        marked
    }

    fn claude_reply(content: Vec<Content>) -> Message {
        Message::Assistant(AssistantMessage {
            content,
            api: "anthropic-messages".into(),
            provider: "anthropic".into(),
            model: "claude-opus-5".into(),
            usage: Usage::default(),
            stop_reason: StopReason::Stop,
            error_message: None,
            timestamp: now_ms(),
        })
    }

    #[test]
    fn assistant_unsigned_thinking_is_dropped_before_anthropic_replay() {
        let messages = vec![Message::Assistant(AssistantMessage {
            content: vec![
                Content::Thinking {
                    thinking: "cross-provider private reasoning".into(),
                    thinking_signature: None,
                },
                Content::Thinking {
                    thinking: "reasoning with an empty signature".into(),
                    thinking_signature: Some(String::new()),
                },
                Content::text("visible answer"),
            ],
            api: "openai-completions".into(),
            provider: "deepseek".into(),
            model: "deepseek-v4".into(),
            usage: Usage::default(),
            stop_reason: StopReason::Stop,
            error_message: None,
            timestamp: now_ms(),
        })];

        let out = convert_messages(&messages);
        let blocks = out[0]["content"].as_array().expect("content blocks");
        assert_eq!(blocks, &[json!({"type": "text", "text": "visible answer"})]);
        let serialized = serde_json::to_string(&out).unwrap();
        assert!(
            !serialized.contains("cross-provider private reasoning")
                && !serialized.contains("reasoning with an empty signature"),
            "unsigned thinking must not reach Anthropic or leak as text: {serialized}"
        );
    }

    // Codex stores encrypted Responses reasoning items behind its
    // REASONING_ITEM_MARKER prefix in thinking_signature. That is NOT an
    // Anthropic signature — replaying it would 400 the request (and leak
    // another provider's reasoning payload). It must be dropped like unsigned
    // thinking.
    #[test]
    fn codex_marked_thinking_is_not_replayed_to_anthropic() {
        let messages = vec![Message::Assistant(AssistantMessage {
            content: vec![
                Content::Thinking {
                    thinking: "codex summary".into(),
                    thinking_signature: Some(format!(
                        "{}{}",
                        crate::providers::codex::REASONING_ITEM_MARKER,
                        json!({"type": "reasoning", "id": "rs_1", "encrypted_content": "blob"})
                    )),
                },
                Content::text("visible answer"),
            ],
            api: "responses".into(),
            provider: "codex".into(),
            model: "gpt-5.6".into(),
            usage: Usage::default(),
            stop_reason: StopReason::Stop,
            error_message: None,
            timestamp: now_ms(),
        })];

        let out = convert_messages(&messages);
        let blocks = out[0]["content"].as_array().expect("content blocks");
        assert_eq!(blocks, &[json!({"type": "text", "text": "visible answer"})]);
        let serialized = serde_json::to_string(&out).unwrap();
        assert!(
            !serialized.contains("encrypted_content") && !serialized.contains("rs_1"),
            "codex reasoning payload must not reach Anthropic: {serialized}"
        );
    }

    #[test]
    fn unsigned_thinking_only_message_is_omitted_from_anthropic_replay() {
        let messages = vec![Message::Assistant(AssistantMessage {
            content: vec![Content::Thinking {
                thinking: "private reasoning only".into(),
                thinking_signature: None,
            }],
            api: "openai-completions".into(),
            provider: "deepseek".into(),
            model: "deepseek-v4".into(),
            usage: Usage::default(),
            stop_reason: StopReason::Stop,
            error_message: None,
            timestamp: now_ms(),
        })];

        assert!(
            convert_messages(&messages).is_empty(),
            "filtering unsigned thinking must not leave an empty assistant message"
        );
    }

    // Opus-5 with interleaved thinking can close a streamed text block with
    // zero deltas, leaving Content::Text("") in stored history. Anthropic
    // rejects such blocks on replay ("text content blocks must be non-empty" /
    // "cache_control cannot be set for empty text blocks"), so they must be
    // dropped at the conversion boundary.
    #[test]
    fn empty_text_blocks_are_dropped_from_anthropic_replay() {
        let messages = vec![
            Message::User {
                content: vec![Content::text("")],
                timestamp: now_ms(),
            },
            Message::Assistant(AssistantMessage {
                content: vec![
                    Content::text(""),
                    Content::text("visible answer"),
                    Content::text(""),
                ],
                api: "anthropic-messages".into(),
                provider: "anthropic".into(),
                model: "claude-opus-5".into(),
                usage: Usage::default(),
                stop_reason: StopReason::Stop,
                error_message: None,
                timestamp: now_ms(),
            }),
        ];

        let out = convert_messages(&messages);
        assert_eq!(
            out.len(),
            1,
            "all-empty user message must be omitted: {out:?}"
        );
        let blocks = out[0]["content"].as_array().expect("content blocks");
        assert_eq!(blocks, &[json!({"type": "text", "text": "visible answer"})]);
    }

    #[test]
    fn empty_tool_result_text_is_filtered_and_content_omitted() {
        let messages = vec![Message::ToolResult(crate::types::ToolResultMessage {
            tool_call_id: "toolu_1".into(),
            tool_name: "bash".into(),
            content: vec![Content::text("")],
            is_error: false,
            timestamp: now_ms(),
        })];

        let out = convert_messages(&messages);
        let result = &out[0]["content"][0];
        assert_eq!(result["type"], "tool_result");
        assert_eq!(result["tool_use_id"], "toolu_1");
        assert!(
            result.get("content").is_none(),
            "empty tool output must omit content, not send an empty text block: {result}"
        );
    }

    // The rolling cache breakpoint must never land on an empty or thinking
    // block: the trailing empty text block of the newest message is filtered
    // out and its thinking blocks are passed over, so cache_control lands on
    // the surviving text block.
    #[test]
    fn cache_breakpoint_skips_filtered_empty_and_thinking_blocks() {
        let mut ctx = ctx_with_history();
        let signed = |signature: &str| Content::Thinking {
            thinking: "signed reasoning".into(),
            thinking_signature: Some(signature.into()),
        };
        ctx.messages = vec![
            Message::user_text("earlier turn"),
            claude_reply(vec![
                signed("sig-1"),
                Content::text("newest answer"),
                Content::text(""),
                signed("sig-2"),
            ]),
        ];

        let body = build_body(
            &Model::anthropic_claude_sonnet_4_6(),
            &ctx,
            &StreamOptions::default(),
        );
        let newest = body["messages"][1]["content"].as_array().unwrap();
        // Both thinking blocks survive (signed) but must not carry the marker.
        let kinds: Vec<&str> = newest.iter().map(|b| b["type"].as_str().unwrap()).collect();
        assert_eq!(kinds, ["thinking", "text", "thinking"], "{body}");
        assert_eq!(
            marked_message_blocks(&body),
            [(1, 1)],
            "breakpoint must land on the last cacheable block: {body}"
        );
        let serialized = serde_json::to_string(&body).unwrap();
        assert!(
            !serialized.contains(r#""text":"""#),
            "no empty text block may reach Anthropic: {body}"
        );
    }

    // Newest messages with nothing that can carry a marker hand it to the
    // closest earlier message that has a cacheable block.
    #[test]
    fn cache_breakpoint_walks_back_past_messages_without_a_cacheable_block() {
        let mut ctx = ctx_with_history();
        let thinking_only = |signature: &str| {
            claude_reply(vec![Content::Thinking {
                thinking: "signed reasoning".into(),
                thinking_signature: Some(signature.into()),
            }])
        };
        ctx.messages = vec![
            Message::user_text("earlier turn"),
            Message::user_text("closest cacheable turn"),
            thinking_only("sig-1"),
            thinking_only("sig-2"),
        ];

        let body = build_body(&anthropic_model(), &ctx, &StreamOptions::default());
        assert_eq!(body["messages"].as_array().unwrap().len(), 4, "{body}");
        assert_eq!(marked_message_blocks(&body), [(1, 0)], "{body}");
    }

    #[test]
    fn assistant_signed_thinking_preserves_anthropic_signature() {
        let messages = vec![Message::Assistant(AssistantMessage {
            content: vec![Content::Thinking {
                thinking: "provider reasoning".into(),
                thinking_signature: Some("sig-abc".into()),
            }],
            api: "anthropic-messages".into(),
            provider: "anthropic".into(),
            model: "claude-sonnet-4-6".into(),
            usage: Usage::default(),
            stop_reason: StopReason::Stop,
            error_message: None,
            timestamp: now_ms(),
        })];

        let out = convert_messages(&messages);
        assert_eq!(
            out[0]["content"][0],
            json!({
                "type": "thinking",
                "thinking": "provider reasoning",
                "signature": "sig-abc",
            })
        );
    }

    // OCEAN-188: Anthropic reports cache_creation/cache_read separately from
    // input_tokens, so the total footprint must add both cache buckets on top
    // of input + output. With input=100, output=50, cache_write=512,
    // cache_read=200 the total is 862, not the 150 that input+output alone gave.
    #[test]
    fn anthropic_total_tokens_includes_both_cache_buckets() {
        let reported = UsageDelta {
            input_tokens: 100,
            output_tokens: 50,
            cache_read_input_tokens: 200,
            cache_creation_input_tokens: 512,
        };
        let mut usage = Usage::default();
        apply_message_delta_usage(&mut usage, &reported);
        assert_eq!(
            (
                usage.input,
                usage.output,
                usage.cache_read,
                usage.cache_write
            ),
            (100, 50, 200, 512),
            "Anthropic reports both cache buckets separately from input_tokens"
        );
        assert_eq!(
            total_tokens(&usage),
            862,
            "total must be input + output + cache_write + cache_read"
        );
    }

    // The API types these counts as nullable and compatible endpoints do send
    // `null`. A `message_delta` frame that failed to parse was skipped whole,
    // and that frame is the only carrier of the turn's `stop_reason`.
    #[test]
    fn usage_frames_with_null_counts_still_parse_and_keep_the_stop_reason() {
        let frame = r#"{
            "type": "message_delta",
            "delta": {"stop_reason": "tool_use", "stop_sequence": null},
            "usage": {
                "input_tokens": null,
                "output_tokens": 12,
                "cache_creation_input_tokens": null,
                "cache_read_input_tokens": null
            }
        }"#;
        let SseEvent::MessageDelta { delta, usage } =
            serde_json::from_str(frame).expect("a null count must not fail the frame")
        else {
            panic!("expected message_delta");
        };
        assert_eq!(delta.stop_reason.as_deref(), Some("tool_use"));
        let usage = usage.expect("usage present");
        assert_eq!(usage.output_tokens, 12);
        assert_eq!(usage.input_tokens, 0);

        let start = r#"{
            "type": "message_start",
            "message": {
                "model": "claude-opus-5-5",
                "usage": {
                    "input_tokens": 9,
                    "output_tokens": 1,
                    "cache_creation_input_tokens": null,
                    "cache_read_input_tokens": null
                }
            }
        }"#;
        let SseEvent::MessageStart { message } =
            serde_json::from_str(start).expect("a null cache count must not fail message_start")
        else {
            panic!("expected message_start");
        };
        assert_eq!(message.usage.expect("usage present").input_tokens, 9);
    }

    // `message_delta` usage is cumulative for the whole message. Adding each
    // report double-counted output on any stream with more than one, and a
    // report that omits the input side must not erase what `message_start` said.
    #[test]
    fn message_delta_usage_replaces_cumulative_counts_and_keeps_reported_input() {
        let mut usage = Usage {
            input: 1_000,
            cache_read: 50_000,
            cache_write: 2_000,
            ..Default::default()
        };
        for output_tokens in [150, 300] {
            apply_message_delta_usage(
                &mut usage,
                &UsageDelta {
                    output_tokens,
                    ..Default::default()
                },
            );
        }
        assert_eq!(usage.output, 300, "cumulative reports must not be summed");
        assert_eq!(
            (usage.input, usage.cache_read, usage.cache_write),
            (1_000, 50_000, 2_000)
        );
        assert_eq!(total_tokens(&usage), 53_300);

        // A newer API version restates the input side cumulatively.
        apply_message_delta_usage(
            &mut usage,
            &UsageDelta {
                input_tokens: 1_200,
                output_tokens: 320,
                cache_read_input_tokens: 51_000,
                cache_creation_input_tokens: 2_000,
            },
        );
        assert_eq!(
            (
                usage.input,
                usage.output,
                usage.cache_read,
                usage.cache_write
            ),
            (1_200, 320, 51_000, 2_000)
        );
    }

    // No caching active: cache buckets are zero, so the total collapses back to
    // input + output — no regression for the non-cached path.
    #[test]
    fn anthropic_total_tokens_without_cache_is_input_plus_output() {
        let usage = Usage {
            input: 377,
            output: 65,
            ..Default::default()
        };
        assert_eq!(total_tokens(&usage), 442);
    }

    // OCEAN-159: on the Anthropic family, build_body must attach an ephemeral
    // cache_control breakpoint on (1) the last tool definition, (2) the system
    // block, and (3) the newest message — so the next request reads everything
    // this one sent from the cache.
    #[test]
    fn anthropic_build_body_emits_cache_control_at_intended_positions() {
        let body = build_body(
            &anthropic_model(),
            &ctx_with_history(),
            &StreamOptions::default(),
        );

        // (1) Last tool carries the breakpoint; earlier tools do not.
        let tools = body["tools"].as_array().expect("tools array");
        assert_eq!(tools.len(), 2);
        assert!(
            tools[0].get("cache_control").is_none(),
            "only the LAST tool should carry cache_control: {body}"
        );
        assert_eq!(
            tools[1]["cache_control"]["type"], "ephemeral",
            "last tool must carry an ephemeral cache breakpoint: {body}"
        );

        // (2) System prompt became a text-block array with a breakpoint.
        let system = body["system"]
            .as_array()
            .expect("system must be a block array");
        assert_eq!(system[0]["type"], "text");
        assert_eq!(system[0]["text"], "You are a helpful assistant.");
        assert_eq!(
            system[0]["cache_control"]["type"], "ephemeral",
            "system block must carry an ephemeral cache breakpoint: {body}"
        );

        // (3) The one message breakpoint sits on the newest message.
        assert_eq!(
            marked_message_blocks(&body),
            [(2, 0)],
            "only the newest message must carry the rolling breakpoint: {body}"
        );

        let serialized = serde_json::to_string(&body).unwrap();
        let count = serialized.matches("\"cache_control\"").count();
        assert_eq!(count, 3, "tools, system and newest message: {body}");
    }

    // Two rounds of one tool loop: each request marks its own newest message,
    // and the second still sends the first one's messages unchanged apart from
    // the marker, so the entry the first request wrote is a prefix of it.
    #[test]
    fn consecutive_requests_each_mark_their_newest_message() {
        let mut ctx = ctx_with_history();
        ctx.messages = vec![Message::user_text("read both files")];
        let first = build_body(&anthropic_model(), &ctx, &session_options());
        assert_eq!(marked_message_blocks(&first), [(0, 0)], "{first}");

        let call = |id: &str| Content::ToolCall {
            id: id.into(),
            name: "read_file".into(),
            arguments: json!({"path": id}),
            thought_signature: None,
        };
        let result = |id: &str| {
            Message::ToolResult(crate::types::ToolResultMessage {
                tool_call_id: id.into(),
                tool_name: "read_file".into(),
                content: vec![Content::text("contents")],
                is_error: false,
                timestamp: now_ms(),
            })
        };
        ctx.messages.extend([
            claude_reply(vec![call("toolu_1"), call("toolu_2")]),
            result("toolu_1"),
            result("toolu_2"),
        ]);
        let second = build_body(&anthropic_model(), &ctx, &session_options());
        assert_eq!(marked_message_blocks(&second), [(3, 0)], "{second}");
        assert_eq!(
            second["messages"][3]["content"][0]["tool_use_id"], "toolu_2",
            "{second}"
        );

        let mut sent_first = first["messages"][0].clone();
        sent_first["content"][0]
            .as_object_mut()
            .unwrap()
            .remove("cache_control");
        assert_eq!(second["messages"][0], sent_first);
        assert_eq!(second["system"], first["system"]);
        assert_eq!(second["tools"], first["tools"]);
    }

    // Anthropic rejects a request with more than 4 cache markers, however long
    // the history, whichever auth method shapes the system blocks.
    #[test]
    fn anthropic_body_never_exceeds_four_cache_breakpoints() {
        for auth in [AuthMethod::ApiKey, AuthMethod::Bearer] {
            for system_prompt in [None, Some("sys".to_string())] {
                for turns in [0, 1, 2, 3, 40] {
                    let mut ctx = ctx_with_history();
                    ctx.system_prompt.clone_from(&system_prompt);
                    ctx.messages = (0..turns)
                        .map(|i| Message::user_text(format!("turn {i}")))
                        .collect();
                    let options = StreamOptions {
                        auth,
                        ..session_options()
                    };
                    let body = build_body(&anthropic_model(), &ctx, &options);
                    let count = serde_json::to_string(&body)
                        .unwrap()
                        .matches("\"cache_control\"")
                        .count();
                    assert!(count <= 4, "found {count} cache breakpoints: {body}");
                    assert_eq!(marked_message_blocks(&body).len(), turns.min(1), "{body}");
                }
            }
        }
    }

    // Non-Anthropic models must get a clean body with no cache_control anywhere,
    // and the system prompt stays a plain string (no array conversion).
    #[test]
    fn non_anthropic_build_body_emits_no_cache_control() {
        let body = build_body(
            &non_anthropic_model(),
            &ctx_with_history(),
            &StreamOptions::default(),
        );
        let serialized = serde_json::to_string(&body).unwrap();
        assert!(
            !serialized.contains("cache_control"),
            "non-Anthropic models must not receive cache_control: {body}"
        );
        assert!(
            body["system"].is_string(),
            "non-Anthropic system prompt must stay a plain string: {body}"
        );
    }

    // OCEAN-199: these assertions exercise the REAL module-level
    // `map_stop_reason` (in scope via `use super::*`) — the production path the
    // stream loop calls — rather than a test-only mirror that could drift.
    //
    // OCEAN-198: every stop_reason Anthropic can send maps to the right
    // StopReason, and an unknown/unexpected value falls back to a sane Stop
    // rather than panicking. `pause_turn` (a newer server-tool reason) and a
    // garbage value both land on Stop.
    #[test]
    fn anthropic_stop_reason_mapping_covers_all_variants_and_unknown() {
        assert_eq!(map_stop_reason("tool_use"), StopReason::ToolUse);
        assert_eq!(map_stop_reason("max_tokens"), StopReason::Length);
        assert_eq!(
            map_stop_reason("model_context_window_exceeded"),
            StopReason::Length
        );
        assert_eq!(map_stop_reason("end_turn"), StopReason::Stop);
        assert_eq!(map_stop_reason("stop_sequence"), StopReason::Stop);
        // Unknown / newer reasons must not panic — default to Stop.
        assert_eq!(map_stop_reason("pause_turn"), StopReason::Stop);
        assert_eq!(map_stop_reason("totally_unexpected"), StopReason::Stop);
        assert_eq!(map_stop_reason(""), StopReason::Stop);
    }

    // OCEAN-188 / OCEAN-198: the message_delta usage decode must read
    // output_tokens off the wire, and message_start usage must read the input +
    // both cache buckets — the exact fields the stream loop folds into Usage.
    // This feeds the REAL Anthropic wire shape through the serde structs the loop
    // uses.
    #[test]
    fn anthropic_usage_delta_decodes_all_token_fields() {
        let wire = r#"{
            "input_tokens": 100,
            "output_tokens": 50,
            "cache_read_input_tokens": 200,
            "cache_creation_input_tokens": 512
        }"#;
        let u: UsageDelta = serde_json::from_str(wire).expect("usage delta decodes");
        assert_eq!(u.input_tokens, 100);
        assert_eq!(u.output_tokens, 50);
        assert_eq!(u.cache_read_input_tokens, 200);
        assert_eq!(u.cache_creation_input_tokens, 512);
    }

    // OCEAN-198: a usage payload missing the cache fields decodes to zeros (via
    // serde defaults), NOT a parse error — so a non-cached turn doesn't panic the
    // decode path.
    #[test]
    fn anthropic_usage_delta_missing_cache_fields_defaults_to_zero() {
        let wire = r#"{"input_tokens": 42, "output_tokens": 7}"#;
        let u: UsageDelta = serde_json::from_str(wire).expect("partial usage decodes");
        assert_eq!(u.input_tokens, 42);
        assert_eq!(u.output_tokens, 7);
        assert_eq!(
            u.cache_read_input_tokens, 0,
            "missing cache_read must default to 0"
        );
        assert_eq!(
            u.cache_creation_input_tokens, 0,
            "missing cache_write must default to 0"
        );
    }

    // OCEAN-198: an entirely empty usage object still decodes (all defaults) —
    // the stream loop must never panic on a usage frame that omits everything.
    #[test]
    fn anthropic_usage_delta_empty_object_is_all_zeros() {
        let u: UsageDelta = serde_json::from_str("{}").expect("empty usage decodes");
        assert_eq!(total_tokens(&Usage::default()), 0);
        assert_eq!(u.input_tokens + u.output_tokens, 0);
    }

    // OCEAN-101 / OCEAN-198: an unrecognized SSE event type must decode to the
    // `Other` catch-all (handled as a no-op in the loop), NOT a deserialize
    // error that would otherwise abort the stream. A future/unknown event name
    // is tolerated gracefully.
    #[test]
    fn anthropic_unknown_sse_event_decodes_to_other() {
        let wire = r#"{"type": "message_resume", "foo": 1}"#;
        let ev: SseEvent =
            serde_json::from_str(wire).expect("unknown event must not fail to parse");
        assert!(
            matches!(ev, SseEvent::Other),
            "unknown event type must map to Other"
        );
    }

    // OCEAN-101 / OCEAN-198: an unmapped content_block_start kind (e.g.
    // redacted_thinking, server_tool_use) decodes to BlockStart::Other, which the
    // loop logs-and-drops instead of panicking; an unmapped block_delta kind
    // likewise decodes to BlockDelta::Other. Proves the `#[serde(other)]`
    // catch-alls are wired.
    #[test]
    fn anthropic_unmapped_block_kinds_decode_to_other() {
        // A redacted_thinking block_start is an Other block (no Content variant).
        let block = r#"{"type": "redacted_thinking", "data": "xyz"}"#;
        let bs: BlockStart = serde_json::from_str(block).expect("unmapped block kind decodes");
        assert!(
            matches!(bs, BlockStart::Other),
            "unmapped block kind must map to Other"
        );

        // An unmapped block_delta kind likewise decodes to Other, not an error.
        let delta = r#"{"type": "citations_delta", "citation": {}}"#;
        let bd: BlockDelta = serde_json::from_str(delta).expect("unmapped delta kind decodes");
        assert!(
            matches!(bd, BlockDelta::Other),
            "unmapped delta kind must map to Other"
        );
    }

    // OCEAN-198: a tool_use input_json_delta assembled across multiple fragments
    // joins into one parseable JSON object — the exact buffer-then-parse the
    // stream loop performs at content_block_stop. Mirrors the loop's json_buf
    // accumulation + final from_str.
    #[test]
    fn anthropic_tool_call_args_assemble_across_deltas() {
        // Fragments as they'd arrive on successive input_json_delta frames.
        let frags = ["{\"path\":", "\"/tmp/a\",", "\"recursive\":", "true}"];
        let mut json_buf = String::new();
        for f in frags {
            let wire = json!({"type": "input_json_delta", "partial_json": f}).to_string();
            let d: BlockDelta = serde_json::from_str(&wire).expect("delta decodes");
            match d {
                BlockDelta::InputJsonDelta { partial_json } => json_buf.push_str(&partial_json),
                _ => panic!("expected InputJsonDelta"),
            }
        }
        let parsed: Value = serde_json::from_str(&json_buf).expect("assembled args must parse");
        assert_eq!(parsed["path"], "/tmp/a");
        assert_eq!(parsed["recursive"], true);
    }

    // OCEAN-198: an empty arg buffer finalizes to `{}`. A malformed (cut-short)
    // buffer fails closed to the invalid-arguments marker the runtime refuses,
    // never a silent `{}`, and the marker holds none of the argument text.
    #[test]
    fn anthropic_tool_call_empty_args_default_to_empty_object_and_malformed_args_fail_closed() {
        use crate::tool_args::{finalize_tool_arguments, invalid_tool_arguments_message};
        let args = finalize_tool_arguments("");
        assert_eq!(
            args,
            json!({}),
            "empty tool args must finalize to an empty object"
        );
        assert!(invalid_tool_arguments_message(&args).is_none());

        let bad = finalize_tool_arguments("{\"path\": \"/tmp/SECRET");
        assert_ne!(bad, json!({}), "malformed args must not be coerced to {{}}");
        let message = invalid_tool_arguments_message(&bad).expect("marked invalid");
        assert!(message.contains("truncated"), "{message}");
        assert!(!bad.to_string().contains("SECRET") && !message.contains("SECRET"));
    }

    #[test]
    fn cache_breakpoint_uses_converted_history_after_unsigned_thinking_drop() {
        let unsigned_only = Message::Assistant(AssistantMessage {
            content: vec![Content::Thinking {
                thinking: "private reasoning only".into(),
                thinking_signature: None,
            }],
            api: "openai-completions".into(),
            provider: "deepseek".into(),
            model: "deepseek-v4".into(),
            usage: Usage::default(),
            stop_reason: StopReason::Stop,
            error_message: None,
            timestamp: now_ms(),
        });
        let ctx = Context {
            system_prompt: None,
            messages: vec![
                Message::user_text("earlier turn"),
                Message::user_text("newest surviving turn"),
                unsigned_only,
            ],
            tools: vec![],
            dynamic_tool_declarations: Vec::new(),
            tool_choice: crate::types::ToolChoice::Auto,
        };

        let body = build_body(&anthropic_model(), &ctx, &StreamOptions::default());
        let messages = body["messages"].as_array().expect("messages array");
        assert_eq!(messages.len(), 2, "unsigned-only message must be omitted");
        assert_eq!(
            marked_message_blocks(&body),
            [(1, 0)],
            "the newest converted message must carry the rolling breakpoint: {body}"
        );
    }

    // The first request of a session has one message. It is marked too, so the
    // second request reads it from the cache.
    #[test]
    fn anthropic_build_body_marks_a_single_message_of_a_session() {
        let ctx = Context {
            system_prompt: Some("sys".into()),
            messages: vec![Message::user_text("only turn")],
            tools: vec![tool("read_file")],
            dynamic_tool_declarations: Vec::new(),
            tool_choice: crate::types::ToolChoice::Auto,
        };
        let body = build_body(&anthropic_model(), &ctx, &session_options());
        assert_eq!(marked_message_blocks(&body), [(0, 0)], "{body}");
        // System + tool breakpoints are still present.
        assert_eq!(body["system"][0]["cache_control"]["type"], "ephemeral");
        assert_eq!(body["tools"][0]["cache_control"]["type"], "ephemeral");

        // Without a session it is a one-shot request, which nothing reads back.
        let one_shot = build_body(&anthropic_model(), &ctx, &StreamOptions::default());
        assert!(marked_message_blocks(&one_shot).is_empty(), "{one_shot}");
        assert_eq!(one_shot["system"], body["system"]);
        assert_eq!(one_shot["tools"], body["tools"]);
    }
    // Helper: read a header off a built request as a &str (None if absent or
    // non-utf8). Keeps the auth assertions below compact and unambiguous.
    fn header_str<'a>(headers: &'a reqwest::header::HeaderMap, name: &str) -> Option<&'a str> {
        headers.get(name).and_then(|v| v.to_str().ok())
    }

    #[test]
    fn only_anthropics_own_route_uses_its_environment_key() {
        let from_env = || Some("sk-ant-fixture".to_string());
        let key = resolve_api_key("anthropic", None, from_env()).unwrap();
        assert_eq!(key, "sk-ant-fixture");
        let key = resolve_api_key("kimi-coding", Some("sk-kimi-fixture"), from_env()).unwrap();
        assert_eq!(key, "sk-kimi-fixture");
        let error = resolve_api_key("kimi-coding", None, from_env()).unwrap_err();
        assert!(matches!(error, Error::MissingApiKey(provider) if provider == "kimi-coding"));
    }

    // AuthMethod::ApiKey (the default) must produce `x-api-key: <secret>` and
    // must NOT set an `authorization` header — the historical Anthropic wire
    // shape, unchanged for existing callers. Exercises the production
    // `apply_auth` helper directly so no real HTTP round-trip is needed.
    #[test]
    fn anthropic_api_key_auth_sets_x_api_key_header() {
        let client = reqwest::Client::new();
        let req = client
            .post("https://example.test/v1/messages")
            .header("anthropic-version", ANTHROPIC_VERSION);
        let built = apply_auth(req, AuthMethod::ApiKey, "sk-test-123")
            .build()
            .expect("request builds");
        let headers = built.headers();
        assert_eq!(
            header_str(headers, "x-api-key"),
            Some("sk-test-123"),
            "ApiKey must set x-api-key to the secret",
        );
        assert_eq!(
            header_str(headers, "authorization"),
            None,
            "ApiKey must not set an authorization header",
        );
        assert_eq!(
            header_str(headers, "anthropic-beta"),
            None,
            "ApiKey must not grow an anthropic-beta header",
        );
    }

    // AuthMethod::Bearer must produce `authorization: Bearer <secret>` and
    // must NOT set `x-api-key` — the OAuth path (Claude Code plan OAuth, Codex
    // OAuth) distinct from the API-key default. Proves the bearer branch of
    // `apply_auth` selects a different header convention than ApiKey.
    #[test]
    fn anthropic_bearer_auth_sets_authorization_and_not_x_api_key() {
        let client = reqwest::Client::new();
        let req = client
            .post("https://example.test/v1/messages")
            .header("anthropic-version", ANTHROPIC_VERSION);
        let built = apply_auth(req, AuthMethod::Bearer, "oauth-token-456")
            .build()
            .expect("request builds");
        let headers = built.headers();
        assert_eq!(
            header_str(headers, "authorization"),
            Some("Bearer oauth-token-456"),
            "Bearer must set authorization to 'Bearer <secret>'",
        );
        assert_eq!(
            header_str(headers, "x-api-key"),
            None,
            "Bearer must not set x-api-key",
        );
        assert_eq!(
            header_str(headers, "anthropic-beta"),
            None,
            "the beta header is composed once by beta_header, not here",
        );
    }

    // One `anthropic-beta` header per request: the OAuth beta rides with a
    // bearer token (Anthropic rejects oat01 tokens without it), the binding
    // beta rides with a model that checks thinking bindings, and a request
    // that needs both sends both in one value.
    #[test]
    fn beta_header_is_composed_once_from_auth_and_body() {
        let plain = json!({"thinking": {"type": "adaptive", "display": "summarized"}});
        let mut bound = plain.clone();
        assert!(request_block_drop(&mut bound));
        assert_eq!(beta_header(&plain, AuthMethod::ApiKey), None);
        assert_eq!(
            beta_header(&plain, AuthMethod::Bearer).as_deref(),
            Some(ANTHROPIC_OAUTH_BETA)
        );
        assert_eq!(
            beta_header(&bound, AuthMethod::ApiKey).as_deref(),
            Some(ANTHROPIC_BINDING_BETA)
        );
        assert_eq!(
            beta_header(&bound, AuthMethod::Bearer).as_deref(),
            Some("oauth-2025-04-20,thinking-binding-controls-2026-08-01")
        );
        // A body without a thinking object at all (Opus 4.8 at its default).
        assert_eq!(beta_header(&json!({}), AuthMethod::ApiKey), None);
        // The models that check bindings send nothing extra by default.
        for id in ["claude-fable-5-1", "claude-opus-5-5", "claude-sonnet-5-5"] {
            let body = build_body(
                &Model {
                    id: id.into(),
                    ..anthropic_model()
                },
                &ctx_with_history(),
                &StreamOptions::default(),
            );
            assert_eq!(beta_header(&body, AuthMethod::ApiKey), None, "{id}");
        }
    }

    // The request as it is sent: auth and the beta header through the one
    // helper the stream uses, so removing either call site fails here.
    #[test]
    fn authorize_sends_auth_and_the_composed_beta_header() {
        let client = reqwest::Client::new();
        let plain = json!({"thinking": {"type": "adaptive", "display": "summarized"}});
        let mut bound = plain.clone();
        assert!(request_block_drop(&mut bound));
        let request = |method, body: &Value| {
            authorize(
                client.post("https://example.test/v1/messages"),
                method,
                "secret-1",
                body,
            )
            .build()
            .expect("request builds")
        };
        let bearer = request(AuthMethod::Bearer, &bound);
        assert_eq!(
            header_str(bearer.headers(), "authorization"),
            Some("Bearer secret-1")
        );
        assert_eq!(
            bearer.headers().get_all("anthropic-beta").iter().count(),
            1,
            "one beta header, never two"
        );
        assert_eq!(
            header_str(bearer.headers(), "anthropic-beta"),
            Some("oauth-2025-04-20,thinking-binding-controls-2026-08-01")
        );
        let key = request(AuthMethod::ApiKey, &plain);
        assert_eq!(header_str(key.headers(), "x-api-key"), Some("secret-1"));
        assert_eq!(header_str(key.headers(), "anthropic-beta"), None);
        let oauth_only = request(AuthMethod::Bearer, &plain);
        assert_eq!(
            header_str(oauth_only.headers(), "anthropic-beta"),
            Some(ANTHROPIC_OAUTH_BETA)
        );
    }

    // No request asks for a mismatched block to be dropped until the account
    // has rejected one: the control would discard reasoning on every edited
    // turn on accounts that let the block through. Once it has, the control is
    // added to an adaptive body, and a `between_tools` body falls back to
    // stripping the blocks themselves.
    #[test]
    fn drop_control_is_opt_in_and_the_recovery_covers_both_shapes() {
        for id in ["claude-fable-5-1", "claude-opus-5-5", "claude-sonnet-5-5"] {
            let model = Model {
                id: id.into(),
                ..anthropic_model()
            };
            let body = build_body(&model, &ctx_with_history(), &StreamOptions::default());
            assert!(
                body["thinking"].get("block_binding").is_none(),
                "{id}: {}",
                body["thinking"]
            );
            assert_eq!(body["thinking"]["type"], "adaptive", "{id}");
        }

        let mut adaptive = json!({"thinking": {"type": "adaptive", "display": "summarized"}});
        assert!(request_block_drop(&mut adaptive));
        assert_eq!(
            adaptive["thinking"]["block_binding"],
            json!({"prefix_mismatch_behavior": "drop_block"})
        );
        let mut between = json!({"thinking": {"type": "between_tools"}});
        assert!(!request_block_drop(&mut between));
        assert_eq!(between["thinking"], json!({"type": "between_tools"}));
        assert!(!request_block_drop(&mut json!({"max_tokens": 1})));

        let mut body = json!({"messages": [
            {"role": "user", "content": [{"type": "text", "text": "q"}]},
            {"role": "assistant", "content": [
                {"type": "thinking", "thinking": "t", "signature": "s"},
                {"type": "redacted_thinking", "data": "x"},
                {"type": "text", "text": "a"}
            ]},
            {"role": "user", "content": "plain"}
        ]});
        assert!(strip_thinking_blocks(&mut body));
        assert_eq!(
            body["messages"][1]["content"],
            json!([{"type": "text", "text": "a"}])
        );
        assert!(!strip_thinking_blocks(&mut body), "nothing left to strip");
        // An assistant turn that held only thinking is dropped whole: the API
        // rejects empty content, and the retry would fail on it.
        let mut only_thinking = json!({"messages": [
            {"role": "user", "content": [{"type": "text", "text": "q"}]},
            {"role": "assistant", "content": [{"type": "thinking", "thinking": "t", "signature": "s"}]},
            {"role": "user", "content": [{"type": "text", "text": "again"}]}
        ]});
        assert!(strip_thinking_blocks(&mut only_thinking));
        let roles: Vec<&str> = only_thinking["messages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["role"].as_str().unwrap())
            .collect();
        assert_eq!(roles, ["user", "user"]);

        assert!(names_binding_mismatch(
            "messages.5.content.0: Invalid `signature` in `thinking` block. The block is bound to a different conversation. Remove the block, or set `thinking.block_binding.prefix_mismatch_behavior` to \"drop_block\"."
        ));
        assert!(!names_binding_mismatch(
            "Invalid `signature` in `thinking` block."
        ));
        assert!(!names_binding_mismatch("max_tokens: must be at least 1"));

        let key = credential_key("probe-secret");
        assert_eq!(key, credential_key("probe-secret"));
        assert_ne!(key, credential_key("other-secret"));
        assert!(!binding_enforced(key));
        remember_binding_enforced(key);
        assert!(binding_enforced(key));
        assert!(!binding_enforced(credential_key("other-secret")));
    }

    /// Answer one request per entry of `responses` on `listener`, reading each
    /// request in full first, and hand back the raw requests so the test can
    /// inspect the headers and bodies the adapter actually sent.
    async fn serve_scripted(
        listener: tokio::net::TcpListener,
        responses: Vec<(u16, &'static str, &'static str)>,
    ) -> Vec<String> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut requests = Vec::new();
        for (status, content_type, body) in responses {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut bytes = Vec::new();
            let mut chunk = [0u8; 4096];
            let expected = loop {
                let n = socket.read(&mut chunk).await.unwrap();
                assert!(n > 0, "request ended before headers");
                bytes.extend_from_slice(&chunk[..n]);
                if let Some(end) = bytes.windows(4).position(|v| v == b"\r\n\r\n") {
                    let headers = String::from_utf8_lossy(&bytes[..end]);
                    let length = headers
                        .lines()
                        .find_map(|line| {
                            let (name, value) = line.split_once(':')?;
                            name.eq_ignore_ascii_case("content-length")
                                .then(|| value.trim().parse::<usize>().unwrap())
                        })
                        .unwrap();
                    break end + 4 + length;
                }
            };
            while bytes.len() < expected {
                let n = socket.read(&mut chunk).await.unwrap();
                assert!(n > 0);
                bytes.extend_from_slice(&chunk[..n]);
            }
            requests.push(String::from_utf8_lossy(&bytes).into_owned());
            let reason = if status == 200 { "OK" } else { "Bad Request" };
            let response = format!(
                "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            socket.write_all(response.as_bytes()).await.unwrap();
        }
        requests
    }

    /// The recovery through the real request path: an account that rejects a
    /// replayed thinking block answers the first request with the binding 400
    /// and the adapter retries once with the drop control and its beta, then
    /// streams the reply. The first request carried neither; the credential
    /// is remembered so the next request asks up front.
    #[tokio::test]
    async fn a_rejected_replay_is_retried_once_with_the_drop_control() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let rejection = r#"{"type":"error","error":{"type":"invalid_request_error","message":"messages.1.content.0: Invalid `signature` in `thinking` block. The block is bound to a different conversation. Remove the block, or set `thinking.block_binding.prefix_mismatch_behavior` to \"drop_block\"."}}"#;
        let reply = concat!(
            "event: message_start\n",
            "data: {\"type\":\"message_start\",\"message\":{\"model\":\"claude-sonnet-5-5\",\"usage\":{\"input_tokens\":40,\"output_tokens\":1},\"input_transformations\":[{\"type\":\"thinking_dropped\",\"path\":\"messages.1.content.0\",\"reason\":\"prefix_binding_mismatch\"}]}}\n\n",
            "event: content_block_start\n",
            "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
            "event: content_block_delta\n",
            "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"recovered\"}}\n\n",
            "event: content_block_stop\n",
            "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
            "event: message_delta\n",
            "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":3}}\n\n",
            "event: message_stop\n",
            "data: {\"type\":\"message_stop\"}\n\n",
        );
        let server = tokio::spawn(serve_scripted(
            listener,
            vec![
                (400, "application/json", rejection),
                (200, "text/event-stream", reply),
            ],
        ));
        let model = Model {
            base_url: format!("http://{address}"),
            ..Model::claude("claude-sonnet-5-5", 1_000_000, 128_000)
        };
        let context = Context {
            messages: vec![
                Message::user_text("first"),
                Message::Assistant(AssistantMessage {
                    content: vec![
                        Content::Thinking {
                            thinking: "earlier reasoning".into(),
                            thinking_signature: Some("sig-1".into()),
                        },
                        Content::text("earlier answer"),
                    ],
                    api: "anthropic-messages".into(),
                    provider: "anthropic".into(),
                    model: "claude-sonnet-5-5".into(),
                    usage: Usage::default(),
                    stop_reason: StopReason::Stop,
                    error_message: None,
                    timestamp: 0,
                }),
                Message::user_text("second"),
            ],
            ..Default::default()
        };
        let secret = format!("loopback-{}", address.port());
        let options = StreamOptions {
            api_key: Some(secret.clone()),
            ..Default::default()
        };
        assert!(!binding_enforced(credential_key(&secret)));
        let probe = async {
            let mut stream = crate::stream_simple(&model, &context, &options)
                .await
                .expect("the rejection is recovered before the stream opens");
            let mut done = None;
            while let Some(event) = stream.next().await {
                if let AssistantMessageEvent::Done { message, .. } = event.unwrap() {
                    done = Some(message);
                }
            }
            let requests = server.await.unwrap();
            assert_eq!(requests.len(), 2, "one retry, no more");
            let (first, second) = (&requests[0], &requests[1]);
            assert!(
                !first.contains("block_binding"),
                "nothing is asked until rejected"
            );
            assert!(!first.contains(ANTHROPIC_BINDING_BETA));
            assert!(
                second.contains("\"block_binding\":{\"prefix_mismatch_behavior\":\"drop_block\"}")
            );
            assert!(second.contains(ANTHROPIC_BINDING_BETA));
            assert!(
                second.contains("\"signature\":\"sig-1\""),
                "the block is left for the API to drop, not stripped"
            );
            let message = done.expect("the retried request completes");
            assert_eq!(message.content[0].as_text(), Some("recovered"));
            assert!(binding_enforced(credential_key(&secret)));
        };
        tokio::time::timeout(std::time::Duration::from_secs(5), probe)
            .await
            .unwrap();
    }

    /// With `between_tools` the control cannot be carried, so the recovery
    /// strips the replayed thinking blocks instead and sends no beta.
    #[tokio::test]
    async fn a_rejected_replay_under_between_tools_is_retried_without_the_blocks() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let rejection = r#"{"type":"error","error":{"type":"invalid_request_error","message":"messages.1.content.0: Invalid `signature` in `thinking` block. The block is bound to a different conversation."}}"#;
        let reply = concat!(
            "event: message_start\n",
            "data: {\"type\":\"message_start\",\"message\":{\"model\":\"claude-sonnet-5-5\",\"usage\":{\"input_tokens\":40,\"output_tokens\":1}}}\n\n",
            "event: content_block_start\n",
            "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
            "event: content_block_delta\n",
            "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"stripped\"}}\n\n",
            "event: content_block_stop\n",
            "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
            "event: message_delta\n",
            "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":2}}\n\n",
            "event: message_stop\n",
            "data: {\"type\":\"message_stop\"}\n\n",
        );
        let server = tokio::spawn(serve_scripted(
            listener,
            vec![
                (400, "application/json", rejection),
                (200, "text/event-stream", reply),
            ],
        ));
        let model = Model {
            base_url: format!("http://{address}"),
            ..Model::claude("claude-sonnet-5-5", 1_000_000, 128_000)
        };
        let context = Context {
            messages: vec![
                Message::user_text("first"),
                Message::Assistant(AssistantMessage {
                    content: vec![
                        Content::Thinking {
                            thinking: "earlier reasoning".into(),
                            thinking_signature: Some("sig-2".into()),
                        },
                        Content::text("earlier answer"),
                    ],
                    api: "anthropic-messages".into(),
                    provider: "anthropic".into(),
                    model: "claude-sonnet-5-5".into(),
                    usage: Usage::default(),
                    stop_reason: StopReason::Stop,
                    error_message: None,
                    timestamp: 0,
                }),
                Message::user_text("second"),
            ],
            ..Default::default()
        };
        let options = StreamOptions {
            api_key: Some(format!("loopback-off-{}", address.port())),
            reasoning: Some(ThinkingLevel::Off),
            ..Default::default()
        };
        let probe = async {
            let mut stream = crate::stream_simple(&model, &context, &options)
                .await
                .expect("recovered");
            let mut done = None;
            while let Some(event) = stream.next().await {
                if let AssistantMessageEvent::Done { message, .. } = event.unwrap() {
                    done = Some(message);
                }
            }
            let requests = server.await.unwrap();
            assert_eq!(requests.len(), 2);
            assert!(requests[0].contains("\"signature\":\"sig-2\""));
            assert!(requests[0].contains("between_tools"));
            assert!(
                !requests[1].contains("\"type\":\"thinking\""),
                "blocks stripped"
            );
            assert!(requests[1].contains("earlier answer"), "text stays");
            assert!(!requests[1].contains("block_binding"));
            assert!(!requests[1].contains(ANTHROPIC_BINDING_BETA));
            assert_eq!(
                done.expect("completes").content[0].as_text(),
                Some("stripped")
            );
        };
        tokio::time::timeout(std::time::Duration::from_secs(5), probe)
            .await
            .unwrap();
    }

    // A `message_start` that carries `input_transformations` decodes, so a
    // dropped block is logged rather than failing the frame; one without it
    // decodes as before.
    #[test]
    fn message_start_decodes_input_transformations() {
        let with: SseEvent = serde_json::from_str(
            r#"{"type":"message_start","message":{"model":"claude-fable-5-1","usage":{"input_tokens":5},"input_transformations":[{"type":"thinking_dropped","path":"messages.1.content.0","reason":"prefix_binding_mismatch"}]}}"#,
        )
        .expect("decodes");
        match with {
            SseEvent::MessageStart { message } => {
                assert_eq!(message.input_transformations.len(), 1);
                assert_eq!(
                    message.input_transformations[0]["reason"],
                    "prefix_binding_mismatch"
                );
                note_input_transformations("claude-fable-5-1", &message.input_transformations);
            }
            other => panic!("unexpected event: {other:?}"),
        }
        let without: SseEvent = serde_json::from_str(
            r#"{"type":"message_start","message":{"model":"claude-fable-5-1","usage":{"input_tokens":5}}}"#,
        )
        .expect("decodes");
        match without {
            SseEvent::MessageStart { message } => assert!(message.input_transformations.is_empty()),
            other => panic!("unexpected event: {other:?}"),
        }
    }

    // OAuth-bearer bodies must OPEN the system array with the Claude Code
    // identity block (Anthropic rejects oat01 tokens otherwise); the real
    // system prompt rides second and keeps the cache breakpoint as the LAST
    // stable system block. API-key bodies keep the historical shape — proven
    // by the cache-position test above running with default (ApiKey) options.
    #[test]
    fn bearer_body_opens_system_with_claude_code_identity() {
        let options = StreamOptions {
            auth: AuthMethod::Bearer,
            ..Default::default()
        };
        let body = build_body(&anthropic_model(), &ctx_with_history(), &options);
        let system = body["system"].as_array().expect("system array");
        assert_eq!(system.len(), 2, "identity + real prompt: {body}");
        assert_eq!(system[0]["text"], CLAUDE_CODE_SYSTEM_INSTRUCTION);
        assert!(
            system[0].get("cache_control").is_none(),
            "breakpoint belongs on the LAST system block: {body}"
        );
        assert_eq!(system[1]["text"], "You are a helpful assistant.");
        assert_eq!(
            system[1]["cache_control"]["type"], "ephemeral",
            "real prompt keeps the system cache breakpoint: {body}"
        );
    }

    #[test]
    fn bearer_body_without_system_prompt_still_sends_identity() {
        let ctx = Context {
            system_prompt: None,
            messages: vec![Message::user_text("only turn")],
            tools: vec![],
            dynamic_tool_declarations: Vec::new(),
            tool_choice: crate::types::ToolChoice::Auto,
        };
        let options = StreamOptions {
            auth: AuthMethod::Bearer,
            ..Default::default()
        };
        let body = build_body(&anthropic_model(), &ctx, &options);
        let system = body["system"].as_array().expect("system array");
        assert_eq!(system.len(), 1, "identity only: {body}");
        assert_eq!(system[0]["text"], CLAUDE_CODE_SYSTEM_INSTRUCTION);
        assert_eq!(
            system[0]["cache_control"]["type"], "ephemeral",
            "identity is the last (only) stable system block: {body}"
        );
    }

    // Backward-compatibility invariant: the default StreamOptions auth method
    // must remain ApiKey, so existing callers that never set `auth` keep
    // emitting `x-api-key` exactly as before the AuthMethod enum existed.
    #[test]
    fn anthropic_default_stream_options_use_api_key_auth() {
        assert_eq!(
            StreamOptions::default().auth,
            AuthMethod::ApiKey,
            "default StreamOptions must select ApiKey to preserve x-api-key behavior",
        );
    }

    #[test]
    fn claude_models_since_fable_5_1_check_replayed_thinking() {
        for id in [
            "claude-fable-5-2",
            "claude-fable-5-1",
            "claude-opus-5-6",
            "claude-sonnet-5-6",
            "claude-opus-5-5",
            "claude-sonnet-5-5",
            "claude-haiku-5-5",
            "claude-opus-7",
        ] {
            assert!(runs_prefix_binding_check(id), "{id}");
        }
        for id in [
            "claude-fable-5",
            "claude-opus-5",
            "claude-sonnet-5",
            "claude-opus-4-8",
            "claude-opus-4-7",
            "claude-sonnet-4-6",
            "claude-haiku-4-5",
            "k3.1-pro",
        ] {
            assert!(!runs_prefix_binding_check(id), "{id}");
        }
    }
}
