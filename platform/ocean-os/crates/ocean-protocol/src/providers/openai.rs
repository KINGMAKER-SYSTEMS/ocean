//! OpenAI Chat Completions provider — streaming via Server-Sent Events.
//!
//! Handles arbitrary OpenAI-compatible endpoints by honoring
//! `StreamOptions::base_url`. Works with OpenAI, OpenRouter, Together, Groq,
//! Cerebras, DeepSeek, Fireworks, etc., whose APIs implement the same wire
//! format.

use std::collections::BTreeMap;

use async_stream::stream;
use async_trait::async_trait;
use eventsource_stream::{EventStreamError, Eventsource};
use futures::StreamExt;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::error::{Error, Result};
use crate::failure::{in_stream_error, stated_error};
use crate::providers::Provider;
use crate::retry::{
    classify_response, parse_retry_after, provider_error_body, with_retry_observed, Attempt,
};
use crate::stream::AssistantMessageEventStream;
use crate::types::{
    now_ms, AssistantMessage, AssistantMessageEvent, Content, Context, Message, Model, StopReason,
    StreamOptions, ThinkingLevel, Usage,
};

#[derive(Deserialize, Debug)]
struct Chunk {
    #[serde(default)]
    choices: Vec<ChunkChoice>,
    #[serde(default)]
    usage: Option<ChunkUsage>,
    #[serde(default)]
    model: Option<String>,
    /// Several OpenAI-compatible gateways (OpenRouter, Together, etc.) deliver a
    /// mid-stream failure as a data frame carrying an `error` object instead of
    /// an HTTP status — `{"error": {"message": "...", ...}}`. Without capturing
    /// it the chunk parses with empty `choices` and the turn ends as a clean but
    /// empty success, hiding the real failure (OCEAN-101). Some servers send a
    /// plain string. No other field is read as a failure.
    #[serde(default, deserialize_with = "stated_error")]
    error: Option<Value>,
}

/// The text of an in-stream error that `in_stream_error` does not know.
fn describe_stream_error(error: &Value) -> String {
    let mut s = String::new();
    if let Some(k) = error["type"].as_str() {
        s.push_str(k);
        s.push_str(": ");
    }
    match error.as_str().or(error["message"].as_str()) {
        Some(message) if !message.is_empty() => s.push_str(message),
        _ => s.push_str("provider returned an in-stream error"),
    }
    if !error["code"].is_null() {
        s.push_str(&format!(" (code: {})", error["code"]));
    }
    s
}

#[derive(Deserialize, Debug)]
struct ChunkChoice {
    #[serde(default)]
    delta: Option<ChunkDelta>,
    #[serde(default)]
    finish_reason: Option<String>,
}

/// Map an OpenAI (Chat Completions) `finish_reason` to a [`StopReason`].
///
/// `tool_calls` → ToolUse and `length` → Length are normal terminations.
/// `content_filter` (OCEAN-142) is the safety filter cutting the turn off; with
/// no accompanying refusal delta (OCEAN-101) it used to collapse into the
/// catch-all clean `Stop`, hiding the truncation. We surface it as
/// `StopReason::Error`, mirroring Gemini's `classify_finish_reason` in
/// `google.rs`, so the operator/agent sees the turn was filtered rather than a
/// silent, possibly-truncated stop. Everything else stays a clean `Stop`.
fn map_finish_reason(reason: &str) -> StopReason {
    match reason {
        "tool_calls" => StopReason::ToolUse,
        "length" => StopReason::Length,
        "content_filter" => StopReason::Error,
        _ => StopReason::Stop,
    }
}

/// OCEAN-142: decide whether a finished turn must be surfaced as an Error event
/// rather than a normal Done.
///
/// A `content_filter` finish_reason maps to [`StopReason::Error`]. If the turn
/// also produced no usable content, the runtime's agent loop would treat a Done
/// (even one carrying `StopReason::Error`) as a clean, empty success — so the
/// safety filter would never reach the user. In that empty/blocked case the
/// stream must emit an `AssistantMessageEvent::Error` instead, mirroring the
/// in-stream error-frame path and Gemini's blocking path. A partial-but-useful
/// turn (some text or tool calls arrived before the filter) is preserved and
/// must NOT be turned into an error.
fn is_blocking_empty_turn(stop: StopReason, has_usable_content: bool) -> bool {
    stop == StopReason::Error && !has_usable_content
}

/// DSML tool-call salvage for DeepSeek-family models.
///
/// DeepSeek V3.2+ models emit tool calls in DSML markup (`<｜DSML｜tool_calls>`
/// blocks with `invoke`/`parameter` elements). The first-party API parses that
/// server-side into structured `tool_calls` deltas — but when the serving
/// stack fails to parse (sampling glitches, third-party hosts of DeepSeek
/// weights without a DSML parser), the raw markup arrives as `content` text.
/// Without salvage the runtime would render the markup verbatim in the
/// transcript and silently drop the model's intended tool call.
///
/// Deliberately conservative to avoid firing on prose that merely *discusses*
/// DSML:
/// - only called when ZERO structured tool calls arrived, and
/// - only lifts a WELL-FORMED block (a real invoke with a non-empty name),
///   never an empty or structurally broken one, and
/// - callers gate on the known leakers: the deepseek provider and the
///   gpt-5.6 family (Sol observed emitting DSML in the wild 2026-07-18 —
///   evidently trained on DeepSeek traces; official endpoint, no routing).
///
/// TASK-51: the leak is INTERLEAVED — Sol emits explanation prose, then a raw
/// DSML `tool_calls` block, then more prose, as one text blob. The earlier
/// tail-only rule (salvage only when nothing but whitespace follows the block)
/// missed exactly this shape and let the call render as markup and drop. We now
/// lift EVERY well-formed block out wherever it lands and stitch the surviving
/// prose back together. Under the caller's gate (known-leaker model + zero
/// structured calls) a well-formed block is a real failed call, not a quote;
/// the residual false-positive risk (the model quoting a complete valid block
/// while making no call) is far rarer than the live drop it fixes.
///
/// Returns the text with the block(s) removed plus `(name, arguments)` pairs.
/// Both the true unicode token (`｜` U+FF5C) and the ASCII-pipe fallback some
/// serving stacks detokenize to are recognized, with single or doubled bars.
/// A missing closing tag (truncated emission) still salvages: the final block
/// extends to end-of-text.
pub(crate) fn salvage_dsml_tool_calls(text: &str) -> Option<(String, Vec<(String, Value)>)> {
    // deepseek-v4-pro on 2026-09-30 leaked the token with a DOUBLED bar
    // (`<｜｜DSML｜｜tool_calls>`); the single-bar forms missed it and every such
    // turn ended with the call printed as text and never run.
    const MARKS: [(&str, &str); 4] = [
        ("<｜DSML｜", "</｜DSML｜"),
        ("<|DSML|", "</|DSML|"),
        ("<｜｜DSML｜｜", "</｜｜DSML｜｜"),
        ("<||DSML||", "</||DSML||"),
    ];
    for (open, close) in MARKS {
        let start_tag = format!("{open}tool_calls>");
        let end_tag = format!("{close}tool_calls>");
        if !text.contains(&start_tag) {
            continue;
        }
        let mut calls: Vec<(String, Value)> = Vec::new();
        // Non-block prose segments, in order, stitched back together at the end.
        let mut kept: Vec<&str> = Vec::new();
        let mut cursor = 0usize;
        while let Some(rel) = text[cursor..].find(&start_tag) {
            let block_start = cursor + rel;
            let body_start = block_start + start_tag.len();
            // Locate the matching close tag; a missing one means a truncated
            // emission whose block runs to end-of-text (only the final block).
            let (body, block_end) = match text[body_start..].find(&end_tag) {
                Some(erel) => (
                    &text[body_start..body_start + erel],
                    body_start + erel + end_tag.len(),
                ),
                None => (&text[body_start..], text.len()),
            };
            match parse_dsml_invokes(body, open, close) {
                // A real block: keep the prose before it, lift the calls out.
                Some(block_calls) if !block_calls.is_empty() => {
                    kept.push(&text[cursor..block_start]);
                    calls.extend(block_calls);
                    cursor = block_end;
                }
                // Empty or structurally broken block: not a salvageable call.
                // Leave its markup in the text (never silently drop visible
                // content) and keep scanning past this start tag.
                _ => {
                    kept.push(&text[cursor..body_start]);
                    cursor = body_start;
                }
            }
        }
        if calls.is_empty() {
            continue;
        }
        kept.push(&text[cursor..]);
        let cleaned = kept
            .iter()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n\n");
        return Some((cleaned, calls));
    }
    None
}

/// Outcome of merging DSML-salvaged tool calls into a turn that may ALSO
/// carry structured function calls (TASK-53). Pure and shared by both stream
/// collectors (Responses `codex.rs` and Chat-Completions here) so mixed-turn
/// behavior is identical across providers and unit-testable without a live
/// stream.
pub(crate) struct DsmlSalvageMerge {
    /// The transcript text with all matched DSML markup stripped. Applies even
    /// when every salvaged call is a duplicate — visible markup is never left
    /// behind once salvage matched.
    pub cleaned_text: String,
    /// Salvaged calls that survived dedupe against the turn's structured calls,
    /// in emission order.
    pub surviving: Vec<(String, Value)>,
    /// True when at least one salvaged call survived: the caller must force
    /// `StopReason::ToolUse`. When false the caller leaves `stop` untouched —
    /// if structured calls exist it is already `ToolUse`, and if none exist
    /// (everything a no-op) forcing it would be a lie.
    pub forces_tool_use: bool,
}

/// Run DSML salvage for a known-leaker turn, then dedupe the recovered calls
/// against the structured calls already parsed from the SAME turn.
///
/// `is_leaker` is the caller's model/provider gate (gpt-5.6 family for the
/// Responses collector; that plus DeepSeek for the compat collector). Returns
/// `None` — leaving the caller's text and calls untouched — for non-leaker
/// turns, empty text, or text carrying no well-formed DSML block. `structured`
/// is `(name, parsed-arguments)` for every structured call in the turn; a
/// salvaged call is dropped when an identical pair exists there, because the
/// model occasionally emits the same call both structurally and as text and
/// executing both would double-run it.
pub(crate) fn merge_dsml_salvage(
    is_leaker: bool,
    text: &str,
    structured: &[(String, Value)],
) -> Option<DsmlSalvageMerge> {
    if !is_leaker || text.is_empty() {
        return None;
    }
    let (cleaned_text, calls) = salvage_dsml_tool_calls(text)?;
    let surviving: Vec<(String, Value)> = calls
        .into_iter()
        .filter(|(name, args)| {
            !structured
                .iter()
                .any(|(sname, sargs)| sname == name && sargs == args)
        })
        .collect();
    let forces_tool_use = !surviving.is_empty();
    Some(DsmlSalvageMerge {
        cleaned_text,
        surviving,
        forces_tool_use,
    })
}

/// Parse the `invoke` elements inside a DSML `tool_calls` block body.
/// `string="false"` parameters are decoded as JSON scalars/objects
/// (falling back to the raw string); everything else stays a string.
/// Returns None on structurally broken markup (better to leave the text
/// untouched than to guess).
fn parse_dsml_invokes(body: &str, open: &str, close: &str) -> Option<Vec<(String, Value)>> {
    let invoke_open = format!("{open}invoke name=\"");
    let invoke_close = format!("{close}invoke>");
    let param_open = format!("{open}parameter name=\"");
    let param_close = format!("{close}parameter>");
    let mut calls = Vec::new();
    let mut rest = body;
    while let Some(pos) = rest.find(invoke_open.as_str()) {
        let after_name = &rest[pos + invoke_open.len()..];
        let name_end = after_name.find('"')?;
        let name = &after_name[..name_end];
        let after_header = &after_name[name_end..];
        let header_close = after_header.find('>')?;
        let invoke_body_start = &after_header[header_close + 1..];
        let (invoke_body, next_rest) = match invoke_body_start.find(invoke_close.as_str()) {
            Some(rel) => (
                &invoke_body_start[..rel],
                &invoke_body_start[rel + invoke_close.len()..],
            ),
            None => (invoke_body_start, ""),
        };
        let mut args = serde_json::Map::new();
        let mut prest = invoke_body;
        while let Some(ppos) = prest.find(param_open.as_str()) {
            let after_pname = &prest[ppos + param_open.len()..];
            let pname_end = after_pname.find('"')?;
            let pname = &after_pname[..pname_end];
            let after_attr = &after_pname[pname_end..];
            let tag_end = after_attr.find('>')?;
            let is_string = !after_attr[..tag_end].contains("string=\"false\"");
            let val_start = &after_attr[tag_end + 1..];
            let (raw, nrest) = match val_start.find(param_close.as_str()) {
                Some(rel) => (&val_start[..rel], &val_start[rel + param_close.len()..]),
                None => (val_start, ""),
            };
            let value = if is_string {
                Value::String(raw.to_string())
            } else {
                serde_json::from_str(raw.trim())
                    .unwrap_or_else(|_| Value::String(raw.trim().to_string()))
            };
            args.insert(pname.to_string(), value);
            prest = nrest;
        }
        // An empty invoke name (`invoke name="">`) is malformed markup, not a
        // callable tool — skip it rather than emit a nameless call.
        if !name.is_empty() {
            calls.push((name.to_string(), Value::Object(args)));
        }
        rest = next_rest;
    }
    Some(calls)
}

#[derive(Deserialize, Debug, Default)]
struct ChunkDelta {
    #[serde(default)]
    content: Option<String>,
    /// DeepSeek extended-reasoning models (deepseek-reasoner, deepseek-v4-pro)
    /// stream their chain-of-thought through `reasoning_content` alongside the
    /// final `content`. OpenAI-compatible "reasoning" models (o1, o3-style)
    /// alias the same channel as `reasoning`. We accept both spellings.
    #[serde(default, alias = "reasoning")]
    reasoning_content: Option<String>,
    /// OpenAI emits a structured refusal (safety decline) through its own
    /// `refusal` channel with `content` left null. Previously this was ignored,
    /// so a refused turn produced an empty assistant message with no explanation
    /// (OCEAN-101). We surface it as visible text so the user sees the decline.
    #[serde(default)]
    refusal: Option<String>,
    #[serde(default)]
    tool_calls: Vec<ToolCallDelta>,
}

#[derive(Deserialize, Debug)]
struct ToolCallDelta {
    index: usize,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    function: Option<FunctionDelta>,
}

#[derive(Deserialize, Debug, Default)]
struct FunctionDelta {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    arguments: Option<String>,
}

#[derive(Deserialize, Debug, Default)]
struct ChunkUsage {
    #[serde(default)]
    prompt_tokens: u64,
    #[serde(default)]
    completion_tokens: u64,
    #[serde(default)]
    total_tokens: u64,
    // OCEAN-158: cached-prompt tokens live under `prompt_tokens_details.cached_tokens`
    // on the Chat Completions API. Decode them so the cache-read HUD shows a true
    // value instead of a structural 0.
    #[serde(default)]
    prompt_tokens_details: Option<PromptTokensDetails>,
    // OCEAN-164: reasoning tokens live under `completion_tokens_details.reasoning_tokens`
    // on the Chat Completions API. They are already part of `completion_tokens`,
    // so we decode them only to surface the reasoning subset (never re-add to total).
    #[serde(default)]
    completion_tokens_details: Option<CompletionTokensDetails>,
}

#[derive(Deserialize, Debug, Default)]
struct PromptTokensDetails {
    #[serde(default)]
    cached_tokens: u64,
}

#[derive(Deserialize, Debug, Default)]
struct CompletionTokensDetails {
    #[serde(default)]
    reasoning_tokens: u64,
}

pub struct OpenAiProvider {
    client: reqwest::Client,
    /// For local routes: the transport idle window is the local first-token
    /// window, so a long prefill or a model loading its weights is waited for.
    /// Once tokens flow, the stream loop enforces the normal stall window
    /// between them.
    local_client: reqwest::Client,
}

/// Longest a local route may stay silent before its first token:
/// `OCEAN_LOCAL_FIRST_TOKEN_SECS`. Unset, empty, zero or invalid means
/// [`DEFAULT_LOCAL_FIRST_TOKEN_SECS`]. Never shorter than the stall window.
pub const LOCAL_FIRST_TOKEN_ENV: &str = "OCEAN_LOCAL_FIRST_TOKEN_SECS";

/// Ten minutes: a long prompt's prefill or a cold weight load on a large local
/// model can outlast the 120s stall window.
pub const DEFAULT_LOCAL_FIRST_TOKEN_SECS: u64 = 600;

fn local_first_token_window(stall: std::time::Duration) -> std::time::Duration {
    first_token_window_from(std::env::var(LOCAL_FIRST_TOKEN_ENV).ok().as_deref(), stall)
}

fn first_token_window_from(raw: Option<&str>, stall: std::time::Duration) -> std::time::Duration {
    let configured = raw
        .and_then(|raw| raw.trim().parse::<u64>().ok())
        .filter(|secs| *secs > 0)
        .unwrap_or(DEFAULT_LOCAL_FIRST_TOKEN_SECS);
    std::time::Duration::from_secs(configured).max(stall)
}

/// Whether `provider` at `base_url` is a local route (see [`local_provider`]).
pub fn is_local_route(provider: &str, base_url: &str) -> bool {
    local_provider(provider, base_url)
}

/// A rough bucket (`"0"`, `"1"` or `"several"`) for how many turns wait ahead
/// of a request at the local gate. `None` when the route has no host queue, or
/// when the queue folder could be shared with other users (not owned by this
/// user, or writable by others), so one user never learns another's load.
#[cfg(unix)]
pub fn gate_queue_ahead(provider: &str, base_url: &str, model: &str) -> Option<&'static str> {
    use std::os::unix::fs::MetadataExt;
    if !gated_provider(provider, base_url) {
        return None;
    }
    let dir = local_gate_dir();
    let meta = std::fs::metadata(&dir).ok()?;
    // SAFETY: geteuid has no preconditions and cannot fail.
    if meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o022 != 0 {
        return None;
    }
    let key = host_gate_key(
        &std::env::var(LOCAL_SERVER_ENV).unwrap_or_default(),
        base_url,
        model,
    );
    let queued = gate_status(&dir)
        .ok()?
        .into_iter()
        .find(|status| status.key == key)
        .map_or(0, |status| status.queued);
    Some(match queued.saturating_sub(1) {
        0 => "0",
        1 => "1",
        _ => "several",
    })
}

#[cfg(not(unix))]
pub fn gate_queue_ahead(_provider: &str, _base_url: &str, _model: &str) -> Option<&'static str> {
    None
}

/// A route served from this machine or its mesh: the named local providers,
/// and `openai-compatible` on a loopback URL. Everything else is a cloud route
/// and keeps the plain transport timeouts.
fn local_provider(provider: &str, base_url: &str) -> bool {
    match provider {
        "mesh" | "ollama" | "llama-cpp" => true,
        "openai-compatible" => loopback_url(base_url),
        _ => false,
    }
}

impl OpenAiProvider {
    pub fn new() -> Self {
        // OCEAN-221: streaming SSE client with connect + idle (read) timeouts
        // and NO total request timeout, so long completions are never cut off.
        let stall = crate::http::StreamingTimeouts::from_env().stall;
        Self {
            client: crate::http::streaming_client(),
            local_client: crate::http::streaming_client_builder()
                .read_timeout(local_first_token_window(stall))
                .build()
                .expect("build local streaming reqwest client"),
        }
    }
}

impl Default for OpenAiProvider {
    fn default() -> Self {
        Self::new()
    }
}

fn persisted_model_id(requested: &str, response: Option<&str>, preserve_requested: bool) -> String {
    if preserve_requested {
        requested.to_string()
    } else {
        response.unwrap_or(requested).to_string()
    }
}

fn tool_wire(t: &crate::types::Tool) -> Value {
    json!({
        "type": "function",
        "function": {
            "name": t.name,
            "description": t.description,
            "parameters": t.parameters,
        }
    })
}

/// Z.AI requires nonempty content for text messages and rejects visible
/// assistant text alongside tool calls. Keep image parts for vision models.
fn normalize_glm_messages(messages: &mut Vec<Value>) {
    for message in messages.iter_mut() {
        let Some(message) = message.as_object_mut() else {
            continue;
        };
        message.remove("reasoning_content");
        message.remove("reasoning");
        let assistant_tool_call = message.get("role").and_then(Value::as_str) == Some("assistant")
            && message
                .get("tool_calls")
                .and_then(Value::as_array)
                .is_some_and(|calls| !calls.is_empty());
        let has_content = match message.get("content") {
            Some(Value::String(text)) => !text.is_empty(),
            Some(Value::Array(parts)) => !parts.is_empty(),
            _ => false,
        };
        if assistant_tool_call || !has_content {
            message.insert("content".into(), json!(" "));
        }
    }

    // A long tool loop can outlast the original user message after trimming.
    if !messages.iter().any(|message| message["role"] == "user") {
        messages.push(json!({"role": "user", "content": "Continue from the preceding context."}));
    }
}

fn convert_messages(
    system_prompt: Option<&str>,
    messages: &[Message],
    model: &Model,
    dynamic_declarations: &[crate::types::DynamicToolDeclaration],
) -> Vec<Value> {
    let supports_images = model.supports_images;
    let local = local_provider(&model.provider, &model.base_url);
    let replay_kimi_reasoning = model.supports_dynamic_tools();
    let replay_deepseek_reasoning = model.provider == "deepseek";
    let mut out: Vec<Value> = Vec::new();
    if let Some(sp) = system_prompt {
        out.push(json!({"role": "system", "content": sp}));
    }
    for (message_index, m) in messages.iter().enumerate() {
        for declaration in dynamic_declarations
            .iter()
            .filter(|declaration| declaration.before_message == message_index)
        {
            out.push(json!({
                "role": "system",
                "tools": declaration.tools.iter().map(tool_wire).collect::<Vec<_>>()
            }));
        }
        match m {
            Message::User { content, .. } => {
                // The chat templates of some local models (Gemma, Mistral Nemo)
                // refuse a user message right after a tool result, and the
                // server then fails the request. There a note joins the result.
                let result = out
                    .last_mut()
                    .filter(|row| local && m.is_runtime_note() && row["role"] == "tool");
                if let Some(result) = result {
                    let output = result["content"].as_str().unwrap_or_default();
                    let note: String = content.iter().filter_map(Content::as_text).collect();
                    result["content"] = json!(format!("{output}\n\n{note}"));
                    continue;
                }
                // If any image is present AND the model takes image parts, emit
                // the content-array form so vision turns survive. Otherwise keep
                // the text form — strict text-only backends (DeepSeek, Kimi,
                // MiniMax) reject unknown content variants with a 400, which
                // permanently bricks any session whose history holds an image
                // (OCEAN-386).
                let has_image = content.iter().any(|c| matches!(c, Content::Image { .. }));
                if has_image && supports_images {
                    let parts: Vec<Value> = content
                        .iter()
                        .filter_map(|c| match c {
                            Content::Text { text } => Some(json!({"type": "text", "text": text})),
                            Content::Image { data, mime_type } => Some(json!({
                                "type": "image_url",
                                "image_url": {
                                    "url": format!("data:{};base64,{}", mime_type, data)
                                }
                            })),
                            _ => None,
                        })
                        .collect();
                    out.push(json!({"role": "user", "content": parts}));
                } else {
                    // Text form. Each image (only reachable on a no-vision
                    // model) degrades to a bracketed note so the model still
                    // learns an attachment existed instead of silently losing
                    // the turn's meaning.
                    let mut text = String::new();
                    for c in content {
                        match c {
                            Content::Text { text: t } => text.push_str(t),
                            Content::Image { mime_type, .. } => {
                                if !text.is_empty() {
                                    text.push('\n');
                                }
                                text.push_str(&format!(
                                    "[image attached ({mime_type}) — omitted: this model has no image input]"
                                ));
                            }
                            _ => {}
                        }
                    }
                    out.push(json!({"role": "user", "content": text}));
                }
            }
            Message::Assistant(a) => {
                let mut text = String::new();
                let mut reasoning = String::new();
                let mut tool_calls: Vec<Value> = Vec::new();
                for c in &a.content {
                    match c {
                        Content::Text { text: t } => text.push_str(t),
                        Content::ToolCall {
                            id,
                            name,
                            arguments,
                            ..
                        } => {
                            tool_calls.push(json!({
                                "id": id,
                                "type": "function",
                                "function": {
                                    "name": name,
                                    "arguments": arguments.to_string(),
                                }
                            }));
                        }
                        // Kimi K3 requires the complete prior assistant message,
                        // including `reasoning_content`, on multi-round tool calls.
                        // Reconstruct it only for same-provider, same-model K3
                        // history. DeepSeek puts the reasoning of all earlier
                        // turns into the context of a request with tools and
                        // wants it back; without it the prompt prefix changes
                        // at a new user message and the cache is lost. Only the
                        // provider counts there, so a switch between two
                        // DeepSeek models does not rewrite the history. Every
                        // other Chat Completions backend retains Ocean's
                        // explicit private-reasoning drop.
                        Content::Thinking { thinking, .. }
                            if (replay_kimi_reasoning
                                && a.provider == "kimi"
                                && a.model == "kimi-k3")
                                || (replay_deepseek_reasoning && a.provider == "deepseek") =>
                        {
                            reasoning.push_str(thinking);
                        }
                        Content::Thinking { .. } => {}
                        // Images never appear in assistant content on this API.
                        Content::Image { .. } => {}
                    }
                }
                let mut msg = json!({"role": "assistant", "content": text});
                // Empty at DeepSeek when the row has none: it answers 400 to a
                // running turn in which only some tool calls carry the field.
                if !reasoning.is_empty() || replay_deepseek_reasoning {
                    msg["reasoning_content"] = json!(reasoning);
                }
                if !tool_calls.is_empty() {
                    msg["tool_calls"] = json!(tool_calls);
                }
                out.push(msg);
            }
            Message::ToolResult(tr) => {
                let mut text = tr
                    .content
                    .iter()
                    .filter_map(|c| c.as_text().map(|s| s.to_string()))
                    .collect::<Vec<_>>()
                    .join("");
                let has_images = tr
                    .content
                    .iter()
                    .any(|c| matches!(c, Content::Image { .. }));
                // On a no-vision model a screenshot tool result would otherwise
                // vanish without a trace — leave a note in the tool text so the
                // model knows the tool DID return something visual (OCEAN-386).
                if has_images && !supports_images {
                    if !text.is_empty() {
                        text.push('\n');
                    }
                    // It must also say a retry is pointless: a model told only that
                    // the image was omitted asked again until its step limit.
                    text.push_str(
                        "[screenshot omitted: this model is not taking images. Do not take \
                         another screenshot; it will be omitted too. Use a tool that returns \
                         text (browser_read_page for a web page), or say you cannot see the \
                         screen.]",
                    );
                }
                out.push(json!({
                    "role": "tool",
                    "tool_call_id": tr.tool_call_id,
                    "content": text,
                }));
                // OpenAI Chat Completions cannot carry image parts inside a
                // `role:tool` message — only text. Browser / computer-use tools
                // return screenshots as Content::Image tool results, and the
                // text-only `role:tool` message above silently drops them, so on
                // OpenAI the model never sees the screenshot (OCEAN-131).
                //
                // The standard workaround: keep the textual tool result as the
                // `role:tool` message (above), then immediately follow it with a
                // `role:user` message carrying the image(s) as image_url
                // data-URL parts — the same encoding used for user-message
                // images (OCEAN-99). This is what surfaces the screenshot to the
                // model. Text-only tool results add no extra message, and a
                // no-vision model gets no image message at all (gated above).
                let image_parts: Vec<Value> = if supports_images {
                    tr.content
                        .iter()
                        .filter_map(|c| match c {
                            Content::Image { data, mime_type } => Some(json!({
                                "type": "image_url",
                                "image_url": {
                                    "url": format!("data:{};base64,{}", mime_type, data)
                                }
                            })),
                            _ => None,
                        })
                        .collect()
                } else {
                    Vec::new()
                };
                if !image_parts.is_empty() {
                    out.push(json!({"role": "user", "content": image_parts}));
                }
            }
        }
    }
    for declaration in dynamic_declarations
        .iter()
        .filter(|declaration| declaration.before_message == messages.len())
    {
        out.push(json!({
            "role": "system",
            "tools": declaration.tools.iter().map(tool_wire).collect::<Vec<_>>()
        }));
    }
    out
}

/// Maps the operator-chosen `ThinkingLevel` into the OpenAI Chat Completions
/// `reasoning_effort` enum, which only understands `minimal | low | medium | high`.
/// `Xhigh` has no distinct OpenAI level, so it folds into `high`.
fn openai_reasoning_effort(level: ThinkingLevel) -> Option<&'static str> {
    match level {
        ThinkingLevel::Off => None,
        ThinkingLevel::Minimal => Some("minimal"),
        ThinkingLevel::Low => Some("low"),
        ThinkingLevel::Medium => Some("medium"),
        ThinkingLevel::High | ThinkingLevel::Xhigh | ThinkingLevel::Max => Some("high"),
    }
}

/// Whether an OpenAI Chat Completions model id belongs to a reasoning family:
/// the o-series (`o1`, `o3`, `o4-mini`, …) or GPT-5 and later.
fn openai_chat_model_reasons(id: &str) -> bool {
    let o_series = id
        .strip_prefix('o')
        .is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit()));
    o_series || id.starts_with("gpt-5") || id.starts_with("gpt-6")
}

/// DeepSeek's effort scale differs from OpenAI's: it accepts only `high | max`,
/// and documents that `low`/`medium` map up to `high` while `xhigh` maps to
/// `max` (per the DeepSeek thinking-mode guide). DeepSeek also requires the
/// `thinking` toggle to actually engage the reasoner.
fn deepseek_reasoning_effort(level: ThinkingLevel) -> Option<&'static str> {
    match level {
        ThinkingLevel::Off => None,
        ThinkingLevel::Minimal
        | ThinkingLevel::Low
        | ThinkingLevel::Medium
        | ThinkingLevel::High => Some("high"),
        ThinkingLevel::Xhigh | ThinkingLevel::Max => Some("max"),
    }
}

/// Z.AI GLM effort ladder. GLM accepts a top-level `reasoning_effort` and its
/// thinking visibly scales with it; nothing above `high` is distinguishable
/// from `high` (or from sending no effort at all), so higher levels clamp
/// there rather than claim a deeper setting the backend does not have.
/// `Off` is not an effort: it is `thinking: {"type": "disabled"}` (see
/// `apply_reasoning`). Measured live against api.z.ai's coding endpoint
/// 2026-10-20, median reasoning tokens over four runs of a fixed arithmetic
/// prompt on glm-5.3: off 89, low 93, medium 189, high 306, max 371, unset
/// 364. Low behaves like Off, which is why the picker
/// (`ocean_providers::model_effort_levels`) offers only off/medium/high for
/// GLM; `low` is still what a Minimal/Low request sends. glm-5.3-flash,
/// glm-5.2, glm-4.7, glm-4.6 and glm-4.5 showed the same off/low/high split.
fn glm_reasoning_effort(level: ThinkingLevel) -> Option<&'static str> {
    match level {
        ThinkingLevel::Off => None,
        ThinkingLevel::Minimal | ThinkingLevel::Low => Some("low"),
        ThinkingLevel::Medium => Some("medium"),
        ThinkingLevel::High | ThinkingLevel::Xhigh | ThinkingLevel::Max => Some("high"),
    }
}

/// Injects the reasoning-effort request param onto an OpenAI-compatible body,
/// using the right wire shape for the routed backend.
///
/// Before OCEAN-134 this was a no-op: every openai-completions model (OpenAI
/// o-series, DeepSeek reasoner/v4, MiniMax M2, Kimi) silently dropped the
/// thinking level the user picked. The decoder already reads `reasoning`/
/// `reasoning_content` deltas — it just never asked for them.
///
/// Param names diverge per backend, so we gate by `model.provider` rather than
/// blasting one param everywhere (an unknown field 400s on stricter gateways):
///   - OpenAI o-series      → top-level `reasoning_effort` (minimal|low|medium|high)
///   - DeepSeek (V4)        → `thinking: {type, reasoning_effort}` (see below)
///   - Z.AI GLM             → top-level `reasoning_effort` (low|medium|high);
///     Off → `thinking: {"type": "disabled"}` (see `glm_reasoning_effort`)
///   - xAI Grok             → top-level `reasoning_effort` (model-specific levels)
///   - Ollama               → Off → top-level `reasoning_effort: "none"`
///   - other openai-compatible backends → left untouched (no agreed param)
///
/// DeepSeek's shape (verified live against api.deepseek.com 2026-07-12):
///
///   - The effort nests INSIDE the thinking object —
///     `thinking: {"type": "enabled", "reasoning_effort": "high"}`. A top-level
///     `reasoning_effort` is not part of DeepSeek's contract, and DeepSeek
///     silently DROPS unknown top-level fields rather than 400ing (probed with a
///     junk param: HTTP 200), so the old top-level form could not be trusted to
///     do anything. Send the documented shape.
///
///   - Thinking is ON BY DEFAULT. A request with no `thinking` object still
///     burns reasoning tokens (probed: ~1.8k–3.1k on a plain math prompt). So
///     `ThinkingLevel::Off` MUST send an explicit `{"type": "disabled"}` — an
///     early return leaves the reasoner running and the user pays for thinking
///     they turned off. This is why the fn no longer bails on Off.
fn apply_reasoning(body: &mut Value, model: &Model, level: ThinkingLevel) {
    match model.provider.as_str() {
        "openai" => {
            // Only reasoning families take the parameter. Anything else (the
            // GPT-4 chat family, fine-tunes, older ids) rejects it with a 400
            // that fails the whole turn, so an unknown id gets nothing.
            if level == ThinkingLevel::Off || !openai_chat_model_reasons(&model.id) {
                return;
            }
            if let Some(effort) = openai_reasoning_effort(level) {
                body["reasoning_effort"] = json!(effort);
            }
        }
        "xai" => {
            let effort = match level {
                ThinkingLevel::Off if model.id == "grok-4.3" => "none",
                ThinkingLevel::Off => return,
                ThinkingLevel::Minimal | ThinkingLevel::Low => "low",
                ThinkingLevel::Medium => "medium",
                _ if model.id == "grok-4.3" => "medium",
                _ if model.id == "grok-4.5" => "high",
                ThinkingLevel::High => "high",
                ThinkingLevel::Xhigh | ThinkingLevel::Max => "xhigh",
            };
            body["reasoning_effort"] = json!(effort);
        }
        "kimi" if model.supports_dynamic_tools() => {
            if level != ThinkingLevel::Off {
                // K3 currently accepts only `max`; omit the field when Ocean's
                // thinking control is Off rather than inventing a disable value.
                body["reasoning_effort"] = json!("max");
            }
        }
        "deepseek" => match deepseek_reasoning_effort(level) {
            Some(effort) => {
                body["thinking"] = json!({"type": "enabled", "reasoning_effort": effort});
            }
            // Off — must be explicit; see the note above. Earlier reasoning is
            // for a thinking request only.
            None => {
                body["thinking"] = json!({"type": "disabled"});
                for message in body["messages"].as_array_mut().into_iter().flatten() {
                    if let Some(message) = message.as_object_mut() {
                        message.remove("reasoning_content");
                    }
                }
            }
        },
        // GLM thinks by default, so Off has to be said out loud (an omitted
        // param keeps the reasoner running, as at DeepSeek). Z.AI accepts
        // unknown fields with HTTP 200, so the shape here is what was
        // measured to change behaviour, not merely what was accepted: the
        // nested `thinking.reasoning_effort` DeepSeek uses had no effect on
        // GLM, while the top-level field did.
        "glm" => match glm_reasoning_effort(level) {
            Some(effort) => {
                body["reasoning_effort"] = json!(effort);
            }
            None => {
                body["thinking"] = json!({"type": "disabled"});
            }
        },
        // Ollama thinks by default with a thinking model. Its `/v1` endpoint
        // reads "none" as off, also for a model that never thinks; the other
        // levels are not passed on, since not every model takes them.
        "ollama" if level == ThinkingLevel::Off => {
            body["reasoning_effort"] = json!("none");
        }
        // MiniMax, Kimi, OpenRouter passthrough, and arbitrary `openai_compat`
        // backends have no common reasoning-effort param — sending one risks a
        // 400. They already stream reasoning by default, so we leave the body
        // alone rather than guess a param.
        _ => {}
    }
}

/// The one way of writing a tool call that Ollama reads from MiMo V2.
///
/// Ollama's prompt for this model never names a format, so the model also
/// writes its arguments as JSON inside the function tag. Ollama's parser drops
/// those without an error and the call arrives as `{}`. Measured on Ollama
/// 0.40.24 with mimo-v2.6, 20 replies each over text, list and object
/// arguments: 10 were right without this text and 20 with it.
const MIMO_TOOL_CALL_FORMAT: &str = "Write every tool call exactly like this, with one <parameter> \
tag per argument and never a JSON object in place of the tags. Write a list or object value as JSON \
inside its tag:\n<tool_call><function=NAME><parameter=ARG>value</parameter></function></tool_call>";

/// Adds [`MIMO_TOOL_CALL_FORMAT`] to the system message of a request that needs it.
/// A mesh peer is usually another machine's Ollama; the tags are MiMo's own, so
/// they are right for a peer on another server too.
fn name_tool_call_format(messages: &mut Vec<Value>, model: &Model, has_tools: bool) {
    let name = model.id.rsplit('/').next().unwrap_or_default();
    let ollama = matches!(model.provider.as_str(), "ollama" | "mesh");
    if !ollama || !has_tools || !name.starts_with("mimo-v2") {
        return;
    }
    match messages.first_mut() {
        Some(first) if first["role"] == "system" && first["content"].is_string() => {
            let text = first["content"].as_str().unwrap_or_default();
            first["content"] = json!(format!("{text}\n\n{MIMO_TOOL_CALL_FORMAT}"));
        }
        _ => messages.insert(
            0,
            json!({"role": "system", "content": MIMO_TOOL_CALL_FORMAT}),
        ),
    }
}

fn build_body(model: &Model, context: &Context, options: &StreamOptions) -> Result<Value> {
    if !context.dynamic_tool_declarations.is_empty() && !model.supports_dynamic_tools() {
        return Err(Error::UnsupportedProvider(format!(
            "dynamic tool declarations require exact kimi-k3 route, got {}/{}",
            model.provider, model.id
        )));
    }
    let mut previous_index = 0usize;
    let mut declared_names = std::collections::HashSet::new();
    let mut declared_count = 0usize;
    let mut declared_bytes = 0usize;
    for (position, declaration) in context.dynamic_tool_declarations.iter().enumerate() {
        if declaration.tools.is_empty()
            || declaration.before_message > context.messages.len()
            || (position > 0 && declaration.before_message < previous_index)
        {
            return Err(Error::Other(
                "dynamic tool declarations require nonempty groups in stable transcript order"
                    .into(),
            ));
        }
        previous_index = declaration.before_message;
        for tool in &declaration.tools {
            if !declared_names.insert(tool.name.as_str()) {
                return Err(Error::Other(format!(
                    "dynamic tool `{}` is declared more than once",
                    tool.name
                )));
            }
            declared_count = declared_count.saturating_add(1);
            declared_bytes = declared_bytes.saturating_add(serde_json::to_vec(tool)?.len());
        }
    }
    if declared_count > 16 || declared_bytes > 512 * 1024 {
        return Err(Error::Other(
            "dynamic tool declarations exceed the 16-tool/512-KiB request bounds".into(),
        ));
    }
    let mut messages = convert_messages(
        context.system_prompt.as_deref(),
        &context.messages,
        model,
        &context.dynamic_tool_declarations,
    );
    if model.provider == "glm" {
        normalize_glm_messages(&mut messages);
    }
    name_tool_call_format(&mut messages, model, !context.tools.is_empty());
    let mut body = json!({
        "model": model.id,
        "messages": messages,
        "stream": true,
        "stream_options": {"include_usage": true},
    });
    if let Some(t) = options.temperature {
        // K3 fixes temperature at 1.0 and documents that clients should omit it.
        if !model.supports_dynamic_tools() {
            body["temperature"] = json!(t);
        }
    }
    if let Some(m) = options.max_tokens {
        // OCEAN-141: real api.openai.com models (o-series, gpt-5-class) on the
        // Chat Completions path REJECT `max_tokens` with HTTP 400 "Unsupported
        // parameter: 'max_tokens'" — it is deprecated there in favor of
        // `max_completion_tokens` and is outright incompatible with o-series.
        // The retry layer treats 400 as fatal, so every turn dies on the token
        // cap. Other openai-compatible backends (DeepSeek/Kimi/MiniMax) still
        // accept the legacy `max_tokens`, so we gate by `model.provider` — the
        // SAME per-backend dispatch `apply_reasoning` (OCEAN-134) uses — rather
        // than blasting one param everywhere.
        let cap_param = match model.provider.as_str() {
            "openai" | "xai" => "max_completion_tokens",
            "kimi" if model.supports_dynamic_tools() => "max_completion_tokens",
            _ => "max_tokens",
        };
        body[cap_param] = json!(m);
    }
    if let Some(level) = options.reasoning {
        apply_reasoning(&mut body, model, level);
    }
    if !context.tools.is_empty() {
        let tools: Vec<Value> = context.tools.iter().map(tool_wire).collect();
        body["tools"] = json!(tools);
    }
    if context.tool_choice != crate::types::ToolChoice::Auto {
        body["tool_choice"] = json!(context.tool_choice.as_str());
    }
    Ok(body)
}

#[derive(Default)]
struct PartialToolCall {
    id: String,
    name: String,
    args: String,
}

/// Picks the bearer token for an openai-completions turn.
///
/// The `OPENAI_API_KEY` env fallback is gated on the routed backend ACTUALLY being
/// OpenAI. Every openai-compatible vendor (DeepSeek, MiniMax, Kimi, GLM, and any
/// custom `base_url`) shares this adapter, so an ungated fallback would bearer-auth
/// the user's OpenAI secret to THAT vendor's host whenever its own key was missing —
/// a cross-provider credential leak, not merely a confusing error. It also used to
/// report `MissingApiKey("openai")` on a DeepSeek turn; the error now names the
/// provider that is actually missing a key.
///
/// `openai_env` is passed in rather than read here so this stays pure and testable
/// without racing on process env in a parallel test run.
fn resolve_api_key(
    provider: &str,
    explicit: Option<&str>,
    openai_env: Option<String>,
) -> Result<Option<String>> {
    if let Some(key) = explicit {
        return Ok(Some(key.to_string()));
    }
    if provider == "openai" {
        if let Some(key) = openai_env {
            return Ok(Some(key));
        }
    }
    if matches!(provider, "ollama" | "llama-cpp" | "mesh") {
        return Ok(None);
    }
    Err(Error::MissingApiKey(provider.to_string()))
}

/// Requests one model on a mesh peer may run at once: `OCEAN_MESH_PARALLEL`.
pub const MESH_PARALLEL_ENV: &str = "OCEAN_MESH_PARALLEL";

/// Requests one model on a same-machine server (`ollama`, `llama-cpp`, or an
/// `openai-compatible` route on loopback) may run at once:
/// `OCEAN_LOCAL_PARALLEL`, comma-separated `key=n` where a key is the server's
/// base URL or `*`. Unset means 1.
pub const LOCAL_PARALLEL_ENV: &str = "OCEAN_LOCAL_PARALLEL";

/// Providers whose requests wait in the machine-wide line for a local model.
///
/// A one-slot local server sends nothing for a request queued behind another,
/// so the stall timeout fires on the queued request, the retry re-queues it
/// behind the same work, and the server still runs the abandoned copy. Waiting
/// here instead costs no server time and no stall window. An
/// `openai-compatible` route is gated when its base URL is on this machine.
/// Cloud providers and mesh peers (another machine) are not.
fn gated_provider(provider: &str, base_url: &str) -> bool {
    match provider {
        "ollama" | "llama-cpp" => true,
        "openai-compatible" => loopback_url(base_url),
        _ => false,
    }
}

/// True when `base_url` points at this machine.
fn loopback_url(base_url: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(base_url) else {
        return false;
    };
    match url.host() {
        Some(url::Host::Domain(host)) => host.eq_ignore_ascii_case("localhost"),
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    }
}

/// How many requests the gate for `provider` at `base_url` admits at once.
fn gate_capacity(provider: &str, base_url: &str) -> usize {
    if provider == "mesh" {
        let spec = std::env::var(MESH_PARALLEL_ENV).unwrap_or_default();
        let peers = std::env::var("OCEAN_MESH_PEERS").unwrap_or_default();
        mesh_parallel(&spec, &peers, base_url)
    } else {
        let spec = std::env::var(LOCAL_PARALLEL_ENV).unwrap_or_default();
        mesh_parallel(&spec, "", base_url)
    }
}

/// How many requests the peer at `base_url` takes per model at once.
///
/// `spec` is `OCEAN_MESH_PARALLEL`: comma-separated `key=n`, where a key is a
/// peer name from `peers` (`OCEAN_MESH_PEERS`, `name=url`), the peer's base
/// URL, or `*` for every peer. A named or URL entry wins over `*`. Unset,
/// malformed or zero entries mean 1, the safe default for a server that runs
/// one request at a time (Ollama loads a second context copy for a second).
/// A batching server such as oMLX or vLLM can take more: with 1, a chat waits
/// behind every long agent turn on the same model.
fn mesh_parallel(spec: &str, peers: &str, base_url: &str) -> usize {
    let url = base_url.trim_end_matches('/');
    let named = peers.split(',').filter_map(|entry| {
        let (name, peer_url) = entry.split_once('=')?;
        (peer_url.trim().trim_end_matches('/') == url).then(|| name.trim())
    });
    let names: Vec<&str> = named.collect();
    let mut any = None;
    for entry in spec.split(',') {
        let Some((key, count)) = entry.split_once('=') else {
            continue;
        };
        let Ok(count) = count.trim().parse::<usize>() else {
            continue;
        };
        if count == 0 {
            continue;
        }
        let key = key.trim();
        if key == "*" {
            any = Some(count);
        } else if key.trim_end_matches('/') == url || names.contains(&key) {
            return count;
        }
    }
    any.unwrap_or(1)
}

/// The gate that admits requests to one model on one mesh peer, shared by
/// every turn in this process. It admits one at a time unless
/// `OCEAN_MESH_PARALLEL` says the peer takes more (see `mesh_parallel`).
///
/// A mesh peer is another machine whose model servers run inside a fixed
/// resource reservation. A request beyond what the server runs at once would
/// only queue there, or make the server hold a second copy of its context, so
/// requests from this daemon wait here instead, in arrival order.
fn mesh_gate(
    provider: &str,
    base_url: &str,
    model: &str,
) -> std::sync::Arc<tokio::sync::Semaphore> {
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex, OnceLock, PoisonError};
    type Gates = Mutex<HashMap<(String, String), Arc<tokio::sync::Semaphore>>>;
    static GATES: OnceLock<Gates> = OnceLock::new();
    let mut gates = GATES
        .get_or_init(Gates::default)
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    gates
        .entry((
            base_url.trim_end_matches('/').to_string(),
            model.to_string(),
        ))
        .or_insert_with(|| {
            Arc::new(tokio::sync::Semaphore::new(gate_capacity(
                provider, base_url,
            )))
        })
        .clone()
}

/// Wait for the mesh gate of `model` at `base_url`; `Err(Cancelled)` when the
/// turn is cancelled while waiting.
async fn acquire_mesh_gate(
    provider: &str,
    base_url: &str,
    model: &str,
    cancel: Option<&tokio_util::sync::CancellationToken>,
) -> Result<tokio::sync::OwnedSemaphorePermit> {
    let acquire = mesh_gate(provider, base_url, model).acquire_owned();
    let permit = match cancel {
        Some(cancel) => tokio::select! {
            permit = acquire => permit,
            () = cancel.cancelled() => return Err(Error::Cancelled),
        },
        None => acquire.await,
    };
    // The semaphore is never closed.
    permit.map_err(|_| Error::Cancelled)
}

/// Directory holding the cross-process slot locks: `OCEAN_LOCAL_GATE_DIR`,
/// else `ocean-model-gate` under the system temporary directory.
pub const LOCAL_GATE_DIR_ENV: &str = "OCEAN_LOCAL_GATE_DIR";

/// One admitted request: this process's gate permit plus, for a local model on Unix, a slot lock
/// shared with every other Ocean process on the host. Dropping it frees both.
struct GatePermit {
    _process: tokio::sync::OwnedSemaphorePermit,
    /// Server slot, taken after the model slot.
    _server: Option<std::fs::File>,
    _host: Option<std::fs::File>,
}

/// Opt-in names for servers reached by more than one URL, as `url=name`
/// entries separated by commas (same form as [`LOCAL_PARALLEL_ENV`]). URLs
/// given one name share the host-wide queue for each model. Aliases cannot be
/// seen from a URL (a relay and a direct port look unrelated), so nothing is
/// merged unless named here.
pub const LOCAL_SERVER_ENV: &str = "OCEAN_LOCAL_SERVER";

/// Optional limit across all models on one named server, as `name=n`
/// entries separated by commas (names from [`LOCAL_SERVER_ENV`]). A turn
/// takes its model's slot first, then a server slot, always in that order, so
/// two turns never wait on each other. Unset, a server has no cap of its own.
pub const LOCAL_SERVER_PARALLEL_ENV: &str = "OCEAN_LOCAL_SERVER_PARALLEL";

/// The server name `spec` (a [`LOCAL_SERVER_ENV`] value) gives `base_url`.
fn server_name<'a>(spec: &'a str, base_url: &str) -> Option<&'a str> {
    let url = base_url.trim_end_matches('/');
    spec.split(',').find_map(|entry| {
        let (key, name) = entry.split_once('=')?;
        let name = name.trim();
        (key.trim().trim_end_matches('/') == url && !name.is_empty()).then_some(name)
    })
}

/// The server-wide slot key and count for `base_url`, when its server is
/// named and given a cap of at least 1.
fn server_cap(names: &str, caps: &str, base_url: &str) -> Option<(u64, usize)> {
    let name = server_name(names, base_url)?;
    let cap = caps.split(',').find_map(|entry| {
        let (key, n) = entry.split_once('=')?;
        (key.trim() == name)
            .then(|| n.trim().parse::<usize>().ok())
            .flatten()
    })?;
    (cap >= 1).then(|| (gate_key(&format!("server-cap:{name}"), ""), cap))
}

/// The host-wide gate key: by server name when `spec` names `base_url`,
/// otherwise by the URL itself ([`gate_key`]).
fn host_gate_key(spec: &str, base_url: &str, model: &str) -> u64 {
    match server_name(spec, base_url) {
        Some(name) => gate_key(&format!("server:{name}"), model),
        None => gate_key(base_url, model),
    }
}

/// FNV-1a: a lock file name that every Ocean build on the host agrees on.
fn gate_key(base_url: &str, model: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in base_url
        .trim_end_matches('/')
        .bytes()
        .chain(*b"\n")
        .chain(model.bytes())
    {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

/// Longest a turn waits in a local model's line, in seconds:
/// `OCEAN_LOCAL_GATE_WAIT_SECS`. Past it the turn fails with
/// [`crate::error::LOCAL_UNAVAILABLE`] so it can fail over to another local
/// route. Unset, zero or unparsable means wait as long as it takes.
pub const LOCAL_GATE_WAIT_ENV: &str = "OCEAN_LOCAL_GATE_WAIT_SECS";

/// The configured wait limit, if any.
fn gate_wait_limit() -> Option<std::time::Duration> {
    gate_wait_limit_from(std::env::var(LOCAL_GATE_WAIT_ENV).ok().as_deref())
}

fn gate_wait_limit_from(raw: Option<&str>) -> Option<std::time::Duration> {
    raw.and_then(|raw| raw.trim().parse::<u64>().ok())
        .filter(|secs| *secs > 0)
        .map(std::time::Duration::from_secs)
}

/// Run `wait` (a line for `model`) for at most `limit`. A wait that runs out
/// reports a busy model; a cancelled wait is passed through as cancelled, since
/// the operator stopped it and the model was not shown to be busy. Dropping the
/// timed-out wait gives up its place in line.
async fn within_gate_wait<T>(
    limit: Option<std::time::Duration>,
    model: &str,
    wait: impl std::future::Future<Output = Result<T>>,
) -> Result<T> {
    let Some(limit) = limit else {
        return wait.await;
    };
    match tokio::time::timeout(limit, wait).await {
        Ok(result) => result,
        Err(_) => Err(Error::ProviderError {
            status: 503,
            body: format!(
                "{}{model} is busy: waited {}s in line",
                crate::error::LOCAL_UNAVAILABLE,
                limit.as_secs()
            ),
        }),
    }
}

/// Admit one request to `model` at `base_url`, waiting at most
/// `OCEAN_LOCAL_GATE_WAIT_SECS` ([`acquire_gate_unbounded`] otherwise).
async fn acquire_gate(
    provider: &str,
    base_url: &str,
    model: &str,
    cancel: Option<&tokio_util::sync::CancellationToken>,
) -> Result<GatePermit> {
    within_gate_wait(
        gate_wait_limit(),
        model,
        acquire_gate_unbounded(provider, base_url, model, cancel),
    )
    .await
}

/// Admit one request to `model` at `base_url`: first this process's gate, then
/// a host-wide slot, so daemons in separate processes sharing one local server
/// also wait their turn instead of queueing silently at the server.
async fn acquire_gate_unbounded(
    provider: &str,
    base_url: &str,
    model: &str,
    cancel: Option<&tokio_util::sync::CancellationToken>,
) -> Result<GatePermit> {
    let process = acquire_mesh_gate(provider, base_url, model, cancel).await?;
    let dir = local_gate_dir();
    let host = acquire_host_slot(
        &dir,
        gate_capacity(provider, base_url),
        base_url,
        model,
        cancel,
    )
    .await?;
    // Server-wide cap, taken after the model slot (one lock order for all).
    let server = match server_cap(
        &std::env::var(LOCAL_SERVER_ENV).unwrap_or_default(),
        &std::env::var(LOCAL_SERVER_PARALLEL_ENV).unwrap_or_default(),
        base_url,
    ) {
        Some((key, cap)) => acquire_host_key(&dir, cap, key, cancel).await?,
        None => None,
    };
    Ok(GatePermit {
        _process: process,
        _server: server,
        _host: host,
    })
}

/// The host's shared gate directory when `OCEAN_LOCAL_GATE_DIR` is unset.
#[cfg(not(test))]
fn default_gate_dir() -> std::path::PathBuf {
    std::env::temp_dir().join("ocean-model-gate")
}

/// Unit tests never lock the host's real gate directory, which live daemons
/// on the same machine may be using.
#[cfg(test)]
fn default_gate_dir() -> std::path::PathBuf {
    std::env::temp_dir().join(format!("ocean-model-gate-unit-{}", std::process::id()))
}

/// Try to lock `path` exclusively without waiting. `Ok(None)` when another
/// open description holds it.
#[cfg(unix)]
fn try_lock_file(path: &std::path::Path, create: bool) -> std::io::Result<Option<std::fs::File>> {
    use std::os::fd::AsRawFd;
    let file = std::fs::OpenOptions::new()
        .create(create)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)?;
    // SAFETY: flock on a descriptor this function owns.
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
        return Ok(Some(file));
    }
    let error = std::io::Error::last_os_error();
    if error.kind() == std::io::ErrorKind::WouldBlock {
        Ok(None)
    } else {
        Err(error)
    }
}

/// True while `path` still names the inode `file` has open.
#[cfg(unix)]
fn still_named(path: &std::path::Path, file: &std::fs::File) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (std::fs::metadata(path), file.metadata()) {
        (Ok(named), Ok(open)) => named.dev() == open.dev() && named.ino() == open.ino(),
        _ => false,
    }
}

/// A waiter's place in line: a locked ticket file named by arrival time.
/// Removed when the waiter is admitted, cancelled or dropped.
#[cfg(unix)]
struct Ticket {
    path: std::path::PathBuf,
    _lock: std::fs::File,
}

#[cfg(unix)]
impl Drop for Ticket {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// The sortable part of a ticket name: arrival time, then process and counter
/// to break ties.
#[cfg(unix)]
fn ticket_unique(nanos: u128, pid: u32, counter: u64) -> String {
    format!("{nanos:024}-{pid:010}-{counter:020}")
}

/// Take a ticket. It is locked under a private name first and only then
/// renamed into line, so no other process can see it unlocked and mistake it
/// for a dead waiter's.
#[cfg(unix)]
fn take_ticket(dir: &std::path::Path, key: u64) -> std::io::Result<Ticket> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let unique = ticket_unique(
        nanos,
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed),
    );
    let pending = dir.join(format!("{key:016x}-p-{unique}"));
    let lock = try_lock_file(&pending, true)?
        .ok_or_else(|| std::io::Error::other("fresh ticket already locked"))?;
    let path = dir.join(format!("{key:016x}-t-{unique}"));
    if let Err(error) = std::fs::rename(&pending, &path) {
        let _ = std::fs::remove_file(&pending);
        return Err(error);
    }
    Ok(Ticket { path, _lock: lock })
}

/// The host-wide gate directory: `OCEAN_LOCAL_GATE_DIR`, else the default
/// under the system temporary directory.
pub fn local_gate_dir() -> std::path::PathBuf {
    std::env::var_os(LOCAL_GATE_DIR_ENV)
        .map(std::path::PathBuf::from)
        .unwrap_or_else(default_gate_dir)
}

/// One host-wide gate queue as found on disk, keyed by its gate key.
#[cfg(unix)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GateStatus {
    pub key: u64,
    /// Slots held right now.
    pub live: usize,
    /// Slot files seen (the largest count any process has used for this key).
    pub slots: usize,
    /// Turns waiting in line.
    pub queued: usize,
    /// How long the oldest waiting turn has waited.
    pub oldest: Option<std::time::Duration>,
    /// Dead tickets (their owner exited) removed while reading.
    pub healed: usize,
}

/// A waiter older than this with a slot free means the line is not moving.
#[cfg(unix)]
pub const GATE_STUCK_AFTER: std::time::Duration = std::time::Duration::from_secs(15 * 60);

#[cfg(unix)]
impl GateStatus {
    /// Turns wait while a slot is free: the line is not moving.
    pub fn stuck(&self) -> bool {
        self.queued > 0
            && self.live < self.slots
            && self.oldest.is_some_and(|age| age >= GATE_STUCK_AFTER)
    }
}

#[cfg(unix)]
impl std::fmt::Display for GateStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "model-gate {:016x} live {}/{}, queued {}, oldest pending {}",
            self.key,
            self.live,
            self.slots,
            self.queued,
            self.oldest
                .map_or_else(|| "-".to_string(), |age| format!("{}s", age.as_secs())),
        )?;
        if self.healed > 0 {
            write!(f, ", removed {} dead tickets", self.healed)?;
        }
        if self.stuck() {
            write!(f, ", STUCK")?;
        }
        Ok(())
    }
}

/// Read every queue in the gate directory. Dead tickets are removed on the
/// way (the same repair a waiter makes), so a line blocked only by them moves
/// again; what is left and still stuck is reported as STUCK.
#[cfg(unix)]
pub fn gate_status(dir: &std::path::Path) -> std::io::Result<Vec<GateStatus>> {
    use std::collections::BTreeMap;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let mut queues: BTreeMap<u64, GateStatus> = BTreeMap::new();
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        let Some(text) = name.to_str() else { continue };
        let Some((key, rest)) = text.split_once('-') else {
            continue;
        };
        let Ok(key) = u64::from_str_radix(key, 16) else {
            continue;
        };
        let status = queues.entry(key).or_insert(GateStatus {
            key,
            live: 0,
            slots: 0,
            queued: 0,
            oldest: None,
            healed: 0,
        });
        let path = dir.join(&name);
        if let Some(stamp) = rest.strip_prefix("t-") {
            match try_lock_file(&path, false) {
                Ok(Some(_dead)) => {
                    let _ = std::fs::remove_file(&path);
                    status.healed += 1;
                }
                Ok(None) => {
                    status.queued += 1;
                    let born: u128 = stamp.get(..24).and_then(|n| n.parse().ok()).unwrap_or(now);
                    let age = std::time::Duration::from_nanos(
                        u64::try_from(now.saturating_sub(born)).unwrap_or(u64::MAX),
                    );
                    status.oldest = Some(status.oldest.map_or(age, |old| old.max(age)));
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        } else if rest.ends_with(".lock") {
            status.slots += 1;
            // Free slots are taken and dropped at once; a waiter that polls in
            // that instant simply tries again on its next poll.
            match try_lock_file(&path, false) {
                Ok(Some(_free)) => {}
                Ok(None) => status.live += 1,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => status.slots -= 1,
                Err(error) => return Err(error),
            }
        }
    }
    Ok(queues
        .into_values()
        .filter(|q| q.slots > 0 || q.queued > 0)
        .collect())
}

/// A pending ticket lives only between being created and being moved into
/// line, a few microseconds. One that is old and unlocked belongs to a process
/// that died in between: remove it. A young one is left alone, since its owner
/// may not have locked it yet.
#[cfg(unix)]
fn sweep_orphaned_pending(entry: &std::fs::DirEntry) {
    const ORPHAN_AGE: std::time::Duration = std::time::Duration::from_secs(60);
    let old = entry
        .metadata()
        .and_then(|m| m.modified())
        .ok()
        .and_then(|modified| modified.elapsed().ok())
        .is_some_and(|age| age > ORPHAN_AGE);
    if old && matches!(try_lock_file(&entry.path(), false), Ok(Some(_))) {
        let _ = std::fs::remove_file(entry.path());
    }
}

/// How many live tickets for `key` are ahead of `mine`. A ticket whose lock
/// is free belongs to a waiter that died, and is removed.
#[cfg(unix)]
fn tickets_ahead(
    dir: &std::path::Path,
    key: u64,
    mine: &std::path::Path,
) -> std::io::Result<usize> {
    let prefix = format!("{key:016x}-t-");
    let pending = format!("{key:016x}-p-");
    let mine = mine.file_name().unwrap_or_default();
    let mut ahead = 0;
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(text) = name.to_str() else { continue };
        if text.starts_with(&pending) {
            sweep_orphaned_pending(&entry);
            continue;
        }
        if !text.starts_with(&prefix) || name.as_os_str() >= mine {
            continue;
        }
        let path = dir.join(&name);
        match try_lock_file(&path, false) {
            Ok(Some(_dead)) => {
                let _ = std::fs::remove_file(&path);
            }
            Ok(None) => ahead += 1,
            // Already admitted and removed by its owner.
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(ahead)
}

/// How long a gate directory may keep failing during a wait before the turn
/// falls back to the per-process gate.
#[cfg(unix)]
const GATE_RECOVERY: std::time::Duration = std::time::Duration::from_secs(5);

/// How often a waiting turn logs the status of its line.
#[cfg(unix)]
const GATE_STATUS_LOG_EVERY: std::time::Duration = std::time::Duration::from_secs(60);

/// Whether a waiting turn should log its line now: when the wait starts, then
/// once per [`GATE_STATUS_LOG_EVERY`].
#[cfg(unix)]
struct GateStatusLog {
    last: Option<std::time::Instant>,
}

#[cfg(unix)]
impl GateStatusLog {
    fn due(&mut self, now: std::time::Instant) -> bool {
        let due = self
            .last
            .is_none_or(|last| now.saturating_duration_since(last) >= GATE_STATUS_LOG_EVERY);
        if due {
            self.last = Some(now);
        }
        due
    }
}

/// The status line for the queue `key` in `dir`, if it can be read.
#[cfg(unix)]
fn gate_status_line(dir: &std::path::Path, key: u64) -> Option<String> {
    gate_status(dir)
        .ok()?
        .into_iter()
        .find(|status| status.key == key)
        .map(|status| status.to_string())
}

/// One look at the line: the slot file this turn now holds, or `None` to wait.
#[cfg(unix)]
fn poll_host_slot(
    dir: &std::path::Path,
    key: u64,
    slots: usize,
    ticket: &std::path::Path,
) -> std::io::Result<Option<std::fs::File>> {
    if tickets_ahead(dir, key, ticket)? >= slots {
        return Ok(None);
    }
    for slot in 0..slots {
        let path = dir.join(format!("{key:016x}-{slot}.lock"));
        if let Some(file) = try_lock_file(&path, true)? {
            // Removed or replaced between open and lock: the lock excludes no
            // one, so try again on the next poll.
            if !still_named(&path, &file) {
                continue;
            }
            // Mark it just used so an age-based temp cleaner leaves it alone
            // while held. Best effort: the lock is what excludes.
            let _ = file.set_modified(std::time::SystemTime::now());
            return Ok(Some(file));
        }
    }
    Ok(None)
}

/// Wait for one of `slots` host-wide lock files for this model, first come
/// first served across every Ocean process on the host: a holder that frees a
/// slot and asks again at once goes behind turns already waiting. An unusable
/// lock directory degrades to the per-process gate rather than failing the
/// turn. The kernel releases a lock when its holder exits, so a crashed daemon
/// never holds a slot or a place in line.
#[cfg(unix)]
async fn acquire_host_slot(
    dir: &std::path::Path,
    slots: usize,
    base_url: &str,
    model: &str,
    cancel: Option<&tokio_util::sync::CancellationToken>,
) -> Result<Option<std::fs::File>> {
    let key = host_gate_key(
        &std::env::var(LOCAL_SERVER_ENV).unwrap_or_default(),
        base_url,
        model,
    );
    acquire_host_key(dir, slots, key, cancel).await
}

/// [`acquire_host_slot`] for an already-computed gate key.
#[cfg(unix)]
async fn acquire_host_key(
    dir: &std::path::Path,
    slots: usize,
    key: u64,
    cancel: Option<&tokio_util::sync::CancellationToken>,
) -> Result<Option<std::fs::File>> {
    let degrade = |error: std::io::Error| {
        tracing::warn!(%error, dir = %dir.display(), "model gate unusable; gating this process only");
        Ok(None)
    };
    if let Err(error) = std::fs::create_dir_all(dir) {
        return degrade(error);
    }
    let slots = slots.max(1);
    let ticket = match take_ticket(dir, key) {
        Ok(ticket) => ticket,
        Err(error) => return degrade(error),
    };
    let mut ticket = ticket;
    // When the directory errors while a turn waits, keep waiting and retry:
    // letting the turn in would run it beside the slot's holder. Only an error
    // that lasts GATE_RECOVERY falls back to the per-process gate.
    let mut failing_since: Option<std::time::Instant> = None;
    let mut status_log = GateStatusLog { last: None };
    loop {
        match poll_host_slot(dir, key, slots, &ticket.path) {
            Ok(Some(file)) => return Ok(Some(file)),
            Ok(None) => {
                failing_since = None;
                if status_log.due(std::time::Instant::now()) {
                    if let Some(line) = gate_status_line(dir, key) {
                        tracing::info!("{line}");
                    }
                }
            }
            Err(error) => {
                let since = *failing_since.get_or_insert_with(std::time::Instant::now);
                if since.elapsed() >= GATE_RECOVERY {
                    return degrade(error);
                }
                // Repair what can be repaired: the directory, then our place.
                let _ = std::fs::create_dir_all(dir);
                if !ticket.path.exists() {
                    if let Ok(fresh) = take_ticket(dir, key) {
                        ticket = fresh;
                    }
                }
            }
        }
        let wait = tokio::time::sleep(std::time::Duration::from_millis(20));
        match cancel {
            Some(cancel) => tokio::select! {
                () = wait => {}
                () = cancel.cancelled() => return Err(Error::Cancelled),
            },
            None => wait.await,
        }
    }
}

#[cfg(not(unix))]
async fn acquire_host_slot(
    _dir: &std::path::Path,
    _slots: usize,
    _base_url: &str,
    _model: &str,
    _cancel: Option<&tokio_util::sync::CancellationToken>,
) -> Result<Option<std::fs::File>> {
    Ok(None)
}

#[async_trait]
impl Provider for OpenAiProvider {
    async fn stream(
        &self,
        model: &Model,
        context: &Context,
        options: &StreamOptions,
    ) -> Result<AssistantMessageEventStream> {
        let api_key = resolve_api_key(
            &model.provider,
            options.api_key.as_deref(),
            std::env::var("OPENAI_API_KEY").ok(),
        )?;
        let base_url = options
            .base_url
            .clone()
            .unwrap_or_else(|| model.base_url.clone());
        if model.supports_dynamic_tools()
            && base_url.trim_end_matches('/') != "https://api.moonshot.ai/v1"
        {
            return Err(Error::UnsupportedProvider(
                "Kimi K3 dynamic tools require the official Moonshot endpoint".into(),
            ));
        }
        let url = format!("{}/chat/completions", base_url.trim_end_matches('/'));
        let body = build_body(model, context, options)?;
        crate::prompt_capture::capture_request_body(&model.api, &model.provider, &model.id, &body);
        let cancel = options.cancel.clone();
        let extra_headers: BTreeMap<String, String> = options.headers.clone();
        // Held until the response stream ends or is dropped.
        let local_route = local_provider(&model.provider, &base_url);
        let stall = crate::http::StreamingTimeouts::from_env().stall;
        let mesh_permit = if model.provider == "mesh" {
            Some(GatePermit {
                _process: acquire_mesh_gate(&model.provider, &base_url, &model.id, cancel.as_ref())
                    .await?,
                _server: None,
                _host: None,
            })
        } else if gated_provider(&model.provider, &base_url) {
            Some(acquire_gate(&model.provider, &base_url, &model.id, cancel.as_ref()).await?)
        } else {
            None
        };

        let resp = with_retry_observed(
            options.effective_retry_config(),
            cancel.as_ref(),
            options.retry_observer.as_ref(),
            |_| {
                let client = if local_route {
                    self.local_client.clone()
                } else {
                    self.client.clone()
                };
                let model_id = model.id.clone();
                let url = url.clone();
                let api_key = api_key.clone();
                let body = body.clone();
                let extra_headers = extra_headers.clone();
                async move {
                    let mut req = client
                        .post(&url)
                        .header("accept", "text/event-stream")
                        .header("content-type", "application/json");
                    if let Some(api_key) = api_key {
                        req = req.bearer_auth(api_key);
                    }
                    for (k, v) in extra_headers {
                        req = req.header(k, v);
                    }
                    let r = match req.json(&body).send().await {
                        Ok(r) => r,
                        Err(e) => {
                            // A local server that let the first-token window
                            // pass without answering is busy or hung, not a
                            // network blip: re-sending would queue a second copy
                            // behind the first and wait the whole window again.
                            // Fail once (an availability error, so the turn can
                            // still fail over to another route).
                            return if e.is_timeout() && local_route {
                                Attempt::Fatal(Error::ProviderError {
                                    status: 503,
                                    body: format!(
                                        "{}{model_id} sent nothing within the first-token window",
                                        crate::error::LOCAL_UNAVAILABLE
                                    ),
                                })
                            } else if e.is_timeout() || e.is_connect() {
                                Attempt::Retry {
                                    error: Error::from(e),
                                    retry_after: None,
                                }
                            } else {
                                Attempt::Fatal(Error::from(e))
                            };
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
        .await?;

        let api = model.api.clone();
        let provider = model.provider.clone();
        let model_id = model.id.clone();
        // K3 lifecycle reconstruction keys durable search evidence to the exact
        // routed model. Persist that route identity even if Moonshot reports a
        // dated/snapshot response model string.
        let preserve_requested_model = model.supports_dynamic_tools();
        let cancel_for_stream = cancel.clone();
        // Small local models print calls as text; see `text_tool_calls`. Never
        // read a call out of a round that offered no tools.
        let reads_text_calls = matches!(provider.as_str(), "ollama" | "llama-cpp" | "mesh")
            && !context.tools.is_empty();

        let s = stream! {
            let _mesh_permit = mesh_permit;
            yield Ok(AssistantMessageEvent::Start);

            let mut sse = resp.bytes_stream().eventsource();

            // Block layout: thinking → text → tool calls (in upstream tc.index order).
            // We assign content_indexes in arrival order via `next_block_index` and
            // remember the index for each open block so deltas can re-use it.
            let mut next_block_index: usize = 0;
            let mut thinking_buf = String::new();
            let mut thinking_index: Option<usize> = None;
            let mut text_buf = String::new();
            let mut text_index: Option<usize> = None;
            let mut tool_calls: std::collections::BTreeMap<usize, PartialToolCall> = Default::default();
            let mut tool_block_indexes: std::collections::BTreeMap<usize, usize> = Default::default();
            let mut stop = StopReason::Stop;
            let mut tool_compatible_finish = false;
            // Set by a `finish_reason` or the `[DONE]` sentinel. A stream that
            // ends without either was cut off by the transport — see
            // `unterminated_stream_error`.
            let mut saw_terminal = false;
            let mut usage = Usage::default();
            let mut response_model: Option<String> = None;
            // Local routes: silence before the first token is bounded by the
            // first-token window (the transport's idle timeout); after it, by
            // the stall window, enforced here.
            let mut token_started = false;

            loop {
                let next = if local_route && token_started {
                    match tokio::time::timeout(stall, sse.next()).await {
                        Ok(next) => next,
                        // The reply already finished (finish_reason seen);
                        // only the closing [DONE] is late. Keep the reply.
                        Err(_) if saw_terminal => break,
                        Err(_) => {
                            yield Err(Error::StreamDropped(format!(
                                "local model sent nothing for {}s after tokens began",
                                stall.as_secs()
                            )));
                            return;
                        }
                    }
                } else {
                    sse.next().await
                };
                let Some(ev) = next else { break };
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
                if ev.data == "[DONE]" {
                    saw_terminal = true;
                    break;
                }
                if ev.data.is_empty() {
                    continue;
                }
                let chunk: Chunk = match serde_json::from_str(&ev.data) {
                    Ok(c) => c,
                    Err(e) => {
                        tracing::debug!(error = %e, "skipping unparseable OpenAI SSE frame");
                        continue;
                    }
                };
                // Mid-stream error frame (OpenRouter/Together/etc.). Surface it
                // rather than ending the turn as a clean empty success. The
                // finish reason `error` is a failure whatever `error` states.
                let failed = chunk
                    .choices
                    .iter()
                    .any(|choice| choice.finish_reason.as_deref() == Some("error"));
                if let Some(error) = chunk.error.or(failed.then(|| json!({}))) {
                    if let Some(error) = in_stream_error(&error) {
                        yield Err(error);
                        return;
                    }
                    let msg = describe_stream_error(&error);
                    tracing::warn!(error = %msg, "OpenAI-compatible stream returned an in-stream error");
                    let am = AssistantMessage {
                        content: vec![],
                        api: api.clone(),
                        provider: provider.clone(),
                        model: persisted_model_id(
                        &model_id,
                        response_model.as_deref(),
                        preserve_requested_model,
                    ),
                        usage: usage.clone(),
                        stop_reason: StopReason::Error,
                        error_message: Some(msg),
                        timestamp: now_ms(),
                    };
                    yield Ok(AssistantMessageEvent::Error { reason: StopReason::Error, error: am });
                    return;
                }
                if let Some(m) = chunk.model { response_model = Some(m); }
                if let Some(u) = chunk.usage {
                    usage.input = u.prompt_tokens;
                    usage.output = u.completion_tokens;
                    usage.total_tokens = u.total_tokens;
                    if let Some(d) = u.prompt_tokens_details {
                        usage.cache_read = d.cached_tokens;
                    }
                    if let Some(d) = u.completion_tokens_details {
                        usage.reasoning = d.reasoning_tokens;
                    }
                }
                for choice in chunk.choices {
                    if let Some(reason) = choice.finish_reason {
                        stop = map_finish_reason(reason.as_str());
                        tool_compatible_finish = matches!(reason.as_str(), "stop" | "function_call");
                        saw_terminal = true;
                    }
                    if let Some(delta) = choice.delta {
                        token_started |= delta.reasoning_content.as_deref().is_some_and(|t| !t.is_empty())
                            || delta.refusal.as_deref().is_some_and(|t| !t.is_empty())
                            || delta.content.as_deref().is_some_and(|t| !t.is_empty())
                            || !delta.tool_calls.is_empty();
                        // Reasoning / chain-of-thought (DeepSeek reasoner & v4-pro,
                        // OpenAI o-series). Streams as its own block ahead of text.
                        if let Some(r) = delta.reasoning_content {
                            if !r.is_empty() {
                                let idx = match thinking_index {
                                    Some(i) => i,
                                    None => {
                                        let i = next_block_index;
                                        next_block_index += 1;
                                        thinking_index = Some(i);
                                        yield Ok(AssistantMessageEvent::ThinkingStart { content_index: i });
                                        i
                                    }
                                };
                                thinking_buf.push_str(&r);
                                yield Ok(AssistantMessageEvent::ThinkingDelta {
                                    content_index: idx,
                                    delta: r,
                                });
                            }
                        }
                        // Structured refusal (safety decline). `content` is null
                        // in this case, so without surfacing `refusal` the turn
                        // would end empty with no explanation. Treat it as text so
                        // the user actually sees why the model declined.
                        if let Some(r) = delta.refusal {
                            if !r.is_empty() {
                                let idx = match text_index {
                                    Some(i) => i,
                                    None => {
                                        let i = next_block_index;
                                        next_block_index += 1;
                                        text_index = Some(i);
                                        yield Ok(AssistantMessageEvent::TextStart { content_index: i });
                                        i
                                    }
                                };
                                text_buf.push_str(&r);
                                yield Ok(AssistantMessageEvent::TextDelta {
                                    content_index: idx,
                                    delta: r,
                                });
                            }
                        }
                        if let Some(c) = delta.content {
                            if !c.is_empty() {
                                let idx = match text_index {
                                    Some(i) => i,
                                    None => {
                                        let i = next_block_index;
                                        next_block_index += 1;
                                        text_index = Some(i);
                                        yield Ok(AssistantMessageEvent::TextStart { content_index: i });
                                        i
                                    }
                                };
                                text_buf.push_str(&c);
                                yield Ok(AssistantMessageEvent::TextDelta {
                                    content_index: idx,
                                    delta: c,
                                });
                            }
                        }
                        for tc in delta.tool_calls {
                            let entry = tool_calls.entry(tc.index).or_default();
                            if let Some(id) = tc.id { entry.id = id; }
                            if let Some(f) = tc.function {
                                if let Some(n) = f.name { entry.name = n; }
                                if let Some(a) = f.arguments {
                                    entry.args.push_str(&a);
                                    let block_index = match tool_block_indexes.get(&tc.index) {
                                        Some(i) => *i,
                                        None => {
                                            let i = next_block_index;
                                            next_block_index += 1;
                                            tool_block_indexes.insert(tc.index, i);
                                            yield Ok(AssistantMessageEvent::ToolCallStart {
                                                content_index: i,
                                                id: entry.id.clone(),
                                                name: entry.name.clone(),
                                            });
                                            i
                                        }
                                    };
                                    yield Ok(AssistantMessageEvent::ToolCallDelta {
                                        content_index: block_index,
                                        delta: a,
                                    });
                                }
                            }
                        }
                    }
                }
            }

            // The stream ended without `[DONE]` or a `finish_reason`: the server
            // never finished the response (gateway/proxy cut, a local server
            // exiting after a flush). Report a transport-class error rather
            // than fabricating a clean completion — truncated text must not be
            // persisted as a finished assistant turn.
            if !saw_terminal {
                yield Err(super::unterminated_stream_error(
                    "OpenAI-compatible",
                    "[DONE] or finish_reason",
                ));
                return;
            }

            if let Some(i) = thinking_index {
                yield Ok(AssistantMessageEvent::ThinkingEnd {
                    content_index: i,
                    content: thinking_buf.clone(),
                });
            }
            if let Some(i) = text_index {
                yield Ok(AssistantMessageEvent::TextEnd {
                    content_index: i,
                    content: text_buf.clone(),
                });
            }

            // Fallback: some reasoning-capable OAI-compat models (notably
            // DeepSeek v4-pro) stream their entire conversational reply
            // through `reasoning_content` and never populate `content`.
            // If we got reasoning but no text AND no tool calls, surface
            // the reasoning as the assistant's text so the user actually
            // sees an answer.
            //
            // We deliberately skip the promotion when tool calls are
            // present: in that case the reasoning is the model's plan for
            // the tool call, not a user-facing reply, and the real text
            // answer will come on the next agent-loop turn after the tool
            // results are appended. Promoting prematurely would dump the
            // private plan into the user's transcript and then duplicate
            // it again when the real answer arrives.
            let has_tool_calls = !tool_calls.is_empty();
            // Compatible servers sometimes finish structured calls with a plain
            // stop (or legacy function_call). Require explicit completion: never
            // promote missing/unknown reasons, length caps, or safety filtering.
            if has_tool_calls && tool_compatible_finish && stop == StopReason::Stop {
                stop = StopReason::ToolUse;
            }
            if text_buf.is_empty() && !thinking_buf.is_empty() && !has_tool_calls {
                let promoted_index = next_block_index;
                next_block_index += 1;
                yield Ok(AssistantMessageEvent::TextStart { content_index: promoted_index });
                yield Ok(AssistantMessageEvent::TextDelta {
                    content_index: promoted_index,
                    delta: thinking_buf.clone(),
                });
                yield Ok(AssistantMessageEvent::TextEnd {
                    content_index: promoted_index,
                    content: thinking_buf.clone(),
                });
                text_buf = thinking_buf.clone();
            }

            // OCEAN-142: the safety filter cut the turn off (`content_filter`
            // finish_reason → StopReason::Error via map_finish_reason). If it
            // produced NO usable content (no text — including promoted thinking
            // above — and no tool calls), falling through to Done with
            // error_message: None would let the runtime treat it as a clean,
            // empty success (agent_loop only returns an error for the Error
            // event, not for a Done carrying StopReason::Error). So mirror the
            // in-stream error-frame path (above) and Gemini's blocking path
            // (google.rs) — emit an Error event with a clear message so the
            // filtering is actually surfaced to the user. A partial-but-useful
            // turn (some text/tool calls arrived before the filter) is preserved
            // and falls through to Done unchanged.
            let has_usable_content =
                !text_buf.is_empty() || !thinking_buf.is_empty() || has_tool_calls;
            if is_blocking_empty_turn(stop, has_usable_content) {
                tracing::warn!("OpenAI content filter blocked the response");
                let am = AssistantMessage {
                    content: vec![],
                    api: api.clone(),
                    provider: provider.clone(),
                    model: persisted_model_id(
                        &model_id,
                        response_model.as_deref(),
                        preserve_requested_model,
                    ),
                    usage: usage.clone(),
                    stop_reason: StopReason::Error,
                    error_message: Some(
                        "OpenAI content filter blocked the response (finish_reason: content_filter)"
                            .to_string(),
                    ),
                    timestamp: now_ms(),
                };
                yield Ok(AssistantMessageEvent::Error { reason: StopReason::Error, error: am });
                return;
            }

            // DSML salvage: a serving stack that failed to parse the model's
            // DSML markup hands us the tool call as literal text. Recover the
            // intent instead of rendering markup and dropping the call. Runs
            // for known leakers (DeepSeek, gpt-5.6 family) whenever there is
            // text — including MIXED turns that also produced structured calls
            // (TASK-53) — and dedupes recovered calls against the structured
            // ones so a call emitted both ways is not double-executed.
            let structured_pairs: Vec<(String, Value)> = tool_calls
                .values()
                .map(|tc| {
                    // Fail closed on malformed text: a marker the
                    // runtime refuses, never a silent `{}`.
                    let args = crate::tool_args::finalize_tool_arguments(&tc.args);
                    (tc.name.clone(), args)
                })
                .collect();
            let is_leaker = provider == "deepseek" || model_id.starts_with("gpt-5.6");
            let mut salvaged_calls: Vec<(String, Value)> = Vec::new();
            if let Some(merge) = merge_dsml_salvage(is_leaker, &text_buf, &structured_pairs) {
                if merge.forces_tool_use {
                    tracing::warn!(
                        count = merge.surviving.len(),
                        "salvaged DSML tool calls leaked as text content"
                    );
                    stop = StopReason::ToolUse;
                }
                text_buf = merge.cleaned_text;
                salvaged_calls = merge.surviving;
            }
            if reads_text_calls
                && tool_calls.is_empty()
                && salvaged_calls.is_empty()
                && matches!(stop, StopReason::Stop | StopReason::ToolUse)
            {
                if let Some((cleaned, calls, format)) =
                    super::text_tool_calls::salvage_local_text_tool_calls(&text_buf)
                {
                    tracing::warn!(
                        format,
                        count = calls.len(),
                        "salvaged tool calls a local model wrote as text"
                    );
                    stop = StopReason::ToolUse;
                    text_buf = cleaned;
                    salvaged_calls = calls;
                }
            }

            let mut out_content: Vec<Content> = Vec::new();
            if !thinking_buf.is_empty() {
                out_content.push(Content::Thinking {
                    thinking: thinking_buf.clone(),
                    thinking_signature: None,
                });
            }
            if !text_buf.is_empty() {
                out_content.push(Content::Text { text: text_buf.clone() });
            }
            for (i, tc) in tool_calls {
                let args: Value = crate::tool_args::finalize_tool_arguments(&tc.args);
                let block_index = tool_block_indexes
                    .get(&i)
                    .copied()
                    .unwrap_or(next_block_index);
                yield Ok(AssistantMessageEvent::ToolCallEnd {
                    content_index: block_index,
                    id: tc.id.clone(),
                    name: tc.name.clone(),
                    arguments: args.clone(),
                });
                out_content.push(Content::ToolCall {
                    id: tc.id,
                    name: tc.name,
                    arguments: args,
                    thought_signature: None,
                });
            }

            for (i, (name, arguments)) in salvaged_calls.into_iter().enumerate() {
                let id = format!("dsml-salvage-{i}");
                let block_index = next_block_index;
                next_block_index += 1;
                yield Ok(AssistantMessageEvent::ToolCallEnd {
                    content_index: block_index,
                    id: id.clone(),
                    name: name.clone(),
                    arguments: arguments.clone(),
                });
                out_content.push(Content::ToolCall { id, name, arguments, thought_signature: None });
            }

            let message = AssistantMessage {
                content: out_content,
                api,
                provider,
                model: persisted_model_id(
                    &model_id,
                    response_model.as_deref(),
                    preserve_requested_model,
                ),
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

    #[tokio::test]
    async fn local_text_tool_calls_run_only_on_local_routes_with_tools() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let text_call = include_str!("../../tests/fixtures/local_text_tool_call.sse");
        let with_structured = text_call.replacen(
            "\"content\":\"Looking up.",
            concat!(
                "\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\"type\":\"function\",",
                "\"function\":{\"name\":\"ls\",\"arguments\":\"{}\"}}],\"content\":\"Looking up."
            ),
            1,
        );
        assert_ne!(with_structured, text_call);
        let filtered = text_call.replace("\"stop\"", "\"content_filter\"");
        let lookup = ("lookup", serde_json::json!({"query": "ocean"}));
        let ls = ("ls", serde_json::json!({}));
        for (provider, body, tools, calls, reason) in [
            (
                "ollama",
                text_call,
                true,
                vec![&lookup],
                StopReason::ToolUse,
            ),
            ("mesh", text_call, true, vec![&lookup], StopReason::ToolUse),
            ("ollama", text_call, false, vec![], StopReason::Stop),
            ("openai", text_call, true, vec![], StopReason::Stop),
            (
                "ollama",
                &with_structured,
                true,
                vec![&ls],
                StopReason::ToolUse,
            ),
            ("ollama", &filtered, true, vec![], StopReason::Error),
        ] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let server = tokio::spawn(async move {
                // Any earlier probe connection gets the same answer.
                loop {
                    let (mut socket, _) = listener.accept().await.unwrap();
                    let mut buf = [0u8; 64 * 1024];
                    let _ = socket.read(&mut buf).await;
                    let _ = socket.write_all(response.as_bytes()).await;
                }
            });
            let mut model = openai_model();
            model.provider = provider.into();
            model.base_url = format!("http://{address}/v1");
            let mut context = Context {
                messages: vec![Message::user_text("fixture")],
                ..Default::default()
            };
            if tools {
                context.tools = vec![crate::types::Tool {
                    name: "lookup".into(),
                    description: "looks things up".into(),
                    parameters: serde_json::json!({"type": "object", "properties": {}}),
                }];
            }
            let options = StreamOptions {
                api_key: Some("synthetic-key".into()),
                ..Default::default()
            };
            let case = format!("{provider}, tools={tools}, {reason:?}");
            let probe = async {
                let mut stream = OpenAiProvider::new()
                    .stream(&model, &context, &options)
                    .await
                    .unwrap();
                while let Some(event) = stream.next().await {
                    if let AssistantMessageEvent::Done { reason, message } = event.unwrap() {
                        return (reason, message);
                    }
                }
                panic!("{case}: no final message");
            };
            let (got, message) = tokio::time::timeout(std::time::Duration::from_secs(10), probe)
                .await
                .unwrap();
            server.abort();
            assert_eq!(got, reason, "{case}");
            let got_calls: Vec<_> = message
                .content
                .iter()
                .filter_map(|c| match c {
                    Content::ToolCall {
                        name, arguments, ..
                    } => Some((name.as_str(), arguments.clone())),
                    _ => None,
                })
                .collect();
            let want: Vec<_> = calls.into_iter().cloned().collect();
            assert_eq!(got_calls, want, "{case}");
            let text: String = message.content.iter().filter_map(|c| c.as_text()).collect();
            let salvaged = want.iter().any(|(name, _)| *name == "lookup");
            assert_eq!(text.contains("<tool_call>"), !salvaged, "{case}: {text}");
            assert!(text.starts_with("Looking up."), "{case}: {text}");
        }
    }

    #[tokio::test]
    async fn structured_tool_calls_require_explicit_compatible_finish() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let fixture = include_str!("../../tests/fixtures/openai_tool_calls_stop.sse");
        for (finish, expected) in [
            (Some("stop"), StopReason::ToolUse),
            (Some("function_call"), StopReason::ToolUse),
            (Some("tool_calls"), StopReason::ToolUse),
            (Some("length"), StopReason::Length),
            (Some("content_filter"), StopReason::Error),
            (Some("unknown"), StopReason::Stop),
            (Some(""), StopReason::Stop),
            (None, StopReason::Stop),
        ] {
            for with_tools in [true, false] {
                let events = fixture
                    .lines()
                    .map(|line| {
                        let Some(data) = line.strip_prefix("data: ") else {
                            return line.to_string();
                        };
                        if data == "[DONE]" {
                            return line.to_string();
                        }
                        let mut chunk: Value = serde_json::from_str(data).unwrap();
                        for choice in chunk["choices"].as_array_mut().unwrap() {
                            if choice["finish_reason"] == "stop" {
                                choice["finish_reason"] = serde_json::json!(finish);
                            }
                            if !with_tools {
                                choice["delta"]
                                    .as_object_mut()
                                    .unwrap()
                                    .remove("tool_calls");
                            }
                        }
                        format!("data: {chunk}")
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
                    + "\n\n";
                let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
                let address = listener.local_addr().unwrap();
                let server = tokio::spawn(async move {
                    let (mut socket, _) = listener.accept().await.unwrap();
                    let mut bytes = Vec::new();
                    let mut buf = [0u8; 4096];
                    let expected = loop {
                        let n = socket.read(&mut buf).await.unwrap();
                        assert!(n > 0);
                        bytes.extend_from_slice(&buf[..n]);
                        assert!(bytes.len() < 64 * 1024);
                        if let Some(end) = bytes.windows(4).position(|b| b == b"\r\n\r\n") {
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
                        let n = socket.read(&mut buf).await.unwrap();
                        assert!(n > 0);
                        bytes.extend_from_slice(&buf[..n]);
                    }
                    let response = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{events}",
                        events.len()
                    );
                    socket.write_all(response.as_bytes()).await.unwrap();
                });
                let mut model = openai_model();
                model.base_url = format!("http://{address}/v1");
                let context = Context {
                    messages: vec![Message::user_text("fixture")],
                    ..Default::default()
                };
                let options = StreamOptions {
                    api_key: Some("synthetic-key".into()),
                    ..Default::default()
                };
                let probe = async {
                    let mut stream = OpenAiProvider::new()
                        .stream(&model, &context, &options)
                        .await
                        .unwrap();
                    let mut done = None;
                    let mut tool_ends = 0;
                    while let Some(event) = stream.next().await {
                        match event.unwrap() {
                            AssistantMessageEvent::Done { reason, message } => {
                                done = Some((reason, message))
                            }
                            AssistantMessageEvent::ToolCallEnd {
                                id,
                                name,
                                arguments,
                                ..
                            } => {
                                tool_ends += 1;
                                assert_eq!(id, "call_1");
                                assert_eq!(name, "lookup");
                                assert_eq!(arguments, serde_json::json!({"query": "ocean"}));
                            }
                            AssistantMessageEvent::Error { .. } => panic!("unexpected error event"),
                            _ => {}
                        }
                    }
                    server.await.unwrap();
                    let (reason, message) = done.expect("stream completes");
                    let expected =
                        if !with_tools && matches!(finish, Some("stop" | "function_call")) {
                            StopReason::Stop
                        } else {
                            expected
                        };
                    assert_eq!(reason, expected, "finish={finish:?}, tools={with_tools}");
                    assert_eq!(message.stop_reason, expected);
                    assert_eq!(tool_ends, usize::from(with_tools));
                    assert_eq!(
                        message
                            .content
                            .iter()
                            .filter(|c| matches!(c, Content::ToolCall { .. }))
                            .count(),
                        tool_ends
                    );
                };
                tokio::time::timeout(std::time::Duration::from_secs(5), probe)
                    .await
                    .unwrap();
            }
        }
    }

    // ── DSML salvage (DeepSeek tool calls leaked as text) ────────────────

    fn dsml_block() -> String {
        [
            "<｜DSML｜tool_calls>",
            "<｜DSML｜invoke name=\"read\">",
            "<｜DSML｜parameter name=\"limit\" string=\"false\">100</｜DSML｜parameter>",
            "<｜DSML｜parameter name=\"offset\" string=\"false\">1793</｜DSML｜parameter>",
            "<｜DSML｜parameter name=\"path\" string=\"true\">/tmp/x/src/components.rs</｜DSML｜parameter>",
            "</｜DSML｜invoke>",
            "</｜DSML｜tool_calls>",
        ]
        .join("\n")
    }

    #[test]
    fn dsml_salvage_recovers_trailing_tool_call() {
        let text = format!("Let me look at that file.\n\n{}", dsml_block());
        let (cleaned, calls) = salvage_dsml_tool_calls(&text).expect("salvage fires");
        assert_eq!(cleaned, "Let me look at that file.");
        assert_eq!(calls.len(), 1);
        let (name, args) = &calls[0];
        assert_eq!(name, "read");
        assert_eq!(args["limit"], serde_json::json!(100));
        assert_eq!(args["offset"], serde_json::json!(1793));
        assert_eq!(args["path"], serde_json::json!("/tmp/x/src/components.rs"));
    }

    #[test]
    fn dsml_salvage_recovers_doubled_bar_tokens() {
        // Verbatim shape from a seeno deepseek-v4-pro turn, 2026-09-30.
        let text = "<｜｜DSML｜｜tool_calls>\n<｜｜DSML｜｜invoke name=\"bash\">\n<｜｜DSML｜｜parameter name=\"command\" string=\"true\">cd /tmp && git show df1db3eef --stat</｜｜DSML｜｜parameter>\n</｜｜DSML｜｜invoke>\n</｜｜DSML｜｜tool_calls>";
        let (cleaned, calls) = salvage_dsml_tool_calls(text).expect("doubled-bar block salvaged");
        assert!(cleaned.is_empty());
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "bash");
        assert_eq!(
            calls[0].1["command"],
            "cd /tmp && git show df1db3eef --stat"
        );
        let ascii = "<||DSML||tool_calls><||DSML||invoke name=\"read\"><||DSML||parameter name=\"path\" string=\"true\">a.rs</||DSML||parameter></||DSML||invoke></||DSML||tool_calls>";
        let (cleaned, calls) =
            salvage_dsml_tool_calls(ascii).expect("doubled ascii block salvaged");
        assert!(cleaned.is_empty());
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "read");
        assert_eq!(calls[0].1["path"], "a.rs");
    }

    #[test]
    fn dsml_salvage_doubled_bar_preserves_arguments_and_truncated_close() {
        for (open, close) in [
            ("<｜｜DSML｜｜", "</｜｜DSML｜｜"),
            ("<||DSML||", "</||DSML||"),
        ] {
            // Only the outer close is missing. Literal strings and malformed
            // JSON keep their existing interpretation; valid JSON stays typed.
            let text = format!(
                "Checking it.\n{open}tool_calls>{open}invoke name=\"edit\">\
                 {open}parameter name=\"new_string\" string=\"true\">true{close}parameter>\
                 {open}parameter name=\"count\" string=\"false\">not-json{close}parameter>\
                 {open}parameter name=\"obj\" string=\"false\">{{\"k\":1}}{close}parameter>\
                 {close}invoke>"
            );
            let (cleaned, calls) = salvage_dsml_tool_calls(&text).expect("doubled-bar salvage");
            assert_eq!(cleaned, "Checking it.");
            assert_eq!(
                calls,
                vec![(
                    "edit".to_string(),
                    json!({
                        "new_string": "true", "count": "not-json", "obj": {"k": 1}
                    })
                )]
            );
        }
    }

    #[test]
    fn dsml_salvage_doubled_bar_leaves_empty_and_broken_markup_untouched() {
        for (open, close) in [
            ("<｜｜DSML｜｜", "</｜｜DSML｜｜"),
            ("<||DSML||", "</||DSML||"),
        ] {
            for text in [
                format!("{open}tool_calls>{close}tool_calls>"),
                format!("{open}tool_calls>{open}invoke name=\"\">{close}invoke>{close}tool_calls>"),
                format!("{open}tool_calls>{open}invoke name=\"read"),
            ] {
                assert!(salvage_dsml_tool_calls(&text).is_none(), "{text}");
            }
        }
    }

    #[test]
    fn dsml_salvage_accepts_ascii_pipe_and_truncated_close() {
        // ASCII-pipe detokenization, closing tool_calls tag lost to truncation.
        let text = "<|DSML|tool_calls>\n<|DSML|invoke name=\"bash\">\n<|DSML|parameter name=\"command\" string=\"true\">ls -la</|DSML|parameter>\n</|DSML|invoke>";
        let (cleaned, calls) = salvage_dsml_tool_calls(text).expect("salvage fires");
        assert_eq!(cleaned, "");
        assert_eq!(calls[0].0, "bash");
        assert_eq!(calls[0].1["command"], serde_json::json!("ls -la"));
    }

    // TASK-51: the gpt-5.6-sol leak observed in the wild is INTERLEAVED — the
    // model emits explanation prose, then a raw DSML tool_calls block, then
    // more prose, all as one text blob. The tool call must be lifted out and
    // the prose on BOTH sides preserved. This inverts the earlier tail-only
    // policy: a well-formed block gated on a known-leaker model with zero
    // structured calls is a real (failed) call wherever it lands, not a quote.
    #[test]
    fn dsml_salvage_recovers_interleaved_tool_call() {
        let text = format!(
            "I'll open the file to check.\n{}\nThat should show the imports.",
            dsml_block()
        );
        let (cleaned, calls) = salvage_dsml_tool_calls(&text).expect("salvage fires");
        assert_eq!(
            cleaned, "I'll open the file to check.\n\nThat should show the imports.",
            "prose before AND after the lifted block is preserved"
        );
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "read");
        assert_eq!(
            calls[0].1["path"],
            serde_json::json!("/tmp/x/src/components.rs")
        );
    }

    #[test]
    fn dsml_salvage_ignores_plain_text_and_empty_blocks() {
        assert!(salvage_dsml_tool_calls("no markup here").is_none());
        assert!(
            salvage_dsml_tool_calls("<｜DSML｜tool_calls></｜DSML｜tool_calls>").is_none(),
            "block without invokes must not fire"
        );
    }

    // TASK-51: the leak arrives on STREAMED deltas and the block can be split
    // across chunk boundaries. The collector accumulates every content delta
    // into one buffer (`text_buf.push_str`) and salvages once at stream end, so
    // salvage must succeed regardless of where the chunk splits fall. Simulate
    // that accumulation by reassembling the block from arbitrary fragments.
    #[test]
    fn dsml_salvage_handles_block_split_across_deltas() {
        let full = format!("Reading it now.\n{}\nDone.", dsml_block());
        // Split the accumulated text at many boundaries — mid-tag, mid-param —
        // to mimic SSE chunking, then reassemble exactly as the collector does.
        for chunk in [1usize, 3, 7, 13, 29, 64] {
            let mut buf = String::new();
            let bytes: Vec<char> = full.chars().collect();
            for piece in bytes.chunks(chunk) {
                buf.push_str(&piece.iter().collect::<String>());
            }
            assert_eq!(buf, full, "reassembly is lossless for chunk={chunk}");
            let (cleaned, calls) = salvage_dsml_tool_calls(&buf)
                .unwrap_or_else(|| panic!("salvage fires chunk={chunk}"));
            assert_eq!(cleaned, "Reading it now.\n\nDone.");
            assert_eq!(calls.len(), 1);
            assert_eq!(calls[0].0, "read");
        }
    }

    // Prose that carries no tool_calls block is returned untouched (None), so a
    // normal streamed answer is never rewritten.
    #[test]
    fn dsml_salvage_leaves_prose_only_stream_untouched() {
        let text = "Here is a plain answer with no markup and no tool call at all.";
        assert!(salvage_dsml_tool_calls(text).is_none());
    }

    // Multiple DSML blocks interleaved with prose (Sol emits explanation, a
    // block, explanation, another block): every call is lifted, all prose kept.
    #[test]
    fn dsml_salvage_recovers_multiple_interleaved_blocks() {
        let text = format!(
            "First I'll read it.\n{first}\nThen edit it.\n{second}\nAll set.",
            first =
                "<|DSML|tool_calls><|DSML|invoke name=\"read\"><|DSML|parameter name=\"path\" string=\"true\">a.rs</|DSML|parameter></|DSML|invoke></|DSML|tool_calls>",
            second =
                "<|DSML|tool_calls><|DSML|invoke name=\"edit\"><|DSML|parameter name=\"new_string\" string=\"true\">true</|DSML|parameter></|DSML|invoke></|DSML|tool_calls>",
        );
        let (cleaned, calls) = salvage_dsml_tool_calls(&text).expect("salvage fires");
        assert_eq!(cleaned, "First I'll read it.\n\nThen edit it.\n\nAll set.");
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].0, "read");
        assert_eq!(calls[0].1["path"], serde_json::json!("a.rs"));
        assert_eq!(calls[1].0, "edit");
        // string="true" attribute form (the shape in the operator screenshot):
        // kept as a literal string, NOT decoded to a JSON bool.
        assert_eq!(calls[1].1["new_string"], serde_json::json!("true"));
    }

    // The operator screenshot showed `string="true"` attribute-style params.
    // Confirm the string/JSON toggle: string="true" stays a string, and a
    // malformed/undecodable string="false" value falls back to a raw string
    // rather than dropping the call.
    #[test]
    fn dsml_salvage_handles_string_true_and_malformed_params() {
        let text = concat!(
            "<|DSML|tool_calls><|DSML|invoke name=\"edit\">",
            "<|DSML|parameter name=\"new_string\" string=\"true\">true</|DSML|parameter>",
            "<|DSML|parameter name=\"count\" string=\"false\">not-json</|DSML|parameter>",
            "<|DSML|parameter name=\"obj\" string=\"false\">{\"k\": 1}</|DSML|parameter>",
            "</|DSML|invoke></|DSML|tool_calls>",
        );
        let (_, calls) = salvage_dsml_tool_calls(text).expect("salvage fires");
        assert_eq!(calls.len(), 1);
        let args = &calls[0].1;
        assert_eq!(
            args["new_string"],
            serde_json::json!("true"),
            "string=\"true\" stays a string"
        );
        assert_eq!(
            args["count"],
            serde_json::json!("not-json"),
            "undecodable JSON falls back to raw string"
        );
        assert_eq!(
            args["obj"],
            serde_json::json!({"k": 1}),
            "string=\"false\" decodes JSON"
        );
    }

    #[test]
    fn dsml_salvage_parses_multiple_invokes() {
        let text = "<|DSML|tool_calls><|DSML|invoke name=\"a\"></|DSML|invoke><|DSML|invoke name=\"b\"><|DSML|parameter name=\"n\" string=\"false\">2</|DSML|parameter></|DSML|invoke></|DSML|tool_calls>";
        let (_, calls) = salvage_dsml_tool_calls(text).expect("salvage fires");
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].0, "a");
        assert_eq!(calls[1].0, "b");
        assert_eq!(calls[1].1["n"], serde_json::json!(2));
    }

    // Direct coverage for the invoke-level parser, one level below
    // salvage_dsml_tool_calls. The fixed prefix pair below is one entry of
    // the caller's MARKS table: `open` prefixes each start tag, `close`
    // each end tag, so `body` is a tool_calls block's inner markup.
    fn parse_invokes(body: &str) -> Option<Vec<(String, Value)>> {
        parse_dsml_invokes(body, "<|DSML|", "</|DSML|")
    }

    #[test]
    fn parse_dsml_invokes_keeps_two_invokes_with_params_in_order() {
        let body = concat!(
            "<|DSML|invoke name=\"read\">",
            "<|DSML|parameter name=\"path\" string=\"true\">a.rs</|DSML|parameter>",
            "</|DSML|invoke>",
            "<|DSML|invoke name=\"bash\">",
            "<|DSML|parameter name=\"command\">ls -la</|DSML|parameter>",
            "</|DSML|invoke>",
        );
        let calls = parse_invokes(body).expect("parses");
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].0, "read");
        assert_eq!(calls[0].1["path"], json!("a.rs"));
        assert_eq!(calls[1].0, "bash");
        assert_eq!(calls[1].1["command"], json!("ls -la"));
    }

    #[test]
    fn parse_dsml_invokes_string_false_decodes_json_or_falls_back() {
        let body = concat!(
            "<|DSML|invoke name=\"edit\">",
            "<|DSML|parameter name=\"count\" string=\"false\"> 42 </|DSML|parameter>",
            "<|DSML|parameter name=\"obj\" string=\"false\">{bad</|DSML|parameter>",
            "</|DSML|invoke>",
        );
        let calls = parse_invokes(body).expect("parses");
        assert_eq!(calls.len(), 1);
        // Valid JSON (after trim) stays typed; invalid JSON falls back to the
        // trimmed raw string.
        assert!(calls[0].1["count"].is_number());
        assert_eq!(calls[0].1["count"], json!(42));
        assert_eq!(calls[0].1["obj"], json!("{bad"));
    }

    #[test]
    fn parse_dsml_invokes_string_param_keeps_surrounding_whitespace() {
        let body = concat!(
            "<|DSML|invoke name=\"grep\">",
            "<|DSML|parameter name=\"q\">  padded  </|DSML|parameter>",
            "</|DSML|invoke>",
        );
        let calls = parse_invokes(body).expect("parses");
        // Without string="false" the raw value is kept verbatim, untrimmed.
        assert_eq!(calls[0].1["q"], json!("  padded  "));
    }

    #[test]
    fn parse_dsml_invokes_skips_invoke_with_empty_name() {
        let body = concat!(
            "<|DSML|invoke name=\"\">",
            "<|DSML|parameter name=\"x\">1</|DSML|parameter>",
            "</|DSML|invoke>",
            "<|DSML|invoke name=\"real\"></|DSML|invoke>",
        );
        let calls = parse_invokes(body).expect("parses");
        // The nameless invoke is dropped, not emitted as an empty-name call.
        assert_eq!(calls, vec![("real".to_string(), json!({}))]);
    }

    #[test]
    fn parse_dsml_invokes_unclosed_invoke_still_yields_its_call() {
        // A missing </|DSML|invoke> makes the body run to end-of-text; the
        // call is still lifted out with its closed parameters.
        let body = concat!(
            "<|DSML|invoke name=\"read\">",
            "<|DSML|parameter name=\"path\">a.rs</|DSML|parameter>",
        );
        let calls = parse_invokes(body).expect("parses");
        assert_eq!(calls, vec![("read".to_string(), json!({"path": "a.rs"}))]);
    }

    #[test]
    fn parse_dsml_invokes_name_without_closing_quote_is_none() {
        // No closing quote after the name...
        assert!(parse_invokes("<|DSML|invoke name=\"read").is_none());
        // ...and a closed name whose header never sees its `>`.
        assert!(parse_invokes("<|DSML|invoke name=\"read\"").is_none());
    }

    #[test]
    fn parse_dsml_invokes_body_without_invokes_is_some_empty() {
        assert_eq!(parse_invokes("just prose, no markup"), Some(Vec::new()));
    }

    // ── TASK-53: mixed-turn DSML salvage (structured calls + leaked text) ──

    // A leaker turn that made a structured call AND leaked a DIFFERENT call as
    // a trailing DSML block: the salvaged call survives, the markup is stripped
    // from the transcript, and ToolUse is forced.
    #[test]
    fn merge_salvages_mixed_turn_with_distinct_call() {
        let structured = vec![("read".to_string(), serde_json::json!({"path": "a.rs"}))];
        let text = concat!(
            "let me also grep\n",
            "<|DSML|tool_calls><|DSML|invoke name=\"grep\">",
            "<|DSML|parameter name=\"q\">foo</|DSML|parameter>",
            "</|DSML|invoke></|DSML|tool_calls>",
        );
        let merge = merge_dsml_salvage(true, text, &structured).expect("salvage fires");
        assert!(
            merge.forces_tool_use,
            "a surviving salvaged call forces ToolUse"
        );
        assert_eq!(merge.surviving.len(), 1);
        assert_eq!(merge.surviving[0].0, "grep");
        assert_eq!(merge.surviving[0].1["q"], serde_json::json!("foo"));
        assert!(
            !merge.cleaned_text.contains("DSML"),
            "markup stripped from transcript: {:?}",
            merge.cleaned_text
        );
        assert!(
            merge.cleaned_text.contains("grep"),
            "surrounding prose preserved"
        );
    }

    // The model emitted the SAME call both structurally and as text: the
    // salvaged duplicate is dropped (no double-execution) but its markup is
    // still stripped, and ToolUse is NOT forced by salvage (the structured
    // path already owns the stop reason).
    #[test]
    fn merge_dedupes_call_emitted_both_ways() {
        let structured = vec![(
            "edit".to_string(),
            serde_json::json!({"path": "x", "s": "y"}),
        )];
        let text = concat!(
            "<|DSML|tool_calls><|DSML|invoke name=\"edit\">",
            "<|DSML|parameter name=\"path\">x</|DSML|parameter>",
            "<|DSML|parameter name=\"s\">y</|DSML|parameter>",
            "</|DSML|invoke></|DSML|tool_calls>",
        );
        let merge = merge_dsml_salvage(true, text, &structured).expect("salvage fires");
        assert!(
            merge.surviving.is_empty(),
            "identical structured call dedupes the salvage"
        );
        assert!(
            !merge.forces_tool_use,
            "no surviving call → salvage does not force ToolUse"
        );
        assert!(
            !merge.cleaned_text.contains("DSML"),
            "dropped duplicate still has its markup stripped: {:?}",
            merge.cleaned_text
        );
    }

    // The same call sent twice, broken as a structured call and whole as text:
    // the whole copy runs and the broken copy keeps its marker, so it is refused
    // with a reason. Deliberately not merged by name, which could hide a second,
    // different broken call.
    #[test]
    fn dsml_mixed_turn_runs_salvaged_copy_and_keeps_marked_structured_copy() {
        let marked = crate::tool_args::finalize_tool_arguments(r#"{"path": "a"#);
        assert!(crate::tool_args::invalid_tool_arguments_message(&marked).is_some());
        let structured = vec![("read".to_string(), marked.clone())];
        let text = concat!(
            "<|DSML|tool_calls><|DSML|invoke name=\"read\">",
            "<|DSML|parameter name=\"path\">a.rs</|DSML|parameter>",
            "</|DSML|invoke></|DSML|tool_calls>",
        );
        let merge = merge_dsml_salvage(true, text, &structured).expect("salvage fires");
        assert_eq!(
            merge.surviving,
            vec![("read".to_string(), serde_json::json!({"path": "a.rs"}))]
        );
        assert!(merge.forces_tool_use);
        assert_eq!(structured, vec![("read".to_string(), marked)]);
    }

    // Non-leaker model: DSML-looking text is left entirely untouched (no
    // salvage, no dedupe) — merge returns None so the caller keeps text as-is.
    #[test]
    fn merge_skips_non_leaker_model() {
        let text = concat!(
            "<|DSML|tool_calls><|DSML|invoke name=\"grep\">",
            "<|DSML|parameter name=\"q\">foo</|DSML|parameter>",
            "</|DSML|invoke></|DSML|tool_calls>",
        );
        assert!(
            merge_dsml_salvage(false, text, &[]).is_none(),
            "non-leaker turn is never salvaged"
        );
    }

    fn test_body(model: &Model, context: &Context, options: &StreamOptions) -> Value {
        super::build_body(model, context, options).expect("request body should build")
    }
    use crate::types::now_ms;

    // OCEAN-99: vision parity. A user message carrying a Content::Image must
    // serialize as the OpenAI image_url content part (data-URL), not be dropped
    // into a text-only string.
    #[test]
    fn user_image_is_encoded_as_image_url_part() {
        let messages = vec![Message::User {
            content: vec![
                Content::text("describe this"),
                Content::Image {
                    data: "AAECAwQ=".into(),
                    mime_type: "image/png".into(),
                },
            ],
            timestamp: now_ms(),
        }];

        let out = convert_messages(None, &messages, &openai_model(), &[]);
        assert_eq!(out.len(), 1);
        let content = &out[0]["content"];
        // Must be the array form, not a bare string.
        assert!(content.is_array(), "expected content array, got {content}");
        let parts = content.as_array().unwrap();

        let has_text = parts
            .iter()
            .any(|p| p["type"] == "text" && p["text"] == "describe this");
        assert!(has_text, "text part missing: {content}");

        let image = parts
            .iter()
            .find(|p| p["type"] == "image_url")
            .expect("image_url part missing — image was dropped");
        assert_eq!(
            image["image_url"]["url"], "data:image/png;base64,AAECAwQ=",
            "image_url data-URL malformed"
        );
    }

    // Text-only user messages keep the simple string form (no regression).
    #[test]
    fn text_only_user_stays_string() {
        let messages = vec![Message::user_text("hello")];
        let out = convert_messages(None, &messages, &openai_model(), &[]);
        assert_eq!(out[0]["content"], "hello");
    }

    // OCEAN-131: tool-result image parity. OpenAI's `role:tool` message can only
    // carry text, so a screenshot returned as a Content::Image tool result was
    // silently dropped and never reached the model. The encoder must keep the
    // textual `role:tool` message AND follow it with a `role:user` message
    // carrying the image as an image_url data-URL part so the model sees it.
    #[test]
    fn tool_result_image_is_followed_by_user_image_url() {
        let messages = vec![Message::ToolResult(crate::types::ToolResultMessage {
            tool_call_id: "call_123".into(),
            tool_name: "browser_screenshot".into(),
            content: vec![
                Content::text("here is the screenshot"),
                Content::Image {
                    data: "AAECAwQ=".into(),
                    mime_type: "image/png".into(),
                },
            ],
            is_error: false,
            timestamp: now_ms(),
        })];

        let out = convert_messages(None, &messages, &openai_model(), &[]);
        // Two messages: the tool message, then a following user image message.
        assert_eq!(
            out.len(),
            2,
            "expected tool message + user image message, got {out:?}"
        );

        // The tool message keeps the text, unchanged.
        assert_eq!(out[0]["role"], "tool");
        assert_eq!(out[0]["tool_call_id"], "call_123");
        assert_eq!(out[0]["content"], "here is the screenshot");

        // The following user message carries the image as an image_url data-URL —
        // the image is NOT dropped.
        assert_eq!(out[1]["role"], "user");
        let parts = out[1]["content"]
            .as_array()
            .expect("image message content must be an array");
        let image = parts
            .iter()
            .find(|p| p["type"] == "image_url")
            .expect("image_url part missing — tool-result image was dropped");
        assert_eq!(
            image["image_url"]["url"], "data:image/png;base64,AAECAwQ=",
            "image_url data-URL malformed"
        );
    }

    // OCEAN-386: a no-vision model (DeepSeek / Kimi / MiniMax via
    // `openai_compat`) rejects `image_url` parts with a 400, permanently
    // bricking any session whose history holds an image. With
    // `supports_images: false` a user image must degrade to the string form
    // with a bracketed placeholder — no `image_url` anywhere in the payload.
    #[test]
    fn user_image_degrades_to_text_placeholder_without_vision() {
        let messages = vec![Message::User {
            content: vec![
                Content::text("describe this"),
                Content::Image {
                    data: "AAECAwQ=".into(),
                    mime_type: "image/png".into(),
                },
            ],
            timestamp: now_ms(),
        }];

        let out = convert_messages(None, &messages, &deepseek_model(), &[]);
        assert_eq!(out.len(), 1);
        let content = &out[0]["content"];
        let text = content.as_str().expect("expected string content form");
        assert!(text.starts_with("describe this"), "text lost: {text}");
        assert!(
            text.contains("[image attached (image/png)"),
            "placeholder missing: {text}"
        );
        assert!(
            !serde_json::to_string(&out).unwrap().contains("image_url"),
            "image_url leaked into a no-vision payload: {out:?}"
        );
    }

    // OCEAN-386: on a no-vision model a screenshot tool result must NOT grow a
    // following `role:user` image message; the tool text carries a note so the
    // model knows the tool returned something visual.
    #[test]
    fn tool_result_image_is_gated_without_vision() {
        let messages = vec![Message::ToolResult(crate::types::ToolResultMessage {
            tool_call_id: "call_123".into(),
            tool_name: "browser_screenshot".into(),
            content: vec![
                Content::text("here is the screenshot"),
                Content::Image {
                    data: "AAECAwQ=".into(),
                    mime_type: "image/png".into(),
                },
            ],
            is_error: false,
            timestamp: now_ms(),
        })];

        let out = convert_messages(None, &messages, &deepseek_model(), &[]);
        assert_eq!(out.len(), 1, "no follow-up image message: {out:?}");
        assert_eq!(out[0]["role"], "tool");
        let text = out[0]["content"].as_str().expect("tool text");
        assert!(text.starts_with("here is the screenshot"));
        assert!(
            text.contains("[screenshot omitted"),
            "omission note missing: {text}"
        );
        assert!(
            text.contains("Do not take another screenshot") && text.contains("browser_read_page"),
            "the note must stop a retry and name another way: {text}"
        );
        assert!(
            !serde_json::to_string(&out).unwrap().contains("image_url"),
            "image_url leaked into a no-vision payload: {out:?}"
        );
    }

    // A text-only tool result stays a single text-only `role:tool` message —
    // no spurious following user message.
    #[test]
    fn text_only_tool_result_stays_single_tool_message() {
        let messages = vec![Message::ToolResult(crate::types::ToolResultMessage {
            tool_call_id: "call_456".into(),
            tool_name: "read_file".into(),
            content: vec![Content::text("file contents")],
            is_error: false,
            timestamp: now_ms(),
        })];

        let out = convert_messages(None, &messages, &openai_model(), &[]);
        assert_eq!(
            out.len(),
            1,
            "text-only tool result must not add a user message"
        );
        assert_eq!(out[0]["role"], "tool");
        assert_eq!(out[0]["content"], "file contents");
    }

    // OCEAN-140: a replayed assistant turn carrying a Content::Thinking block must
    // be handled by an EXPLICIT match arm, not the old silent `_ => {}`. Chat
    // Completions has no input shape for assistant reasoning, so the documented
    // behavior is an intentional drop: the thinking text must NOT leak into the
    // assistant message content or tool_calls, while the text + tool call survive.
    #[test]
    fn assistant_thinking_is_explicitly_dropped() {
        let messages = vec![Message::Assistant(AssistantMessage {
            content: vec![
                Content::Thinking {
                    thinking: "secret chain of thought".into(),
                    thinking_signature: Some("sig-abc".into()),
                },
                Content::text("the answer is 42"),
                Content::ToolCall {
                    id: "call_1".into(),
                    name: "calc".into(),
                    arguments: serde_json::json!({"x": 1}),
                    thought_signature: None,
                },
            ],
            api: "chat".into(),
            provider: "openai".into(),
            model: "gpt-5".into(),
            usage: Usage::default(),
            stop_reason: StopReason::ToolUse,
            error_message: None,
            timestamp: now_ms(),
        })];

        let out = convert_messages(None, &messages, &openai_model(), &[]);
        assert_eq!(out.len(), 1, "expected a single assistant message");
        let msg = &out[0];
        assert_eq!(msg["role"], "assistant");

        // Visible text survives; thinking text does NOT leak into it.
        assert_eq!(msg["content"], "the answer is 42");
        let serialized = serde_json::to_string(msg).unwrap();
        assert!(
            !serialized.contains("secret chain of thought"),
            "thinking text must not appear anywhere in the encoded message: {serialized}"
        );
        assert!(
            !serialized.contains("sig-abc"),
            "thinking signature must not appear in the encoded message: {serialized}"
        );

        // The tool call still rides along.
        let calls = msg["tool_calls"].as_array().expect("tool_calls present");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0]["function"]["name"], "calc");
    }

    // OCEAN-101: a mid-stream error frame must decode into `Chunk.error` so the
    // loop can surface it. Previously this frame parsed with empty `choices` and
    // the turn ended as a clean empty success, hiding the failure.
    #[test]
    fn in_stream_error_frame_is_captured() {
        let raw = r#"{"error":{"message":"rate limited","type":"rate_limit_error","code":429}}"#;
        let chunk: Chunk = serde_json::from_str(raw).expect("chunk parses");
        let err = chunk
            .error
            .expect("error object must be captured, not dropped");
        let desc = describe_stream_error(&err);
        assert!(desc.contains("rate limited"), "message lost: {desc}");
        assert!(desc.contains("rate_limit_error"), "type lost: {desc}");
        assert!(desc.contains("429"), "code lost: {desc}");
    }

    // OCEAN-142: a `content_filter` finish_reason means the safety filter cut
    // the turn off. With no refusal delta (OCEAN-101) it must NOT collapse into
    // a clean Stop — it has to surface as an error, like Gemini does. The other
    // finish reasons keep their existing mapping.
    #[test]
    fn content_filter_finish_reason_is_error_not_stop() {
        // The exact wire path: a chunk choice carrying only `finish_reason`.
        let raw = r#"{"index":0,"finish_reason":"content_filter"}"#;
        let choice: ChunkChoice = serde_json::from_str(raw).expect("choice parses");
        let reason = choice.finish_reason.expect("finish_reason present");
        assert_eq!(
            map_finish_reason(&reason),
            StopReason::Error,
            "content_filter must surface as an error, not a silent clean Stop",
        );

        // Existing mappings are untouched.
        assert_eq!(map_finish_reason("tool_calls"), StopReason::ToolUse);
        assert_eq!(map_finish_reason("length"), StopReason::Length);
        assert_eq!(map_finish_reason("stop"), StopReason::Stop);
        assert_eq!(map_finish_reason("anything_else"), StopReason::Stop);
    }

    // OCEAN-142: changing the StopReason label is not enough — the runtime's
    // agent loop only RETURNS an error for an `AssistantMessageEvent::Error`
    // event; a `Done` carrying `StopReason::Error` is treated as a completed
    // turn. So a bare `content_filter` with no usable content must take the
    // blocking branch that emits an Error event, exactly like Gemini's blocking
    // path. This asserts the actual user-visible decision, not just the label.
    #[test]
    fn bare_content_filter_takes_blocking_error_branch() {
        // Full path: decode the wire finish_reason, map it, and ask whether the
        // empty turn must surface as an Error event.
        let raw = r#"{"index":0,"finish_reason":"content_filter"}"#;
        let choice: ChunkChoice = serde_json::from_str(raw).expect("choice parses");
        let stop = map_finish_reason(&choice.finish_reason.unwrap());

        // No text, no thinking, no tool calls → blocked/empty → must error.
        assert!(
            is_blocking_empty_turn(stop, /* has_usable_content */ false),
            "bare content_filter with no content must emit an Error event, \
             not a clean Done",
        );

        // A partial-but-useful turn (content arrived before the filter) is
        // preserved, NOT turned into an error.
        assert!(
            !is_blocking_empty_turn(stop, /* has_usable_content */ true),
            "a content_filter turn that produced usable content must be \
             preserved, not errored",
        );

        // Normal terminations never take the blocking branch, even when empty.
        assert!(!is_blocking_empty_turn(StopReason::Stop, false));
        assert!(!is_blocking_empty_turn(StopReason::ToolUse, true));
        assert!(!is_blocking_empty_turn(StopReason::Length, false));
    }

    // OCEAN-134: reasoning-effort parity. `build_body` must translate
    // `options.reasoning` into the right wire param for the routed backend, and
    // must omit it entirely when no reasoning level is set (or it's Off).
    /// An OpenAI reasoning model on the Chat Completions route.
    fn openai_reasoning_model() -> Model {
        let mut model = Model::openai_gpt_4o();
        model.id = "o4-mini".into();
        model.reasoning = true;
        model
    }

    fn openai_model() -> Model {
        Model::openai_gpt_4o()
    }

    fn deepseek_model() -> Model {
        Model::openai_compat(
            "deepseek",
            "deepseek-reasoner",
            "https://api.deepseek.com/v1",
            128_000,
            8_192,
        )
    }

    fn kimi_model(id: &str) -> Model {
        Model::openai_compat(
            "kimi",
            id,
            "https://api.moonshot.ai/v1",
            if id == "kimi-k3" { 1_000_000 } else { 256_000 },
            8_192,
        )
    }

    fn dynamic_tool(name: &str) -> crate::types::Tool {
        crate::types::Tool {
            name: name.into(),
            description: format!("{name} description"),
            parameters: json!({"type": "object", "properties": {}}),
        }
    }

    #[test]
    fn kimi_k3_persists_exact_requested_route_over_response_snapshot() {
        assert_eq!(
            persisted_model_id("kimi-k3", Some("kimi-k3-2026-07-16"), true),
            "kimi-k3"
        );
        assert_eq!(
            persisted_model_id("gpt-4o", Some("gpt-4o-2024-08-06"), false),
            "gpt-4o-2024-08-06"
        );
    }

    #[test]
    fn kimi_k3_dynamic_tools_are_a_contentless_system_message() {
        let context = Context {
            messages: vec![Message::user_text("use a calculator")],
            tools: vec![dynamic_tool("search_tools")],
            dynamic_tool_declarations: vec![crate::types::DynamicToolDeclaration {
                tools: vec![dynamic_tool("calculator")],
                before_message: 1,
            }],
            ..Default::default()
        };
        let body = test_body(&kimi_model("kimi-k3"), &context, &StreamOptions::default());
        assert_eq!(body["tools"][0]["function"]["name"], "search_tools");
        let messages = body["messages"].as_array().expect("messages array");
        let injected = messages.last().expect("dynamic system message");
        assert_eq!(injected["role"], "system");
        assert_eq!(injected["tools"][0]["function"]["name"], "calculator");
        assert!(
            injected.get("content").is_none(),
            "Kimi rejects content: {injected}"
        );
        assert_eq!(
            injected.as_object().expect("system object").len(),
            2,
            "dynamic declaration must contain only role and tools: {injected}"
        );
    }

    #[test]
    fn kimi_k3_retains_dynamic_declaration_before_historical_target_call() {
        let assistant_call = |id: &str, name: &str| {
            Message::Assistant(AssistantMessage {
                content: vec![Content::ToolCall {
                    id: id.into(),
                    name: name.into(),
                    arguments: json!({}),
                    thought_signature: None,
                }],
                api: "openai-completions".into(),
                provider: "kimi".into(),
                model: "kimi-k3".into(),
                usage: Usage::default(),
                stop_reason: StopReason::ToolUse,
                error_message: None,
                timestamp: now_ms(),
            })
        };
        let tool_result = |id: &str, name: &str| {
            Message::ToolResult(crate::types::ToolResultMessage {
                tool_call_id: id.into(),
                tool_name: name.into(),
                content: vec![Content::text("ok")],
                is_error: false,
                timestamp: now_ms(),
            })
        };
        let context = Context {
            messages: vec![
                Message::user_text("calculate"),
                assistant_call("search-1", "search_tools"),
                tool_result("search-1", "search_tools"),
                assistant_call("calc-1", "calculator"),
                tool_result("calc-1", "calculator"),
            ],
            tools: vec![dynamic_tool("search_tools")],
            dynamic_tool_declarations: vec![crate::types::DynamicToolDeclaration {
                tools: vec![dynamic_tool("calculator")],
                before_message: 3,
            }],
            ..Default::default()
        };

        let body = test_body(&kimi_model("kimi-k3"), &context, &StreamOptions::default());
        let messages = body["messages"].as_array().expect("messages array");
        assert_eq!(messages[2]["role"], "tool");
        assert_eq!(messages[2]["tool_call_id"], "search-1");
        assert_eq!(messages[3]["role"], "system");
        assert_eq!(messages[3]["tools"][0]["function"]["name"], "calculator");
        assert!(messages[3].get("content").is_none());
        assert_eq!(messages[4]["role"], "assistant");
        assert_eq!(
            messages[4]["tool_calls"][0]["function"]["name"],
            "calculator"
        );
        assert_eq!(messages[5]["tool_call_id"], "calc-1");
    }

    #[test]
    fn kimi_k3_serializes_multiple_declaration_epochs_and_tool_choice_none() {
        let assistant_call = |id: &str, name: &str| {
            Message::Assistant(AssistantMessage {
                content: vec![Content::ToolCall {
                    id: id.into(),
                    name: name.into(),
                    arguments: json!({}),
                    thought_signature: None,
                }],
                api: "openai-completions".into(),
                provider: "kimi".into(),
                model: "kimi-k3".into(),
                usage: Usage::default(),
                stop_reason: StopReason::ToolUse,
                error_message: None,
                timestamp: now_ms(),
            })
        };
        let tool_result = |id: &str, name: &str| {
            Message::ToolResult(crate::types::ToolResultMessage {
                tool_call_id: id.into(),
                tool_name: name.into(),
                content: vec![Content::text("ok")],
                is_error: false,
                timestamp: now_ms(),
            })
        };
        let context = Context {
            messages: vec![
                Message::user_text("run two tools"),
                assistant_call("search-1", "search_tools"),
                tool_result("search-1", "search_tools"),
                assistant_call("echo-1", "echo"),
                tool_result("echo-1", "echo"),
                assistant_call("search-2", "search_tools"),
                tool_result("search-2", "search_tools"),
                assistant_call("gated-1", "gated"),
            ],
            dynamic_tool_declarations: vec![
                crate::types::DynamicToolDeclaration {
                    tools: vec![dynamic_tool("echo")],
                    before_message: 3,
                },
                crate::types::DynamicToolDeclaration {
                    tools: vec![dynamic_tool("gated")],
                    before_message: 7,
                },
            ],
            tool_choice: crate::types::ToolChoice::None,
            ..Default::default()
        };

        let body = test_body(&kimi_model("kimi-k3"), &context, &StreamOptions::default());
        let messages = body["messages"].as_array().expect("messages array");
        assert_eq!(body["tool_choice"], "none");
        assert_eq!(messages[3]["role"], "system");
        assert_eq!(messages[3]["tools"][0]["function"]["name"], "echo");
        assert!(messages[3].get("content").is_none());
        assert_eq!(messages[8]["role"], "system");
        assert_eq!(messages[8]["tools"][0]["function"]["name"], "gated");
        assert!(messages[8].get("content").is_none());
    }

    #[test]
    fn invalid_dynamic_declaration_groups_fail_closed() {
        let model = kimi_model("kimi-k3");
        let invalid = [
            vec![crate::types::DynamicToolDeclaration {
                tools: Vec::new(),
                before_message: 0,
            }],
            vec![crate::types::DynamicToolDeclaration {
                tools: vec![dynamic_tool("echo")],
                before_message: 1,
            }],
            vec![
                crate::types::DynamicToolDeclaration {
                    tools: vec![dynamic_tool("echo")],
                    before_message: 1,
                },
                crate::types::DynamicToolDeclaration {
                    tools: vec![dynamic_tool("gated")],
                    before_message: 0,
                },
            ],
        ];
        for declarations in invalid {
            let messages = if declarations.len() == 1 && !declarations[0].tools.is_empty() {
                Vec::new()
            } else {
                vec![Message::user_text("one")]
            };
            let context = Context {
                messages,
                dynamic_tool_declarations: declarations,
                ..Default::default()
            };
            super::build_body(&model, &context, &StreamOptions::default())
                .expect_err("invalid declaration group must fail closed");
        }

        let duplicate = Context {
            dynamic_tool_declarations: vec![
                crate::types::DynamicToolDeclaration {
                    tools: vec![dynamic_tool("echo")],
                    before_message: 0,
                },
                crate::types::DynamicToolDeclaration {
                    tools: vec![dynamic_tool("echo")],
                    before_message: 0,
                },
            ],
            ..Default::default()
        };
        super::build_body(&model, &duplicate, &StreamOptions::default())
            .expect_err("duplicate declaration must fail closed");
    }

    #[test]
    fn seventeen_dynamic_tools_fail_the_wire_bound() {
        // TASK-18: pin the 16-tool request bound with a direct 17-tool case —
        // exactly 16 passes, the 17th trips the typed guard.
        let model = kimi_model("kimi-k3");
        let declaration = |count: usize| Context {
            dynamic_tool_declarations: vec![crate::types::DynamicToolDeclaration {
                tools: (0..count)
                    .map(|index| dynamic_tool(&format!("tool{index:02}")))
                    .collect(),
                before_message: 0,
            }],
            ..Default::default()
        };
        super::build_body(&model, &declaration(16), &StreamOptions::default())
            .expect("sixteen dynamic tools are within bounds");
        let error = super::build_body(&model, &declaration(17), &StreamOptions::default())
            .expect_err("seventeen dynamic tools must fail closed");
        match error {
            crate::Error::Other(message) => assert_eq!(
                message,
                "dynamic tool declarations exceed the 16-tool/512-KiB request bounds"
            ),
            other => panic!("expected Error::Other with the exact bound message, got {other:?}"),
        }
    }

    #[test]
    fn dynamic_schema_bytes_pass_at_exactly_512_kib_and_fail_one_byte_over() {
        // TASK-18: calibrate the byte bound at its exact edge. The guard sums
        // serialized tool bytes, so the fixture pads the description until the
        // whole serialized declaration lands exactly on 512 KiB (pass), then
        // adds one byte (fail) — proving the boundary, not just gross overflow.
        let model = kimi_model("kimi-k3");
        let sized_context = |description_len: usize| {
            let mut tool = dynamic_tool("huge");
            tool.description = "x".repeat(description_len);
            Context {
                dynamic_tool_declarations: vec![crate::types::DynamicToolDeclaration {
                    tools: vec![tool],
                    before_message: 0,
                }],
                ..Default::default()
            }
        };
        let mut empty = dynamic_tool("huge");
        empty.description = String::new();
        let overhead = serde_json::to_vec(&empty)
            .expect("fixture serializes")
            .len();
        let at_limit = 512 * 1024 - overhead;
        assert_eq!(
            serde_json::to_vec(&sized_context(at_limit).dynamic_tool_declarations[0].tools[0])
                .expect("serializes")
                .len(),
            512 * 1024,
            "fixture calibration: serialized tool is exactly 512 KiB"
        );

        super::build_body(&model, &sized_context(at_limit), &StreamOptions::default())
            .expect("exactly 512 KiB of dynamic schema is within bounds");
        let error = super::build_body(
            &model,
            &sized_context(at_limit + 1),
            &StreamOptions::default(),
        )
        .expect_err("one byte past 512 KiB must fail closed");
        match error {
            crate::Error::Other(message) => assert_eq!(
                message,
                "dynamic tool declarations exceed the 16-tool/512-KiB request bounds"
            ),
            other => panic!("expected Error::Other with the exact bound message, got {other:?}"),
        }
    }

    #[test]
    fn dynamic_tools_fail_closed_for_kimi_k2_and_other_models() {
        let context = Context {
            dynamic_tool_declarations: vec![crate::types::DynamicToolDeclaration {
                tools: vec![dynamic_tool("calculator")],
                before_message: 0,
            }],
            ..Default::default()
        };
        for model in [kimi_model("kimi-k2.6"), openai_model()] {
            let error = super::build_body(&model, &context, &StreamOptions::default())
                .expect_err("unsupported dynamic declaration must fail closed");
            assert!(matches!(error, Error::UnsupportedProvider(_)));
        }
    }

    #[test]
    fn kimi_k2_wire_stays_unchanged_without_dynamic_tools() {
        let options = StreamOptions {
            temperature: Some(0.6),
            reasoning: Some(ThinkingLevel::High),
            ..Default::default()
        };
        let body = test_body(&kimi_model("kimi-k2.6"), &Context::default(), &options);
        assert!(
            (body["temperature"].as_f64().expect("temperature") - 0.6).abs() < 1e-6,
            "K2 temperature remains on the wire: {body}"
        );
        assert!(body.get("reasoning_effort").is_none());
        assert!(body.get("thinking").is_none());
        assert!(body.get("tool_choice").is_none());
        assert!(body["messages"].as_array().expect("messages").is_empty());
    }

    #[test]
    fn kimi_k3_omits_temperature_sets_max_reasoning_and_replays_same_model_thinking() {
        let history = Message::Assistant(AssistantMessage {
            content: vec![
                Content::Thinking {
                    thinking: "preserved reasoning".into(),
                    thinking_signature: None,
                },
                Content::text("visible"),
            ],
            api: "openai-completions".into(),
            provider: "kimi".into(),
            model: "kimi-k3".into(),
            usage: Usage::default(),
            stop_reason: StopReason::Stop,
            error_message: None,
            timestamp: now_ms(),
        });
        let context = Context {
            messages: vec![history],
            ..Default::default()
        };
        let options = StreamOptions {
            temperature: Some(0.2),
            max_tokens: Some(8_192),
            reasoning: Some(ThinkingLevel::Low),
            ..Default::default()
        };
        let body = test_body(&kimi_model("kimi-k3"), &context, &options);
        assert!(
            body.get("temperature").is_none(),
            "K3 temperature is fixed: {body}"
        );
        assert_eq!(body["reasoning_effort"], "max");
        assert_eq!(body["max_completion_tokens"], 8_192);
        assert!(body.get("max_tokens").is_none());
        assert_eq!(
            body["messages"][0]["reasoning_content"],
            "preserved reasoning"
        );
        assert_eq!(body["messages"][0]["content"], "visible");

        let k2_body = test_body(
            &kimi_model("kimi-k2.6"),
            &context,
            &StreamOptions::default(),
        );
        assert!(
            k2_body["messages"][0].get("reasoning_content").is_none(),
            "K3 reasoning must not replay cross-model: {k2_body}"
        );
    }

    #[test]
    fn build_body_omits_reasoning_when_unset() {
        let body = test_body(
            &openai_reasoning_model(),
            &Context::default(),
            &StreamOptions::default(),
        );
        assert!(
            body.get("reasoning_effort").is_none(),
            "reasoning_effort must not be sent when options.reasoning is None: {body}"
        );
        assert!(
            body.get("thinking").is_none(),
            "thinking must not be sent: {body}"
        );
    }

    #[test]
    fn build_body_omits_reasoning_when_off() {
        let opts = StreamOptions {
            reasoning: Some(ThinkingLevel::Off),
            ..Default::default()
        };
        // A reasoning model, so the omission is the Off rule and not the
        // non-reasoning gate.
        let body = test_body(&openai_reasoning_model(), &Context::default(), &opts);
        assert!(
            body.get("reasoning_effort").is_none(),
            "ThinkingLevel::Off must not emit reasoning_effort: {body}"
        );
    }

    #[test]
    fn build_body_sends_reasoning_effort_only_to_reasoning_families() {
        for id in ["o1", "o3-mini", "o4-mini", "gpt-5.5", "gpt-6-sol"] {
            let mut model = openai_model();
            model.id = id.into();
            let opts = StreamOptions {
                reasoning: Some(ThinkingLevel::High),
                ..Default::default()
            };
            let body = test_body(&model, &Context::default(), &opts);
            assert_eq!(body["reasoning_effort"], "high", "{id}");
        }
        for id in [
            "gpt-4o",
            "gpt-4o-mini",
            "gpt-4.1",
            "gpt-3.5-turbo",
            "chatgpt-4o-latest",
            "omni-moderation-latest",
            "ft:gpt-4o:acme::abc",
        ] {
            let mut model = openai_model();
            model.id = id.into();
            for level in [
                ThinkingLevel::Minimal,
                ThinkingLevel::High,
                ThinkingLevel::Max,
            ] {
                let opts = StreamOptions {
                    reasoning: Some(level),
                    ..Default::default()
                };
                let body = test_body(&model, &Context::default(), &opts);
                assert!(
                    body.get("reasoning_effort").is_none(),
                    "{id} is not a reasoning model and rejects the parameter: {body}"
                );
            }
        }
    }

    #[test]
    fn xai_chat_encodes_model_specific_effort_and_completion_cap() {
        for (id, level, expected) in [
            ("grok-4.7", ThinkingLevel::Off, None),
            ("grok-4.7", ThinkingLevel::Xhigh, Some("xhigh")),
            ("grok-4.6", ThinkingLevel::Max, Some("xhigh")),
            ("grok-4.5", ThinkingLevel::Xhigh, Some("high")),
            ("grok-4.3", ThinkingLevel::High, Some("medium")),
            ("grok-4.3", ThinkingLevel::Off, Some("none")),
        ] {
            let model = Model::openai_compat("xai", id, "https://api.x.ai/v1", 500_000, 128_000);
            let options = StreamOptions {
                reasoning: Some(level),
                max_tokens: Some(1000),
                ..Default::default()
            };
            let body = test_body(&model, &Context::default(), &options);
            assert_eq!(body["reasoning_effort"].as_str(), expected, "{id}");
            assert_eq!(body["max_completion_tokens"], 1000);
            assert!(body.get("max_tokens").is_none());
        }
    }

    #[test]
    fn build_body_emits_openai_reasoning_effort() {
        let opts = StreamOptions {
            reasoning: Some(ThinkingLevel::High),
            ..Default::default()
        };
        let body = test_body(&openai_reasoning_model(), &Context::default(), &opts);
        assert_eq!(
            body["reasoning_effort"], "high",
            "OpenAI o-series must receive top-level reasoning_effort: {body}"
        );
        // OpenAI does not use the DeepSeek `thinking` toggle.
        assert!(
            body.get("thinking").is_none(),
            "thinking toggle is DeepSeek-only: {body}"
        );
    }

    #[test]
    fn build_body_maps_openai_levels() {
        for (level, expected) in [
            (ThinkingLevel::Minimal, "minimal"),
            (ThinkingLevel::Low, "low"),
            (ThinkingLevel::Medium, "medium"),
            (ThinkingLevel::High, "high"),
            (ThinkingLevel::Xhigh, "high"),
        ] {
            let opts = StreamOptions {
                reasoning: Some(level),
                ..Default::default()
            };
            let body = test_body(&openai_reasoning_model(), &Context::default(), &opts);
            assert_eq!(
                body["reasoning_effort"], expected,
                "level {level:?} mismapped: {body}"
            );
        }
    }

    // DeepSeek nests the effort inside the thinking object. A top-level
    // `reasoning_effort` is NOT part of its contract, and DeepSeek silently drops
    // unknown top-level fields (verified live: a junk param returns HTTP 200), so
    // the old shape failed open — no error, no guarantee the effort was read.
    #[test]
    fn build_body_nests_deepseek_reasoning_effort_inside_thinking() {
        let opts = StreamOptions {
            reasoning: Some(ThinkingLevel::Low),
            ..Default::default()
        };
        let body = test_body(&deepseek_model(), &Context::default(), &opts);
        assert_eq!(
            body["thinking"]["type"], "enabled",
            "DeepSeek must enable the thinking toggle: {body}"
        );
        // DeepSeek maps low/medium/high all up to "high".
        assert_eq!(
            body["thinking"]["reasoning_effort"], "high",
            "DeepSeek effort must nest inside `thinking`: {body}"
        );
        assert!(
            body.get("reasoning_effort").is_none(),
            "DeepSeek must not receive a top-level reasoning_effort: {body}"
        );
    }

    #[test]
    fn build_body_maps_deepseek_xhigh_to_max() {
        let opts = StreamOptions {
            reasoning: Some(ThinkingLevel::Xhigh),
            ..Default::default()
        };
        let body = test_body(&deepseek_model(), &Context::default(), &opts);
        assert_eq!(
            body["thinking"]["reasoning_effort"], "max",
            "DeepSeek xhigh must map to max: {body}"
        );
    }

    // Thinking is ON BY DEFAULT at DeepSeek — a request carrying no `thinking`
    // object still burns reasoning tokens (probed live: ~1.8k-3.1k on a plain
    // math prompt). So `Off` has to say so out loud, or the user pays for
    // reasoning they explicitly turned off. Regression guard for that silent cost.
    #[test]
    fn build_body_explicitly_disables_deepseek_thinking_when_off() {
        let opts = StreamOptions {
            reasoning: Some(ThinkingLevel::Off),
            ..Default::default()
        };
        let body = test_body(&deepseek_model(), &Context::default(), &opts);
        assert_eq!(
            body["thinking"]["type"], "disabled",
            "DeepSeek thinking-off must be explicit, not an omitted param: {body}"
        );
        assert!(
            body["thinking"].get("reasoning_effort").is_none(),
            "disabled thinking must not carry an effort: {body}"
        );
    }

    fn assistant_row(provider: &str, model: &str, content: Vec<Content>) -> Message {
        Message::Assistant(AssistantMessage {
            content,
            api: "openai-completions".into(),
            provider: provider.into(),
            model: model.into(),
            usage: Usage::default(),
            stop_reason: StopReason::Stop,
            error_message: None,
            timestamp: now_ms(),
        })
    }

    fn thinking(text: &str) -> Content {
        Content::Thinking {
            thinking: text.into(),
            thinking_signature: None,
        }
    }

    fn read_tool() -> crate::types::Tool {
        crate::types::Tool {
            name: "read".into(),
            description: "Read a file".into(),
            parameters: json!({"type": "object"}),
        }
    }

    #[test]
    fn deepseek_replays_reasoning_of_deepseek_rows_only() {
        let context = Context {
            messages: vec![
                Message::user_text("one"),
                assistant_row(
                    "deepseek",
                    "deepseek-reasoner",
                    vec![thinking("own reasoning"), Content::text("first")],
                ),
                assistant_row(
                    "deepseek",
                    "deepseek-v4-pro",
                    vec![thinking("sibling reasoning"), Content::text("second")],
                ),
                assistant_row(
                    "deepseek",
                    "deepseek-reasoner",
                    vec![Content::text("third")],
                ),
                assistant_row(
                    "kimi",
                    "kimi-k3",
                    vec![thinking("foreign reasoning"), Content::text("fourth")],
                ),
                Message::user_text("two"),
            ],
            tools: vec![read_tool()],
            ..Default::default()
        };

        let body = test_body(&deepseek_model(), &context, &StreamOptions::default());
        assert_eq!(body["tools"].as_array().map(Vec::len), Some(1));
        let messages = body["messages"].as_array().expect("messages");
        assert_eq!(messages[1]["reasoning_content"], "own reasoning");
        assert_eq!(messages[1]["content"], "first");
        // Only the provider counts: a switch between two DeepSeek models must
        // not rewrite the history.
        assert_eq!(messages[2]["reasoning_content"], "sibling reasoning");
        // DeepSeek refuses a running turn in which only some tool calls carry
        // the field, so a row without its own reasoning sends it empty.
        for message in &messages[3..=4] {
            assert_eq!(message["reasoning_content"], "", "{message}");
        }
        assert!(!body.to_string().contains("foreign reasoning"));
        for message in [&messages[0], &messages[5]] {
            assert!(message.get("reasoning_content").is_none(), "{message}");
        }

        // With thinking off, no row carries the field.
        let off = StreamOptions {
            reasoning: Some(ThinkingLevel::Off),
            ..Default::default()
        };
        let body = test_body(&deepseek_model(), &context, &off);
        assert_eq!(body["thinking"], json!({"type": "disabled"}));
        assert_eq!(body["messages"][1]["content"], "first");
        assert!(!body.to_string().contains("reasoning_content"), "{body}");

        for other in [openai_model(), kimi_model("kimi-k3"), glm_model()] {
            let body = test_body(&other, &context, &StreamOptions::default()).to_string();
            assert!(
                !body.contains("own reasoning") && !body.contains("sibling reasoning"),
                "{} must not receive DeepSeek reasoning: {body}",
                other.provider
            );
        }
    }

    #[test]
    fn deepseek_message_prefix_survives_a_new_user_message() {
        let mut context = Context {
            system_prompt: Some("You are a coding assistant.".into()),
            messages: vec![
                Message::user_text("Read the status file."),
                assistant_row(
                    "deepseek",
                    "deepseek-reasoner",
                    vec![
                        thinking("The file has to be read first."),
                        Content::ToolCall {
                            id: "call-read".into(),
                            name: "read".into(),
                            arguments: json!({"path": "STATUS.md"}),
                            thought_signature: None,
                        },
                    ],
                ),
                Message::ToolResult(crate::types::ToolResultMessage {
                    tool_call_id: "call-read".into(),
                    tool_name: "read".into(),
                    content: vec![Content::text("status: green")],
                    is_error: false,
                    timestamp: now_ms(),
                }),
            ],
            tools: vec![read_tool()],
            ..Default::default()
        };
        let in_turn = test_body(&deepseek_model(), &context, &StreamOptions::default());

        context.messages.extend([
            assistant_row(
                "deepseek",
                "deepseek-reasoner",
                vec![
                    thinking("It is green."),
                    Content::text("The status is green."),
                ],
            ),
            Message::user_text("And yesterday?"),
        ]);
        let follow_up = test_body(&deepseek_model(), &context, &StreamOptions::default());

        let in_turn = in_turn["messages"].as_array().expect("messages");
        let follow_up = follow_up["messages"].as_array().expect("messages");
        assert_eq!(in_turn[..], follow_up[..in_turn.len()]);
        assert_eq!(
            follow_up[2]["reasoning_content"],
            "The file has to be read first."
        );
        assert_eq!(follow_up[4]["reasoning_content"], "It is green.");
    }

    fn glm_model() -> Model {
        Model::openai_compat(
            "glm",
            "glm-5.3",
            "https://api.z.ai/api/coding/paas/v4",
            200_000,
            131_072,
        )
    }

    #[test]
    fn glm_tool_history_is_normalized_to_strict_chat_completion_messages() {
        let messages = vec![
            Message::user_text("Read the project status and summarize it."),
            Message::Assistant(AssistantMessage {
                content: vec![
                    Content::Thinking {
                        thinking: "private planning must not be replayed".into(),
                        thinking_signature: Some("private-signature".into()),
                    },
                    Content::text("I will inspect the files before summarizing them."),
                    Content::ToolCall {
                        id: "call-read".into(),
                        name: "read_file".into(),
                        arguments: serde_json::json!({"path": "STATUS.md"}),
                        thought_signature: None,
                    },
                    Content::ToolCall {
                        id: "call-git".into(),
                        name: "git_status".into(),
                        arguments: serde_json::json!({"short": true}),
                        thought_signature: None,
                    },
                ],
                api: "openai-completions".into(),
                provider: "glm".into(),
                model: "glm-5.3".into(),
                usage: Usage::default(),
                stop_reason: StopReason::ToolUse,
                error_message: None,
                timestamp: now_ms(),
            }),
            Message::ToolResult(crate::types::ToolResultMessage {
                tool_call_id: "call-read".into(),
                tool_name: "read_file".into(),
                content: vec![Content::text("status: green")],
                is_error: false,
                timestamp: now_ms(),
            }),
            Message::ToolResult(crate::types::ToolResultMessage {
                tool_call_id: "call-git".into(),
                tool_name: "git_status".into(),
                content: vec![Content::text(" M crates/ocean-protocol")],
                is_error: false,
                timestamp: now_ms(),
            }),
            Message::Assistant(AssistantMessage {
                content: vec![Content::text("The project status is green.")],
                api: "openai-completions".into(),
                provider: "glm".into(),
                model: "glm-5.3".into(),
                usage: Usage::default(),
                stop_reason: StopReason::Stop,
                error_message: None,
                timestamp: now_ms(),
            }),
        ];
        let context = Context {
            system_prompt: Some("You are a concise coding assistant.".into()),
            messages,
            ..Default::default()
        };
        let body = test_body(&glm_model(), &context, &StreamOptions::default());
        let wire_messages = body["messages"].as_array().expect("messages array");

        assert_eq!(wire_messages.len(), 6);
        assert_eq!(wire_messages[0]["role"], "system");
        assert_eq!(
            wire_messages[0]["content"],
            "You are a concise coding assistant."
        );
        assert!(
            wire_messages
                .iter()
                .skip(1)
                .all(|message| message["role"] != "system"),
            "GLM system message must be first: {wire_messages:?}"
        );

        let mut previous_role = None;
        for message in wire_messages {
            let role = message["role"].as_str().expect("every message has a role");
            assert!(
                message["content"].is_string(),
                "content must be a string: {message}"
            );
            assert!(
                message.get("reasoning_content").is_none(),
                "GLM must not receive reasoning_content: {message}"
            );
            assert!(
                message.get("reasoning").is_none(),
                "GLM must not receive reasoning: {message}"
            );
            if role != "tool" {
                assert_ne!(
                    previous_role,
                    Some(role),
                    "GLM must not receive consecutive non-tool roles: {wire_messages:?}"
                );
            }
            previous_role = Some(role);

            let keys: std::collections::BTreeSet<&str> = message
                .as_object()
                .expect("message object")
                .keys()
                .map(String::as_str)
                .collect();
            let expected_keys = match role {
                "assistant" if message.get("tool_calls").is_some() => {
                    std::collections::BTreeSet::from(["content", "role", "tool_calls"])
                }
                "assistant" | "system" | "user" => {
                    std::collections::BTreeSet::from(["content", "role"])
                }
                "tool" => std::collections::BTreeSet::from(["content", "role", "tool_call_id"]),
                other => panic!("unexpected role: {other}"),
            };
            assert_eq!(
                keys, expected_keys,
                "unexpected GLM message keys: {message}"
            );
            if role == "tool" {
                assert!(message["tool_call_id"].is_string());
                assert!(message.get("name").is_none());
            }
        }

        let assistant = &wire_messages[2];
        assert_eq!(
            assistant["content"], " ",
            "GLM assistant tool-call text must be removed and replaced with one space"
        );
        let tool_calls = assistant["tool_calls"]
            .as_array()
            .expect("assistant tool_calls array");
        assert_eq!(tool_calls.len(), 2);
        for (call, (id, name, arguments)) in tool_calls.iter().zip([
            ("call-read", "read_file", r#"{"path":"STATUS.md"}"#),
            ("call-git", "git_status", r#"{"short":true}"#),
        ]) {
            let call_keys: std::collections::BTreeSet<&str> = call
                .as_object()
                .expect("tool call object")
                .keys()
                .map(String::as_str)
                .collect();
            assert_eq!(
                call_keys,
                std::collections::BTreeSet::from(["function", "id", "type"])
            );
            assert_eq!(call["id"], id);
            assert_eq!(call["type"], "function");
            let function = &call["function"];
            let function_keys: std::collections::BTreeSet<&str> = function
                .as_object()
                .expect("function object")
                .keys()
                .map(String::as_str)
                .collect();
            assert_eq!(
                function_keys,
                std::collections::BTreeSet::from(["arguments", "name"])
            );
            assert_eq!(function["name"], name);
            assert_eq!(function["arguments"], arguments);
            assert!(serde_json::from_str::<Value>(arguments).is_ok());
        }

        assert_eq!(wire_messages[3]["role"], "tool");
        assert_eq!(wire_messages[3]["tool_call_id"], "call-read");
        assert_eq!(wire_messages[4]["role"], "tool");
        assert_eq!(wire_messages[4]["tool_call_id"], "call-git");
        assert_eq!(wire_messages[5]["role"], "assistant");
        assert_eq!(wire_messages[5]["content"], "The project status is green.");
    }

    #[test]
    fn glm_history_without_user_gets_a_non_empty_user_turn() {
        let messages = vec![Message::Assistant(AssistantMessage {
            content: vec![Content::text("tool history without its original user turn")],
            api: "openai-completions".into(),
            provider: "glm".into(),
            model: "glm-5.3".into(),
            usage: Usage::default(),
            stop_reason: StopReason::Stop,
            error_message: None,
            timestamp: now_ms(),
        })];
        let context = Context {
            messages,
            ..Default::default()
        };
        let body = test_body(&glm_model(), &context, &StreamOptions::default());
        let wire_messages = body["messages"].as_array().expect("messages array");
        let user = wire_messages
            .iter()
            .find(|message| message["role"] == "user")
            .expect("GLM history must contain a user message");
        assert_eq!(user["content"], "Continue from the preceding context.");
        assert!(user["content"]
            .as_str()
            .is_some_and(|text| !text.is_empty()));
    }

    // OCEAN-131: tool-result image parity. OpenAI's `role:tool` message can only
    // carry text, so a screenshot returned as a Content::Image tool result was
    // silently dropped and never reached the model. The encoder must keep the
    // textual `role:tool` message AND follow it with a `role:user` message
    // carrying the image as an image_url data-URL part so the model sees it.
    #[test]
    fn glm_vision_history_preserves_image_parts() {
        let mut model = glm_model();
        model.supports_images = true;
        let messages = vec![Message::User {
            content: vec![Content::Image {
                data: "AA==".into(),
                mime_type: "image/png".into(),
            }],
            timestamp: now_ms(),
        }];
        let context = Context {
            messages,
            ..Default::default()
        };
        let body = test_body(&model, &context, &StreamOptions::default());
        assert_eq!(body["messages"][0]["content"][0]["type"], "image_url");
    }

    /// Pictures reach a local model that takes them, both one the person
    /// attached and one a tool returned; a text-only model gets a note.
    #[test]
    fn local_routes_send_pictures_only_to_models_that_take_them() {
        let image = || Content::Image {
            data: "AA==".into(),
            mime_type: "image/png".into(),
        };
        for provider in ["ollama", "llama-cpp", "mesh", "openai-compatible"] {
            for vision in [true, false] {
                let mut model =
                    Model::openai_compat(provider, "m", "http://localhost/v1", 32_768, 2_048);
                model.supports_images = vision;
                let context = Context {
                    messages: vec![
                        Message::User {
                            content: vec![Content::text("look"), image()],
                            timestamp: now_ms(),
                        },
                        Message::ToolResult(crate::ToolResultMessage {
                            tool_call_id: "shot".into(),
                            tool_name: "screenshot".into(),
                            content: vec![image()],
                            is_error: false,
                            timestamp: 0,
                        }),
                    ],
                    ..Default::default()
                };
                let body = test_body(&model, &context, &StreamOptions::default()).to_string();
                let pictures = body.matches("data:image/png;base64,AA==").count();
                assert_eq!(pictures, if vision { 2 } else { 0 }, "{provider} {vision}");
                assert_eq!(body.contains("omitted"), !vision, "{provider} {vision}");
            }
        }
    }

    #[test]
    fn a_runtime_note_joins_the_tool_result_on_local_routes_only() {
        let sent_after_a_tool_result = |provider: &str, base_url: &str, row: Message| {
            let model = Model::openai_compat(provider, "m", base_url, 32_768, 2_048);
            let call = Content::ToolCall {
                id: "call_1".into(),
                name: "read".into(),
                arguments: json!({}),
                thought_signature: None,
            };
            let context = Context {
                messages: vec![
                    Message::user_text("go"),
                    assistant_row(provider, "m", vec![call]),
                    Message::ToolResult(crate::ToolResultMessage {
                        tool_call_id: "call_1".into(),
                        tool_name: "read".into(),
                        content: vec![Content::text("output")],
                        is_error: false,
                        timestamp: 0,
                    }),
                    row,
                ],
                ..Default::default()
            };
            let body = test_body(&model, &context, &StreamOptions::default());
            body["messages"].as_array().unwrap()[2..]
                .iter()
                .map(|row| (row["role"].clone(), row["content"].clone()))
                .collect::<Vec<_>>()
        };
        let note = || Message::runtime_note("3 more rounds.");
        let local = "http://localhost/v1";
        for provider in ["ollama", "llama-cpp", "mesh", "openai-compatible"] {
            assert_eq!(
                sent_after_a_tool_result(provider, local, note()),
                [(
                    json!("tool"),
                    json!("output\n\n[Ocean runtime: 3 more rounds.]")
                )],
                "{provider}"
            );
        }
        assert_eq!(
            sent_after_a_tool_result("deepseek", "https://api.deepseek.com/v1", note()),
            [
                (json!("tool"), json!("output")),
                (json!("user"), json!("[Ocean runtime: 3 more rounds.]"))
            ]
        );
        assert_eq!(
            sent_after_a_tool_result("ollama", local, Message::user_text("stop")),
            [
                (json!("tool"), json!("output")),
                (json!("user"), json!("stop"))
            ],
            "what a person sent stays a message of its own"
        );
    }

    // GLM takes a TOP-LEVEL reasoning_effort. The nested DeepSeek shape was
    // accepted with HTTP 200 but changed nothing (Z.AI ignores unknown fields),
    // so a regression back to it would fail open, silently.
    #[test]
    fn build_body_sends_glm_reasoning_effort_top_level() {
        for (level, expected) in [
            (ThinkingLevel::Minimal, "low"),
            (ThinkingLevel::Low, "low"),
            (ThinkingLevel::Medium, "medium"),
            (ThinkingLevel::High, "high"),
            (ThinkingLevel::Xhigh, "high"),
            (ThinkingLevel::Max, "high"),
        ] {
            let opts = StreamOptions {
                reasoning: Some(level),
                ..Default::default()
            };
            let body = test_body(&glm_model(), &Context::default(), &opts);
            assert_eq!(
                body["reasoning_effort"], expected,
                "GLM {level:?} mismapped: {body}"
            );
            assert!(
                body.get("thinking").is_none(),
                "GLM effort must not be nested in a thinking object: {body}"
            );
        }
    }

    #[test]
    fn thinking_off_is_passed_on_to_ollama_only_when_asked_for() {
        let body = |provider: &str, reasoning| {
            let mut model = glm_model();
            model.provider = provider.into();
            let opts = StreamOptions {
                reasoning,
                ..Default::default()
            };
            test_body(&model, &Context::default(), &opts)
        };
        let off = Some(ThinkingLevel::Off);
        assert_eq!(body("ollama", off)["reasoning_effort"], "none");
        for (provider, level) in [
            ("ollama", None),
            ("ollama", Some(ThinkingLevel::High)),
            ("llama-cpp", off),
            ("mesh", off),
        ] {
            let body = body(provider, level);
            assert!(body.get("reasoning_effort").is_none(), "{provider}: {body}");
        }
    }

    #[test]
    fn mimo_on_ollama_is_told_which_tool_call_format_is_read() {
        let system = |provider: &str, id: &str, prompt: Option<&str>, tools: bool| {
            let mut model = glm_model();
            model.provider = provider.into();
            model.id = id.into();
            let tool = crate::types::Tool {
                name: "open".into(),
                description: "Open a page".into(),
                parameters: json!({"type": "object", "properties": {}}),
            };
            let context = Context {
                system_prompt: prompt.map(Into::into),
                messages: vec![Message::user_text("hi")],
                tools: if tools { vec![tool] } else { Vec::new() },
                ..Default::default()
            };
            let body = test_body(&model, &context, &StreamOptions::default());
            let messages = body["messages"].as_array().unwrap().clone();
            assert_eq!(messages.last().unwrap()["role"], "user");
            let system: Vec<_> = messages.iter().filter(|m| m["role"] == "system").collect();
            assert!(system.len() <= 1, "{messages:?}");
            system
                .first()
                .map(|m| m["content"].as_str().unwrap().to_string())
        };
        let mimo = "mimo-v2.6:9b-nvfp4";
        let told = system("ollama", mimo, Some("Be kind."), true).unwrap();
        assert!(told.starts_with("Be kind.\n\n"), "{told}");
        assert!(told.contains("<parameter=ARG>value</parameter>"), "{told}");
        // Without a system prompt the format still goes first.
        let alone = system("ollama", mimo, None, true).unwrap();
        assert_eq!(alone, MIMO_TOOL_CALL_FORMAT);
        // A namespaced id and a mesh peer are the same model.
        for (provider, id) in [("ollama", "someone/mimo-v2.6:9b"), ("mesh", mimo)] {
            let same = system(provider, id, Some("Be kind."), true).unwrap();
            assert_eq!(same, told, "{provider} {id}");
        }
        // No tools, another model or another server: nothing is added.
        for (provider, id, tools) in [
            ("ollama", mimo, false),
            ("ollama", "qwen3.8:27b-nvfp4", true),
            ("llama-cpp", mimo, true),
        ] {
            let kept = system(provider, id, Some("Be kind."), tools);
            assert_eq!(kept.as_deref(), Some("Be kind."), "{provider} {id}");
        }
    }

    // GLM thinks by default; Off must disable it explicitly or the user pays
    // for reasoning they turned off.
    #[test]
    fn build_body_explicitly_disables_glm_thinking_when_off() {
        let opts = StreamOptions {
            reasoning: Some(ThinkingLevel::Off),
            ..Default::default()
        };
        let body = test_body(&glm_model(), &Context::default(), &opts);
        assert_eq!(
            body["thinking"]["type"], "disabled",
            "GLM thinking-off must be explicit: {body}"
        );
        assert!(
            body.get("reasoning_effort").is_none(),
            "disabled GLM thinking must not carry an effort: {body}"
        );
    }

    // No level chosen leaves the body untouched: GLM's own default applies.
    #[test]
    fn build_body_leaves_glm_untouched_without_a_level() {
        let body = test_body(&glm_model(), &Context::default(), &StreamOptions::default());
        assert!(
            body.get("reasoning_effort").is_none() && body.get("thinking").is_none(),
            "GLM without a chosen level must keep the backend default: {body}"
        );
    }

    // The leak: a keyless DeepSeek turn with OPENAI_API_KEY set in the environment
    // used to bearer-auth the OpenAI secret straight to api.deepseek.com. The env
    // fallback must be reachable ONLY when the routed backend is really OpenAI.
    #[test]
    fn openai_env_key_never_leaks_to_a_compat_backend() {
        for provider in ["deepseek", "minimax", "kimi", "glm", "openai-compatible"] {
            let err = resolve_api_key(provider, None, Some("sk-openai-secret".into()))
                .expect_err("keyless compat backend must not fall back to OPENAI_API_KEY");
            match err {
                Error::MissingApiKey(p) => assert_eq!(
                    p, provider,
                    "error must name the provider actually missing a key"
                ),
                other => panic!("expected MissingApiKey, got {other:?}"),
            }
        }
    }

    /// Serve `connections` chat completions, each held open for a while, and
    /// return the most requests that were ever in flight at once.
    async fn serve_held_completions(
        listener: tokio::net::TcpListener,
        connections: usize,
    ) -> usize {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let active = Arc::new(AtomicUsize::new(0));
        let most = Arc::new(AtomicUsize::new(0));
        let mut handlers = Vec::new();
        for _ in 0..connections {
            let (mut socket, _) = listener.accept().await.unwrap();
            let (active, most) = (active.clone(), most.clone());
            handlers.push(tokio::spawn(async move {
                let mut bytes = Vec::new();
                let mut buf = [0u8; 4096];
                let expected = loop {
                    let n = socket.read(&mut buf).await.unwrap();
                    assert!(n > 0);
                    bytes.extend_from_slice(&buf[..n]);
                    if let Some(end) = bytes.windows(4).position(|b| b == b"\r\n\r\n") {
                        let headers = String::from_utf8_lossy(&bytes[..end]).to_string();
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
                    let n = socket.read(&mut buf).await.unwrap();
                    assert!(n > 0);
                    bytes.extend_from_slice(&buf[..n]);
                }
                let now = active.fetch_add(1, Ordering::SeqCst) + 1;
                most.fetch_max(now, Ordering::SeqCst);
                tokio::time::sleep(std::time::Duration::from_millis(300)).await;
                active.fetch_sub(1, Ordering::SeqCst);
                let events = "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{events}",
                    events.len()
                );
                socket.write_all(response.as_bytes()).await.unwrap();
            }));
        }
        for handler in handlers {
            handler.await.unwrap();
        }
        most.load(Ordering::SeqCst)
    }

    /// Run two turns against `provider` at once and return the most requests
    /// the server saw in flight together.
    async fn concurrent_requests_seen(provider: &str, model_id: &str) -> usize {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(serve_held_completions(listener, 2));
        let model = Model::openai_compat(
            provider,
            model_id,
            format!("http://{address}/v1"),
            16_384,
            2_048,
        );
        let context = Context {
            messages: vec![Message::user_text("hello")],
            ..Default::default()
        };
        let options = StreamOptions {
            api_key: Some("fixture-key".into()),
            ..Default::default()
        };
        let turn = || async {
            let mut stream = OpenAiProvider::new()
                .stream(&model, &context, &options)
                .await
                .unwrap();
            let mut done = false;
            while let Some(event) = stream.next().await {
                done |= matches!(event.unwrap(), AssistantMessageEvent::Done { .. });
            }
            assert!(done, "each turn completes");
        };
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            tokio::join!(turn(), turn());
            server.await.unwrap()
        })
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn a_mesh_peer_model_gets_one_request_at_a_time() {
        assert_eq!(
            concurrent_requests_seen("mesh", "qwen-gate-test:27b").await,
            1
        );
        // The same server without the gate sees both at once, so the count
        // above is the gate's doing, not the stub's.
        assert_eq!(
            concurrent_requests_seen("openai", "qwen-gate-test:27b").await,
            2
        );
    }

    #[test]
    fn a_batching_mesh_peer_can_take_several_requests_per_model() {
        let peers = "studio=http://10.0.0.5:11434/v1,studio-fast=http://10.0.0.5:8001/v1/";
        let fast = "http://10.0.0.5:8001/v1";
        let slow = "http://10.0.0.5:11434/v1/";
        // Unset: one at a time, as before.
        assert_eq!(mesh_parallel("", peers, fast), 1);
        // By peer name, and only that peer.
        assert_eq!(mesh_parallel("studio-fast=8", peers, fast), 8);
        assert_eq!(mesh_parallel("studio-fast=8", peers, slow), 1);
        // By URL, ignoring a trailing slash.
        assert_eq!(mesh_parallel("http://10.0.0.5:8001/v1/=4", peers, fast), 4);
        // `*` covers every peer; a named entry wins over it in any order.
        assert_eq!(mesh_parallel("*=3", peers, slow), 3);
        assert_eq!(mesh_parallel("*=3,studio=1", peers, slow), 1);
        // Malformed or zero entries fall back to one.
        assert_eq!(
            mesh_parallel("studio-fast=0,studio-fast=x,junk", peers, fast),
            1
        );
    }

    #[tokio::test]
    async fn the_mesh_gate_is_per_model_and_released_when_a_turn_is_cancelled() {
        let base = "http://mesh-gate-test.invalid/v1";
        let held = acquire_mesh_gate("mesh", base, "model-a", None)
            .await
            .unwrap();
        // Another model on the same peer is not blocked.
        let other = acquire_mesh_gate("mesh", base, "model-b", None)
            .await
            .unwrap();
        drop(other);
        // A waiting turn that is cancelled gives up instead of waiting forever.
        let cancel = tokio_util::sync::CancellationToken::new();
        cancel.cancel();
        assert!(matches!(
            acquire_mesh_gate("mesh", base, "model-a", Some(&cancel)).await,
            Err(Error::Cancelled)
        ));
        // Releasing the held permit admits the next request.
        drop(held);
        let next = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            acquire_mesh_gate("mesh", base, "model-a", None),
        )
        .await;
        assert!(matches!(next, Ok(Ok(_))));
    }

    #[tokio::test]
    async fn a_same_machine_local_model_gets_one_request_at_a_time() {
        for provider in ["ollama", "llama-cpp", "openai-compatible"] {
            assert_eq!(
                concurrent_requests_seen(provider, "local-gate-test:8b").await,
                1,
                "{provider}"
            );
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_host_slot_is_held_shared_by_count_and_freed_on_drop() {
        let dir = std::env::temp_dir().join(format!("ocean-gate-unit-{}", std::process::id()));
        let url = "http://127.0.0.1:9/v1";
        let held = acquire_host_slot(&dir, 1, url, "m", None).await.unwrap();
        assert!(held.is_some());
        // Another model on the same server has its own slot.
        assert!(acquire_host_slot(&dir, 1, url, "other", None)
            .await
            .unwrap()
            .is_some());
        // A second slot exists only when the capacity says so.
        assert!(acquire_host_slot(&dir, 2, url, "m", None)
            .await
            .unwrap()
            .is_some());
        // A waiter gives up when its turn is cancelled.
        let cancel = tokio_util::sync::CancellationToken::new();
        cancel.cancel();
        assert!(matches!(
            acquire_host_slot(&dir, 1, url, "m", Some(&cancel)).await,
            Err(Error::Cancelled)
        ));
        // Dropping the holder frees the slot.
        drop(held);
        let next = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            acquire_host_slot(&dir, 1, url, "m", None),
        )
        .await;
        assert!(matches!(next, Ok(Ok(Some(_)))));
        // An unusable directory degrades to no host slot instead of failing.
        let blocked = dir.join("not-a-dir");
        std::fs::write(&blocked, b"").unwrap();
        assert!(acquire_host_slot(&blocked, 1, url, "m", None)
            .await
            .unwrap()
            .is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A busy holder that frees its slot and asks again at once must not
    /// starve a turn that was already waiting (an agent loop on one seat
    /// versus a voice turn on another).
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_waiting_turn_is_not_starved_by_a_holder_that_asks_again() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let dir = std::env::temp_dir().join(format!("ocean-gate-fair-{}", std::process::id()));
        let url = "http://127.0.0.1:9/v1";
        // Count the busy holder's turns, not the clock: under load a fair wait
        // can take long, but it never lets the holder in again and again.
        let holds = std::sync::Arc::new(AtomicUsize::new(0));
        let busy = tokio::spawn({
            let dir = dir.clone();
            let holds = holds.clone();
            async move {
                for _ in 0..40 {
                    let slot = acquire_host_slot(&dir, 1, url, "m", None).await.unwrap();
                    holds.fetch_add(1, Ordering::SeqCst);
                    tokio::time::sleep(std::time::Duration::from_millis(30)).await;
                    drop(slot);
                }
            }
        });
        while holds.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        let before = holds.load(Ordering::SeqCst);
        let slot = acquire_host_slot(&dir, 1, url, "m", None).await.unwrap();
        let holder_turns_while_waiting = holds.load(Ordering::SeqCst) - before;
        drop(slot);
        busy.await.unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        println!("GATE_FAIRNESS holder_turns_while_waiting={holder_turns_while_waiting}");
        // Fair: the holder finishes the hold it has, takes at most one more
        // that began before our ticket, and then we are in.
        assert!(
            holder_turns_while_waiting <= 1,
            "waiting turn starved for {holder_turns_while_waiting} holder turns"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_dead_waiters_ticket_does_not_hold_up_the_line() {
        let dir = std::env::temp_dir().join(format!("ocean-gate-dead-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let url = "http://127.0.0.1:9/v1";
        let key = gate_key(url, "m");
        // An older, unlocked ticket: its waiter exited without cleaning up.
        let stale = dir.join(format!("{key:016x}-t-{:024}-1-0", 1));
        std::fs::write(&stale, b"").unwrap();
        let admitted = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            acquire_host_slot(&dir, 1, url, "m", None),
        )
        .await;
        assert!(matches!(admitted, Ok(Ok(Some(_)))));
        assert!(!stale.exists(), "the dead ticket is removed");
        // The admitted waiter's own ticket is gone too.
        let left: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok()?.file_name().into_string().ok())
            .filter(|name| name.contains("-t-") || name.contains("-p-"))
            .collect();
        assert!(left.is_empty(), "{left:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_gate_wait_limit_reports_a_busy_model_instead_of_waiting() {
        let limit = Some(std::time::Duration::from_millis(30));
        let started = std::time::Instant::now();
        let err = within_gate_wait(limit, "busy-model", std::future::pending::<Result<()>>())
            .await
            .unwrap_err();
        match &err {
            Error::ProviderError { status: 503, body } => {
                assert!(body.starts_with(crate::error::LOCAL_UNAVAILABLE), "{body}");
                assert!(body.contains("busy-model"), "{body}");
            }
            other => panic!("{other:?}"),
        }
        assert!(err.is_local_unavailable());
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
        // A wait that ends inside the limit, or has no limit, is unchanged.
        assert_eq!(
            within_gate_wait(limit, "m", async { Ok(7) }).await.unwrap(),
            7
        );
        assert_eq!(
            within_gate_wait(None, "m", async { Ok(8) }).await.unwrap(),
            8
        );
    }

    #[tokio::test]
    async fn a_busy_model_can_fail_over_and_a_cancelled_wait_cannot() {
        let limit = Some(std::time::Duration::from_secs(5));
        let cancelled = within_gate_wait(limit, "m", async { Err::<(), _>(Error::Cancelled) })
            .await
            .unwrap_err();
        assert!(matches!(cancelled, Error::Cancelled), "{cancelled:?}");
        assert!(!cancelled.is_local_unavailable());
        let busy = within_gate_wait(
            Some(std::time::Duration::from_millis(10)),
            "m",
            std::future::pending::<Result<()>>(),
        )
        .await
        .unwrap_err();
        assert!(busy.is_local_unavailable());
    }

    #[test]
    fn the_gate_wait_limit_is_parsed_from_seconds() {
        assert_eq!(gate_wait_limit_from(None), None);
        for (raw, want) in [("30", Some(30)), (" 5 ", Some(5)), ("0", None), ("x", None)] {
            assert_eq!(
                gate_wait_limit_from(Some(raw)).map(|d| d.as_secs()),
                want,
                "{raw}"
            );
        }
    }

    /// Hosts that spell loopback unusually are still this machine; hosts that
    /// merely look like it are not.
    #[test]
    fn loopback_check_handles_normalised_spellings() {
        for (url, local) in [
            ("http://127.1/v1", true),
            ("http://2130706433/v1", true),
            ("http://0x7f.0.0.1:11434/v1", true),
            ("http://[::ffff:127.0.0.1]/v1", false),
            ("http://[0:0:0:0:0:0:0:1]:8080/v1", true),
            ("http://LocalHost/v1", true),
            ("http://localhost./v1", false),
            ("http://127.0.0.1.nip.io/v1", false),
        ] {
            assert_eq!(loopback_url(url), local, "{url}");
        }
    }

    /// Line order is arrival order; ties at the same instant break by
    /// process id and counter as numbers, not as text ("9" before "10").
    #[cfg(unix)]
    #[test]
    fn ticket_names_sort_in_arrival_order() {
        assert!(ticket_unique(5, 9, 0) < ticket_unique(5, 10, 0));
        assert!(ticket_unique(5, 7, 9) < ticket_unique(5, 7, 10));
        assert!(ticket_unique(5, u32::MAX, u64::MAX) < ticket_unique(6, 0, 0));
    }

    /// A process that died between creating its private ticket and moving it
    /// into line leaves a `-p-` file nobody owns; it is swept once it is old,
    /// while a fresh one (its owner may be about to lock it) is left alone.
    #[cfg(unix)]
    #[test]
    fn an_orphaned_pending_ticket_is_swept_once_old() {
        let dir = std::env::temp_dir().join(format!("ocean-gate-orphan-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let key = gate_key("http://127.0.0.1:9/v1", "m");
        let stale = dir.join(format!("{key:016x}-p-{}", ticket_unique(1, 1, 0)));
        let fresh = dir.join(format!("{key:016x}-p-{}", ticket_unique(2, 1, 1)));
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(120);
        std::fs::File::create(&stale)
            .unwrap()
            .set_modified(old)
            .unwrap();
        std::fs::File::create(&fresh).unwrap();
        let mine = dir.join(format!("{key:016x}-t-{}", ticket_unique(3, 1, 2)));
        assert_eq!(tickets_ahead(&dir, key, &mine).unwrap(), 0);
        assert!(!stale.exists(), "an old orphan is swept");
        assert!(fresh.exists(), "a fresh pending ticket is left alone");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A waiting turn logs its line when the wait starts and once a minute
    /// after, and the line it logs is the one for its own queue.
    #[cfg(unix)]
    #[test]
    fn a_wait_logs_the_gate_status_at_the_start_and_each_minute() {
        let start = std::time::Instant::now();
        let mut log = GateStatusLog { last: None };
        assert!(log.due(start), "the wait starts with a line");
        assert!(!log.due(start + std::time::Duration::from_secs(59)));
        assert!(log.due(start + GATE_STATUS_LOG_EVERY));
        assert!(!log.due(start + GATE_STATUS_LOG_EVERY + std::time::Duration::from_secs(1)));
        assert!(log.due(start + GATE_STATUS_LOG_EVERY * 2));

        let dir = std::env::temp_dir().join(format!("ocean-gate-line-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let key = gate_key("http://127.0.0.1:9/v1", "m");
        assert_eq!(gate_status_line(&dir, key), None);
        std::fs::create_dir_all(&dir).unwrap();
        let waiting = take_ticket(&dir, key).unwrap();
        let line = gate_status_line(&dir, key).unwrap();
        assert!(line.starts_with(&format!("model-gate {key:016x} live 0/0, queued 1")));
        assert_eq!(gate_status_line(&dir, key ^ 1), None);
        drop(waiting);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The status line counts a held slot and a waiting turn, removes a dead
    /// ticket on the way, and calls a line with a free slot and an old waiter
    /// STUCK.
    #[cfg(unix)]
    #[tokio::test]
    async fn gate_status_reports_live_queued_and_heals_dead_tickets() {
        let dir = std::env::temp_dir().join(format!("ocean-gate-status-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert!(
            gate_status(&dir).unwrap().is_empty(),
            "no directory is no queues"
        );
        let key = gate_key("http://127.0.0.1:9/v1", "m");
        let held = acquire_host_slot(&dir, 1, "http://127.0.0.1:9/v1", "m", None)
            .await
            .unwrap();
        let waiting = take_ticket(&dir, key).unwrap();
        // A dead ticket: on disk, nobody holds its lock.
        std::fs::write(
            dir.join(format!("{key:016x}-t-{:024}-{:010}-{:020}", 1, 1, 1)),
            b"",
        )
        .unwrap();
        let status = gate_status(&dir).unwrap();
        assert_eq!(status.len(), 1);
        let line = &status[0];
        assert_eq!(
            (line.live, line.slots, line.queued, line.healed),
            (1, 1, 1, 1)
        );
        assert!(!line.stuck());
        assert!(line.to_string().starts_with(&format!(
            "model-gate {key:016x} live 1/1, queued 1, oldest pending "
        )));
        let stuck = GateStatus {
            live: 0,
            oldest: Some(GATE_STUCK_AFTER),
            ..line.clone()
        };
        assert!(stuck.stuck() && stuck.to_string().ends_with(", STUCK"));
        drop((held, waiting));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A temp cleaner removes slot files by age. Taking a slot marks the file
    /// as just used, so an idle-for-days file taken for a turn is not removed
    /// under its holder (which would let the next waiter in beside it).
    #[cfg(unix)]
    #[tokio::test]
    async fn taking_a_slot_marks_its_lock_file_as_just_used() {
        let dir = std::env::temp_dir().join(format!("ocean-gate-touch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let url = "http://127.0.0.1:9/v1";
        drop(acquire_host_slot(&dir, 1, url, "m", None).await.unwrap());
        let slot = dir.join(format!("{:016x}-0.lock", gate_key(url, "m")));
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(10 * 24 * 3600);
        std::fs::File::options()
            .write(true)
            .open(&slot)
            .unwrap()
            .set_modified(old)
            .unwrap();
        let held = acquire_host_slot(&dir, 1, url, "m", None).await.unwrap();
        assert!(held.is_some());
        let age = std::fs::metadata(&slot)
            .unwrap()
            .modified()
            .unwrap()
            .elapsed()
            .unwrap();
        assert!(
            age < std::time::Duration::from_secs(60),
            "slot file still looks {age:?} old"
        );
        drop(held);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A slot whose file was removed or replaced after it was opened is not a
    /// slot: its lock no longer excludes anyone who opens the path.
    #[cfg(unix)]
    #[test]
    fn a_lock_on_a_removed_slot_file_is_not_held() {
        let dir = std::env::temp_dir().join(format!("ocean-gate-inode-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("slot.lock");
        let file = try_lock_file(&path, true).unwrap().unwrap();
        assert!(still_named(&path, &file));
        std::fs::remove_file(&path).unwrap();
        assert!(!still_named(&path, &file));
        std::fs::write(&path, b"").unwrap();
        assert!(
            !still_named(&path, &file),
            "a new file at the same path is not ours"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A brief error on the gate directory while a turn waits must not let
    /// that turn in while another holds the slot; the wait carries on once the
    /// directory is usable again.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_brief_gate_dir_error_does_not_let_a_waiter_jump_the_holder() {
        use std::os::unix::fs::PermissionsExt;
        // SAFETY: geteuid has no preconditions.
        if unsafe { libc::geteuid() } == 0 {
            eprintln!("skipped: root ignores directory permissions, so no error can be injected");
            return;
        }
        let dir = std::env::temp_dir().join(format!("ocean-gate-outage-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let url = "http://127.0.0.1:9/v1";
        let held = acquire_host_slot(&dir, 1, url, "m", None).await.unwrap();
        assert!(held.is_some());
        let waiter = tokio::spawn({
            let dir = dir.clone();
            async move { acquire_host_slot(&dir, 1, url, "m", None).await }
        });
        tokio::time::sleep(std::time::Duration::from_millis(60)).await;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o000)).unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        let jumped = waiter.is_finished();
        drop(held);
        let admitted = tokio::time::timeout(std::time::Duration::from_secs(2), waiter).await;
        let _ = std::fs::remove_dir_all(&dir);
        assert!(!jumped, "the waiter was let in while the slot was held");
        assert!(
            matches!(admitted, Ok(Ok(Ok(Some(_))))),
            "the waiter gets the host slot once it is free"
        );
    }

    #[test]
    fn only_local_providers_are_gated() {
        let remote = "https://api.example.com/v1";
        for provider in ["ollama", "llama-cpp"] {
            assert!(gated_provider(provider, remote), "{provider}");
        }
        // An openai-compatible route is local when its URL is on this machine.
        for local in [
            "http://127.0.0.1:11434/v1",
            "http://localhost:8110/v1",
            "http://[::1]:8080/v1",
        ] {
            assert!(gated_provider("openai-compatible", local), "{local}");
        }
        for provider in ["openai-compatible", "openai", "anthropic"] {
            assert!(!gated_provider(provider, remote), "{provider}");
        }
        assert!(!gated_provider("openai", "http://127.0.0.1:11434/v1"));
    }

    #[test]
    fn a_batching_local_server_can_take_several_requests_per_model() {
        // `OCEAN_LOCAL_PARALLEL` uses the same `key=n` form as the mesh spec.
        let url = "http://127.0.0.1:8080/v1";
        assert_eq!(mesh_parallel("", "", url), 1);
        assert_eq!(mesh_parallel("http://127.0.0.1:8080/v1/=4", "", url), 4);
        assert_eq!(mesh_parallel("*=2", "", url), 2);
        assert_eq!(mesh_parallel("http://127.0.0.1:11434/v1=4", "", url), 1);
    }

    /// A server cap names a server and a count; anything else is no cap.
    #[test]
    fn a_server_cap_needs_a_named_server_and_a_count() {
        let names =
            "http://127.0.0.1:11434/v1=studio-ollama,http://127.0.0.1:11440/v1=studio-ollama";
        let caps = "studio-ollama=2, other=9";
        let direct = server_cap(names, caps, "http://127.0.0.1:11434/v1");
        assert_eq!(direct.map(|(_, n)| n), Some(2));
        assert_eq!(
            direct,
            server_cap(names, caps, "http://127.0.0.1:11440/v1/"),
            "aliases share it"
        );
        assert_eq!(
            server_cap(names, caps, "http://127.0.0.1:8110/v1"),
            None,
            "unnamed"
        );
        assert_eq!(
            server_cap(names, "", "http://127.0.0.1:11434/v1"),
            None,
            "no cap set"
        );
        assert_eq!(
            server_cap(names, "studio-ollama=0", "http://127.0.0.1:11434/v1"),
            None
        );
        assert_eq!(
            server_cap(names, "studio-ollama=x", "http://127.0.0.1:11434/v1"),
            None
        );
        assert_ne!(
            direct.unwrap().0,
            host_gate_key(names, "http://127.0.0.1:11434/v1", ""),
            "own key"
        );
    }

    /// Two models on one server with a cap of 1: the second model waits for
    /// the server slot though its own model slot is free; the cap's release
    /// lets it in.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_server_cap_holds_back_a_second_model() {
        let dir = std::env::temp_dir().join(format!("ocean-gate-cap-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let names = "http://127.0.0.1:11434/v1=s";
        let url = "http://127.0.0.1:11434/v1";
        let (cap_key, cap) = server_cap(names, "s=1", url).unwrap();
        let model_a = acquire_host_key(&dir, 1, host_gate_key(names, url, "a"), None)
            .await
            .unwrap();
        let server_a = acquire_host_key(&dir, cap, cap_key, None).await.unwrap();
        let model_b = acquire_host_key(&dir, 1, host_gate_key(names, url, "b"), None)
            .await
            .unwrap();
        assert!(model_b.is_some(), "model b's own slot is free");
        let blocked = tokio::time::timeout(
            std::time::Duration::from_millis(200),
            acquire_host_key(&dir, cap, cap_key, None),
        )
        .await;
        assert!(blocked.is_err(), "server cap holds model b back");
        drop((server_a, model_a));
        let admitted = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            acquire_host_key(&dir, cap, cap_key, None),
        )
        .await;
        assert!(matches!(admitted, Ok(Ok(Some(_)))));
        drop(model_b);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A turn on a server's relay URL waits while its direct URL holds the
    /// slot, once both are named as one server; unnamed, they don't.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_named_alias_waits_for_the_holder_on_the_other_url() {
        let dir = std::env::temp_dir().join(format!("ocean-gate-alias-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (direct, relay) = ("http://127.0.0.1:8110/v1", "http://100.64.0.10:8001/v1");
        for (spec, shared) in [
            (format!("{direct}=ds41u,{relay}=ds41u"), true),
            (String::new(), false),
        ] {
            let held = acquire_host_key(&dir, 1, host_gate_key(&spec, direct, "m"), None)
                .await
                .unwrap();
            assert!(held.is_some());
            let other = tokio::time::timeout(
                std::time::Duration::from_millis(200),
                acquire_host_key(&dir, 1, host_gate_key(&spec, relay, "m"), None),
            )
            .await;
            assert_eq!(other.is_err(), shared, "spec {spec:?}: waited = shared");
            drop(held);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Two URLs named as one server share a queue per model; anything not
    /// named keeps its own queue, as before.
    #[test]
    fn urls_named_as_one_server_share_a_gate() {
        let spec = "http://127.0.0.1:8110/v1=ds41u, http://100.64.0.10:8001/v1/=ds41u";
        let direct = host_gate_key(spec, "http://127.0.0.1:8110/v1", "m");
        let relay = host_gate_key(spec, "http://100.64.0.10:8001/v1", "m");
        assert_eq!(direct, relay);
        assert_ne!(
            direct,
            host_gate_key(spec, "http://127.0.0.1:8110/v1", "n"),
            "per model"
        );
        assert_eq!(
            host_gate_key(spec, "http://127.0.0.1:11434/v1", "m"),
            gate_key("http://127.0.0.1:11434/v1", "m"),
            "an unnamed URL is unchanged"
        );
        assert_eq!(
            host_gate_key("", "http://a/v1", "m"),
            gate_key("http://a/v1", "m"),
            "unset is unchanged"
        );
        assert_eq!(
            host_gate_key("http://a/v1=", "http://a/v1", "m"),
            gate_key("http://a/v1", "m"),
            "an empty name is ignored"
        );
    }

    #[test]
    fn the_gate_key_is_stable_and_ignores_a_trailing_slash() {
        assert_eq!(gate_key("http://a/v1/", "m"), gate_key("http://a/v1", "m"));
        assert_ne!(gate_key("http://a/v1", "m"), gate_key("http://a/v1", "n"));
        // Fixed value: every Ocean build on a host must name the same file.
        assert_eq!(gate_key("", ""), 0xaf63_c74c_8601_c8dd);
    }

    #[test]
    fn first_token_window_defaults_overrides_and_never_undercuts_the_stall() {
        use std::time::Duration;
        let stall = Duration::from_secs(120);
        let default = Duration::from_secs(DEFAULT_LOCAL_FIRST_TOKEN_SECS);
        for raw in [None, Some(""), Some("0"), Some("-3"), Some("soon")] {
            assert_eq!(first_token_window_from(raw, stall), default, "{raw:?}");
        }
        assert_eq!(
            first_token_window_from(Some(" 900 "), stall),
            Duration::from_secs(900)
        );
        assert_eq!(first_token_window_from(Some("30"), stall), stall);
    }

    #[test]
    fn only_local_routes_get_the_first_token_window() {
        for provider in ["mesh", "ollama", "llama-cpp"] {
            assert!(local_provider(provider, "http://10.0.0.5:11434/v1"));
        }
        for url in [
            "http://127.0.0.1:8080/v1",
            "http://localhost:8080/v1",
            "http://[::1]:8080/v1",
        ] {
            assert!(local_provider("openai-compatible", url), "{url}");
        }
        assert!(!local_provider(
            "openai-compatible",
            "https://api.example.com/v1"
        ));
        assert!(!local_provider(
            "openai-compatible",
            "http://10.0.0.5:8080/v1"
        ));
        assert!(!local_provider("openai", "http://127.0.0.1:8080/v1"));
    }

    #[test]
    fn keyless_local_routes_do_not_inherit_openai_auth() {
        for provider in ["ollama", "llama-cpp", "mesh"] {
            assert_eq!(
                resolve_api_key(provider, None, Some("synthetic-key".into())).unwrap(),
                None
            );
        }
    }

    #[test]
    fn openai_env_key_still_serves_a_real_openai_turn() {
        let key = resolve_api_key("openai", None, Some("sk-openai-secret".into()))
            .expect("openai must still accept the env fallback");
        assert_eq!(key.as_deref(), Some("sk-openai-secret"));
        // An explicitly resolved key always wins, whatever the backend.
        let key = resolve_api_key("deepseek", Some("sk-deepseek"), Some("sk-openai".into()))
            .expect("explicit key must be used");
        assert_eq!(key.as_deref(), Some("sk-deepseek"));
    }

    // OpenAI has no thinking toggle — Off there stays an omission.
    #[test]
    fn build_body_omits_reasoning_for_openai_when_off() {
        let opts = StreamOptions {
            reasoning: Some(ThinkingLevel::Off),
            ..Default::default()
        };
        let body = test_body(&openai_reasoning_model(), &Context::default(), &opts);
        assert!(
            body.get("reasoning_effort").is_none() && body.get("thinking").is_none(),
            "OpenAI must receive no reasoning params when off: {body}"
        );
    }

    #[test]
    fn build_body_omits_reasoning_for_unknown_backend() {
        // MiniMax / Kimi / arbitrary openai-compat backends have no agreed param;
        // sending one risks a 400, so build_body must leave the body untouched.
        let model = Model::openai_compat(
            "minimax",
            "MiniMax-M2",
            "https://api.minimaxi.com/v1",
            128_000,
            8_192,
        );
        let opts = StreamOptions {
            reasoning: Some(ThinkingLevel::High),
            ..Default::default()
        };
        let body = test_body(&model, &Context::default(), &opts);
        assert!(
            body.get("reasoning_effort").is_none(),
            "unknown backend must not receive reasoning_effort: {body}"
        );
        assert!(
            body.get("thinking").is_none(),
            "unknown backend must not receive thinking: {body}"
        );
    }

    // OCEAN-141: token-cap param parity. Real api.openai.com models (o-series,
    // gpt-5-class) on the Chat Completions path reject the deprecated `max_tokens`
    // with HTTP 400 and require `max_completion_tokens`. `build_body` must emit
    // `max_completion_tokens` (NOT `max_tokens`) for the OpenAI-family provider,
    // gating on `model.provider` the same way `apply_reasoning` does.
    #[test]
    fn build_body_emits_max_completion_tokens_for_openai() {
        let opts = StreamOptions {
            max_tokens: Some(1024),
            ..Default::default()
        };
        let body = test_body(&openai_model(), &Context::default(), &opts);
        assert_eq!(
            body["max_completion_tokens"], 1024,
            "OpenAI must receive max_completion_tokens: {body}"
        );
        // The legacy param must NOT be present — o-series 400s on it.
        assert!(
            body.get("max_tokens").is_none(),
            "OpenAI must not receive the deprecated max_tokens: {body}"
        );
    }

    // Other openai-compatible backends (DeepSeek/Kimi/MiniMax) still accept the
    // legacy `max_tokens`, so build_body must keep emitting it for them — flipping
    // them to max_completion_tokens would risk breaking those gateways.
    #[test]
    fn build_body_keeps_max_tokens_for_openai_compat_backend() {
        let opts = StreamOptions {
            max_tokens: Some(2048),
            ..Default::default()
        };
        let body = test_body(&deepseek_model(), &Context::default(), &opts);
        assert_eq!(
            body["max_tokens"], 2048,
            "openai-compatible backends must keep the legacy max_tokens: {body}"
        );
        assert!(
            body.get("max_completion_tokens").is_none(),
            "openai-compatible backends must not receive max_completion_tokens: {body}"
        );
    }

    // No token cap set → neither param is emitted.
    #[test]
    fn build_body_omits_token_cap_when_unset() {
        let body = test_body(
            &openai_model(),
            &Context::default(),
            &StreamOptions::default(),
        );
        assert!(
            body.get("max_tokens").is_none(),
            "max_tokens must be absent when unset: {body}"
        );
        assert!(
            body.get("max_completion_tokens").is_none(),
            "max_completion_tokens must be absent when unset: {body}"
        );
    }

    // OCEAN-101: a structured refusal must decode into `ChunkDelta.refusal` so it
    // can be surfaced as visible text. Previously `refusal` was ignored and the
    // refused turn produced an empty message.
    #[test]
    fn refusal_delta_is_captured() {
        let raw = r#"{"choices":[{"delta":{"refusal":"I can't help with that.","content":null}}]}"#;
        let chunk: Chunk = serde_json::from_str(raw).expect("chunk parses");
        let delta = chunk.choices[0].delta.as_ref().expect("delta present");
        assert_eq!(
            delta.refusal.as_deref(),
            Some("I can't help with that."),
            "refusal text was dropped"
        );
    }

    // OCEAN-158: a usage payload carrying `prompt_tokens_details.cached_tokens`
    // must decode that count so it can populate usage.cache_read. Without the
    // detail field the cache-read HUD shows a structural 0 for OpenAI users even
    // when the prompt was cached.
    #[test]
    fn usage_decodes_cached_tokens_into_cache_read() {
        let raw = r#"{
            "usage": {
                "prompt_tokens": 1200,
                "completion_tokens": 40,
                "total_tokens": 1240,
                "prompt_tokens_details": {"cached_tokens": 1024}
            }
        }"#;
        let chunk: Chunk = serde_json::from_str(raw).expect("usage chunk parses");
        let u = chunk.usage.expect("usage present");
        assert_eq!(
            u.prompt_tokens_details
                .expect("details present")
                .cached_tokens,
            1024,
            "cached_tokens must decode from prompt_tokens_details"
        );
    }

    // OCEAN-164: a usage payload carrying
    // `completion_tokens_details.reasoning_tokens` must decode that count so it
    // can populate usage.reasoning. Reasoning is already inside completion_tokens,
    // so this is surfaced only to show the reasoning subset of output.
    #[test]
    fn usage_decodes_reasoning_tokens() {
        let raw = r#"{
            "usage": {
                "prompt_tokens": 1200,
                "completion_tokens": 240,
                "total_tokens": 1440,
                "completion_tokens_details": {"reasoning_tokens": 200}
            }
        }"#;
        let chunk: Chunk = serde_json::from_str(raw).expect("usage chunk parses");
        let u = chunk.usage.expect("usage present");
        assert_eq!(
            u.completion_tokens_details
                .expect("details present")
                .reasoning_tokens,
            200,
            "reasoning_tokens must decode from completion_tokens_details"
        );
    }

    // OCEAN-198: the finish_reason mapper must be exhaustive over OpenAI's wire
    // values AND fall back to a clean Stop for unknown/empty values, never
    // panicking. An unexpected string the API might add later must default to Stop.
    #[test]
    fn map_finish_reason_handles_unknown_and_empty() {
        // Every documented value.
        assert_eq!(map_finish_reason("stop"), StopReason::Stop);
        assert_eq!(map_finish_reason("tool_calls"), StopReason::ToolUse);
        assert_eq!(map_finish_reason("length"), StopReason::Length);
        assert_eq!(map_finish_reason("content_filter"), StopReason::Error);
        // Unknown / future / empty values must NOT panic — default to Stop.
        assert_eq!(map_finish_reason("function_call"), StopReason::Stop);
        assert_eq!(map_finish_reason(""), StopReason::Stop);
        assert_eq!(map_finish_reason("🤖"), StopReason::Stop);
    }

    // OCEAN-198: a single tool call delivered across several `delta.tool_calls`
    // fragments (id+name on the first, argument JSON split across the rest) must
    // assemble — by upstream `index` — into one complete call. This is the exact
    // accumulation the stream loop does into `PartialToolCall`, exercised through
    // the real wire decode of each chunk.
    #[test]
    fn tool_call_assembles_across_multiple_deltas() {
        // Frame 1: id + name, empty args. Frames 2-4: argument fragments.
        let frames = [
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_1","function":{"name":"search","arguments":""}}]}}]}"#,
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"{\"q\":"}}]}}]}"#,
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"\"rust"}}]}}]}"#,
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"\"}"}}]}}]}"#,
        ];

        let mut acc: std::collections::BTreeMap<usize, PartialToolCall> = Default::default();
        for raw in frames {
            let chunk: Chunk = serde_json::from_str(raw).expect("tool-call chunk parses");
            let delta = chunk.choices[0].delta.as_ref().expect("delta present");
            for tc in &delta.tool_calls {
                let entry = acc.entry(tc.index).or_default();
                if let Some(id) = &tc.id {
                    entry.id = id.clone();
                }
                if let Some(f) = &tc.function {
                    if let Some(n) = &f.name {
                        entry.name = n.clone();
                    }
                    if let Some(a) = &f.arguments {
                        entry.args.push_str(a);
                    }
                }
            }
        }

        assert_eq!(acc.len(), 1, "all fragments belong to one call");
        let call = &acc[&0];
        assert_eq!(call.id, "call_1");
        assert_eq!(call.name, "search");
        let parsed: Value = serde_json::from_str(&call.args).expect("assembled args must parse");
        assert_eq!(parsed["q"], "rust");
    }

    // OCEAN-198: parallel tool calls arrive INTERLEAVED across frames and must
    // stay separated by their upstream `index` — call 0's args never leak into
    // call 1. This guards the BTreeMap keying that makes OpenAI parallel tool
    // calls correct.
    #[test]
    fn parallel_tool_calls_keyed_by_index_do_not_collide() {
        let frames = [
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_A","function":{"name":"get_weather","arguments":""}}]}}]}"#,
            r#"{"choices":[{"delta":{"tool_calls":[{"index":1,"id":"call_B","function":{"name":"get_time","arguments":""}}]}}]}"#,
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"{\"city\":\"SF\"}"}}]}}]}"#,
            r#"{"choices":[{"delta":{"tool_calls":[{"index":1,"function":{"arguments":"{\"tz\":\"UTC\"}"}}]}}]}"#,
        ];
        let mut acc: std::collections::BTreeMap<usize, PartialToolCall> = Default::default();
        for raw in frames {
            let chunk: Chunk = serde_json::from_str(raw).expect("chunk parses");
            let delta = chunk.choices[0].delta.as_ref().expect("delta present");
            for tc in &delta.tool_calls {
                let entry = acc.entry(tc.index).or_default();
                if let Some(id) = &tc.id {
                    entry.id = id.clone();
                }
                if let Some(f) = &tc.function {
                    if let Some(n) = &f.name {
                        entry.name = n.clone();
                    }
                    if let Some(a) = &f.arguments {
                        entry.args.push_str(a);
                    }
                }
            }
        }
        assert_eq!(acc.len(), 2, "two distinct parallel calls");
        assert_eq!(acc[&0].id, "call_A");
        assert_eq!(acc[&0].name, "get_weather");
        assert_eq!(acc[&0].args, "{\"city\":\"SF\"}");
        assert_eq!(acc[&1].id, "call_B");
        assert_eq!(acc[&1].name, "get_time");
        assert_eq!(acc[&1].args, "{\"tz\":\"UTC\"}");
    }

    // OCEAN-198: a tool call whose args never streamed finalizes to `{}`, and a
    // malformed/truncated arg buffer never panics the turn. It now fails closed:
    // it becomes the invalid-arguments marker the runtime refuses, never `{}`.
    #[test]
    fn tool_call_empty_args_default_to_empty_object_and_malformed_args_fail_closed() {
        use crate::tool_args::{finalize_tool_arguments, invalid_tool_arguments_message};
        assert_eq!(
            finalize_tool_arguments(""),
            json!({}),
            "empty args finalize to an empty object"
        );

        let args2 = finalize_tool_arguments("{\"q\": \"ru");
        assert_ne!(
            args2,
            json!({}),
            "malformed args are not coerced to an empty object"
        );
        assert!(
            invalid_tool_arguments_message(&args2).is_some(),
            "malformed args are marked"
        );
    }

    // OCEAN-198: a chunk with NO usage field decodes cleanly to `None` (not an
    // error), so the loop leaves usage at its zero default instead of panicking.
    // A frame carrying only choices is the common case and must not require usage.
    #[test]
    fn chunk_without_usage_decodes_to_none() {
        let raw = r#"{"choices":[{"delta":{"content":"hi"}}]}"#;
        let chunk: Chunk = serde_json::from_str(raw).expect("usage-less chunk parses");
        assert!(
            chunk.usage.is_none(),
            "absent usage must decode to None, not error"
        );
    }

    // OCEAN-198: a usage object with no detail sub-objects decodes with both
    // details None — cache_read / reasoning then stay at the zero default instead
    // of the loop unwrapping a missing field.
    #[test]
    fn usage_without_details_leaves_cache_and_reasoning_zero() {
        let raw = r#"{"usage":{"prompt_tokens":10,"completion_tokens":5,"total_tokens":15}}"#;
        let chunk: Chunk = serde_json::from_str(raw).expect("usage chunk parses");
        let u = chunk.usage.expect("usage present");
        assert_eq!(u.prompt_tokens, 10);
        assert!(
            u.prompt_tokens_details.is_none(),
            "no cached-token detail → None"
        );
        assert!(
            u.completion_tokens_details.is_none(),
            "no reasoning detail → None"
        );
    }

    // OCEAN-101 / OCEAN-198: StreamError.describe must produce a useful string
    // across the field-presence matrix — full (type+message+code), message-only,
    // and the fully-empty frame (must still say *something*, never an empty
    // string or a panic).
    #[test]
    fn stream_error_describe_handles_partial_and_empty() {
        // Fully populated.
        let raw = r#"{"error":{"message":"boom","type":"server_error","code":"e_500"}}"#;
        let chunk: Chunk = serde_json::from_str(raw).expect("parses");
        let d = describe_stream_error(&chunk.error.unwrap());
        assert!(
            d.contains("server_error") && d.contains("boom") && d.contains("e_500"),
            "full: {d}"
        );

        // Message only — no type, no code.
        let raw = r#"{"error":{"message":"just a message"}}"#;
        let chunk: Chunk = serde_json::from_str(raw).expect("parses");
        let d = describe_stream_error(&chunk.error.unwrap());
        assert_eq!(
            d, "just a message",
            "message-only must be exactly the message: {d}"
        );

        // No message, type or code — must still produce a non-empty,
        // human-readable fallback, not "".
        let raw = r#"{"error":{"param":"model"}}"#;
        let chunk: Chunk = serde_json::from_str(raw).expect("parses");
        let d = describe_stream_error(&chunk.error.unwrap());
        assert!(!d.is_empty(), "empty error must still describe itself");
        assert!(
            d.contains("in-stream error"),
            "empty error falls back to a generic message: {d}"
        );
    }

    // OCEAN-198: a structurally unexpected/garbage frame is NOT a hard failure —
    // the loop's `serde_json::from_str(...)` skip path relies on a malformed frame
    // returning Err so it can be logged-and-skipped rather than aborting the
    // stream. Assert both: a junk frame errors (→ skipped), and an empty `{}`
    // chunk decodes to an all-empty Chunk (→ harmless no-op), neither panics.
    #[test]
    fn malformed_frame_errors_and_empty_object_is_harmless() {
        // Not even JSON → Err, which the loop turns into a debug-log + skip.
        assert!(
            serde_json::from_str::<Chunk>("this is not json").is_err(),
            "a non-JSON frame must surface as a decode error so the loop skips it"
        );
        // A valid-but-empty object decodes to a Chunk with no choices/usage/error.
        let chunk: Chunk = serde_json::from_str("{}").expect("empty object decodes");
        assert!(chunk.choices.is_empty());
        assert!(chunk.usage.is_none());
        assert!(chunk.error.is_none());
    }

    // Issue #1421: pin the ThinkingLevel -> reasoning_effort ladders and the
    // reasoning-family detector, so a silent edit cannot send a provider the
    // wrong effort or route reasoning parameters to a non-reasoning model.
    #[test]
    fn openai_reasoning_effort_maps_every_thinking_level() {
        // OpenAI only understands minimal|low|medium|high; Xhigh and Max fold
        // into "high", and Off sends no effort at all.
        for (level, effort) in [
            (ThinkingLevel::Off, None),
            (ThinkingLevel::Minimal, Some("minimal")),
            (ThinkingLevel::Low, Some("low")),
            (ThinkingLevel::Medium, Some("medium")),
            (ThinkingLevel::High, Some("high")),
            (ThinkingLevel::Xhigh, Some("high")),
            (ThinkingLevel::Max, Some("high")),
        ] {
            assert_eq!(
                openai_reasoning_effort(level),
                effort,
                "{level:?} must map to {effort:?}"
            );
        }
    }

    #[test]
    fn deepseek_reasoning_effort_maps_every_thinking_level() {
        // DeepSeek accepts only high|max: Minimal..High map up to "high" and
        // Xhigh/Max map to "max"; Off sends no effort.
        for (level, effort) in [
            (ThinkingLevel::Off, None),
            (ThinkingLevel::Minimal, Some("high")),
            (ThinkingLevel::Low, Some("high")),
            (ThinkingLevel::Medium, Some("high")),
            (ThinkingLevel::High, Some("high")),
            (ThinkingLevel::Xhigh, Some("max")),
            (ThinkingLevel::Max, Some("max")),
        ] {
            assert_eq!(
                deepseek_reasoning_effort(level),
                effort,
                "{level:?} must map to {effort:?}"
            );
        }
    }

    #[test]
    fn openai_chat_model_reasons_detects_reasoning_families() {
        // o-series (o followed by a digit) and gpt-5/gpt-6 and later.
        for id in ["o1", "o3", "o4-mini", "gpt-5", "gpt-5.1", "gpt-6"] {
            assert!(
                openai_chat_model_reasons(id),
                "{id} is a reasoning model and must be detected"
            );
        }
        // "omni" and bare "o" are not o-series; gpt-4* predates reasoning.
        for id in ["omni", "o", "gpt-4o", "gpt-4.1", ""] {
            assert!(
                !openai_chat_model_reasons(id),
                "{id:?} is not a reasoning model and must not be detected"
            );
        }
    }

    #[test]
    fn glm_reasoning_effort_maps_every_thinking_level() {
        for (level, expected) in [
            (ThinkingLevel::Off, None),
            (ThinkingLevel::Minimal, Some("low")),
            (ThinkingLevel::Low, Some("low")),
            (ThinkingLevel::Medium, Some("medium")),
            (ThinkingLevel::High, Some("high")),
            (ThinkingLevel::Xhigh, Some("high")),
            (ThinkingLevel::Max, Some("high")),
        ] {
            assert_eq!(glm_reasoning_effort(level), expected, "{level:?}");
        }
    }

    #[test]
    fn normalize_glm_messages_blanks_assistant_tool_call_text() {
        let calls = json!([{"id": "c1", "type": "function",
            "function": {"name": "t", "arguments": "{}"}}]);
        let mut messages = vec![
            json!({"role": "user", "content": "hi"}),
            json!({"role": "assistant", "content": "visible text", "tool_calls": calls}),
        ];
        normalize_glm_messages(&mut messages);
        assert_eq!(
            messages,
            vec![
                json!({"role": "user", "content": "hi"}),
                json!({"role": "assistant", "content": " ", "tool_calls": calls}),
            ]
        );
    }

    #[test]
    fn normalize_glm_messages_fills_empty_content_and_keeps_text() {
        let mut messages = vec![
            json!({"role": "user", "content": ""}),
            json!({"role": "assistant", "content": "answer"}),
            json!({"role": "assistant"}),
        ];
        normalize_glm_messages(&mut messages);
        assert_eq!(
            messages,
            vec![
                json!({"role": "user", "content": " "}),
                json!({"role": "assistant", "content": "answer"}),
                json!({"role": "assistant", "content": " "}),
            ]
        );
    }

    #[test]
    fn normalize_glm_messages_keeps_image_part_arrays() {
        let parts = json!([
            {"type": "text", "text": "look"},
            {"type": "image_url", "image_url": {"url": "data:image/png;base64,AAAA"}}
        ]);
        let mut messages = vec![json!({"role": "user", "content": parts})];
        normalize_glm_messages(&mut messages);
        assert_eq!(messages, vec![json!({"role": "user", "content": parts})]);
    }

    #[test]
    fn normalize_glm_messages_strips_reasoning_fields() {
        let mut messages = vec![
            json!({"role": "user", "content": "hi"}),
            json!({"role": "assistant", "content": "ok",
                "reasoning": "r", "reasoning_content": "rc"}),
            json!({"role": "assistant", "reasoning_content": "only"}),
        ];
        normalize_glm_messages(&mut messages);
        assert_eq!(
            messages,
            vec![
                json!({"role": "user", "content": "hi"}),
                json!({"role": "assistant", "content": "ok"}),
                json!({"role": "assistant", "content": " "}),
            ]
        );
    }

    #[test]
    fn normalize_glm_messages_appends_user_message_when_none_remains() {
        let mut messages = vec![json!({"role": "assistant", "content": "done"})];
        normalize_glm_messages(&mut messages);
        assert_eq!(
            messages,
            vec![
                json!({"role": "assistant", "content": "done"}),
                json!({"role": "user", "content": "Continue from the preceding context."}),
            ]
        );
        // A user message already present means nothing is appended.
        let mut with_user = vec![json!({"role": "user", "content": "hi"})];
        normalize_glm_messages(&mut with_user);
        assert_eq!(with_user, vec![json!({"role": "user", "content": "hi"})]);
    }

    #[test]
    fn normalize_glm_messages_skips_non_object_entries() {
        let mut messages = vec![
            json!("stray"),
            json!(7),
            json!({"role": "user", "content": "hi"}),
        ];
        normalize_glm_messages(&mut messages);
        assert_eq!(
            messages,
            vec![
                json!("stray"),
                json!(7),
                json!({"role": "user", "content": "hi"})
            ]
        );
    }
}
