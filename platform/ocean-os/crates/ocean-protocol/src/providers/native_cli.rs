//! Native coding hosts. Execution is a delegation, not a substitute for
//! Ocean's per-tool approval path. Never retry a launch.
//!
//! Grok runs inside its own kernel sandbox (`--sandbox enabled`: writes only
//! the working directory, temp dirs and `~/.grok`) with commands approved
//! unasked inside it, because headless grok cancels the whole run on any
//! command its approval check would ask about. Cursor and Antigravity remain
//! unrestricted delegations.
use crate::{types::*, AssistantMessageEventStream, Error, Result};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{ChildStderr, Command},
};

const MAX_LINE: usize = 1024 * 1024;
const MAX_TEXT: usize = 8 * 1024 * 1024;
const ANTIGRAVITY_SIGN_IN: &str = "antigravity CLI is not signed in";
/// The kernel sandbox profile every grok launch uses. Clients that must not
/// run an unsandboxed native CLI (AgentsWorld) read it from `/v1/models`.
pub const GROK_SANDBOX: &str = "enabled";
/// The permission mode grok runs with inside [`GROK_SANDBOX`].
pub const GROK_PERMISSION_MODE: &str = "bypassPermissions";

/// The sandbox profile a native CLI provider runs under, `None` when the
/// delegation is unrestricted.
pub fn native_cli_sandbox(provider: &str) -> Option<&'static str> {
    (provider == "grok").then_some(GROK_SANDBOX)
}

/// The arguments of the one `native_cli` permission decision taken before
/// every launch of a native CLI (each round of a turn is a fresh process).
pub fn native_cli_permission_args(provider: &str, cwd: &str) -> serde_json::Value {
    match native_cli_sandbox(provider) {
        Some(sandbox) => serde_json::json!({
            "provider": provider, "cwd": cwd, "sandbox": sandbox,
            "scope": "native tools including shell, inside a kernel sandbox that writes only the working directory, temp dirs and ~/.grok"
        }),
        None => serde_json::json!({
            "provider": provider, "cwd": cwd,
            "scope": "native tools including shell, writes and configured MCP servers"
        }),
    }
}

const TURN_FAILED: &str = "native CLI turn failed (check CLI login/status)";
/// Spent provider balance. Fixed text: the CLI's own message is never echoed.
const OUT_OF_CREDIT: &str = "native CLI usage balance exhausted (status 402 Payment Required)";
/// Bytes of CLI stderr kept for classifying a failed turn; the rest is drained and discarded.
const STDERR_LIMIT: u64 = 4096;

fn is_out_of_credit(text: &str) -> bool {
    let text = text.to_ascii_lowercase();
    text.contains("usage balance exhausted") || text.contains("status 402")
}

/// The turn error for a failed CLI result: a spent balance is distinguished
/// from a generic failure so callers do not treat it as a sign-in problem.
fn turn_failure(text: &str, generic: &str) -> Error {
    Error::Other(
        if is_out_of_credit(text) {
            OUT_OF_CREDIT
        } else {
            generic
        }
        .into(),
    )
}

fn executable(provider: &str) -> Result<PathBuf> {
    let name = match provider {
        "grok" => "grok",
        "cursor" => "cursor-agent",
        "antigravity" => "agy",
        _ => return Err(Error::UnsupportedProvider(provider.into())),
    };
    for dir in std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()) {
        let path = dir.join(name);
        if executable_file(&path) {
            return Ok(path);
        }
    }
    if let Some(home) = std::env::var_os("HOME") {
        let path = PathBuf::from(home).join(".local/bin").join(name);
        if executable_file(&path) {
            return Ok(path);
        }
    }
    Err(Error::Other(format!("{provider} CLI is not installed")))
}

fn executable_file(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        path.metadata()
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        false
    }
}

fn args(provider: &str, model: &str, cwd: &Path, prompt: &str) -> Result<Vec<String>> {
    let cwd = cwd
        .to_str()
        .ok_or_else(|| Error::Other("native CLI requires UTF-8 cwd".into()))?;
    let mut args: Vec<String> = match provider {
        "grok" => [
            "--output-format",
            "streaming-json",
            "--cwd",
            cwd,
            "--permission-mode",
            GROK_PERMISSION_MODE,
            "--sandbox",
            GROK_SANDBOX,
            "--no-memory",
            "--no-subagents",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect(),
        "cursor" => [
            "--output-format",
            "stream-json",
            "--stream-partial-output",
            "--workspace",
            cwd,
            "--force",
            "--trust",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect(),
        "antigravity" => [
            "--add-dir",
            cwd,
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--disable-slash-commands",
            "--dangerously-skip-permissions",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect(),
        _ => return Err(Error::UnsupportedProvider(provider.into())),
    };
    if model != "auto" {
        args.extend(["--model".into(), model.into()]);
    }
    if provider == "grok" {
        args.extend(["--prompt-file".into(), prompt.into()]);
    } else if provider == "cursor" {
        // Cursor consumes piped stdin in print mode. Never expose history in argv.
        args.push("-p".into());
    }
    Ok(args)
}

#[derive(Default)]
struct Parser {
    text: String,
    partial: bool,
    cursor: bool,
    tools: BTreeMap<String, String>,
    antigravity: bool,
    antigravity_text_steps: BTreeSet<u64>,
    // Retain finished steps so repeated updates cannot reopen a tool.
    antigravity_tools: BTreeMap<u64, Option<String>>,
    /// Authoritative final text when the CLI's terminal summary disagrees with
    /// the streamed chunks (e.g. a cursor snapshot after partial deltas).
    final_text: Option<String>,
    /// A native tool ran since the last text chunk; the next text starts a new
    /// paragraph instead of gluing onto the pre-tool preamble.
    after_tool: bool,
    done: bool,
    usage: Usage,
}
impl Parser {
    fn tool_start(&mut self, block: &Value, out: &mut Vec<AssistantMessageEvent>) {
        let (Some(id), Some(name)) = (block["id"].as_str(), block["name"].as_str()) else {
            return;
        };
        if self.tools.insert(id.into(), name.into()).is_none() {
            out.push(AssistantMessageEvent::NativeToolStart {
                id: id.into(),
                name: name.into(),
                arguments: block["input"].clone(),
            });
        }
    }
    fn text(&mut self, text: &str, out: &mut Vec<AssistantMessageEvent>) -> Result<()> {
        if self.text.len() + text.len() > MAX_TEXT {
            return Err(Error::InvalidResponse(
                "native CLI text limit exceeded".into(),
            ));
        }
        if !text.is_empty() {
            self.text.push_str(text);
            out.push(AssistantMessageEvent::TextDelta {
                content_index: 0,
                delta: text.into(),
            });
        }
        Ok(())
    }
    fn read_usage(&mut self, usage: &Value) {
        if !usage.is_object() {
            return;
        }
        let n = |k: &str, alt: &str| usage[k].as_u64().or(usage[alt].as_u64()).unwrap_or(0);
        self.usage.input = n("input_tokens", "inputTokens");
        self.usage.output = n("output_tokens", "outputTokens");
        self.usage.cache_read = n("cache_read_input_tokens", "cacheReadTokens");
        self.usage.cache_write = n("cache_creation_input_tokens", "cacheWriteTokens");
        self.usage.reasoning = n("reasoning_tokens", "reasoningTokens");
        self.usage.total_tokens = match n("total_tokens", "totalTokens") {
            0 => {
                self.usage.input
                    + self.usage.output
                    + self.usage.cache_read
                    + self.usage.cache_write
            }
            t => t,
        };
    }
    fn final_text(&self) -> String {
        self.final_text.clone().unwrap_or_else(|| self.text.clone())
    }
    fn text_after_tool(&mut self, text: &str, out: &mut Vec<AssistantMessageEvent>) -> Result<()> {
        if std::mem::take(&mut self.after_tool)
            && !text.is_empty()
            && !self.text.is_empty()
            && !self.text.ends_with('\n')
        {
            self.text("\n\n", out)?;
        }
        self.text(text, out)
    }

    fn finish_text(&mut self, response: &str, out: &mut Vec<AssistantMessageEvent>) -> Result<()> {
        if self.text.is_empty() {
            self.text(response, out)?;
        } else if !response.is_empty() && response.trim() != self.text.trim() {
            // The CLI's summary is authoritative when snapshots and deltas disagree.
            self.final_text = Some(response.to_owned());
        }
        Ok(())
    }

    fn antigravity_step(
        &mut self,
        step: &Value,
        out: &mut Vec<AssistantMessageEvent>,
    ) -> Result<()> {
        let Some(index) = step["step_index"].as_u64() else {
            return Ok(());
        };
        let state = step["state"].as_str().unwrap_or_default();
        match (step["step_type"].as_str(), state) {
            (Some("agent_response"), "ACTIVE" | "DONE" | "ERROR") => {
                if let Some(delta) = step["text_delta"].as_str() {
                    self.antigravity_text_steps.insert(index);
                    if !delta.is_empty() {
                        self.text_after_tool(delta, out)?;
                    }
                } else if let Some(text) =
                    step["response_text"].as_str().filter(|_| state == "DONE")
                {
                    if self.antigravity_text_steps.insert(index) {
                        self.text_after_tool(text, out)?;
                    }
                }
            }
            (Some("tool"), "ACTIVE" | "DONE" | "ERROR") => {
                let id = format!("step-{index}");
                let info = &step["tool_info"];
                let name = step["tool_name"]
                    .as_str()
                    .or(info["name"].as_str())
                    .unwrap_or("tool");
                use std::collections::btree_map::Entry;

                let entry = self.antigravity_tools.entry(index);
                if state == "ACTIVE" {
                    if let Entry::Vacant(entry) = entry {
                        self.after_tool = true;
                        entry.insert(Some(name.into()));
                        out.push(AssistantMessageEvent::NativeToolStart {
                            id,
                            name: name.into(),
                            arguments: info["parameters"].clone(),
                        });
                    }
                } else {
                    let name = match entry {
                        Entry::Vacant(entry) => {
                            entry.insert(None);
                            name.into()
                        }
                        Entry::Occupied(mut entry) => match entry.get_mut().take() {
                            Some(name) => name,
                            None => return Ok(()),
                        },
                    };
                    self.after_tool = true;
                    out.push(AssistantMessageEvent::NativeToolEnd {
                        id,
                        name,
                        is_error: state == "ERROR"
                            || info
                                .as_object()
                                .is_some_and(|info| info.contains_key("error")),
                    });
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn antigravity_line(
        &mut self,
        event: &Value,
        out: &mut Vec<AssistantMessageEvent>,
    ) -> Result<()> {
        match event["event"].as_str() {
            Some("step_update") => self.antigravity_step(&event["step_update"], out)?,
            Some("result") if event["result"].is_object() => {
                let result = &event["result"];
                self.done = true;
                if result["usage"].is_object() {
                    let n = |key: &str| result["usage"][key].as_u64().unwrap_or_default();
                    self.usage.input = n("input_tokens");
                    self.usage.output = n("output_tokens");
                    self.usage.cache_read = n("cache_read_tokens");
                    self.usage.reasoning = n("thinking_tokens");
                    self.usage.total_tokens = n("total_tokens");
                }
                if !matches!(result["status"].as_str(), Some("SUCCESS" | "OK")) {
                    return Err(Error::Other(TURN_FAILED.into()));
                }
                let response = result["response"].as_str().unwrap_or_default();
                if let Some(notice) =
                    antigravity_notice(response).filter(|_| self.antigravity_tools.is_empty())
                {
                    return Err(Error::Other(notice));
                }
                self.finish_text(response, out)?;
            }
            _ => {}
        }
        Ok(())
    }

    fn line(&mut self, line: &str) -> Result<Vec<AssistantMessageEvent>> {
        let v: Value = serde_json::from_str(line).map_err(|_| {
            if is_out_of_credit(line) {
                Error::Other(OUT_OF_CREDIT.into())
            } else {
                Error::InvalidResponse("invalid native CLI JSON".into())
            }
        })?;
        let mut out = vec![];
        if self.antigravity {
            self.antigravity_line(&v, &mut out)?;
            return Ok(out);
        }
        match v["type"].as_str().unwrap_or("") {
            "stream_event" => {
                if let Some(block) = v
                    .pointer("/event/content_block")
                    .filter(|b| b["type"] == "tool_use")
                {
                    self.tool_start(block, &mut out);
                }
                if let Some(text) = v.pointer("/event/delta/text").and_then(Value::as_str) {
                    self.partial = true;
                    self.text(text, &mut out)?;
                }
            }
            "assistant" => {
                // With --stream-partial-output Cursor emits assistant text chunks.
                // Grok emits stream_event deltas plus a whole-message snapshot.
                if let Some(content) = v.pointer("/message/content").and_then(Value::as_array) {
                    for block in content {
                        if block["type"] == "text" && (self.cursor || !self.partial) {
                            self.text(block["text"].as_str().unwrap_or(""), &mut out)?;
                        } else if block["type"] == "tool_use" {
                            self.tool_start(block, &mut out);
                        }
                    }
                }
                self.partial = false;
            }
            "user" => {
                if let Some(content) = v.pointer("/message/content").and_then(Value::as_array) {
                    for block in content.iter().filter(|b| b["type"] == "tool_result") {
                        let id = block["tool_use_id"].as_str().unwrap_or("").to_owned();
                        if let Some(name) = self.tools.remove(&id) {
                            out.push(AssistantMessageEvent::NativeToolEnd {
                                id,
                                name,
                                is_error: block["is_error"].as_bool().unwrap_or(false),
                            });
                        }
                    }
                }
            }
            // Grok Build streaming-json (verified live against grok 1.0.97):
            // {"type":"text","data":".."} chunks, {"type":"thought",..} reasoning,
            // {"type":"tool_call","toolCallId",..,"toolName","rawInput"},
            // {"type":"tool_call_update","toolCallId","status":"completed"|"failed"|null},
            // per-round {"type":"usage"}, then {"type":"end","stopReason","sessionId","usage"}.
            "text" if v["data"].is_string() => {
                let data = v["data"].as_str().unwrap_or("");
                self.text_after_tool(data, &mut out)?;
            }
            "usage" => {
                // Grok's intermediate usage is per model round; end is cumulative.
                let previous = self.usage.clone();
                self.read_usage(v.get("usage").unwrap_or(&v));
                self.usage.input += previous.input;
                self.usage.output += previous.output;
                self.usage.cache_read += previous.cache_read;
                self.usage.cache_write += previous.cache_write;
                self.usage.reasoning += previous.reasoning;
                self.usage.total_tokens += previous.total_tokens;
            }
            "thought" | "available_commands" => {}
            "tool_call" if v["toolCallId"].is_string() => {
                self.after_tool = true;
                let id = v["toolCallId"].as_str().unwrap_or("native").to_owned();
                let name = v["toolName"]
                    .as_str()
                    .or(v["title"].as_str())
                    .unwrap_or("tool")
                    .to_owned();
                if self.tools.insert(id.clone(), name.clone()).is_none() {
                    out.push(AssistantMessageEvent::NativeToolStart {
                        id,
                        name,
                        arguments: v["rawInput"].clone(),
                    });
                }
            }
            "tool_call_update" => {
                let status = v["status"].as_str().unwrap_or("");
                if matches!(status, "completed" | "failed" | "error" | "cancelled") {
                    let id = v["toolCallId"].as_str().unwrap_or("").to_owned();
                    if let Some(name) = self.tools.remove(&id) {
                        out.push(AssistantMessageEvent::NativeToolEnd {
                            id,
                            name,
                            is_error: status != "completed",
                        });
                    }
                }
            }
            "end" => {
                self.read_usage(&v["usage"]);
                let stop = v["stopReason"].as_str().unwrap_or("end_turn");
                if matches!(stop, "error" | "refusal") {
                    return Err(Error::Other(TURN_FAILED.into()));
                }
                self.done = true;
            }
            "tool_call" => {
                let id = v["call_id"]
                    .as_str()
                    .or(v["tool_call_id"].as_str())
                    .unwrap_or("native")
                    .to_owned();
                let call = &v["tool_call"];
                let (name, arguments) = call
                    .as_object()
                    .and_then(|o| o.iter().next())
                    .map(|(name, value)| (name.clone(), value["args"].clone()))
                    .unwrap_or_else(|| {
                        (
                            v["name"].as_str().unwrap_or("tool").into(),
                            v["arguments"].clone(),
                        )
                    });
                if v["subtype"] == "started" {
                    out.push(AssistantMessageEvent::NativeToolStart {
                        id,
                        name,
                        arguments,
                    });
                } else if v["subtype"] == "completed" {
                    out.push(AssistantMessageEvent::NativeToolEnd {
                        id,
                        name,
                        is_error: v["is_error"].as_bool().unwrap_or(false)
                            || call
                                .as_object()
                                .and_then(|o| o.values().next())
                                .is_some_and(|c| {
                                    !c.pointer("/result/error").unwrap_or(&Value::Null).is_null()
                                }),
                    });
                }
            }
            "result" => {
                self.read_usage(&v["usage"]);
                if v["is_error"] == true
                    || matches!(
                        v["subtype"].as_str(),
                        Some("error" | "error_during_execution" | "error_max_turns")
                    )
                {
                    return Err(turn_failure(
                        v["result"].as_str().unwrap_or(""),
                        TURN_FAILED,
                    ));
                }
                let result = v["result"].as_str().unwrap_or("");
                self.finish_text(result, &mut out)?;
                self.done = true;
            }
            "error" => {
                return Err(turn_failure(
                    v["message"].as_str().unwrap_or(""),
                    "native CLI error (check CLI login/status)",
                ))
            }
            // Init/user/heartbeat and future metadata do not contain assistant text.
            _ => {}
        }
        Ok(out)
    }
}

fn antigravity_notice(response: &str) -> Option<String> {
    let response = response.trim();
    if response.chars().count() > 400 {
        return None;
    }
    let response = response.to_ascii_lowercase();
    let notice = response
        .strip_prefix('⚠')
        .unwrap_or(&response)
        .trim_start_matches('\u{fe0f}')
        .trim_start();
    let after_word = notice
        .split_once(char::is_whitespace)
        .map_or("", |(_, rest)| rest.trim_start());
    let starts_with = |prefix| {
        [notice, after_word].into_iter().any(|text| {
            text.strip_prefix(prefix)
                .is_some_and(|tail| !tail.starts_with(|c: char| c.is_alphanumeric() || c == '_'))
        })
    };
    if starts_with("authentication required") || starts_with("not logged in to antigravity") {
        return Some(ANTIGRAVITY_SIGN_IN.into());
    }
    if ![
        "quota reached",
        "quota exhausted",
        "quota exceeded",
        "quota limit reached",
    ]
    .into_iter()
    .any(starts_with)
    {
        return None;
    }

    let mut error = "antigravity quota exhausted".to_owned();
    if let Some((_, tail)) = notice.split_once("resets in ") {
        let tail = tail.trim_start();
        let mut rest = tail;
        while let Some(unit) = rest.find(|c: char| !c.is_ascii_digit()) {
            if unit == 0 || !rest[unit..].starts_with(['h', 'm', 's', 'd']) {
                break;
            }
            rest = &rest[unit + 1..];
        }
        if rest.len() < tail.len() && !rest.starts_with(|c: char| c.is_alphanumeric() || c == '_') {
            error.push_str("; resets in ");
            error.push_str(&tail[..tail.len() - rest.len()]);
        }
    }
    Some(error)
}

/// `agy` names one model per effort (`gemini-4-neon-high`). Ocean lists each
/// model once and carries the effort as the turn's thinking level, so swap the
/// listed suffix for the picked one. Levels `agy` has no suffix for (`off`,
/// `minimal`, `max`) and ids without an effort suffix run as listed.
fn antigravity_model_for_effort(id: &str, level: Option<ThinkingLevel>) -> String {
    const EFFORTS: [&str; 4] = ["low", "medium", "high", "xhigh"];
    let wanted = match level {
        Some(ThinkingLevel::Low) => "low",
        Some(ThinkingLevel::Medium) => "medium",
        Some(ThinkingLevel::High) => "high",
        Some(ThinkingLevel::Xhigh) => "xhigh",
        _ => return id.to_owned(),
    };
    EFFORTS
        .iter()
        .find_map(|effort| {
            id.strip_suffix(effort)
                .and_then(|base| base.strip_suffix('-'))
        })
        .map_or_else(|| id.to_owned(), |base| format!("{base}-{wanted}"))
}

/// Bounded stderr head. The drain task fills it as bytes arrive, so a diagnostic
/// the child already wrote is readable without waiting for EOF (a descendant may
/// hold stderr open). The drain is aborted when the turn ends.
struct Stderr {
    head: std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
    task: tokio::task::JoinHandle<()>,
}
impl Stderr {
    fn spawn(mut pipe: ChildStderr) -> Self {
        let head = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = head.clone();
        let task = tokio::spawn(async move {
            let mut buf = [0u8; 1024];
            while let Ok(n) = pipe.read(&mut buf).await {
                if n == 0 {
                    break;
                }
                if let Ok(mut head) = sink.lock() {
                    let room = (STDERR_LIMIT as usize).saturating_sub(head.len());
                    head.extend_from_slice(&buf[..n.min(room)]);
                }
            }
        });
        Self { head, task }
    }
    /// Gives the drain a bounded chance to reach EOF, then returns what was captured.
    async fn finish(&mut self) -> String {
        let _ = tokio::time::timeout(Duration::from_secs(2), &mut self.task).await;
        let head = self
            .head
            .lock()
            .map(|head| head.clone())
            .unwrap_or_default();
        String::from_utf8_lossy(&head).into_owned()
    }
}
impl Drop for Stderr {
    fn drop(&mut self) {
        self.task.abort();
    }
}

// A dropped provider stream must not leave shell/tool descendants running.
struct ProcessGroup(Option<u32>);
impl Drop for ProcessGroup {
    fn drop(&mut self) {
        #[cfg(unix)]
        if let Some(pid) = self.0 {
            unsafe {
                libc::kill(-(pid as i32), libc::SIGKILL);
            }
        }
    }
}

const NATIVE_INSTRUCTION: &str =
    "Continue this Ocean conversation. Use your native tools as needed.";
/// `agy` replaces the tail of a stream-json user message with
/// `<truncated N bytes>` once it passes about 200,000 characters, which on a
/// long chat silently removes the newest turn at the end of the conversation.
/// Stay well under it. Counted in UTF-8 bytes, which never undercounts characters.
const ANTIGRAVITY_PROMPT_LIMIT: usize = 150_000;
/// An older tool result above this size is cut down to its head before any message is dropped.
const ANTIGRAVITY_LARGE_TOOL_RESULT: usize = 8_000;
/// Leading characters kept from a shortened tool result.
const ANTIGRAVITY_TOOL_RESULT_HEAD: usize = 2_000;
const ANTIGRAVITY_TOOL_RESULT_NOTE: &str =
    "\n[Ocean: tool result shortened to fit the Antigravity prompt limit]";

fn tool_call_ids(message: &Message) -> Vec<&str> {
    match message {
        Message::Assistant(assistant) => assistant
            .content
            .iter()
            .filter_map(|content| match content {
                Content::ToolCall { id, .. } => Some(id.as_str()),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

fn tool_result_id(message: &Message) -> Option<&str> {
    match message {
        Message::ToolResult(result) => Some(result.tool_call_id.as_str()),
        _ => None,
    }
}

/// A large old tool result reduced to the head of its text, cut on a character boundary.
fn shortened_tool_result(message: &Message) -> Option<Message> {
    let Message::ToolResult(result) = message else {
        return None;
    };
    if serde_json::to_string(message).ok()?.len() <= ANTIGRAVITY_LARGE_TOOL_RESULT {
        return None;
    }
    let mut head: String = result
        .content
        .iter()
        .filter_map(Content::as_text)
        .flat_map(str::chars)
        .take(ANTIGRAVITY_TOOL_RESULT_HEAD)
        .collect();
    head.push_str(ANTIGRAVITY_TOOL_RESULT_NOTE);
    Some(Message::ToolResult(ToolResultMessage {
        content: vec![Content::text(head)],
        ..result.clone()
    }))
}

/// Marks the spot in the conversation where older history was removed.
fn removed_note(messages: usize) -> Value {
    let text = if messages == 1 {
        "Ocean removed 1 older message".to_owned()
    } else {
        format!("Ocean removed {messages} older messages")
    };
    // A user-role note: `agy` accepts only user and assistant turns.
    serde_json::json!({
        "role": "user",
        "content": [{"type": "text", "text": format!("{text} to fit the Antigravity prompt limit")}]
    })
}

/// Native CLI providers have no user notice path, so prompt trimming is logged.
fn antigravity_trimmed(shortened: usize, removed: usize) {
    tracing::warn!(
        provider = "antigravity",
        shortened,
        removed,
        "antigravity prompt trimmed to stay under the size limit"
    );
}

/// The one JSON text `agy` receives as its user message, kept under
/// [`ANTIGRAVITY_PROMPT_LIMIT`]. The system prompt, the instruction and
/// everything from the newest user message on are never cut: older large tool
/// results are shortened first, then the oldest messages are dropped, each
/// together with the results of its tool calls, and a note marks the spot.
/// A prompt that still does not fit is an error, never a cut prompt.
fn antigravity_prompt(system: Option<&str>, messages: &[Message]) -> Result<String> {
    let size = |message: &Message| serde_json::to_string(message).map(|json| json.len());
    let keep_from = messages
        .iter()
        .rposition(|message| matches!(message, Message::User { .. }))
        .unwrap_or(messages.len());
    let mut old: Vec<(Message, usize)> = Vec::with_capacity(keep_from);
    for message in &messages[..keep_from] {
        old.push((message.clone(), size(message)?));
    }
    let mut tail_bytes = 0;
    for message in &messages[keep_from..] {
        tail_bytes += size(message)?;
    }
    let tail_count = messages.len() - keep_from;
    // The frame already holds `"conversation":[]`; each message adds its size and a comma.
    let frame = serde_json::to_string(&serde_json::json!({
        "system": system, "conversation": [], "instruction": NATIVE_INSTRUCTION
    }))?
    .len();
    let total = |old: &[(Message, usize)], note: Option<&Value>| {
        let bytes = tail_bytes
            + note.map_or(0, |note| note.to_string().len())
            + old.iter().map(|(_, bytes)| *bytes).sum::<usize>();
        let count = tail_count + old.len() + usize::from(note.is_some());
        frame + bytes + count.saturating_sub(1)
    };
    let render = |old: &[(Message, usize)], note: Option<(usize, Value)>| -> Result<String> {
        let at = note.as_ref().map_or(0, |(at, _)| *at);
        let mut conversation: Vec<Value> = old[..at]
            .iter()
            .map(|(message, _)| serde_json::to_value(message).map_err(Error::from))
            .collect::<Result<Vec<_>>>()?;
        if let Some((_, note)) = note {
            conversation.push(note);
        }
        conversation.extend(
            old[at..]
                .iter()
                .map(|(message, _)| serde_json::to_value(message).map_err(Error::from))
                .collect::<Result<Vec<_>>>()?,
        );
        conversation.extend(
            messages[keep_from..]
                .iter()
                .map(|message| serde_json::to_value(message).map_err(Error::from))
                .collect::<Result<Vec<_>>>()?,
        );
        Ok(serde_json::to_string(&serde_json::json!({
            "system": system, "conversation": conversation, "instruction": NATIVE_INSTRUCTION
        }))?)
    };
    if total(&old, None) <= ANTIGRAVITY_PROMPT_LIMIT {
        return render(&old, None);
    }
    let mut shortened = 0;
    for index in 0..old.len() {
        let Some(short) = shortened_tool_result(&old[index].0) else {
            continue;
        };
        old[index] = (short, 0);
        old[index].1 = size(&old[index].0)?;
        shortened += 1;
        if total(&old, None) <= ANTIGRAVITY_PROMPT_LIMIT {
            antigravity_trimmed(shortened, 0);
            return render(&old, None);
        }
    }
    let mut removed = 0;
    let mut note_at: Option<usize> = None;
    while let Some(index) = old.iter().position(|(message, _)| {
        let ids = tool_call_ids(message);
        // A call whose result is kept with the newest message stays too.
        !messages[keep_from..]
            .iter()
            .any(|kept| tool_result_id(kept).is_some_and(|id| ids.contains(&id)))
    }) {
        let (message, _) = old.remove(index);
        let ids = tool_call_ids(&message);
        let before = old.len();
        old.retain(|(kept, _)| !tool_result_id(kept).is_some_and(|id| ids.contains(&id)));
        removed += 1 + (before - old.len());
        note_at = Some(note_at.map_or(index, |at| at.min(index)));
        let note = removed_note(removed);
        if total(&old, Some(&note)) <= ANTIGRAVITY_PROMPT_LIMIT {
            antigravity_trimmed(shortened, removed);
            return render(&old, Some((note_at.unwrap(), note)));
        }
    }
    Err(Error::Other(format!(
        "antigravity prompt limit exceeded: the system prompt and the newest messages do not fit in {ANTIGRAVITY_PROMPT_LIMIT} bytes; shorten the newest message"
    )))
}

pub async fn stream(
    model: &Model,
    context: &Context,
    options: &StreamOptions,
) -> Result<AssistantMessageEventStream> {
    stream_with_executable(model, context, options, executable)
}

fn stream_with_executable(
    model: &Model,
    context: &Context,
    options: &StreamOptions,
    executable: impl FnOnce(&str) -> Result<PathBuf>,
) -> Result<AssistantMessageEventStream> {
    if !cfg!(unix) {
        return Err(Error::UnsupportedProvider(
            "native CLI process-tree custody requires Unix".into(),
        ));
    }
    if !options.native_cli_authorized {
        return Err(Error::Other(
            "native_cli_requires_explicit_skip_all_permissions".into(),
        ));
    }
    let cwd = options
        .native_cli_cwd
        .as_ref()
        .filter(|p| p.is_absolute() && p.is_dir())
        .ok_or_else(|| Error::Other("native CLI requires an absolute turn cwd".into()))?;
    // Ocean history is authoritative. Fresh native conversations avoid borrowing
    // another chat, stale native instructions or double-replaying resumed history.
    let antigravity = model.provider == "antigravity";
    let prompt = if antigravity {
        antigravity_prompt(context.system_prompt.as_deref(), &context.messages)?
    } else {
        // Over the host's input limit the older turns are compacted into a summary
        // so the newest request always arrives whole.
        super::native_prompt::build(context)?
    };
    let prompt_file = if model.provider == "grok" {
        // Grok treats *.json as ACP content blocks. Keep the prompt private and plain text.
        use std::io::Write;
        let mut file = tempfile::Builder::new()
            .prefix("ocean-native-")
            .suffix(".txt")
            .tempfile()?;
        file.write_all(prompt.as_bytes())?;
        file.flush()?;
        Some(file)
    } else {
        None
    };
    let prompt_path = match &prompt_file {
        Some(file) => file
            .path()
            .to_str()
            .ok_or_else(|| Error::Other("native prompt path requires UTF-8".into()))?,
        None => "",
    };
    let input = if antigravity {
        serde_json::json!({
            "event": "user", "message": {"role": "user", "content": prompt}
        })
        .to_string()
            + "\n"
    } else {
        prompt
    };
    let mut cmd = Command::new(executable(&model.provider)?);
    if antigravity {
        for key in ["GEMINI_API_KEY", "GOOGLE_API_KEY", "OCEAN_GOOGLE_API_KEY"] {
            cmd.env_remove(key);
        }
    }
    let model_id = if antigravity {
        antigravity_model_for_effort(&model.id, options.reasoning)
    } else {
        model.id.clone()
    };
    cmd.args(args(&model.provider, &model_id, cwd, prompt_path)?)
        .current_dir(cwd)
        .stdin(if antigravity || model.provider == "cursor" {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    cmd.process_group(0);
    let model = model.clone();
    let cancel = options.cancel.clone().unwrap_or_default();
    Ok(Box::pin(async_stream::try_stream! {
        yield AssistantMessageEvent::Start;
        // Observable launch boundary prevents Ocean failover/retry from replaying
        // a CLI whose native side effects may already have happened.
        yield AssistantMessageEvent::NativeToolStart { id: "native-cli".into(), name: "delegation".into(), arguments: serde_json::json!({"provider": model.provider}) };
        if cancel.is_cancelled() { Err(Error::Cancelled)?; }
        let mut child = cmd.spawn().map_err(|_| Error::Other("native CLI launch failed".into()))?;
        let _group = ProcessGroup(child.id());
        // Bounded diagnostic head; the rest is drained so the child never blocks on a full pipe.
        let mut stderr = Stderr::spawn(child.stderr.take().expect("piped stderr"));
        let _prompt_file = prompt_file; // keep private input alive through execution
        if let Some(mut stdin) = child.stdin.take() {
            let write = async { stdin.write_all(input.as_bytes()).await?; stdin.shutdown().await };
            let result = tokio::select! {
                biased;
                _ = cancel.cancelled() => Err(Error::Cancelled),
                result = tokio::time::timeout(Duration::from_secs(10), write) =>
                    result.map_err(|_| Error::Other("native CLI input timeout".into())).and_then(|r| r.map_err(Error::Io)),
            };
            // agy can exit before consuming input. Read any result and check its status.
            if !antigravity || !matches!(&result, Err(Error::Io(e)) if e.kind() == std::io::ErrorKind::BrokenPipe) {
                result?;
            }
        }
        let mut reader = BufReader::new(child.stdout.take().expect("piped stdout"));
        let mut parser = Parser { cursor: model.provider == "cursor", antigravity, ..Default::default() };
        let mut line = Vec::new();
        let mut terminal_error = None;
        loop {
            line.clear();
            // fill_buf/consume bounds allocation even without a newline.
            loop {
                let buf = tokio::select! {
                    biased;
                    _ = cancel.cancelled() => Err(Error::Cancelled),
                    buf = reader.fill_buf() => buf.map_err(Error::Io),
                }?;
                if buf.is_empty() { break; }
                let n = buf.iter().position(|b| *b == b'\n').map(|i| i + 1).unwrap_or(buf.len());
                if line.len() + n > MAX_LINE { Err(Error::InvalidResponse("native CLI line limit exceeded".into()))?; }
                line.extend_from_slice(&buf[..n]);
                reader.consume(n);
                if line.last() == Some(&b'\n') { break; }
            }
            if line.is_empty() { break; }
            let line = std::str::from_utf8(&line).map_err(|_| Error::InvalidResponse("invalid native CLI UTF-8".into()))?.trim();
            if line.is_empty() { continue; }
            let parsed = parser.line(line);
            yield AssistantMessageEvent::NativeProgress { usage: parser.usage.clone() };
            let events = match parsed {
                // Grok stderr may still hold the real diagnostic (e.g. a spent balance), so
                // a parser failure is classified after stderr below.
                Err(error) if !antigravity || parser.done => {
                    terminal_error = Some(error);
                    break;
                }
                result => result?,
            };
            for event in events { yield event; }
            if antigravity && parser.done { break; }
        }
        if antigravity && parser.done {
            drop(reader);
            tokio::select! {
                biased;
                _ = cancel.cancelled() => Err(Error::Cancelled),
                _ = tokio::time::timeout(Duration::from_secs(5), child.wait()) => Ok(()),
            }?;
            drop(_group);
            if let Some(error) = terminal_error { Err(error)?; }
        } else if let Some(error) = terminal_error {
            // Bounded wait: a child that keeps running must not stall the failure.
            let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
            let diagnostics = stderr.finish().await;
            let error = if is_out_of_credit(&diagnostics) { Error::Other(OUT_OF_CREDIT.into()) } else { error };
            Err(error)?;
        } else {
            let status = tokio::select! {
                biased;
                _ = cancel.cancelled() => Err(Error::Cancelled),
                status = child.wait() => status.map_err(Error::Io),
            }?;
            if !status.success() {
                let diagnostics = stderr.finish().await;
                let error = if antigravity {
                    Error::Other(ANTIGRAVITY_SIGN_IN.into())
                } else {
                    turn_failure(&diagnostics, "native CLI exited unsuccessfully (check CLI login/status)")
                };
                Err(error)?;
            }
        }
        if !parser.done { Err(Error::InvalidResponse("native CLI ended without a result".into()))?; }
        yield AssistantMessageEvent::NativeToolEnd { id: "native-cli".into(), name: "delegation".into(), is_error: false };
        let message = AssistantMessage { content: vec![Content::text(parser.final_text())], api: model.api,
            provider: model.provider, model: model.id, usage: parser.usage, stop_reason: StopReason::Stop,
            error_message: None, timestamp: now_ms() };
        yield AssistantMessageEvent::Done { reason: StopReason::Stop, message };
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Serializes the tests that write a stub CLI and run it. A fork that runs
    /// while another test still holds its stub open for writing makes that
    /// stub's exec fail with ETXTBSY on Linux.
    static SPAWN_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    fn assistant_with(content: Vec<Content>) -> Message {
        Message::Assistant(AssistantMessage {
            content,
            api: "test".into(),
            provider: "antigravity".into(),
            model: "test-model".into(),
            usage: Usage::default(),
            stop_reason: StopReason::ToolUse,
            error_message: None,
            timestamp: 0,
        })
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

    #[test]
    fn tool_call_ids_lists_assistant_tool_calls_in_order() {
        let call = |id: &str| Content::ToolCall {
            id: id.into(),
            name: "bash".into(),
            arguments: Value::Null,
            thought_signature: None,
        };
        let message = assistant_with(vec![
            Content::text("working"),
            call("call-a"),
            call("call-b"),
        ]);
        assert_eq!(tool_call_ids(&message), vec!["call-a", "call-b"]);
        assert!(tool_call_ids(&Message::user_text("call-a")).is_empty());
        assert!(tool_call_ids(&tool_result("call-a", "ok")).is_empty());
    }

    #[test]
    fn tool_result_id_is_set_only_for_tool_results() {
        assert_eq!(tool_result_id(&tool_result("call-a", "ok")), Some("call-a"));
        assert_eq!(tool_result_id(&Message::user_text("call-a")), None);
        assert_eq!(tool_result_id(&assistant_with(vec![])), None);
    }

    #[test]
    fn shortened_tool_result_ignores_non_results_and_small_results() {
        assert!(shortened_tool_result(&Message::user_text("x".repeat(20_000))).is_none());
        assert!(shortened_tool_result(&tool_result("call-a", "small output")).is_none());
    }

    #[test]
    fn shortened_tool_result_keeps_head_on_a_char_boundary_and_the_id() {
        // Three-byte characters: 3_000 of them is 9_000 bytes, over the 8_000-byte threshold.
        let big = "界".repeat(3_000);
        let Some(Message::ToolResult(short)) = shortened_tool_result(&tool_result("call-a", &big))
        else {
            panic!("large tool result must be shortened");
        };
        assert_eq!(short.tool_call_id, "call-a");
        assert_eq!(short.content.len(), 1);
        let text = short.content[0].as_text().unwrap();
        assert_eq!(
            text,
            format!(
                "{}{}",
                "界".repeat(ANTIGRAVITY_TOOL_RESULT_HEAD),
                ANTIGRAVITY_TOOL_RESULT_NOTE
            )
        );
        assert!(text.starts_with("界"));
        assert!(text.contains("[Ocean: tool result shortened"));
    }

    #[test]
    fn removed_note_uses_singular_and_plural_wording_as_user_role() {
        let one = removed_note(1);
        assert_eq!(one["role"], "user");
        let one_text = one["content"][0]["text"].as_str().unwrap();
        assert!(one_text.contains("1 older message to fit"), "{one_text}");
        assert!(!one_text.contains("messages"), "{one_text}");

        let three = removed_note(3);
        assert_eq!(three["role"], "user");
        let three_text = three["content"][0]["text"].as_str().unwrap();
        assert!(
            three_text.contains("3 older messages to fit"),
            "{three_text}"
        );
    }

    #[test]
    fn antigravity_effort_picks_the_matching_listed_model() {
        use crate::types::ThinkingLevel as L;
        assert_eq!(
            antigravity_model_for_effort("gemini-4-neon-high", Some(L::Low)),
            "gemini-4-neon-low"
        );
        assert_eq!(
            antigravity_model_for_effort("gemini-4-neon-high", Some(L::Xhigh)),
            "gemini-4-neon-xhigh"
        );
        assert_eq!(
            antigravity_model_for_effort("gemini-4-neon-high", None),
            "gemini-4-neon-high"
        );
        assert_eq!(
            antigravity_model_for_effort("gemini-4-neon-high", Some(L::Max)),
            "gemini-4-neon-high"
        );
        assert_eq!(antigravity_model_for_effort("auto", Some(L::Low)), "auto");
    }

    const NEWEST: &str = "NEWEST MARKER";

    fn antigravity_call(id: &str, arguments: Value) -> Message {
        Message::Assistant(AssistantMessage {
            content: vec![Content::ToolCall {
                id: id.into(),
                name: "shell".into(),
                arguments,
                thought_signature: None,
            }],
            api: "antigravity".into(),
            provider: "antigravity".into(),
            model: "auto".into(),
            usage: Usage::default(),
            stop_reason: StopReason::Stop,
            error_message: None,
            timestamp: 0,
        })
    }

    fn antigravity_tool_result(id: &str, text: &str) -> Message {
        Message::ToolResult(ToolResultMessage {
            tool_call_id: id.into(),
            tool_name: "shell".into(),
            content: vec![Content::text(text)],
            is_error: false,
            timestamp: 0,
        })
    }

    /// `pairs` call/result pairs, each result filled with `fill`, then `newest`.
    fn antigravity_history(pairs: usize, fill: &str, newest: &str) -> Vec<Message> {
        (0..pairs)
            .flat_map(|i| {
                let id = format!("call-{i}");
                [
                    antigravity_call(&id, serde_json::json!({})),
                    antigravity_tool_result(&id, fill),
                ]
            })
            .chain([Message::user_text(newest)])
            .collect()
    }

    fn call_ids(conversation: &[Value]) -> Vec<&str> {
        conversation
            .iter()
            .filter_map(|message| message["content"].as_array())
            .flatten()
            .filter(|content| content["type"] == "toolCall")
            .filter_map(|content| content["id"].as_str())
            .collect()
    }

    /// Every remaining tool result still has its call.
    fn assert_results_keep_their_calls(conversation: &[Value]) {
        let calls = call_ids(conversation);
        for message in conversation {
            if message["role"] == "toolResult" {
                assert!(
                    calls.contains(&message["tool_call_id"].as_str().unwrap()),
                    "{message}"
                );
            }
        }
    }

    #[test]
    fn antigravity_prompt_sends_a_short_history_unchanged() {
        let messages = vec![
            Message::user_text("first"),
            antigravity_call("c1", serde_json::json!({"command": "ls"})),
            antigravity_tool_result("c1", "output"),
            Message::user_text(NEWEST),
        ];
        assert_eq!(
            antigravity_prompt(Some("system"), &messages).unwrap(),
            serde_json::to_string(&serde_json::json!({
                "system": "system", "conversation": messages, "instruction": NATIVE_INSTRUCTION
            }))
            .unwrap()
        );
    }

    #[test]
    fn antigravity_prompt_trims_oversized_history_and_keeps_the_newest_message() {
        let prompt = antigravity_prompt(
            Some("system"),
            &antigravity_history(100, &"x".repeat(20_000), NEWEST),
        )
        .unwrap();
        assert!(
            prompt.len() <= ANTIGRAVITY_PROMPT_LIMIT,
            "{} bytes",
            prompt.len()
        );
        let value: Value = serde_json::from_str(&prompt).unwrap();
        assert_eq!(value["system"], "system");
        assert_eq!(value["instruction"], NATIVE_INSTRUCTION);
        let conversation = value["conversation"].as_array().unwrap();
        assert_eq!(conversation.last().unwrap()["content"][0]["text"], NEWEST);
        let notes: Vec<&str> = conversation
            .iter()
            .filter_map(|message| message["content"][0]["text"].as_str())
            .filter(|text| text.starts_with("Ocean removed "))
            .collect();
        // 40 shortened call/result pairs (80 messages) stay ahead of the newest message.
        assert_eq!(
            notes,
            ["Ocean removed 80 older messages to fit the Antigravity prompt limit"]
        );
        assert_eq!(conversation.len(), 122); // 40 kept pairs, the note, the newest message
        assert_results_keep_their_calls(conversation);
        let shortened = conversation
            .iter()
            .filter(|message| message["role"] == "toolResult")
            .count();
        assert!(shortened > 0 && shortened < 100, "{shortened} results kept");
        for message in conversation
            .iter()
            .filter(|message| message["role"] == "toolResult")
        {
            assert!(message["content"][0]["text"]
                .as_str()
                .unwrap()
                .ends_with(ANTIGRAVITY_TOOL_RESULT_NOTE));
        }
    }

    #[test]
    fn antigravity_prompt_never_splits_multibyte_text() {
        let newest = "最新のメッセージ 🏆 ça va";
        let messages = antigravity_history(40, &"日本語é".repeat(5_000), newest);
        let prompt = antigravity_prompt(Some("システム"), &messages).unwrap();
        assert!(
            prompt.len() <= ANTIGRAVITY_PROMPT_LIMIT,
            "{} bytes",
            prompt.len()
        );
        let value: Value = serde_json::from_str(&prompt).unwrap();
        assert_eq!(value["system"], "システム");
        let conversation = value["conversation"].as_array().unwrap();
        assert_eq!(conversation.last().unwrap()["content"][0]["text"], newest);
        assert_results_keep_their_calls(conversation);
        for message in conversation
            .iter()
            .filter(|message| message["role"] == "toolResult")
        {
            let text = message["content"][0]["text"].as_str().unwrap();
            assert!(text.starts_with("日本語é"));
            assert_eq!(
                text.chars().count(),
                ANTIGRAVITY_TOOL_RESULT_HEAD + ANTIGRAVITY_TOOL_RESULT_NOTE.chars().count()
            );
        }
    }

    #[test]
    fn antigravity_prompt_refuses_an_oversized_newest_message() {
        let messages = vec![
            Message::user_text("old"),
            Message::user_text(&"y".repeat(ANTIGRAVITY_PROMPT_LIMIT)),
            antigravity_tool_result("c1", "result after the newest message"),
        ];
        let error = antigravity_prompt(Some("system"), &messages).unwrap_err();
        assert_eq!(
            error.to_string(),
            format!(
                "antigravity prompt limit exceeded: the system prompt and the newest messages do not fit in {ANTIGRAVITY_PROMPT_LIMIT} bytes; shorten the newest message"
            )
        );
    }

    #[test]
    fn antigravity_prompt_keeps_a_call_whose_result_follows_the_newest_message() {
        let messages = vec![
            antigravity_call("kept", serde_json::json!({})),
            antigravity_call(
                "dropped",
                serde_json::json!({"command": "k".repeat(ANTIGRAVITY_PROMPT_LIMIT)}),
            ),
            antigravity_tool_result("dropped", "old output"),
            Message::user_text(NEWEST),
            antigravity_tool_result("kept", "late output"),
        ];
        let prompt = antigravity_prompt(None, &messages).unwrap();
        assert!(
            prompt.len() <= ANTIGRAVITY_PROMPT_LIMIT,
            "{} bytes",
            prompt.len()
        );
        let conversation = serde_json::from_str::<Value>(&prompt).unwrap()["conversation"]
            .as_array()
            .unwrap()
            .clone();
        assert_results_keep_their_calls(&conversation);
        assert_eq!(call_ids(&conversation), ["kept"]);
        assert_eq!(conversation.last().unwrap()["tool_call_id"], "kept");
        assert!(conversation
            .iter()
            .any(|message| message["content"][0]["text"]
                .as_str()
                .is_some_and(|text| text.starts_with("Ocean removed "))));
    }
    #[test]
    fn failed_results_retain_reported_usage() {
        for (mut parser, line) in [
            (
                Parser::default(),
                r#"{"type":"end","stopReason":"error","usage":{"input_tokens":12,"output_tokens":3}}"#,
            ),
            (
                Parser {
                    cursor: true,
                    ..Default::default()
                },
                r#"{"type":"result","is_error":true,"usage":{"input_tokens":12,"output_tokens":3}}"#,
            ),
            (
                antigravity_parser(),
                r#"{"event":"result","result":{"status":"FAILED","usage":{"input_tokens":12,"output_tokens":3}}}"#,
            ),
        ] {
            assert!(parser.line(line).is_err());
            assert_eq!((parser.usage.input, parser.usage.output), (12, 3));
        }
        let mut parser = Parser::default();
        for _ in 0..2 {
            parser
                .line(r#"{"type":"usage","usage":{"input_tokens":12,"output_tokens":3}}"#)
                .unwrap();
        }
        assert_eq!((parser.usage.input, parser.usage.output), (24, 6));
        assert!(parser.line(r#"{"type":"error"}"#).is_err());
        assert_eq!(parser.usage.total_tokens, 30);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn heartbeat_and_usage_are_streamed_before_failure() {
        use futures::StreamExt;
        use std::{fs, os::unix::fs::PermissionsExt};
        let _spawn = SPAWN_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().canonicalize().unwrap();
        let cli = cwd.join("cli");
        fs::write(&cli, "#!/bin/sh\ncat >/dev/null\nprintf '%s\\n' '{\"type\":\"heartbeat\"}' '{\"type\":\"result\",\"is_error\":true,\"usage\":{\"input_tokens\":12,\"output_tokens\":3}}'\n").unwrap();
        fs::set_permissions(&cli, fs::Permissions::from_mode(0o700)).unwrap();
        let model = Model::openai_compat("cursor", "auto", "", 100, 100);
        let options = StreamOptions {
            native_cli_authorized: true,
            native_cli_cwd: Some(cwd),
            ..Default::default()
        };
        let mut stream =
            stream_with_executable(&model, &Context::default(), &options, |_| Ok(cli)).unwrap();
        let mut snapshots = vec![];
        let mut failed = false;
        while let Some(event) = stream.next().await {
            match event {
                Ok(AssistantMessageEvent::NativeProgress { usage }) => snapshots.push(usage),
                Err(_) => {
                    failed = true;
                    break;
                }
                _ => {}
            }
        }
        assert!(failed);
        assert_eq!(
            snapshots.len(),
            2,
            "heartbeat must reach runtime even without text"
        );
        assert_eq!((snapshots[1].input, snapshots[1].output), (12, 3));
    }

    #[test]
    fn commands_are_headless_and_prompt_is_not_an_option() {
        for provider in ["grok", "cursor", "antigravity"] {
            let a = args(
                provider,
                "auto",
                Path::new("/tmp/project with spaces"),
                "--help",
            )
            .unwrap();
            if provider == "grok" {
                assert_eq!(a.last().unwrap(), "--help");
            } else {
                assert!(!a.contains(&"--help".into()));
            }
            assert!(!a.contains(&"--model".into()));
            assert!(a.contains(&"/tmp/project with spaces".into()));
            let a = args(provider, "test-model", Path::new("/tmp"), "hello").unwrap();
            assert!(a.windows(2).any(|a| a == ["--model", "test-model"]));
        }
    }
    const ANTIGRAVITY_FIXTURE: &str =
        include_str!("../../tests/fixtures/antigravity_stream_json.jsonl");

    #[cfg(unix)]
    #[tokio::test]
    async fn antigravity_stream_yields_fixture_and_stops_reading_at_result() {
        use futures::TryStreamExt;
        use std::{fs, os::unix::fs::PermissionsExt};

        let _spawn = SPAWN_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().canonicalize().unwrap();
        let agy = cwd.join("agy");
        fs::write(cwd.join("fixture.jsonl"), ANTIGRAVITY_FIXTURE).unwrap();
        fs::write(
            &agy,
            r#"#!/bin/sh
set -eu
test -z "${GEMINI_API_KEY+x}${GOOGLE_API_KEY+x}${OCEAN_GOOGLE_API_KEY+x}"
printf '%s\n' "$@" > argv
cat > stdin
cat fixture.jsonl
printf 'this is after the result and must be ignored\n'
exit 17
"#,
        )
        .unwrap();
        fs::set_permissions(&agy, fs::Permissions::from_mode(0o700)).unwrap();
        let model = Model::openai_compat("antigravity", "auto", "", 100, 100);
        let context = Context {
            system_prompt: Some("prompt with \n and \"quotes\"".into()),
            ..Default::default()
        };
        let options = StreamOptions {
            native_cli_authorized: true,
            native_cli_cwd: Some(cwd.clone()),
            ..Default::default()
        };
        let run = || {
            stream_with_executable(&model, &context, &options, |provider| {
                assert_eq!(provider, "antigravity");
                Ok(agy.clone())
            })
            .unwrap()
        };
        let events: Vec<_> = run().try_collect().await.unwrap();
        assert_eq!(
            fs::read_to_string(cwd.join("argv"))
                .unwrap()
                .lines()
                .collect::<Vec<_>>(),
            [
                "--add-dir",
                cwd.to_str().unwrap(),
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
                "--disable-slash-commands",
                "--dangerously-skip-permissions",
            ]
        );
        let stdin = fs::read_to_string(cwd.join("stdin")).unwrap();
        let [line] = stdin.lines().collect::<Vec<_>>()[..] else {
            panic!("expected one JSON line");
        };
        assert!(stdin.ends_with('\n'));
        let user: Value = serde_json::from_str(line).unwrap();
        let prompt: Value =
            serde_json::from_str(user["message"]["content"].as_str().unwrap()).unwrap();
        assert_eq!(
            user,
            serde_json::json!({
                "event": "user", "message": {
                    "role": "user", "content": prompt.to_string()
                }
            })
        );
        assert_eq!(prompt["system"], context.system_prompt.as_deref().unwrap());
        let deltas: String = events
            .iter()
            .filter_map(|event| match event {
                AssistantMessageEvent::TextDelta { delta, .. } => Some(delta.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(deltas, "Looking at the file.\n\nDone.");
        assert!(events.iter().any(|event| matches!(event,
            AssistantMessageEvent::NativeToolStart { id, name, arguments }
                if id == "step-2" && name == "view_file" && arguments["path"] == "README.md"
        )));
        assert!(events.iter().any(|event| matches!(event,
            AssistantMessageEvent::NativeToolEnd { id, name, is_error: false }
                if id == "step-2" && name == "view_file"
        )));
        let Some(AssistantMessageEvent::Done { message, .. }) = events.last() else {
            panic!("expected a completed turn");
        };
        assert_eq!(message.content, vec![Content::text(deltas)]);
        let usage = &message.usage;
        assert_eq!(
            (
                usage.input,
                usage.output,
                usage.cache_read,
                usage.reasoning,
                usage.total_tokens
            ),
            (1200, 40, 800, 12, 1252)
        );

        fs::write(
            &agy,
            "#!/bin/sh\ncat >/dev/null\ncat fixture.jsonl\nexec sleep 30\n",
        )
        .unwrap();
        let events = tokio::time::timeout(Duration::from_secs(10), run().try_collect::<Vec<_>>())
            .await
            .expect("agy must be cleaned up after the result")
            .unwrap();
        assert!(matches!(
            events.last(),
            Some(AssistantMessageEvent::Done { .. })
        ));

        fs::write(&agy, "#!/bin/sh\nexit 17\n").unwrap();
        let error = run().try_collect::<Vec<_>>().await.unwrap_err();
        assert_eq!(error.to_string(), "antigravity CLI is not signed in");
    }

    fn antigravity_parser() -> Parser {
        Parser {
            antigravity: true,
            ..Default::default()
        }
    }

    fn antigravity_result(status: &str, response: &str) -> String {
        serde_json::json!({
            "event": "result", "result": {"status": status, "response": response}
        })
        .to_string()
    }

    #[test]
    fn antigravity_ignores_unknown_events_and_uses_text_fallback_once() {
        let mut parser = antigravity_parser();
        assert!(parser
            .line(r#"{"event":"future_event","type":"error"}"#)
            .unwrap()
            .is_empty());
        parser.line(r#"{"event":"step_update","step_update":{"step_index":1,"state":"ACTIVE","step_type":"agent_response","text_delta":"hello"}}"#).unwrap();
        assert!(parser.line(r#"{"event":"step_update","step_update":{"step_index":1,"state":"DONE","step_type":"agent_response","response_text":"hello"}}"#).unwrap().is_empty());
        parser.line(r#"{"event":"step_update","step_update":{"step_index":2,"state":"DONE","step_type":"agent_response","response_text":" world"}}"#).unwrap();
        assert_eq!(parser.text, "hello world");
        parser
            .line(&antigravity_result("OK", "corrected answer"))
            .unwrap();
        assert_eq!(parser.final_text(), "corrected answer");
    }

    #[test]
    fn antigravity_tool_errors_and_repeated_updates() {
        for (state, info) in [
            ("ERROR", serde_json::json!({})),
            ("DONE", serde_json::json!({"error": "private error"})),
        ] {
            let mut parser = antigravity_parser();
            let start = r#"{"event":"step_update","step_update":{"step_index":3,"state":"ACTIVE","step_type":"tool","tool_info":{"name":"run_command"}}}"#;
            assert_eq!(parser.line(start).unwrap().len(), 1);
            assert!(parser.line(start).unwrap().is_empty());
            let end = serde_json::json!({
                "event": "step_update", "step_update": {
                    "step_index": 3, "step_type": "tool", "state": state, "tool_info": info
                }
            })
            .to_string();
            assert!(matches!(
                parser.line(&end).unwrap().as_slice(),
                [AssistantMessageEvent::NativeToolEnd { id, name, is_error: true }]
                    if id == "step-3" && name == "run_command"
            ));
            assert!(parser.line(&end).unwrap().is_empty());
            assert!(parser.line(start).unwrap().is_empty());
            parser
                .line(&antigravity_result("SUCCESS", "Quota reached"))
                .unwrap();
            assert_eq!(parser.final_text(), "Quota reached");
        }
    }

    #[test]
    fn antigravity_failed_results_and_notices() {
        for (status, response, expected) in [
            ("CANCELED", "private failure", TURN_FAILED),
            ("SUCCESS", "Quota reached.", "antigravity quota exhausted"),
            (
                "OK",
                "⚠️ Model QUOTA EXHAUSTED. Resets in 4h12m3s.",
                "antigravity quota exhausted; resets in 4h12m3s",
            ),
            ("SUCCESS", "Quota exceeded!", "antigravity quota exhausted"),
            (
                "SUCCESS",
                "Quota limit reached.",
                "antigravity quota exhausted",
            ),
            (
                "SUCCESS",
                "Authentication required.",
                "antigravity CLI is not signed in",
            ),
            (
                "SUCCESS",
                "⚠ Error not logged in to Antigravity",
                "antigravity CLI is not signed in",
            ),
        ] {
            let error = antigravity_parser()
                .line(&antigravity_result(status, response))
                .unwrap_err();
            assert_eq!(error.to_string(), expected);
        }
        for response in [
            format!(
                "Quota reached is mentioned here. {}",
                "Normal answer. ".repeat(40)
            ),
            "The test mentions quota reached.".into(),
        ] {
            let mut parser = antigravity_parser();
            parser
                .line(&antigravity_result("SUCCESS", &response))
                .unwrap();
            assert_eq!(parser.final_text(), response);
        }
    }

    #[test]
    fn antigravity_notice_matches_only_short_notice_prefixes() {
        for (notice, expected) in [
            ("Authentication required", ANTIGRAVITY_SIGN_IN),
            ("Not logged in to Antigravity", ANTIGRAVITY_SIGN_IN),
            ("Quota reached", "antigravity quota exhausted"),
            ("Quota exhausted", "antigravity quota exhausted"),
            ("Quota exceeded", "antigravity quota exhausted"),
            ("Quota limit reached", "antigravity quota exhausted"),
        ] {
            assert_eq!(antigravity_notice(notice).as_deref(), Some(expected));
        }
        // The optional warning sign, with and without the U+FE0F variation
        // selector, is skipped before the prefix match.
        for lead in ["\u{26a0}", "\u{26a0}\u{fe0f}"] {
            assert_eq!(
                antigravity_notice(&format!("{lead} Not logged in to Antigravity")).as_deref(),
                Some(ANTIGRAVITY_SIGN_IN)
            );
            assert_eq!(
                antigravity_notice(&format!("{lead}Quota reached")).as_deref(),
                Some("antigravity quota exhausted")
            );
        }
        // A prefix starting the second word still counts as a notice.
        assert_eq!(
            antigravity_notice("Error: quota exceeded").as_deref(),
            Some("antigravity quota exhausted")
        );
        assert_eq!(
            antigravity_notice("Error: authentication required").as_deref(),
            Some(ANTIGRAVITY_SIGN_IN)
        );
        // A prefix glued to an alphanumeric or underscore is ordinary text.
        for text in [
            "Quota reached42",
            "Quota reached_soon",
            "Authentication required2",
            "Authentication required_for_setup",
        ] {
            assert_eq!(antigravity_notice(text).as_deref(), None, "{text}");
        }
        // Ordinary model output and the empty string are not notices.
        for text in ["", "Here is the answer you asked for."] {
            assert_eq!(antigravity_notice(text).as_deref(), None, "{text}");
        }
        // The cap is 400 chars, so a notice at the cap matches and one past it
        // is treated as ordinary output.
        let exactly_400 = format!("Quota reached {}", "a".repeat(386));
        assert_eq!(exactly_400.chars().count(), 400);
        assert_eq!(
            antigravity_notice(&exactly_400).as_deref(),
            Some("antigravity quota exhausted")
        );
        let too_long = format!("Quota reached {}", "a".repeat(387));
        assert_eq!(antigravity_notice(&too_long).as_deref(), None);
    }

    /// Real `grok -p .. --output-format streaming-json --always-approve` output
    /// (grok 1.0.97, grok-4.7-build) for a list_dir + read_file turn.
    const GROK_FIXTURE: &str = include_str!("../../tests/fixtures/grok_streaming_json.jsonl");

    #[test]
    fn grok_real_stream_yields_text_tools_and_usage() {
        let mut p = Parser::default();
        let mut events = vec![];
        for line in GROK_FIXTURE.lines().filter(|l| !l.trim().is_empty()) {
            events.extend(p.line(line).unwrap());
        }
        assert!(p.done, "grok `end` event must complete the turn");
        assert_eq!(
            p.final_text(),
            "I'll list the directory and read `a.txt`.\n\nhello"
        );
        let starts: Vec<_> = events
            .iter()
            .filter_map(|e| match e {
                AssistantMessageEvent::NativeToolStart { name, .. } => Some(name.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(starts, ["list_dir", "read_file"]);
        let ends = events
            .iter()
            .filter(|e| {
                matches!(
                    e,
                    AssistantMessageEvent::NativeToolEnd {
                        is_error: false,
                        ..
                    }
                )
            })
            .count();
        assert_eq!(
            ends, 2,
            "each tool closes exactly once on its completed update"
        );
        assert!(p.tools.is_empty());
        assert_eq!(p.usage.input, 28652);
        assert_eq!(p.usage.output, 399);
        assert_eq!(p.usage.cache_read, 31488);
        assert_eq!(p.usage.reasoning, 326);
        assert_eq!(p.usage.total_tokens, 60539);
    }

    #[test]
    fn grok_thoughts_are_not_assistant_text() {
        let mut p = Parser::default();
        assert!(p
            .line(r#"{"type":"thought","data":"private reasoning"}"#)
            .unwrap()
            .is_empty());
        p.line(r#"{"type":"text","data":"OK"}"#).unwrap();
        p.line(r#"{"type":"end","stopReason":"end_turn","sessionId":"s","usage":{"input_tokens":3,"output_tokens":1}}"#).unwrap();
        assert_eq!(p.final_text(), "OK");
        assert_eq!(p.usage.total_tokens, 4);
    }

    #[test]
    fn grok_failed_tool_update_is_an_error_end() {
        let mut p = Parser::default();
        p.line(r#"{"type":"tool_call","toolCallId":"c1","toolName":"run_terminal_command","rawInput":{"command":"false"},"status":"pending"}"#).unwrap();
        let end = p
            .line(r#"{"type":"tool_call_update","toolCallId":"c1","status":"failed"}"#)
            .unwrap();
        assert!(matches!(
            &end[0],
            AssistantMessageEvent::NativeToolEnd { is_error: true, .. }
        ));
    }

    #[test]
    fn grok_error_event_does_not_echo_provider_body() {
        let e = Parser::default()
            .line(r#"{"type":"error","message":"Couldn't set model 'synthetic-secret'","cwd":"/tmp"}"#)
            .unwrap_err();
        assert!(!e.to_string().contains("synthetic-secret"));
    }

    #[test]
    fn grok_spent_balance_is_reported_with_status_and_message() {
        for line in [
            r#"{"type":"error","message":"API error (status 402 Payment Required): Grok Build usage balance exhausted"}"#,
            r#"{"type":"result","is_error":true,"result":"API error (status 402 Payment Required): Grok Build usage balance exhausted"}"#,
            "API error (status 402 Payment Required): Grok Build usage balance exhausted",
        ] {
            let text = Parser::default().line(line).unwrap_err().to_string();
            assert!(
                text.contains("402") && text.contains("balance exhausted"),
                "{text}"
            );
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn grok_spent_balance_on_stderr_fails_with_status_and_message() {
        use futures::TryStreamExt;
        use std::{fs, os::unix::fs::PermissionsExt};

        let _spawn = SPAWN_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().canonicalize().unwrap();
        let grok = cwd.join("grok");
        fs::write(
            &grok,
            "#!/bin/sh\necho 'API error (status 402 Payment Required): Grok Build usage balance exhausted' >&2\nexit 1\n",
        )
        .unwrap();
        fs::set_permissions(&grok, fs::Permissions::from_mode(0o700)).unwrap();
        let model = Model::openai_compat("grok", "grok-4.6", "", 100, 100);
        let options = StreamOptions {
            native_cli_authorized: true,
            native_cli_cwd: Some(cwd.clone()),
            ..Default::default()
        };
        let events = stream_with_executable(&model, &Context::default(), &options, |provider| {
            assert_eq!(provider, "grok");
            Ok(grok.clone())
        })
        .unwrap();
        let text = events
            .try_collect::<Vec<_>>()
            .await
            .unwrap_err()
            .to_string();
        assert!(
            text.contains("402") && text.contains("balance exhausted"),
            "{text}"
        );
        assert!(!text.contains("check CLI login"), "{text}");
    }

    #[tokio::test]
    async fn grok_generic_stdout_error_still_checks_stderr_for_spent_balance() {
        use futures::TryStreamExt;
        use std::{fs, os::unix::fs::PermissionsExt};

        let _spawn = SPAWN_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().canonicalize().unwrap();
        let grok = cwd.join("grok");
        fs::write(
            &grok,
            "#!/bin/sh\necho '{\"type\":\"error\",\"message\":\"unexpected response\"}'\necho 'API error (status 402 Payment Required): Grok Build usage balance exhausted' >&2\nexit 1\n",
        )
        .unwrap();
        fs::set_permissions(&grok, fs::Permissions::from_mode(0o700)).unwrap();
        let model = Model::openai_compat("grok", "grok-4.6", "", 100, 100);
        let options = StreamOptions {
            native_cli_authorized: true,
            native_cli_cwd: Some(cwd.clone()),
            ..Default::default()
        };
        let events =
            stream_with_executable(&model, &Context::default(), &options, |_| Ok(grok.clone()))
                .unwrap();
        let text = events
            .try_collect::<Vec<_>>()
            .await
            .unwrap_err()
            .to_string();
        assert!(
            text.contains("402") && text.contains("balance exhausted"),
            "{text}"
        );
    }

    #[tokio::test]
    async fn grok_spent_balance_is_not_held_behind_a_descendant_holding_stderr() {
        use futures::TryStreamExt;
        use std::{fs, os::unix::fs::PermissionsExt};

        let _spawn = SPAWN_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().canonicalize().unwrap();
        let grok = cwd.join("grok");
        // The background sleep inherits stderr and keeps that pipe open after the CLI exits.
        fs::write(
            &grok,
            "#!/bin/sh\nsleep 30 >/dev/null &\necho 'API error (status 402 Payment Required): Grok Build usage balance exhausted' >&2\nexit 1\n",
        )
        .unwrap();
        fs::set_permissions(&grok, fs::Permissions::from_mode(0o700)).unwrap();
        let model = Model::openai_compat("grok", "grok-4.6", "", 100, 100);
        let options = StreamOptions {
            native_cli_authorized: true,
            native_cli_cwd: Some(cwd.clone()),
            ..Default::default()
        };
        let events =
            stream_with_executable(&model, &Context::default(), &options, |_| Ok(grok.clone()))
                .unwrap();
        let text = tokio::time::timeout(Duration::from_secs(10), events.try_collect::<Vec<_>>())
            .await
            .expect("failure must not wait for descendant EOF")
            .unwrap_err()
            .to_string();
        assert!(
            text.contains("402") && text.contains("balance exhausted"),
            "{text}"
        );
    }

    #[test]
    fn grok_prompt_file_is_plain_text_and_flags_are_real() {
        let a = args(
            "grok",
            "grok-4.7",
            Path::new("/tmp"),
            "/tmp/ocean-native-x.txt",
        )
        .unwrap();
        assert!(!a.contains(&"--include-partial-messages".into()));
        assert!(a
            .windows(2)
            .any(|w| w == ["--output-format", "streaming-json"]));
        assert!(a
            .windows(2)
            .any(|w| w == ["--prompt-file", "/tmp/ocean-native-x.txt"]));
    }

    #[test]
    fn grok_always_runs_in_its_kernel_sandbox() {
        let a = args("grok", "auto", Path::new("/tmp"), "/tmp/p.txt").unwrap();
        assert!(!a.contains(&"--always-approve".into()));
        assert!(a.windows(2).any(|w| w == ["--sandbox", "enabled"]));
        assert!(a
            .windows(2)
            .any(|w| w == ["--permission-mode", "bypassPermissions"]));
        assert_eq!(native_cli_sandbox("grok"), Some("enabled"));
        assert_eq!(native_cli_sandbox("cursor"), None);
        assert_eq!(native_cli_sandbox("antigravity"), None);
    }

    #[test]
    fn out_of_credit_detection_is_case_insensitive_and_specific() {
        assert!(is_out_of_credit("Usage Balance Exhausted"));
        assert!(is_out_of_credit("HTTP status 402 Payment Required"));
        assert!(is_out_of_credit(
            "request failed for run 7: usage balance exhausted, top up"
        ));
        assert!(!is_out_of_credit("HTTP status 401 Unauthorized"));
        assert!(!is_out_of_credit(""));
        assert!(!is_out_of_credit("usage balance is low"));
    }

    #[test]
    fn turn_failure_distinguishes_a_spent_balance_and_never_echoes_the_cli() {
        let e = turn_failure(
            "HTTP status 402: Usage Balance Exhausted, secret-run-id",
            TURN_FAILED,
        );
        assert!(matches!(&e, Error::Other(text) if text.as_str() == OUT_OF_CREDIT));
        assert!(!e.to_string().contains("secret-run-id"));

        let e = turn_failure(
            "CLI exited: socket timeout, secret-run-id",
            "native CLI exited unsuccessfully (check CLI login/status)",
        );
        assert!(
            matches!(&e, Error::Other(text) if text == "native CLI exited unsuccessfully (check CLI login/status)")
        );
        assert!(!e.to_string().contains("secret-run-id"));
    }

    #[test]
    fn permission_args_pin_sandbox_shape_and_always_echo_provider_and_cwd() {
        let grok = native_cli_permission_args("grok", "/work/dir");
        assert_eq!(grok["provider"], "grok");
        assert_eq!(grok["cwd"], "/work/dir");
        assert_eq!(grok["sandbox"], GROK_SANDBOX);
        assert_eq!(
            grok["scope"],
            "native tools including shell, inside a kernel sandbox that writes only the working directory, temp dirs and ~/.grok"
        );

        let cursor = native_cli_permission_args("cursor", "/work/dir");
        assert_eq!(cursor["provider"], "cursor");
        assert_eq!(cursor["cwd"], "/work/dir");
        assert!(cursor.get("sandbox").is_none());
        assert_eq!(
            cursor["scope"],
            "native tools including shell, writes and configured MCP servers"
        );
    }

    #[test]
    fn cursor_snapshot_after_deltas_prefers_terminal_result() {
        let mut p = Parser {
            cursor: true,
            ..Default::default()
        };
        for text in ["hel", "lo", "hello"] {
            p.line(&serde_json::json!({"type":"assistant","message":{"content":[{"type":"text","text":text}]}}).to_string()).unwrap();
        }
        p.line(r#"{"type":"result","subtype":"success","is_error":false,"result":"hello","session_id":"x"}"#).unwrap();
        assert_eq!(p.final_text(), "hello");
    }

    #[test]
    fn cursor_tool_result_error_marks_end_as_error() {
        let mut p = Parser {
            cursor: true,
            ..Default::default()
        };
        let end = p.line(r#"{"type":"tool_call","subtype":"completed","call_id":"1","tool_call":{"shellToolCall":{"args":{},"result":{"error":{"message":"x"}}}}}"#).unwrap();
        assert!(matches!(
            &end[0],
            AssistantMessageEvent::NativeToolEnd { is_error: true, .. }
        ));
    }

    #[test]
    fn cursor_init_and_user_lines_are_ignored() {
        let mut p = Parser {
            cursor: true,
            ..Default::default()
        };
        assert!(p
            .line(r#"{"type":"system","subtype":"init","session_id":"x","model":"auto"}"#)
            .unwrap()
            .is_empty());
        assert!(p.line(r#"{"type":"user","message":{"role":"user","content":[{"type":"text","text":"hi"}]}}"#).unwrap().is_empty());
        assert!(p.text.is_empty());
    }
    #[test]
    fn cursor_tool_activity_is_observational() {
        let mut p = Parser::default();
        let start = p.line(r#"{"type":"tool_call","subtype":"started","call_id":"1","tool_call":{"shellToolCall":{"args":{"command":"pwd"}}}}"#).unwrap();
        assert!(
            matches!(&start[0], AssistantMessageEvent::NativeToolStart { name, .. } if name == "shellToolCall")
        );
        let end = p.line(r#"{"type":"tool_call","subtype":"completed","call_id":"1","tool_call":{"shellToolCall":{}}}"#).unwrap();
        assert!(matches!(
            &end[0],
            AssistantMessageEvent::NativeToolEnd { .. }
        ));
        p.line(r#"{"type":"result","result":"done"}"#).unwrap();
        assert_eq!(p.text, "done");
    }
    #[test]
    fn cursor_partial_text_and_terminal_summary_are_not_duplicated() {
        let mut p = Parser {
            cursor: true,
            ..Default::default()
        };
        for text in ["hello", " world"] {
            p.line(&serde_json::json!({"type":"assistant", "message":{"content":[{"type":"text","text":text}]}}).to_string()).unwrap();
        }
        p.line(r#"{"type":"result","result":"hello world"}"#)
            .unwrap();
        assert_eq!(p.text, "hello world");
    }
    #[test]
    fn errors_do_not_echo_provider_bodies() {
        let e = Parser::default()
            .line(r#"{"type":"result","is_error":true,"result":"synthetic-secret"}"#)
            .unwrap_err();
        assert!(!e.to_string().contains("synthetic-secret"));
        assert!(Parser::default().line("not json synthetic-secret").is_err());
    }
    #[tokio::test]
    async fn unauthorized_never_spawns() {
        let m = Model::openai_compat("cursor", "auto", "", 100, 100);
        let e = stream(&m, &Context::default(), &StreamOptions::default())
            .await
            .err()
            .unwrap();
        assert!(e.to_string().contains("skip_all"));
    }
}
