//! Google Generative AI provider (`google-generative-ai`).
//!
//! Targets the v1beta `generativelanguage.googleapis.com` endpoint with the
//! `streamGenerateContent` method. Emits the unified `AssistantMessageEvent`
//! protocol like the other providers.
//!
//! The Google SSE format is a JSON array of "candidates" chunks rather than
//! discrete event names, but `eventsource-stream` still works because the
//! server sends `data:` framed records.

use std::collections::BTreeMap;
use std::time::Duration;

use async_stream::stream;
use async_trait::async_trait;
use eventsource_stream::{EventStreamError, Eventsource};
use futures::StreamExt;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::error::{Error, Result};
use crate::failure::{in_stream_error, stated_error};
use crate::providers::Provider;
use crate::retry::{classify_response, parse_retry_after, with_retry_observed, Attempt};
use crate::stream::AssistantMessageEventStream;
use crate::types::{
    now_ms, AssistantMessage, AssistantMessageEvent, Content, Context, Message, Model, StopReason,
    StreamOptions, ThinkingLevel, Usage,
};

// Gemini's v1beta REST / SSE wire shape is camelCase (`functionCall`,
// `finishReason`, `usageMetadata`, `modelVersion`, …). These decode structs MUST
// declare `rename_all = "camelCase"` or every field silently fails to
// deserialize and falls back to its `#[serde(default)]` — which is exactly the
// OCEAN-145 P1: `function_call` (snake) never matched the wire `functionCall`,
// so the captured `id` was always empty and parallel same-tool disambiguation
// was inert. (The same latent bug affected usage/finishReason decoding.)
#[derive(Deserialize, Debug)]
#[serde(rename_all = "camelCase")]
struct Chunk {
    #[serde(default)]
    candidates: Vec<Candidate>,
    #[serde(default)]
    usage_metadata: Option<UsageMetadata>,
    #[serde(default)]
    model_version: Option<String>,
    /// A failure sent inside the stream instead of an HTTP status.
    #[serde(default, deserialize_with = "stated_error")]
    error: Option<Value>,
    /// Says why a blocked prompt gets no candidates.
    #[serde(default)]
    prompt_feedback: Option<PromptFeedback>,
}

#[derive(Deserialize, Debug)]
#[serde(rename_all = "camelCase")]
struct PromptFeedback {
    #[serde(default)]
    block_reason: Option<String>,
}

#[derive(Deserialize, Debug)]
#[serde(rename_all = "camelCase")]
struct Candidate {
    #[serde(default)]
    content: Option<CandidateContent>,
    #[serde(default)]
    finish_reason: Option<String>,
}

#[derive(Deserialize, Debug)]
#[serde(rename_all = "camelCase")]
struct CandidateContent {
    #[serde(default)]
    parts: Vec<Part>,
}

#[derive(Deserialize, Debug)]
#[serde(rename_all = "camelCase")]
struct Part {
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    thought: Option<bool>,
    #[serde(default)]
    function_call: Option<FunctionCall>,
    #[serde(alias = "thought_signature")]
    thought_signature: Option<String>,
}

#[derive(Deserialize, Debug)]
#[serde(rename_all = "camelCase")]
struct FunctionCall {
    // OCEAN-145 (2): Gemini 3 models return a unique `id` on every functionCall;
    // older models omit it. Capture the wire id when present so it round-trips
    // into the eventual functionResponse.id (the disambiguation channel for two
    // parallel calls to the SAME tool).
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    name: String,
    #[serde(default)]
    args: Value,
}

/// Classify a Gemini `finishReason` into the unified `StopReason`, flagging the
/// abnormal/blocking reasons so they surface as an error rather than masquerading
/// as a clean stop. Gemini returns reasons like `SAFETY`, `RECITATION`,
/// `PROHIBITED_CONTENT`, `BLOCKLIST`, `SPII`, `MALFORMED_FUNCTION_CALL`,
/// `IMAGE_SAFETY` — all of which previously mapped to a normal `Stop`, so a
/// content-filtered response with empty content looked like a successful empty
/// completion (OCEAN-101 silent-drop).
///
/// Returns `(StopReason, is_blocking)`. When `is_blocking` is true the caller
/// surfaces an error so the operator/agent sees *why* the turn produced nothing
/// instead of receiving a clean-but-empty assistant message.
fn classify_finish_reason(reason: &str) -> (StopReason, bool) {
    match reason {
        // Normal completions.
        "STOP" | "FINISH_REASON_UNSPECIFIED" | "" => (StopReason::Stop, false),
        "MAX_TOKENS" => (StopReason::Length, false),
        // Abnormal / blocking terminations — the model stopped because content
        // was filtered, recited, malformed, etc. These must not look like a
        // clean stop; surface them.
        _ => (StopReason::Error, true),
    }
}

#[derive(Deserialize, Debug, Default)]
#[serde(rename_all = "camelCase")]
struct UsageMetadata {
    #[serde(default)]
    prompt_token_count: u64,
    #[serde(default)]
    candidates_token_count: u64,
    #[serde(default)]
    total_token_count: u64,
    // OCEAN-158: Gemini reports cached-prompt tokens under `cachedContentTokenCount`
    // in usageMetadata. Decode it into usage.cache_read.
    #[serde(default)]
    cached_content_token_count: u64,
    // OCEAN-164: Gemini reports reasoning ("thoughts") tokens under
    // `thoughtsTokenCount` in usageMetadata. It is already included in
    // `totalTokenCount`, so we decode it only to surface the reasoning subset.
    #[serde(default)]
    thoughts_token_count: u64,
}

fn convert_messages(messages: &[Message]) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::new();
    for m in messages {
        match m {
            Message::User { content, .. } => {
                let parts: Vec<Value> = content
                    .iter()
                    .filter_map(|c| match c {
                        Content::Text { text } => Some(json!({"text": text})),
                        Content::Image { data, mime_type } => Some(json!({
                            "inlineData": {"mimeType": mime_type, "data": data}
                        })),
                        _ => None,
                    })
                    .collect();
                out.push(json!({"role": "user", "parts": parts}));
            }
            Message::Assistant(a) => {
                let mut parts: Vec<Value> = Vec::new();
                for c in &a.content {
                    match c {
                        Content::Text { text } => parts.push(json!({"text": text})),
                        Content::ToolCall {
                            id,
                            name,
                            arguments,
                            thought_signature,
                        } => {
                            // OCEAN-145 (2): echo the call id on the replayed
                            // functionCall so it round-trips with the matching
                            // functionResponse.id below. Gemini 3 always returns a
                            // unique functionCall.id; older models match by name
                            // and ignore it. Including it lets the model pair up
                            // parallel same-tool calls with their results.
                            let mut call = json!({"name": name, "args": arguments});
                            if !id.is_empty() {
                                call["id"] = json!(id);
                            }
                            let mut part = json!({ "functionCall": call });
                            if let Some(signature) = thought_signature {
                                part["thoughtSignature"] = json!(signature);
                            }
                            parts.push(part);
                        }
                        // Standalone thinking is not a replayable Gemini part.
                        Content::Thinking { .. } => {}
                        // Images never appear in model (assistant) content.
                        Content::Image { .. } => {}
                    }
                }
                out.push(json!({"role": "model", "parts": parts}));
            }
            Message::ToolResult(tr) => {
                let text = tr
                    .content
                    .iter()
                    .filter_map(|c| c.as_text().map(|s| s.to_string()))
                    .collect::<Vec<_>>()
                    .join("");
                // OCEAN-145 (1): tool-error legibility. Anthropic surfaces a
                // failure via a first-class `is_error: true` on the tool_result
                // block, which the model is trained to read. Gemini has no such
                // structured flag — stuffing `is_error` inside
                // `functionResponse.response` is invisible to the model. So on an
                // error result, prefix the output text with a clear "ERROR: "
                // marker so the failure is legible even without a structured
                // field. We keep the structured `is_error` too (harmless, and
                // some tooling reads it), but the marker is what the model sees.
                let output = if tr.is_error {
                    format!("ERROR: {text}")
                } else {
                    text
                };
                // OCEAN-145 (2): parallel same-tool disambiguation. Gemini's REST
                // functionResponse accepts an optional `id` field that the model
                // uses to map each result back to its originating functionCall
                // (verified via Context7 / ai.google.dev: "every FunctionResponse
                // must include the id from its corresponding FunctionCall").
                // Name-only matching breaks when two parallel calls target the
                // SAME tool — the results become indistinguishable. Ocean's
                // ToolResultMessage carries `tool_call_id`, which the decoder
                // populated from Gemini's own functionCall.id (or an id it made
                // up), so echo it here to disambiguate. Older Gemini
                // models that match by name simply ignore the extra field.
                let mut fr = json!({
                    "name": tr.tool_name,
                    "response": {"output": output, "is_error": tr.is_error}
                });
                if !tr.tool_call_id.is_empty() {
                    fr["id"] = json!(tr.tool_call_id);
                }
                // The structured/textual tool output stays in the
                // functionResponse part. The Gemini functionResponse schema
                // carries the tool's text/JSON result; it has no slot for image
                // bytes.
                out.push(json!({
                    "role": "user",
                    "parts": [{ "functionResponse": fr }]
                }));
                // OCEAN-132: tool-result images (browser / computer-use
                // screenshots come back as Content::Image) were silently dropped
                // — only `.as_text()` was collected above, so the model never saw
                // the screenshot ("I can't see any screenshot"). Gemini reads
                // images from inlineData parts, so follow the functionResponse
                // with a user-role content carrying each image as an inlineData
                // part (mirroring how user-message images are encoded above).
                let image_parts: Vec<Value> = tr
                    .content
                    .iter()
                    .filter_map(|c| match c {
                        Content::Image { data, mime_type } => Some(json!({
                            "inlineData": {"mimeType": mime_type, "data": data}
                        })),
                        _ => None,
                    })
                    .collect();
                if !image_parts.is_empty() {
                    out.push(json!({"role": "user", "parts": image_parts}));
                }
            }
        }
    }
    out
}

/// Gemini's `thinkingLevel` for the chosen level. A model refuses a level that
/// Google's thinking guide does not list for it, so `minimal` and `xhigh` go only
/// to models that take them. Thinking cannot be switched off: `Off` asks for the
/// least there is.
fn thinking_level(model_id: &str, level: ThinkingLevel) -> &'static str {
    let id = model_id.rsplit('/').next().unwrap_or(model_id);
    let takes_minimal = matches!(id, "gemini-helium" | "gemini-3.6-flash");
    let takes_xhigh = matches!(id, "gemini-helium" | "gemini-4-neon" | "gemini-4-hydrogen");
    match level {
        ThinkingLevel::Off | ThinkingLevel::Minimal if takes_minimal => "minimal",
        ThinkingLevel::Off | ThinkingLevel::Minimal | ThinkingLevel::Low => "low",
        ThinkingLevel::Medium => "medium",
        ThinkingLevel::Xhigh | ThinkingLevel::Max if takes_xhigh => "xhigh",
        ThinkingLevel::High | ThinkingLevel::Xhigh | ThinkingLevel::Max => "high",
    }
}

/// Map Gemini `usageMetadata` onto the shared usage. `candidatesTokenCount`
/// leaves thinking tokens out while `totalTokenCount` includes them, so output
/// taken from candidates alone under-reports and breaks the shared rule that
/// reasoning is a subset of output. The provider's own total decides whether
/// thoughts still need adding, which stays correct if a variant ever folds
/// them into the candidates count.
fn apply_usage_metadata(usage: &mut Usage, reported: &UsageMetadata) {
    let thoughts_are_separate = reported.total_token_count
        >= reported.prompt_token_count
            + reported.candidates_token_count
            + reported.thoughts_token_count;
    usage.input = reported.prompt_token_count;
    usage.output = if thoughts_are_separate {
        reported.candidates_token_count + reported.thoughts_token_count
    } else {
        reported.candidates_token_count
    };
    usage.total_tokens = reported.total_token_count;
    usage.cache_read = reported.cached_content_token_count;
    usage.reasoning = reported.thoughts_token_count;
}

// Gemini's parameters field accepts an OpenAPI subset. Project each schema node
// onto those fields to keep the existing wire format and preserve shared schemas.
fn gemini_schema(schema: &Value) -> Value {
    let mut cleaned = serde_json::Map::new();
    if let Some(fields) = schema.as_object() {
        for (key, value) in fields {
            let value = match key.as_str() {
                "properties" => {
                    let Some(properties) = value.as_object() else {
                        continue;
                    };
                    Value::Object(
                        properties
                            .iter()
                            .map(|(name, schema)| (name.clone(), gemini_schema(schema)))
                            .collect(),
                    )
                }
                "items" if value.is_object() => gemini_schema(value),
                "anyOf" => {
                    let Some(alternatives) = value.as_array() else {
                        continue;
                    };
                    Value::Array(alternatives.iter().map(gemini_schema).collect())
                }
                "type" | "format" | "title" | "description" | "nullable" | "enum" | "required"
                | "minItems" | "maxItems" | "minProperties" | "maxProperties" | "minimum"
                | "maximum" | "minLength" | "maxLength" | "pattern" | "propertyOrdering"
                | "default" | "example" => value.clone(),
                _ => continue,
            };
            cleaned.insert(key.clone(), value);
        }
    }
    Value::Object(cleaned)
}

fn build_body(model: &Model, context: &Context, options: &StreamOptions) -> Value {
    let mut body = json!({
        "contents": convert_messages(&context.messages),
    });
    if let Some(sp) = &context.system_prompt {
        body["systemInstruction"] = json!({"role": "system", "parts": [{"text": sp}]});
    }
    let mut generation = serde_json::Map::new();
    if let Some(t) = options.temperature {
        generation.insert("temperature".into(), json!(t));
    }
    // Summaries of the thoughts (`includeThoughts`) are not asked for.
    if let Some(level) = options.reasoning {
        let level = thinking_level(&model.id, level);
        generation.insert("thinkingConfig".into(), json!({ "thinkingLevel": level }));
    }
    if let Some(m) = options.max_tokens {
        generation.insert("maxOutputTokens".into(), json!(m));
    }
    if !generation.is_empty() {
        body["generationConfig"] = Value::Object(generation);
    }
    if !context.tools.is_empty() {
        let decls: Vec<Value> = context
            .tools
            .iter()
            .map(|t| {
                let mut declaration = json!({"name": t.name, "description": t.description});
                // Gemini accepts a declaration without parameters for zero-argument tools.
                if t.parameters["properties"]
                    .as_object()
                    .is_some_and(|properties| !properties.is_empty())
                {
                    declaration["parameters"] = gemini_schema(&t.parameters);
                }
                declaration
            })
            .collect();
        body["tools"] = json!([{"functionDeclarations": decls}]);
    }
    body
}

fn failed_response<T>(status: u16, body: String, retry_after: Option<Duration>) -> Attempt<T> {
    let retryable = classify_response(status, &body).is_some();
    let error = Error::ProviderError { status, body };
    if retryable {
        Attempt::Retry { error, retry_after }
    } else {
        Attempt::Fatal(error)
    }
}

pub struct GoogleProvider {
    client: reqwest::Client,
}

impl GoogleProvider {
    pub fn new() -> Self {
        // OCEAN-221: streaming SSE client with connect + idle (read) timeouts
        // and NO total request timeout, so long completions are never cut off.
        Self {
            client: crate::http::streaming_client(),
        }
    }
}

impl Default for GoogleProvider {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl Provider for GoogleProvider {
    async fn stream(
        &self,
        model: &Model,
        context: &Context,
        options: &StreamOptions,
    ) -> Result<AssistantMessageEventStream> {
        let api_key = options
            .api_key
            .clone()
            .or_else(|| std::env::var("GOOGLE_API_KEY").ok())
            .or_else(|| std::env::var("GEMINI_API_KEY").ok())
            .ok_or_else(|| Error::MissingApiKey("google".into()))?;
        let base_url = options
            .base_url
            .clone()
            .unwrap_or_else(|| model.base_url.clone());
        let url = format!(
            "{}/v1beta/models/{}:streamGenerateContent?alt=sse&key={}",
            base_url.trim_end_matches('/'),
            model.id,
            api_key,
        );
        let body = build_body(model, context, options);
        crate::prompt_capture::capture_request_body(&model.api, &model.provider, &model.id, &body);
        let cancel = options.cancel.clone();
        let extra_headers: BTreeMap<String, String> = options.headers.clone();

        let resp = with_retry_observed(
            options.effective_retry_config(),
            cancel.as_ref(),
            options.retry_observer.as_ref(),
            |_| {
                let client = self.client.clone();
                let url = url.clone();
                let body = body.clone();
                let extra_headers = extra_headers.clone();
                async move {
                    let mut req = client
                        .post(&url)
                        .header("accept", "text/event-stream")
                        .header("content-type", "application/json");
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
                    failed_response(
                        status.as_u16(),
                        r.text().await.unwrap_or_default(),
                        retry_after,
                    )
                }
            },
        )
        .await?;

        Ok(Self::collect_stream(
            resp.bytes_stream().eventsource().boxed(),
            model,
            cancel,
        ))
    }
}

impl GoogleProvider {
    fn collect_stream(
        mut sse: futures::stream::BoxStream<
            'static,
            std::result::Result<eventsource_stream::Event, EventStreamError<reqwest::Error>>,
        >,
        model: &Model,
        cancel_for_stream: Option<tokio_util::sync::CancellationToken>,
    ) -> AssistantMessageEventStream {
        let api = model.api.clone();
        let provider = model.provider.clone();
        let model_id = model.id.clone();

        let s = stream! {
            yield Ok(AssistantMessageEvent::Start);

            let mut text_buf = String::new();
            let mut text_started = false;
            let mut text_index: usize = 0;
            let mut thinking_buf = String::new();
            let mut thinking_started = false;
            let mut tool_blocks = Vec::new();
            let mut pending_thought_signature: Option<String> = None;
            let mut stop = StopReason::Stop;
            let mut usage = Usage::default();
            let mut response_model: Option<String> = None;
            // Track an abnormal/blocking finishReason (SAFETY, RECITATION, …) so
            // it surfaces as a real error instead of a clean empty completion.
            let mut block_reason: Option<String> = None;
            // Set by a candidate `finishReason`. A stream that ends without one
            // was cut off by the transport — see `unterminated_stream_error`.
            let mut saw_terminal = false;
            let error_event = |message: String, response_model: &Option<String>, usage: &Usage| {
                AssistantMessageEvent::Error {
                    reason: StopReason::Error,
                    error: AssistantMessage {
                        content: vec![],
                        api: api.clone(),
                        provider: provider.clone(),
                        model: response_model.clone().unwrap_or_else(|| model_id.clone()),
                        usage: usage.clone(),
                        stop_reason: StopReason::Error,
                        error_message: Some(message),
                        timestamp: now_ms(),
                    },
                }
            };

            while let Some(ev) = sse.next().await {
                if let Some(c) = &cancel_for_stream {
                    if c.is_cancelled() { yield Err(Error::Cancelled); return; }
                }
                let ev = match ev {
                    Ok(e) => e,
                    Err(EventStreamError::Transport(e)) => { yield Err(Error::from(e)); return; }
                    Err(e) => { yield Err(Error::InvalidResponse(format!("sse: {e}"))); return; }
                };
                if ev.data.is_empty() { continue; }
                let chunk: Chunk = match serde_json::from_str(&ev.data) {
                    Ok(c) => c,
                    Err(e) => {
                        tracing::warn!(error = %e, "skipping unparseable Gemini SSE frame");
                        continue;
                    }
                };
                if let Some(m) = chunk.model_version { response_model = Some(m); }
                if let Some(u) = chunk.usage_metadata {
                    apply_usage_metadata(&mut usage, &u);
                }
                if let Some(error) = chunk.error {
                    if let Some(error) = in_stream_error(&error) {
                        yield Err(error);
                        return;
                    }
                    let message = error.as_str().or(error["message"].as_str()).unwrap_or("unknown stream error");
                    yield Ok(error_event(format!("Gemini stream error: {message}"), &response_model, &usage));
                    return;
                }
                // A blocked prompt is final. Left alone, the stream would end
                // without a `finishReason` and the prompt would be sent again.
                if let Some(reason) = chunk
                    .prompt_feedback
                    .and_then(|feedback| feedback.block_reason)
                    .filter(|reason| !matches!(reason.as_str(), "" | "BLOCK_REASON_UNSPECIFIED"))
                {
                    yield Ok(error_event(format!("Gemini blocked the prompt (blockReason: {reason})"), &response_model, &usage));
                    return;
                }
                for cand in chunk.candidates {
                    if let Some(reason) = cand.finish_reason {
                        let (mapped, is_blocking) = classify_finish_reason(&reason);
                        stop = mapped;
                        saw_terminal = true;
                        if is_blocking {
                            tracing::warn!(
                                finish_reason = %reason,
                                "Gemini terminated abnormally; surfacing as error"
                            );
                            block_reason = Some(reason);
                        }
                    }
                    if let Some(content) = cand.content {
                        for part in content.parts {
                            if part.thought_signature.is_some() && part.function_call.is_none() {
                                pending_thought_signature = part.thought_signature.clone();
                            }
                            if let Some(t) = part.text {
                                if !t.is_empty() {
                                    if part.thought == Some(true) {
                                        if !thinking_started {
                                            thinking_started = true;
                                            yield Ok(AssistantMessageEvent::ThinkingStart { content_index: text_index });
                                        }
                                        thinking_buf.push_str(&t);
                                        yield Ok(AssistantMessageEvent::ThinkingDelta { content_index: text_index, delta: t });
                                    } else {
                                    if !text_started {
                                        text_started = true;
                                        yield Ok(AssistantMessageEvent::TextStart { content_index: text_index });
                                    }
                                    text_buf.push_str(&t);
                                    yield Ok(AssistantMessageEvent::TextDelta { content_index: text_index, delta: t });
                                    }
                                }
                            }
                            if let Some(fc) = part.function_call {
                                // OCEAN-145 (2): prefer Gemini's own functionCall.id
                                // (Gemini 3) so the result can round-trip back via
                                // functionResponse.id and disambiguate parallel
                                // same-tool calls. Older models send none.
                                let id = fc
                                    .id
                                    .clone()
                                    .filter(|s| !s.is_empty())
                                    .unwrap_or_else(super::new_tool_call_id);
                                let block_index = text_index + if text_started { 1 } else { 0 } + tool_blocks.len();
                                // OCEAN-145 (3): ACCEPTED PROVIDER LIMITATION — no
                                // streamed tool-arg deltas. Gemini delivers the
                                // entire functionCall (name + complete args) in a
                                // single SSE part; unlike Anthropic/OpenAI it does
                                // NOT stream partial argument JSON. We therefore
                                // emit ToolCallStart immediately followed by
                                // ToolCallEnd with the full args and zero
                                // ToolArgsDelta events. We deliberately do NOT
                                // fabricate fake arg-streaming for UI consistency:
                                // the args genuinely arrive atomically, and faking
                                // deltas would invent a partial-parse timeline that
                                // never happened (risking malformed-JSON renders
                                // mid-stream). This is faithful to Gemini's wire
                                // format and is the documented, intentional
                                // behavior — not a bug.
                                yield Ok(AssistantMessageEvent::ToolCallStart {
                                    content_index: block_index,
                                    id: id.clone(),
                                    name: fc.name.clone(),
                                });
                                yield Ok(AssistantMessageEvent::ToolCallEnd {
                                    content_index: block_index,
                                    id: id.clone(),
                                    name: fc.name.clone(),
                                    arguments: fc.args.clone(),
                                });
                                if fc.finish_reason_set_to_tool_use() { stop = StopReason::ToolUse; }
                                tool_blocks.push(Content::ToolCall {
                                    id,
                                    name: fc.name,
                                    arguments: fc.args,
                                    thought_signature: part.thought_signature.or_else(|| {
                                        pending_thought_signature.take()
                                    }),
                                });
                            }
                        }
                    }
                }
            }

            // The stream ended without a `finishReason`: Gemini never finished
            // the response (gateway/proxy cut, a local server exiting after a
            // flush). Report a transport-class error rather than fabricating a
            // clean completion — truncated text must not be persisted as a
            // finished assistant turn.
            if !saw_terminal {
                yield Err(super::unterminated_stream_error("Gemini", "finishReason"));
                return;
            }

            if thinking_started {
                yield Ok(AssistantMessageEvent::ThinkingEnd { content_index: text_index, content: thinking_buf.clone() });
            }
            if text_started {
                yield Ok(AssistantMessageEvent::TextEnd { content_index: text_index, content: text_buf.clone() });
                text_index += 1;
            }

            // A blocking finishReason (SAFETY / RECITATION / BLOCKLIST / …) that
            // produced no usable content is an error, not a clean stop. Surface it
            // so the caller sees *why* the turn yielded nothing rather than a
            // silently-empty success (OCEAN-101).
            if let Some(reason) = &block_reason {
                if !text_started && tool_blocks.is_empty() {
                    yield Ok(error_event(format!("Gemini blocked the response (finishReason: {reason})"), &response_model, &usage));
                    return;
                }
            }

            if !tool_blocks.is_empty() && stop == StopReason::Stop {
                stop = StopReason::ToolUse;
            }
            let mut out_content: Vec<Content> = Vec::new();
            if thinking_started {
                out_content.push(Content::Thinking { thinking: thinking_buf, thinking_signature: None });
            }
            if text_started {
                out_content.push(Content::Text { text: text_buf });
            }
            out_content.extend(tool_blocks);
            let _ = text_index;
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

        s.boxed()
    }
}

// Helper marker — Gemini doesn't signal tool use in finish_reason; treat any
// function_call as implying ToolUse if no other stop reason is reported.
impl FunctionCall {
    fn finish_reason_set_to_tool_use(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::retry::{RetryConfig, RetryObserver};
    use crate::types::now_ms;
    use std::sync::{Arc, Mutex};

    /// Google's thinking guide lists the levels each model takes.
    #[test]
    fn a_model_gets_only_the_thinking_levels_it_takes() {
        use ThinkingLevel::*;
        let levels = [Off, Minimal, Low, Medium, High, Xhigh, Max];
        for (model_id, expected) in [
            (
                "gemini-helium",
                [
                    "minimal", "minimal", "low", "medium", "high", "xhigh", "xhigh",
                ],
            ),
            (
                "models/gemini-4-neon",
                ["low", "low", "low", "medium", "high", "xhigh", "xhigh"],
            ),
            (
                "gemini-4-hydrogen",
                ["low", "low", "low", "medium", "high", "xhigh", "xhigh"],
            ),
            (
                "gemini-4-carbon",
                ["low", "low", "low", "medium", "high", "high", "high"],
            ),
            (
                "gemini-3.8-flash",
                ["low", "low", "low", "medium", "high", "high", "high"],
            ),
            (
                "gemini-3.6-flash",
                [
                    "minimal", "minimal", "low", "medium", "high", "high", "high",
                ],
            ),
        ] {
            let model = Model::gemini(model_id, 1, 1);
            for (level, expected) in levels.into_iter().zip(expected) {
                let options = StreamOptions {
                    reasoning: Some(level),
                    ..Default::default()
                };
                let body = build_body(&model, &empty_context(), &options);
                assert_eq!(
                    body["generationConfig"],
                    json!({"thinkingConfig": {"thinkingLevel": expected}}),
                    "{model_id} at {level:?}"
                );
            }
        }
    }

    #[test]
    fn every_offered_effort_changes_the_request() {
        super::super::assert_offered_efforts_differ(&["google"], build_body);
    }

    #[test]
    fn gemini_schema_projects_supported_fields_recursively() {
        let schema = json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "additionalProperties": false,
            "required": ["tags"],
            "properties": {
                "tags": {
                    "type": "array",
                    "minItems": 1,
                    "uniqueItems": true,
                    "items": {
                        "anyOf": [
                            {"type": "string", "minLength": 1, "const": "tag"},
                            {"type": "integer", "minimum": 0, "multipleOf": 2}
                        ],
                        "not": {"type": "null"}
                    }
                }
            }
        });

        assert_eq!(
            gemini_schema(&schema),
            json!({
                "type": "object",
                "required": ["tags"],
                "properties": {
                    "tags": {
                        "type": "array",
                        "minItems": 1,
                        "items": {
                            "anyOf": [
                                {"type": "string", "minLength": 1},
                                {"type": "integer", "minimum": 0}
                            ]
                        }
                    }
                }
            })
        );
    }

    #[tokio::test]
    async fn structured_daily_quota_controls_retry_attempts() {
        let requests_per_day = "GenerateRequestsPerDayPerProjectPerModel-FreeTier";
        let tokens_per_day = "GenerateContentInputTokensPerModelPerDay-FreeTier";
        let requests_per_minute = "GenerateRequestsPerMinutePerProjectPerModel-FreeTier";
        let quota_failure = |detail_type: &str, ids: &[&str]| {
            let violations: Vec<_> = ids.iter().map(|id| json!({"quotaId": id})).collect();
            json!({
                "error": {
                    "code": 429,
                    "status": "RESOURCE_EXHAUSTED",
                    "details": [{"@type": detail_type, "violations": violations}]
                }
            })
        };
        let quota_type = "type.googleapis.com/google.rpc.QuotaFailure";
        let daily = quota_failure(quota_type, &[requests_per_day]);
        let mut malformed = daily.clone();
        malformed["error"]["details"][0]["violations"] = json!({"quotaId": requests_per_day});
        let message_only = json!({"error": {
            "code": 429,
            "status": "RESOURCE_EXHAUSTED",
            "message": requests_per_day
        }});

        let cases = [
            ("daily requests", 429, daily.clone(), true),
            (
                "daily tokens",
                429,
                quota_failure(quota_type, &[tokens_per_day]),
                true,
            ),
            (
                "mixed",
                429,
                quota_failure(quota_type, &[requests_per_minute, requests_per_day]),
                true,
            ),
            (
                "minute only",
                429,
                quota_failure(quota_type, &[requests_per_minute]),
                false,
            ),
            (
                "unknown ID",
                429,
                quota_failure(quota_type, &["UnknownPerDay-FreeTier"]),
                false,
            ),
            (
                "wrong detail type",
                429,
                quota_failure("google.rpc.ErrorInfo", &[requests_per_day]),
                false,
            ),
            ("message only", 429, message_only, false),
            ("malformed violations", 429, malformed, false),
            ("server error", 503, daily, false),
        ];
        let cases =
            cases.map(|(label, status, body, daily)| (label, status, body.to_string(), daily));
        let invalid_json = (
            "malformed JSON",
            429,
            format!("{{{requests_per_day}"),
            false,
        );
        for (label, status, body, daily) in cases.into_iter().chain([invalid_json]) {
            let cfg = RetryConfig {
                max_attempts: 2,
                base_delay: Duration::from_millis(1),
                max_delay: Duration::from_millis(20),
            };
            let delays = Arc::new(Mutex::new(Vec::new()));
            let recorded = Arc::clone(&delays);
            let observer = RetryObserver::new(move |notice| {
                recorded.lock().unwrap().push(notice.delay_ms);
            });
            let mut attempts = 0;
            let result = with_retry_observed::<(), _, _>(&cfg, None, Some(&observer), |_| {
                attempts += 1;
                let retry_after = Some(Duration::from_millis(5));
                std::future::ready(failed_response(status, body.clone(), retry_after))
            })
            .await;

            let error = result.unwrap_err();
            let original = if daily {
                assert_eq!(attempts, 1, "{label}");
                assert!(delays.lock().unwrap().is_empty(), "{label}");
                assert!(error.is_retryable_availability(), "{label}");
                error
            } else {
                assert_eq!(attempts, 2, "{label}");
                assert_eq!(*delays.lock().unwrap(), [5], "{label}");
                let Error::RetryExhausted {
                    attempts: 2,
                    source,
                } = error
                else {
                    panic!("{label}: expected retry exhaustion");
                };
                *source
            };
            let Error::ProviderError {
                status: actual,
                body: returned_body,
            } = original
            else {
                panic!("{label}: expected provider error");
            };
            assert_eq!(actual, status, "{label}");
            assert!(
                returned_body == body,
                "{label}: provider error body changed"
            );
        }
    }

    #[tokio::test]
    async fn function_call_thought_signatures_round_trip() {
        // Gemini GenerateContent SSE fixture with placeholder signatures.
        let fixture = concat!(
            r#"data: {"candidates":[{"content":{"role":"model","parts":[{"text":"thinking...","thought":true,"thoughtSignature":"sig-1"},{"functionCall":{"id":"fc-glob","name":"glob","args":{"pattern":"*.rs"}}},{"functionCall":{"id":"fc-read","name":"read","args":{"path":"lib.rs"}}}]},"finishReason":"STOP"}]}"#,
            "\n\n",
        );
        let sse = futures::stream::iter([Ok(fixture.as_bytes())])
            .eventsource()
            .boxed();
        let model = Model::gemini("gemini-4-hydrogen", 8192, 1024);
        let mut events = GoogleProvider::collect_stream(sse, &model, None);
        let message = loop {
            match events.next().await.expect("missing Done event").unwrap() {
                AssistantMessageEvent::Done { message, reason } => {
                    assert_eq!(reason, StopReason::ToolUse);
                    break message;
                }
                _ => continue,
            }
        };

        assert_eq!(
            message
                .content
                .iter()
                .filter_map(Content::as_text)
                .collect::<String>(),
            ""
        );
        assert!(message.content.iter().any(|content| matches!(content, Content::Thinking { thinking, .. } if thinking == "thinking...")));
        let mut context = empty_context();
        context.messages.push(Message::Assistant(message));
        for (id, name) in [("fc-glob", "glob"), ("fc-read", "read")] {
            context
                .messages
                .push(Message::ToolResult(crate::types::ToolResultMessage {
                    tool_call_id: id.into(),
                    tool_name: name.into(),
                    content: vec![Content::text("ok")],
                    is_error: false,
                    timestamp: now_ms(),
                }));
        }
        let body = build_body(&model, &context, &StreamOptions::default());
        let replayed_model = &body["contents"][1];
        assert_eq!(replayed_model["role"], "model");
        assert_eq!(
            replayed_model["parts"],
            json!([
                {
                    "functionCall": {"id": "fc-glob", "name": "glob", "args": {"pattern": "*.rs"}},
                    "thoughtSignature": "sig-1"
                },
                {
                    "functionCall": {"id": "fc-read", "name": "read", "args": {"path": "lib.rs"}}
                }
            ])
        );
        let unsigned = convert_messages(&[Message::Assistant(AssistantMessage {
            content: vec![Content::ToolCall {
                id: "call_1".into(),
                name: "glob".into(),
                arguments: json!({}),
                thought_signature: None,
            }],
            api: "google".into(),
            provider: "google".into(),
            model: "test".into(),
            usage: Usage::default(),
            stop_reason: StopReason::ToolUse,
            error_message: None,
            timestamp: now_ms(),
        })]);
        assert!(unsigned[0]["parts"][0].get("thoughtSignature").is_none());
    }

    // OCEAN-99: vision parity. A user message carrying a Content::Image must
    // serialize as a Gemini inlineData part, not be dropped to text-only.
    #[test]
    fn user_image_is_encoded_as_inline_data_part() {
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

        let out = convert_messages(&messages);
        assert_eq!(out.len(), 1);
        let parts = out[0]["parts"].as_array().expect("parts array missing");

        let has_text = parts.iter().any(|p| p["text"] == "describe this");
        assert!(has_text, "text part missing: {:?}", parts);

        let image = parts
            .iter()
            .find(|p| p.get("inlineData").is_some())
            .expect("inlineData part missing — image was dropped");
        assert_eq!(image["inlineData"]["mimeType"], "image/png");
        assert_eq!(image["inlineData"]["data"], "AAECAwQ=");
    }

    // OCEAN-132: tool-result image parity. A Message::ToolResult carrying a
    // Content::Image (browser / computer-use screenshot) must reach the model as
    // a Gemini inlineData part — previously only `.as_text()` was collected into
    // functionResponse.output, so the screenshot was silently dropped and the
    // model replied "I can't see any screenshot".
    #[test]
    fn tool_result_image_is_encoded_as_inline_data_part() {
        let messages = vec![Message::ToolResult(crate::types::ToolResultMessage {
            tool_call_id: "call_1".into(),
            tool_name: "screenshot".into(),
            content: vec![
                Content::text("captured viewport"),
                Content::Image {
                    data: "AAECAwQ=".into(),
                    mime_type: "image/png".into(),
                },
            ],
            is_error: false,
            timestamp: now_ms(),
        })];

        let out = convert_messages(&messages);

        // functionResponse still carries the textual output…
        let fr = out
            .iter()
            .find(|c| c["parts"][0].get("functionResponse").is_some())
            .expect("functionResponse missing");
        assert_eq!(
            fr["parts"][0]["functionResponse"]["response"]["output"],
            "captured viewport"
        );

        // …and the image is present somewhere as an inlineData part (NOT dropped).
        let image = out
            .iter()
            .flat_map(|c| c["parts"].as_array().cloned().unwrap_or_default())
            .find(|p| p.get("inlineData").is_some())
            .expect("inlineData part missing — tool-result image was dropped");
        assert_eq!(image["inlineData"]["mimeType"], "image/png");
        assert_eq!(image["inlineData"]["data"], "AAECAwQ=");
    }

    // A text-only tool result stays exactly as before: one functionResponse
    // content, no stray inlineData part appended.
    #[test]
    fn text_only_tool_result_stays_text_only() {
        let messages = vec![Message::ToolResult(crate::types::ToolResultMessage {
            tool_call_id: "call_1".into(),
            tool_name: "read_file".into(),
            content: vec![Content::text("file contents here")],
            is_error: false,
            timestamp: now_ms(),
        })];

        let out = convert_messages(&messages);
        assert_eq!(out.len(), 1, "no extra image content should be appended");
        assert_eq!(
            out[0]["parts"][0]["functionResponse"]["response"]["output"],
            "file contents here"
        );
        let has_inline = out
            .iter()
            .flat_map(|c| c["parts"].as_array().cloned().unwrap_or_default())
            .any(|p| p.get("inlineData").is_some());
        assert!(!has_inline, "text-only result must not emit inlineData");
    }

    // Standalone thinking stays out of Gemini history while text and tool calls replay.
    #[test]
    fn model_thinking_is_explicitly_dropped() {
        let messages = vec![Message::Assistant(AssistantMessage {
            content: vec![
                Content::Thinking {
                    thinking: "secret chain of thought".into(),
                    thinking_signature: Some("sig-abc".into()),
                },
                Content::text("visible answer"),
                Content::ToolCall {
                    id: "call_1".into(),
                    name: "calc".into(),
                    arguments: serde_json::json!({"x": 1}),
                    thought_signature: None,
                },
            ],
            api: "generateContent".into(),
            provider: "google".into(),
            model: "gemini-2.5-flash".into(),
            usage: Usage::default(),
            stop_reason: StopReason::ToolUse,
            error_message: None,
            timestamp: now_ms(),
        })];

        let out = convert_messages(&messages);
        assert_eq!(out.len(), 1, "expected a single model content");
        assert_eq!(out[0]["role"], "model");

        let serialized = serde_json::to_string(&out[0]).unwrap();
        assert!(
            !serialized.contains("secret chain of thought"),
            "thinking text must not appear in encoded model content: {serialized}"
        );
        assert!(
            !serialized.contains("sig-abc"),
            "thinking signature must not appear in encoded model content: {serialized}"
        );

        let parts = out[0]["parts"].as_array().expect("parts array");
        // Exactly the text part + the functionCall part — thinking produced none.
        assert_eq!(parts.len(), 2, "thinking must not add a part: {parts:?}");
        assert_eq!(parts[0]["text"], "visible answer");
        assert_eq!(
            parts[1],
            json!({"functionCall": {"id": "call_1", "name": "calc", "args": {"x": 1}}})
        );
    }

    // OCEAN-101: a content-filter / abnormal finishReason must NOT map to a clean
    // `Stop`. Previously every non-MAX_TOKENS reason fell through to `Stop`, so a
    // SAFETY/RECITATION block looked like a successful empty completion.
    #[test]
    fn blocking_finish_reasons_classify_as_error() {
        for reason in [
            "SAFETY",
            "RECITATION",
            "PROHIBITED_CONTENT",
            "BLOCKLIST",
            "SPII",
            "MALFORMED_FUNCTION_CALL",
            "IMAGE_SAFETY",
            "OTHER",
        ] {
            let (stop, blocking) = classify_finish_reason(reason);
            assert_eq!(
                stop,
                StopReason::Error,
                "{reason} must surface as Error, not a silent Stop"
            );
            assert!(blocking, "{reason} must be flagged as blocking");
        }
    }

    fn empty_context() -> Context {
        Context {
            messages: vec![Message::User {
                content: vec![Content::text("hi")],
                timestamp: now_ms(),
            }],
            ..Default::default()
        }
    }

    fn thinker() -> Model {
        Model::gemini("gemini-4-neon", 1_048_576, 65_536)
    }

    #[test]
    fn build_body_filters_nested_tool_schemas_without_changing_shared_tools() {
        let schema = json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "additionalProperties": false,
            "required": ["filters"],
            "properties": {
                "filters": {
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {
                        "entries": {
                            "type": "array",
                            "items": {
                                "type": "object",
                                "additionalProperties": false,
                                "properties": {
                                    "mode": {
                                        "anyOf": [{"type": "string", "const": "all"}, {"type": "integer"}]
                                    }
                                }
                            }
                        }
                    }
                }
            }
        });
        let mut context = empty_context();
        context.tools.push(crate::types::Tool {
            name: "search".into(),
            description: "Search with filters".into(),
            parameters: schema.clone(),
        });

        let body = build_body(&thinker(), &context, &StreamOptions::default());
        assert_eq!(
            body["tools"][0]["functionDeclarations"][0]["parameters"],
            json!({
                "type": "object",
                "required": ["filters"],
                "properties": {
                    "filters": {
                        "type": "object",
                        "properties": {
                            "entries": {
                                "type": "array",
                                "items": {
                                    "type": "object",
                                    "properties": {
                                        "mode": {
                                            "anyOf": [{"type": "string"}, {"type": "integer"}]
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            })
        );
        assert_eq!(context.tools[0].parameters, schema);
    }

    #[test]
    fn build_body_omits_parameters_for_zero_argument_tools() {
        for schema in [
            json!({}),
            json!({"type": "object", "additionalProperties": false}),
            json!({"type": "object", "properties": {}}),
        ] {
            let mut context = empty_context();
            context.tools.push(crate::types::Tool {
                name: "ping".into(),
                description: "Check status".into(),
                parameters: schema,
            });

            let body = build_body(&thinker(), &context, &StreamOptions::default());
            assert_eq!(
                body["tools"][0]["functionDeclarations"][0],
                json!({"name": "ping", "description": "Check status"})
            );
        }
    }

    #[test]
    fn generation_config_holds_only_what_was_chosen() {
        let body = build_body(&thinker(), &empty_context(), &StreamOptions::default());
        assert!(body.get("generationConfig").is_none(), "{body}");

        let options = StreamOptions {
            temperature: Some(0.5),
            reasoning: Some(ThinkingLevel::Medium),
            max_tokens: Some(4096),
            ..Default::default()
        };
        let body = build_body(&thinker(), &empty_context(), &options);
        assert_eq!(
            body["generationConfig"],
            json!({
                "temperature": 0.5,
                "thinkingConfig": {"thinkingLevel": "medium"},
                "maxOutputTokens": 4096,
            })
        );
    }

    // OCEAN-145 (1): a FAILED tool result must be legible to the model. Gemini
    // has no first-class `is_error` channel the model reads, so the output text
    // itself must carry an "ERROR: " marker. (The structured is_error flag is
    // kept too, but the marker is what the model actually sees.)
    #[test]
    fn failed_tool_result_has_error_marker_in_output_text() {
        let messages = vec![Message::ToolResult(crate::types::ToolResultMessage {
            tool_call_id: "call_1".into(),
            tool_name: "run_cmd".into(),
            content: vec![Content::text("command not found: frobnicate")],
            is_error: true,
            timestamp: now_ms(),
        })];

        let out = convert_messages(&messages);
        let output = out[0]["parts"][0]["functionResponse"]["response"]["output"]
            .as_str()
            .expect("output text missing");
        assert!(
            output.starts_with("ERROR: "),
            "failed tool result must prefix output with an ERROR marker so the \
             model can see the failure: got {output:?}"
        );
        assert!(
            output.contains("command not found: frobnicate"),
            "original error text must be preserved after the marker: {output:?}"
        );
        // The structured flag is still kept for any tooling that reads it.
        assert_eq!(
            out[0]["parts"][0]["functionResponse"]["response"]["is_error"],
            true
        );
    }

    // OCEAN-145 (1) negative: a SUCCESSFUL tool result must NOT get the marker.
    #[test]
    fn successful_tool_result_has_no_error_marker() {
        let messages = vec![Message::ToolResult(crate::types::ToolResultMessage {
            tool_call_id: "call_1".into(),
            tool_name: "run_cmd".into(),
            content: vec![Content::text("ok")],
            is_error: false,
            timestamp: now_ms(),
        })];

        let out = convert_messages(&messages);
        assert_eq!(
            out[0]["parts"][0]["functionResponse"]["response"]["output"], "ok",
            "successful result output must be untouched (no ERROR prefix)"
        );
    }

    // OCEAN-145 (2) WIRE CONTRACT: the decode path must parse Gemini's ACTUAL
    // camelCase SSE shape — `functionCall` (not snake `function_call`) carrying a
    // top-level `id` and `args`. This is the bug Codex caught: without
    // rename_all="camelCase" the `functionCall` field silently fell back to its
    // default (None) on the real wire, so the captured id was ALWAYS empty and
    // the disambiguation we built was inert. This test feeds the real wire JSON
    // (the exact string `serde_json::from_str::<Chunk>` sees in the stream loop),
    // NOT a hand-built struct, so it actually exercises the wire contract.
    #[test]
    fn decode_real_camelcase_functioncall_captures_wire_id() {
        // Shape taken from ai.google.dev streamGenerateContent SSE: camelCase
        // `functionCall`, with the Gemini-3 unique `id` and `args`, plus a
        // camelCase `finishReason` and `usageMetadata` so we prove those decode
        // too (they were latently broken by the same snake_case mismatch).
        let wire = r#"{
            "candidates": [
                {
                    "content": {
                        "parts": [
                            {
                                "functionCall": {
                                    "id": "function-call-abc123",
                                    "name": "get_weather",
                                    "args": {"location": "Boston, MA"}
                                }
                            }
                        ],
                        "role": "model"
                    },
                    "finishReason": "STOP"
                }
            ],
            "usageMetadata": {
                "promptTokenCount": 11,
                "candidatesTokenCount": 7,
                "totalTokenCount": 18
            },
            "modelVersion": "gemini-3-pro"
        }"#;

        let chunk: Chunk =
            serde_json::from_str(wire).expect("real Gemini camelCase chunk must deserialize");

        // The functionCall part decoded from the REAL wire key (not defaulted away).
        let part = &chunk.candidates[0].content.as_ref().expect("content").parts[0];
        let fc = part
            .function_call
            .as_ref()
            .expect("functionCall part must decode from camelCase wire — not fall back to default");
        // The wire id is captured (this is what round-trips into functionResponse.id).
        assert_eq!(
            fc.id.as_deref(),
            Some("function-call-abc123"),
            "Gemini's wire functionCall.id must be captured from the real SSE shape"
        );
        assert_eq!(fc.name, "get_weather");
        assert_eq!(fc.args["location"], "Boston, MA");

        // And the other camelCase fields decode too (regression guard for the
        // same snake_case mismatch that silently broke usage + finishReason).
        assert_eq!(chunk.candidates[0].finish_reason.as_deref(), Some("STOP"));
        assert_eq!(chunk.model_version.as_deref(), Some("gemini-3-pro"));
        let usage = chunk.usage_metadata.expect("usageMetadata must decode");
        assert_eq!(usage.prompt_token_count, 11);
        assert_eq!(usage.candidates_token_count, 7);
        assert_eq!(usage.total_token_count, 18);
    }

    // OCEAN-158: Gemini reports cached-prompt tokens under
    // `cachedContentTokenCount` in usageMetadata. The decode struct must capture
    // it (camelCase wire shape) so it can populate usage.cache_read; otherwise
    // Gemini users see a false 0 in the cache-read HUD.
    #[test]
    fn usage_metadata_decodes_cached_content_token_count() {
        let wire = r#"{
            "promptTokenCount": 1500,
            "candidatesTokenCount": 30,
            "totalTokenCount": 1530,
            "cachedContentTokenCount": 1280
        }"#;
        let usage: UsageMetadata =
            serde_json::from_str(wire).expect("usageMetadata with cached count must decode");
        assert_eq!(
            usage.cached_content_token_count, 1280,
            "cachedContentTokenCount must decode from the camelCase wire shape"
        );
    }

    // OCEAN-11: Gemini's prompt count is the effective prompt and therefore
    // already includes cached content. Keep the cache-read bucket as a
    // breakdown, but use the provider total as the footprint so the cache hit
    // is never added a second time.
    #[test]
    fn cached_content_is_a_subset_of_gemini_prompt_and_total_counts() {
        let wire = r#"{
            "promptTokenCount": 1500,
            "candidatesTokenCount": 30,
            "totalTokenCount": 1530,
            "cachedContentTokenCount": 1280
        }"#;
        let reported: UsageMetadata = serde_json::from_str(wire).unwrap();
        let mut usage = Usage::default();
        apply_usage_metadata(&mut usage, &reported);

        assert_eq!(usage.input, 1500, "Gemini input includes cached tokens");
        assert_eq!(usage.cache_read, 1280, "cache read is a breakdown");
        assert_eq!(usage.output, 30);
        assert_eq!(usage.total_tokens, 1530);
        assert_eq!(usage.total_tokens, usage.input + usage.output);
        assert_ne!(
            usage.total_tokens,
            usage.input + usage.output + usage.cache_read,
            "adding the cache breakdown would double-count it"
        );
    }

    // OCEAN-164: Gemini reports reasoning ("thoughts") tokens under
    // `thoughtsTokenCount` in usageMetadata. The decode struct must capture it
    // (camelCase wire shape) so it can populate usage.reasoning. It is already
    // included in totalTokenCount, so it is surfaced only as the reasoning subset.
    #[test]
    fn usage_metadata_decodes_thoughts_token_count() {
        let wire = r#"{
            "promptTokenCount": 1500,
            "candidatesTokenCount": 30,
            "totalTokenCount": 1730,
            "thoughtsTokenCount": 200
        }"#;
        let usage: UsageMetadata =
            serde_json::from_str(wire).expect("usageMetadata with thoughts count must decode");
        assert_eq!(
            usage.thoughts_token_count, 200,
            "thoughtsTokenCount must decode from the camelCase wire shape"
        );

        // 1500 + 30 + 200 = 1730: thoughts are billed output that the
        // candidates count leaves out. Output taken from candidates alone was
        // 30, so input + output fell 200 short of the provider's own total.
        let mut mapped = Usage::default();
        apply_usage_metadata(&mut mapped, &usage);
        assert_eq!(mapped.input, 1500);
        assert_eq!(mapped.output, 230);
        assert_eq!(mapped.reasoning, 200);
        assert_eq!(mapped.total_tokens, 1730);
        assert_eq!(mapped.input + mapped.output, mapped.total_tokens);
        assert!(
            mapped.reasoning <= mapped.output,
            "reasoning is a subset of output"
        );
    }

    #[test]
    fn thoughts_already_inside_the_candidates_count_are_not_added_twice() {
        let reported = UsageMetadata {
            prompt_token_count: 1500,
            candidates_token_count: 230,
            total_token_count: 1730,
            thoughts_token_count: 200,
            ..Default::default()
        };
        let mut mapped = Usage::default();
        apply_usage_metadata(&mut mapped, &reported);
        assert_eq!(mapped.output, 230);
        assert_eq!(mapped.input + mapped.output, mapped.total_tokens);
    }

    // OCEAN-145 (2): two PARALLEL calls to the SAME tool must be distinguishable.
    // Gemini's only disambiguation channel at the REST level is the
    // functionResponse.id echoing the originating functionCall.id (name-matching
    // alone makes two same-name results indistinguishable). The encoder must put
    // each ToolResultMessage.tool_call_id onto functionResponse.id, and the
    // replayed functionCall must carry its matching id.
    #[test]
    fn parallel_same_tool_results_are_disambiguated_by_id() {
        let messages = vec![
            // Model issued two parallel calls to the SAME tool.
            Message::Assistant(AssistantMessage {
                content: vec![
                    Content::ToolCall {
                        id: "fc-paris".into(),
                        name: "get_temp".into(),
                        arguments: serde_json::json!({"city": "Paris"}),
                        thought_signature: None,
                    },
                    Content::ToolCall {
                        id: "fc-london".into(),
                        name: "get_temp".into(),
                        arguments: serde_json::json!({"city": "London"}),
                        thought_signature: None,
                    },
                ],
                api: "generateContent".into(),
                provider: "google".into(),
                model: "gemini-3-pro".into(),
                usage: Usage::default(),
                stop_reason: StopReason::ToolUse,
                error_message: None,
                timestamp: now_ms(),
            }),
            // Their results come back (order intentionally swapped).
            Message::ToolResult(crate::types::ToolResultMessage {
                tool_call_id: "fc-london".into(),
                tool_name: "get_temp".into(),
                content: vec![Content::text("12C")],
                is_error: false,
                timestamp: now_ms(),
            }),
            Message::ToolResult(crate::types::ToolResultMessage {
                tool_call_id: "fc-paris".into(),
                tool_name: "get_temp".into(),
                content: vec![Content::text("18C")],
                is_error: false,
                timestamp: now_ms(),
            }),
        ];

        let out = convert_messages(&messages);

        // Replayed functionCalls each carry their id.
        let model_parts = out[0]["parts"].as_array().expect("model parts");
        assert_eq!(model_parts[0]["functionCall"]["id"], "fc-paris");
        assert_eq!(model_parts[1]["functionCall"]["id"], "fc-london");

        // Each functionResponse echoes the matching id, so even though both share
        // the tool name "get_temp" the model can map each result correctly.
        let london = &out[1]["parts"][0]["functionResponse"];
        let paris = &out[2]["parts"][0]["functionResponse"];
        assert_eq!(london["name"], "get_temp");
        assert_eq!(paris["name"], "get_temp");
        assert_eq!(london["id"], "fc-london");
        assert_eq!(paris["id"], "fc-paris");
        assert_eq!(london["response"]["output"], "12C");
        assert_eq!(paris["response"]["output"], "18C");
        // The two responses are NOT indistinguishable: ids differ.
        assert_ne!(london["id"], paris["id"]);
    }

    // OCEAN-145 (2): a functionResponse with no id (empty tool_call_id) must not
    // emit a null/empty id field — older name-matching models stay clean.
    #[test]
    fn tool_result_without_id_omits_id_field() {
        let messages = vec![Message::ToolResult(crate::types::ToolResultMessage {
            tool_call_id: String::new(),
            tool_name: "read_file".into(),
            content: vec![Content::text("contents")],
            is_error: false,
            timestamp: now_ms(),
        })];

        let out = convert_messages(&messages);
        assert!(
            out[0]["parts"][0]["functionResponse"].get("id").is_none(),
            "an empty tool_call_id must not produce a functionResponse.id field"
        );
    }

    // Normal terminations stay normal.
    #[test]
    fn normal_finish_reasons_are_not_blocking() {
        assert_eq!(classify_finish_reason("STOP"), (StopReason::Stop, false));
        assert_eq!(classify_finish_reason(""), (StopReason::Stop, false));
        assert_eq!(
            classify_finish_reason("FINISH_REASON_UNSPECIFIED"),
            (StopReason::Stop, false)
        );
        assert_eq!(
            classify_finish_reason("MAX_TOKENS"),
            (StopReason::Length, false)
        );
    }

    // OCEAN-198: a functionCall with NO `args` key decodes `args` to JSON null
    // (serde default for Value), and the loop forwards it as-is. The decode must
    // not fail or panic on a zero-arg tool call.
    #[test]
    fn function_call_without_args_decodes_to_null() {
        let wire = r#"{"name": "ping"}"#;
        let fc: FunctionCall = serde_json::from_str(wire).expect("argless functionCall decodes");
        assert_eq!(fc.name, "ping");
        assert!(
            fc.args.is_null(),
            "a missing args field defaults to JSON null"
        );
    }

    // OCEAN-198: usageMetadata that OMITS the cache + thoughts fields decodes them
    // to zero (serde defaults), not a parse error — a turn with no cache/reasoning
    // must not panic the decode or report garbage.
    #[test]
    fn usage_metadata_missing_optional_fields_defaults_to_zero() {
        let wire = r#"{"promptTokenCount": 50, "candidatesTokenCount": 10, "totalTokenCount": 60}"#;
        let u: UsageMetadata = serde_json::from_str(wire).expect("minimal usageMetadata decodes");
        assert_eq!(u.prompt_token_count, 50);
        assert_eq!(u.candidates_token_count, 10);
        assert_eq!(u.total_token_count, 60);
        assert_eq!(u.cached_content_token_count, 0, "missing cache count → 0");
        assert_eq!(u.thoughts_token_count, 0, "missing thoughts count → 0");
    }

    // OCEAN-198: an entirely empty usageMetadata object decodes to all zeros —
    // the loop must never panic on a usage frame that omits everything.
    #[test]
    fn usage_metadata_empty_object_is_all_zeros() {
        let u: UsageMetadata = serde_json::from_str("{}").expect("empty usageMetadata decodes");
        assert_eq!(u.prompt_token_count, 0);
        assert_eq!(u.total_token_count, 0);
        assert_eq!(u.cached_content_token_count, 0);
    }

    // OCEAN-198: a chunk that is missing candidates entirely (e.g. a usage-only
    // tail chunk, or a prompt-feedback-only chunk) decodes to a Chunk with an
    // empty candidates Vec — the loop iterates zero candidates and moves on, no
    // panic, no unwrap.
    #[test]
    fn chunk_without_candidates_decodes_to_empty_vec() {
        let wire = r#"{"usageMetadata": {"promptTokenCount": 5, "totalTokenCount": 5}}"#;
        let chunk: Chunk = serde_json::from_str(wire).expect("candidate-less chunk decodes");
        assert!(
            chunk.candidates.is_empty(),
            "absent candidates → empty Vec, not error"
        );
        assert!(
            chunk.usage_metadata.is_some(),
            "usage-only tail chunk still carries usage"
        );
    }

    // OCEAN-198: a malformed/garbage SSE frame must surface as a decode Err so the
    // loop's `Err(e) => { debug!; continue }` skip path fires — a single bad frame
    // must NOT be parseable into a bogus Chunk that would corrupt state.
    #[test]
    fn malformed_chunk_surfaces_as_decode_error() {
        assert!(
            serde_json::from_str::<Chunk>("not json at all").is_err(),
            "a non-JSON Gemini frame must error so the loop skips it"
        );
        // A candidate missing its `content` is still valid (content is optional) —
        // it must decode, not error, so a finish-reason-only chunk works.
        let wire = r#"{"candidates": [{"finishReason": "STOP"}]}"#;
        let chunk: Chunk = serde_json::from_str(wire).expect("content-less candidate decodes");
        assert!(chunk.candidates[0].content.is_none(), "content is optional");
        assert_eq!(chunk.candidates[0].finish_reason.as_deref(), Some("STOP"));
    }
}
