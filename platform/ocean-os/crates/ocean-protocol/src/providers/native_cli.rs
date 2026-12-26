//! Native coding hosts. Execution is a delegation, not a substitute for
//! Ocean's per-tool approval path. Never retry a launch, except one that only asked for
//! an earlier conversation and was refused before the program did anything.
//!
//! Grok runs inside its own kernel sandbox (`--sandbox enabled`: writes only
//! the working directory, temp dirs and `~/.grok`) with commands approved
//! unasked inside it, because headless grok cancels the whole run on any
//! command its approval check would ask about. Cursor and Antigravity remain
//! unrestricted delegations.
use super::native_conversation::Conversation;
pub use super::native_prompt::native_cli_prompt_limit;
use crate::{
    native_run::{error_text, some_of, NativeRun, NativeRunEnd, NativeRunLog},
    types::*,
    AssistantMessageEventStream, Error, FailureClass, Result,
};
use futures::StreamExt;
use ocean_providers::{
    native_cli_abilities, native_cli_version, split_antigravity_effort, NativeAbilities,
};
use ocean_spawn::folder::{look_in_time, start_in};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    process::{ExitStatus, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{ChildStderr, Command},
};

const MAX_LINE: usize = 1024 * 1024;
const MAX_TEXT: usize = 8 * 1024 * 1024;
pub(crate) const ANTIGRAVITY_SIGN_IN: &str = "antigravity CLI is not signed in";
/// Start of the error for a spent Antigravity quota.
pub(crate) const ANTIGRAVITY_QUOTA_SPENT: &str = "antigravity quota exhausted";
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
const EXITED: &str = "native CLI exited unsuccessfully (check CLI login/status)";
const NO_RESULT: &str = "native CLI ended without a result";
/// Spent provider balance. Fixed text: the CLI's own message is never echoed.
pub(crate) const OUT_OF_CREDIT: &str =
    "native CLI usage balance exhausted (status 402 Payment Required)";
/// Bytes of CLI stderr kept for classifying a failed turn; the rest is drained and discarded.
const STDERR_LIMIT: u64 = 4096;

fn is_out_of_credit(text: &str) -> bool {
    let text = text.to_ascii_lowercase();
    [
        "usage balance exhausted",
        "status 402",
        "balance is too low",
        "balance is insufficient",
    ]
    .into_iter()
    .any(|spent| text.contains(spent))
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

/// The program of `provider`, and what Ocean knows about its version so far.
fn installed(provider: &str) -> Result<(PathBuf, Option<NativeAbilities>)> {
    let path = executable(provider)?;
    let abilities = native_cli_abilities(&path);
    Ok((path, abilities))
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

/// Options a run can do without: `--effort` then leaves the program its default.
const DISPENSABLE: [&str; 2] = ["--effort", "--stream-partial-output"];

/// The arguments of a run. An option that the help of the installed version does not
/// name is never sent: a dispensable one is left out, and without another the program
/// does not start, because the sandbox can depend on it. While Ocean does not know the
/// version, it sends them all but the limit of `steps`, which it holds the run to anyway.
fn args(
    provider: &str,
    model: &str,
    effort: Option<&str>,
    steps: Option<u32>,
    cwd: &Path,
    prompt: &str,
    abilities: Option<&NativeAbilities>,
) -> Result<Vec<String>> {
    let cwd = cwd
        .to_str()
        .ok_or_else(|| Error::Other("native CLI requires UTF-8 cwd".into()))?;
    let mut options: Vec<(&str, Option<&str>)> = match provider {
        "grok" => vec![
            ("--output-format", Some("streaming-json")),
            ("--cwd", Some(cwd)),
            ("--permission-mode", Some(GROK_PERMISSION_MODE)),
            ("--sandbox", Some(GROK_SANDBOX)),
            ("--no-memory", None),
            ("--no-subagents", None),
        ],
        "cursor" => vec![
            ("--output-format", Some("stream-json")),
            ("--stream-partial-output", None),
            ("--workspace", Some(cwd)),
            ("--force", None),
            ("--trust", None),
        ],
        "antigravity" => vec![
            ("--add-dir", Some(cwd)),
            ("--input-format", Some("stream-json")),
            ("--output-format", Some("stream-json")),
            ("--disable-slash-commands", None),
            ("--dangerously-skip-permissions", None),
        ],
        _ => return Err(Error::UnsupportedProvider(provider.into())),
    };
    if model != "auto" {
        options.push(("--model", Some(model)));
    }
    if effort.is_some() {
        options.push(("--effort", effort));
    }
    let steps = steps
        .filter(|_| abilities.is_some_and(|installed| installed.step_limit))
        .map(|steps| steps.to_string());
    if steps.is_some() {
        options.push(("--max-turns", steps.as_deref()));
    }
    if provider == "grok" {
        options.push(("--prompt-file", Some(prompt)));
    } else if provider == "cursor" {
        // Cursor consumes piped stdin in print mode. Never expose history in argv.
        options.push(("-p", None));
    }
    let mut args = vec![];
    for (option, value) in options {
        if let Some(installed) = abilities.filter(|abilities| !abilities.names(option)) {
            let version = installed.version.as_deref().unwrap_or("unknown");
            if !DISPENSABLE.contains(&option) {
                return Err(Error::Other(format!(
                    "the installed {provider} CLI has no {option}, which Ocean needs; \
                     its version is {version}"
                )));
            }
            tracing::warn!(
                provider,
                version,
                option,
                "native CLI runs without an option"
            );
            continue;
        }
        args.push(option.to_owned());
        args.extend(value.map(str::to_owned));
    }
    Ok(args)
}

/// What `--version` prints, for [`unexplained`]. `None` when the CLI does not
/// answer in time.
async fn cli_version(cli: &Path) -> Option<String> {
    let mut ask = Command::new(cli);
    ask.arg("--version").stdin(Stdio::null()).kill_on_drop(true);
    let answer = tokio::time::timeout(Duration::from_secs(2), ask.output());
    let answer = answer.await.ok()?.ok()?;
    native_cli_version(&answer.stdout)
}

/// The error text for a run that gave neither an answer nor a reason Ocean can
/// read. A CLI that changed is a likely cause, so it names the version and the
/// events Ocean does not know.
async fn unexplained(
    what: &str,
    cli: &Path,
    unknown_events: &BTreeSet<String>,
    log: &NativeRunLog,
) -> String {
    let mut text = what.to_owned();
    if let Some(version) = cli_version(cli).await {
        text.push_str("; its version is ");
        text.push_str(&version);
        log.update(|run| run.version = Some(version));
    }
    if !unknown_events.is_empty() {
        let names: Vec<_> = unknown_events.iter().map(String::as_str).collect();
        text.push_str("; Ocean does not know its events ");
        text.push_str(&names.join(", "));
    }
    text
}

#[derive(Default)]
struct Parser {
    text: String,
    /// Cursor's text since its last whole message.
    message: String,
    tools: BTreeMap<String, String>,
    antigravity: bool,
    antigravity_text_steps: BTreeSet<u64>,
    // Retain finished steps so repeated updates cannot reopen a tool.
    antigravity_tools: BTreeMap<u64, Option<String>>,
    /// Authoritative final text when the CLI's terminal summary disagrees with
    /// the streamed chunks.
    final_text: Option<String>,
    /// A native tool ran since the last text chunk; the next text starts a new
    /// paragraph instead of gluing onto the pre-tool preamble.
    after_tool: bool,
    done: bool,
    /// The model reached its output limit in the middle of the answer.
    cut_off: bool,
    /// The program stopped at a limit of steps, its own or that of the turn.
    out_of_steps: bool,
    usage: Usage,
    /// Types of events this parser has never heard of.
    unknown_events: BTreeSet<String>,
    /// Why the run failed, in the words of the CLI. No error quotes them.
    said: String,
    /// What the CLI calls its conversation.
    conversation: Option<String>,
    /// An event came that is more than a greeting, an error or an end.
    has_begun: bool,
}
impl Parser {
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

    /// Whether the last thing that the program gave is text. Text before a tool only says
    /// what comes next.
    fn has_answered(&self) -> bool {
        !self.after_tool && !self.text.trim().is_empty()
    }

    /// Whether the model may have been asked, or a tool started.
    fn has_worked(&self) -> bool {
        self.has_begun || !self.text.is_empty() || self.usage.input + self.usage.output > 0
    }

    fn end(&self) -> NativeRunEnd {
        if self.out_of_steps {
            NativeRunEnd::MaxTurns
        } else if self.cut_off {
            NativeRunEnd::CutOff
        } else if self.done {
            NativeRunEnd::Finished
        } else {
            NativeRunEnd::NoClosingEvent
        }
    }

    fn stop_reason(&self) -> StopReason {
        if self.cut_off {
            StopReason::Length
        } else {
            StopReason::Stop
        }
    }

    /// A newer CLI can send events that Ocean cannot read, the closing one
    /// included. Only the name is kept: the rest may hold private text.
    fn unknown_event(&mut self, name: &str) {
        let name = plain_name(name);
        if !name.is_empty() && self.unknown_events.insert(name.clone()) {
            tracing::warn!(event = %name, "native CLI sent an event Ocean does not know");
        }
    }

    /// The CLI's summary is authoritative when it and the streamed text
    /// disagree. Their spacing may differ: Ocean parts the text around a tool.
    fn finish_text(&mut self, response: &str, out: &mut Vec<AssistantMessageEvent>) -> Result<()> {
        if self.text.is_empty() {
            self.text(response, out)?;
        } else if !response.is_empty()
            && !response
                .split_whitespace()
                .flat_map(str::chars)
                .eq(self.text.split_whitespace().flat_map(str::chars))
        {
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
                            out.push(AssistantMessageEvent::NativeToolStart {
                                id: id.clone(),
                                name: name.into(),
                                arguments: info["parameters"].clone(),
                            });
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
        let kind = event["event"].as_str();
        self.has_begun |= !matches!(kind, Some("init" | "result"));
        let id = [event, &event[kind.unwrap_or_default()]]
            .into_iter()
            .find_map(|named| named["conversation_id"].as_str());
        if let Some(id) = id {
            self.conversation = Some(id.to_owned());
        }
        match kind {
            Some("step_update") => self.antigravity_step(&event["step_update"], out)?,
            Some("result") if event["result"].is_object() => {
                let result = &event["result"];
                self.done = true;
                if result["usage"].is_object() {
                    let n = |key: &str| result["usage"][key].as_u64().unwrap_or_default();
                    self.usage.input = n("input_tokens");
                    self.usage.cache_read = n("cache_read_tokens");
                    self.usage.reasoning = n("thinking_tokens");
                    // Counted beside the output, unlike everywhere else.
                    self.usage.output = n("output_tokens") + self.usage.reasoning;
                    self.usage.total_tokens = n("total_tokens");
                }
                let response = result["response"].as_str().unwrap_or_default();
                if let Some(notice) =
                    antigravity_notice(response).filter(|_| self.antigravity_tools.is_empty())
                {
                    self.said = response.to_owned();
                    return Err(Error::Other(notice));
                }
                if !matches!(result["status"].as_str(), Some("SUCCESS" | "OK")) {
                    let reason = result["error"].as_str().unwrap_or_default();
                    self.said = reason.to_owned();
                    return Err(antigravity_failure(reason, TURN_FAILED));
                }
                self.finish_text(response, out)?;
            }
            Some("init") => {}
            other => self.unknown_event(other.unwrap_or_default()),
        }
        Ok(())
    }

    fn line(&mut self, line: &str) -> Result<Vec<AssistantMessageEvent>> {
        let v: Value = serde_json::from_str(line).map_err(|_| {
            self.said = line.to_owned();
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
        let kind = v["type"].as_str().unwrap_or("");
        self.has_begun |= !matches!(
            kind,
            "system" | "user" | "heartbeat" | "available_commands" | "error" | "end" | "result"
        );
        match kind {
            // Cursor's stream-json, as the guide that Grok Build 2.0 writes to
            // ~/.grok/docs/user-guide/14-headless-mode.md describes it. With
            // --stream-partial-output each chunk of text is one of these
            // events, and then the whole message is another.
            "assistant" => {
                let text: String = v["message"]["content"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|block| block["text"].as_str())
                    .collect();
                if text == self.message {
                    self.message.clear();
                } else {
                    self.message.push_str(&text);
                    self.text_after_tool(&text, &mut out)?;
                }
            }
            // Grok Build streaming-json (verified live against grok 1.0.97; the
            // guides of 1.0.116 and 2.0.21 describe the same events):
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
                self.conversation = v["sessionId"].as_str().map(str::to_owned);
                match v["stopReason"].as_str().unwrap_or("end_turn") {
                    "end_turn" => {}
                    "max_tokens" => self.cut_off = true,
                    "max_turn_requests" | "max_turns" => self.out_of_steps = true,
                    "error" => return Err(Error::Other(TURN_FAILED.into())),
                    // `refusal`, `cancelled`, `hook_blocked` and others. Grok
                    // asks callers to take one they do not know for a failure.
                    stop => {
                        return Err(Error::Other(format!(
                            "native CLI stopped before it finished: {}",
                            plain_name(stop)
                        )))
                    }
                }
                self.done = true;
            }
            "tool_call" => {
                let id = v["call_id"].as_str().unwrap_or("native").to_owned();
                // One key names the tool and holds the call, beside its times.
                let (kind, call) = v["tool_call"]
                    .as_object()
                    .and_then(|body| body.iter().find(|(_, call)| call.is_object()))
                    .map_or(("tool", &Value::Null), |(kind, call)| (kind.as_str(), call));
                // A tool without a key of its own is a `function` with a name.
                let name = call["name"].as_str().unwrap_or(kind).to_owned();
                if v["subtype"] == "started" {
                    self.after_tool = true;
                    let arguments = call["arguments"]
                        .as_str()
                        .and_then(|text| serde_json::from_str(text).ok())
                        .unwrap_or_else(|| call["args"].clone());
                    out.push(AssistantMessageEvent::NativeToolStart {
                        id,
                        name,
                        arguments,
                    });
                } else if v["subtype"] == "completed" {
                    // `success`, or what went wrong, such as `failure`.
                    let result = call["result"].as_object();
                    out.push(AssistantMessageEvent::NativeToolEnd {
                        id,
                        name,
                        is_error: result.is_some_and(|result| !result.contains_key("success")),
                    });
                }
            }
            "result" => {
                self.read_usage(&v["usage"]);
                self.out_of_steps = v["subtype"] == "error_max_turns";
                if self.out_of_steps {
                    self.done = true;
                    return Ok(out);
                }
                if v["is_error"] == true
                    || matches!(
                        v["subtype"].as_str(),
                        Some("error" | "error_during_execution")
                    )
                {
                    self.said = v["result"].as_str().unwrap_or_default().to_owned();
                    return Err(turn_failure(&self.said, TURN_FAILED));
                }
                let result = v["result"].as_str().unwrap_or("");
                self.finish_text(result, &mut out)?;
                self.done = true;
            }
            "error" => {
                self.said = v["message"].as_str().unwrap_or_default().to_owned();
                return Err(turn_failure(
                    &self.said,
                    "native CLI error (check CLI login/status)",
                ));
            }
            // These do not contain assistant text.
            "system" | "user" | "heartbeat" | "thought" | "thinking" | "plan"
            | "available_commands" | "retry" | "max_turns_reached" => {}
            compaction if compaction.starts_with("auto_compact_") => {}
            other => self.unknown_event(other),
        }
        Ok(out)
    }
}

/// The name of an event or a stop reason, safe to show and log.
fn plain_name(name: &str) -> String {
    name.chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
        .take(64)
        .collect()
}

/// The error for a failed Antigravity run, read from the reason the CLI gives
/// in its result or on stderr. That text is never echoed.
fn antigravity_failure(reason: &str, generic: &str) -> Error {
    let lower = reason.to_ascii_lowercase();
    let says = |words: &[&str]| words.iter().any(|word| lower.contains(word));
    if lower.contains("quota") && says(&["exhausted", "reached", "exceeded"]) {
        Error::Other(antigravity_quota_spent(&lower))
    } else if says(&["authentication required", "not logged in"]) {
        Error::Other(ANTIGRAVITY_SIGN_IN.into())
    } else {
        turn_failure(reason, generic)
    }
}

/// The same two refusals when the CLI reports them as a successful answer. An
/// ordinary answer can mention a quota, so only a short text that opens with
/// the notice counts.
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
    Some(antigravity_quota_spent(notice))
}

/// The error for a spent quota, with the time to its reset when the lowercase
/// `text` names one.
fn antigravity_quota_spent(text: &str) -> String {
    let mut error = ANTIGRAVITY_QUOTA_SPENT.to_owned();
    let reset = ["resets in ", "reset after "]
        .into_iter()
        .find_map(|lead| text.split_once(lead));
    if let Some((_, tail)) = reset {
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
    error
}

/// The time to the reset in an error of [`antigravity_quota_spent`].
pub(crate) fn antigravity_reset(error: &str) -> Option<Duration> {
    let (_, mut rest) = error.split_once("; resets in ")?;
    let mut seconds = 0_u64;
    while let Some(unit) = rest.find(|c: char| !c.is_ascii_digit()) {
        let length = match rest.as_bytes()[unit] {
            b'd' => 24 * 60 * 60,
            b'h' => 60 * 60,
            b'm' => 60,
            _ => 1,
        };
        let count: u64 = rest[..unit].parse().ok()?;
        seconds = seconds.checked_add(count.checked_mul(length)?)?;
        rest = &rest[unit + 1..];
    }
    Some(Duration::from_secs(seconds))
}

/// `agy` names one model per effort (`gemini-4-neon-high`). Ocean lists each
/// model once and carries the effort as the turn's thinking level, so swap the
/// listed suffix for the picked one. Levels `agy` has no suffix for (`off`,
/// `minimal`, `max`) and ids without an effort suffix run as listed. Nobody has
/// measured that `--effort` alone does the same, so a run gets both.
fn antigravity_model_for_effort(id: &str, level: Option<ThinkingLevel>) -> String {
    use ThinkingLevel::{High, Low, Medium, Xhigh};
    match (split_antigravity_effort(id), level) {
        (Some((model, _)), Some(level @ (Low | Medium | High | Xhigh))) => {
            format!("{model}-{}", level.as_str())
        }
        _ => id.to_owned(),
    }
}

/// The effort that a CLI's own option takes, `None` for its default. It refuses
/// a level that the model does not list. `model_id` is the name that the CLI gets.
fn effort_option(model: &Model, model_id: &str, options: &StreamOptions) -> Option<&'static str> {
    // The option and a name that holds an effort have to say the same.
    let named = split_antigravity_effort(model_id).filter(|_| model.provider == "antigravity");
    let level = named.map(|(_, effort)| effort);
    let level = level.or_else(|| super::thinking_level(model, options));
    level.map(super::effort_name)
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

/// How the program ended, when it did so by itself.
fn exited(run: &mut NativeRun, status: ExitStatus) {
    run.exit_code = status.code();
    #[cfg(unix)]
    {
        run.signal = std::os::unix::process::ExitStatusExt::signal(&status);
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

pub async fn stream(
    model: &Model,
    context: &Context,
    options: &StreamOptions,
) -> Result<AssistantMessageEventStream> {
    if let Some(cwd) = options.native_cli_cwd.as_ref().filter(|p| p.is_absolute()) {
        let there = look_in_time(cwd).await;
        if there
            .map_err(|silent| Error::Other(silent.to_string()))?
            .is_none()
        {
            return Err(Error::Other("the folder of the turn is gone".into()));
        }
    }
    stream_with_executable(model, context, options, installed)
}

fn stream_with_executable(
    model: &Model,
    context: &Context,
    options: &StreamOptions,
    installed: impl FnOnce(&str) -> Result<(PathBuf, Option<NativeAbilities>)>,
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
        .filter(|p| p.is_absolute())
        .ok_or_else(|| Error::Other("native CLI requires an absolute turn cwd".into()))?;
    let program = installed(&model.provider)?;
    let conversation = options
        .native_conversation
        .as_ref()
        .and_then(|slot| Conversation::open(slot, model, cwd, context, program.1.as_ref()));
    let log = options.native_run.clone().unwrap_or_default();
    let has_worked = Arc::new(AtomicBool::new(false));
    let launch = Launch {
        program: program.clone(),
        conversation: conversation.clone(),
        log: log.clone(),
        has_worked: has_worked.clone(),
    };
    let mut events = start(launch, model, context, options, cwd)?;
    let Some(conversation) = conversation.filter(Conversation::goes_on) else {
        return Ok(log.watch(events));
    };
    let (model, context, options) = (model.clone(), context.clone(), options.clone());
    let (cwd, record) = (cwd.clone(), log.clone());
    let events: AssistantMessageEventStream = Box::pin(async_stream::try_stream! {
        let refusal = loop {
            match events.next().await {
                Some(Err(error)) if !has_worked.load(Ordering::Relaxed)
                    && error.failure().class == FailureClass::Other => break error,
                Some(event) => yield event?,
                None => return,
            }
        };
        drop(events);
        tracing::info!(provider = %model.provider, %refusal, "a native CLI did not go on with its conversation, so it gets the whole chat");
        let conversation = Some(conversation.begins_anew());
        let launch = Launch { program, conversation, log, has_worked };
        // Its `Start` would be the second one of this answer.
        let mut events = start(launch, &model, &context, &options, &cwd)?.skip(1);
        while let Some(event) = events.next().await {
            yield event?;
        }
    });
    Ok(record.watch(events))
}

/// One start of a program.
struct Launch {
    program: (PathBuf, Option<NativeAbilities>),
    conversation: Option<Conversation>,
    log: NativeRunLog,
    /// Set as soon as the program does more than greet or refuse.
    has_worked: Arc<AtomicBool>,
}

fn start(
    launch: Launch,
    model: &Model,
    context: &Context,
    options: &StreamOptions,
    cwd: &Path,
) -> Result<AssistantMessageEventStream> {
    let Launch {
        program: (cli, abilities),
        conversation,
        log,
        has_worked,
    } = launch;
    let antigravity = model.provider == "antigravity";
    let news = conversation
        .as_ref()
        .and_then(|conversation| conversation.news(context));
    let super::native_prompt::Prompt {
        text: prompt,
        shortened: shortened_messages,
        removed: removed_messages,
        too_long,
    } = super::native_prompt::build(&model.provider, news.as_ref().unwrap_or(context))?;
    let (shortened_before, removed_before) =
        conversation.as_ref().map_or((0, 0), Conversation::missing);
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
    let mut cmd = Command::new(&cli);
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
    let effort = effort_option(model, &model_id, options);
    // Not every version of `agy` has the option.
    let may_refuse = antigravity && abilities.is_none();
    let is_in_name = antigravity && split_antigravity_effort(&model_id).is_some();
    if may_refuse && effort.is_some() && !is_in_name {
        tracing::warn!(
            provider = "antigravity",
            effort,
            "native CLI runs without --effort: its help is not read yet"
        );
    }
    let args = args(
        &model.provider,
        &model_id,
        effort.filter(|_| !may_refuse),
        options.native_cli_steps,
        cwd,
        prompt_path,
        abilities.as_ref(),
    )?;
    let effort = effort.filter(|_| is_in_name || args.iter().any(|arg| arg == "--effort"));
    let run = NativeRun {
        version: abilities.and_then(|abilities| abilities.version),
        effort: effort.map(str::to_owned),
        shortened_messages: shortened_before + shortened_messages,
        removed_messages: removed_before + removed_messages,
        too_long,
        ..NativeRun::default()
    };
    cmd.args(args)
        .args(
            conversation
                .as_ref()
                .and_then(Conversation::arguments)
                .into_iter()
                .flatten(),
        )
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
    let (model, cwd) = (model.clone(), cwd.to_owned());
    let cancel = options.cancel.clone().unwrap_or_default();
    let limit = options.native_cli_steps;
    log.begin(run);
    Ok(Box::pin(async_stream::try_stream! {
        yield AssistantMessageEvent::Start;
        yield AssistantMessageEvent::NativeRun;
        if cancel.is_cancelled() { Err(Error::Cancelled)?; }
        let launch = start_in(&cwd, cmd, |cmd| {
            let child = cmd.spawn()?;
            let group = ProcessGroup(child.id());
            Ok((child, group))
        });
        let (mut child, _group) = tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(Error::Cancelled),
            launched = launch => launched
                .map_err(|error| Error::Other(format!("native CLI launch failed: {error}"))),
        }?;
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
        let mut parser = Parser { antigravity, ..Default::default() };
        let mut line = Vec::new();
        let mut terminal_error = None;
        let mut stopped = false;
        'output: loop {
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
            has_worked.store(parser.has_worked(), Ordering::Relaxed);
            let named = conversation.as_ref().zip(parser.conversation.as_deref());
            if !parser.has_worked() && named.is_some_and(|(asked, id)| asked.is_another(id)) {
                // It would work without knowing the chat.
                Err(Error::InvalidResponse("native CLI began another conversation".into()))?;
            }
            log.update(|run| run.unknown_events = some_of(&parser.unknown_events));
            yield AssistantMessageEvent::NativeProgress { usage: parser.usage.clone() };
            let events = match parsed {
                Ok(events) => events,
                // stderr may still hold the real diagnostic (e.g. a spent balance), so
                // a parser failure is classified after stderr below.
                Err(error) => {
                    terminal_error = Some(error);
                    break;
                }
            };
            for event in events {
                yield event;
                // The log has the event by the time this goes on.
                stopped = limit.is_some_and(|limit| log.has_used(limit));
                if stopped { break 'output; }
            }
            if (antigravity || parser.out_of_steps) && parser.done { break; }
        }
        if stopped {
            parser.out_of_steps = true;
            tracing::info!(provider = %model.provider, limit, "a native CLI was stopped at its step limit");
            drop(_group);
            // Only so that no zombie is left: how it ended was not up to the program.
            let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
        } else if (antigravity || parser.out_of_steps) && parser.done {
            drop(reader);
            tokio::select! {
                biased;
                _ = cancel.cancelled() => Err(Error::Cancelled),
                ended = tokio::time::timeout(Duration::from_secs(5), child.wait()) => {
                    if let Ok(Ok(status)) = ended { log.update(|run| exited(run, status)); }
                    Ok(())
                }
            }?;
            drop(_group);
            if let Some(error) = terminal_error {
                let diagnostics = stderr.finish().await;
                log.update(|run| run.error_text = error_text(&[&parser.said, &diagnostics]));
                Err(error)?;
            }
        } else if let Some(error) = terminal_error {
            // Bounded wait: a child that keeps running must not stall the failure.
            if let Ok(Ok(status)) = tokio::time::timeout(Duration::from_secs(2), child.wait()).await {
                log.update(|run| exited(run, status));
            }
            let diagnostics = stderr.finish().await;
            log.update(|run| run.error_text = error_text(&[&parser.said, &diagnostics]));
            let error = match error {
                _ if is_out_of_credit(&diagnostics) => Error::Other(OUT_OF_CREDIT.into()),
                Error::InvalidResponse(what) => Error::InvalidResponse(
                    unexplained(&what, &cli, &parser.unknown_events, &log).await,
                ),
                error => error,
            };
            Err(error)?;
        } else {
            let status = tokio::select! {
                biased;
                _ = cancel.cancelled() => Err(Error::Cancelled),
                status = child.wait() => status.map_err(Error::Io),
            }?;
            log.update(|run| exited(run, status));
            if !status.success() || !parser.done && !parser.has_answered() {
                let diagnostics = stderr.finish().await;
                log.update(|run| run.error_text = error_text(&[&diagnostics]));
                if status.success() {
                    let ended = unexplained(NO_RESULT, &cli, &parser.unknown_events, &log).await;
                    Err(Error::InvalidResponse(ended))?;
                }
                let generic = unexplained(EXITED, &cli, &parser.unknown_events, &log).await;
                let error = if antigravity {
                    antigravity_failure(&diagnostics, &generic)
                } else {
                    turn_failure(&diagnostics, &generic)
                };
                Err(error)?;
            }
            if !parser.done {
                if let Some(refusal) = antigravity_notice(&parser.text).filter(|_| antigravity) {
                    log.update(|run| run.error_text = error_text(&[&parser.text]));
                    Err(Error::Other(refusal))?;
                }
                tracing::warn!(provider = %model.provider, "a native CLI answered without saying that it was done");
            }
        }
        log.update(|run| run.end = parser.end());
        let reason = parser.stop_reason();
        let message = AssistantMessage { content: vec![Content::text(parser.final_text())], api: model.api,
            provider: model.provider, model: model.id, usage: parser.usage, stop_reason: reason,
            error_message: None, native_run: log.read(), timestamp: now_ms() };
        if let Some(conversation) = conversation {
            conversation.ends(parser.conversation.as_deref(), &message);
        }
        yield AssistantMessageEvent::Done { reason, message };
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    mod conversation;
    mod folder;
    mod probes;
    mod step_limit;
    mod what_is_sent;

    /// Serializes the tests that write a stub CLI and run it. A fork that runs
    /// while another test still holds its stub open for writing makes that
    /// stub's exec fail with ETXTBSY on Linux.
    static SPAWN_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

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
        for id in ["auto", "gemini-9-max", "high"] {
            assert_eq!(antigravity_model_for_effort(id, Some(L::Low)), id);
        }
    }

    #[test]
    fn failed_results_retain_reported_usage() {
        for (mut parser, line) in [
            (
                Parser::default(),
                r#"{"type":"end","stopReason":"error","usage":{"input_tokens":12,"output_tokens":3}}"#,
            ),
            (
                Parser::default(),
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
            stream_with_executable(&model, &Context::default(), &options, |_| Ok((cli, None)))
                .unwrap();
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
                None,
                None,
                Path::new("/tmp/project with spaces"),
                "--help",
                None,
            )
            .unwrap();
            if provider == "grok" {
                assert_eq!(a.last().unwrap(), "--help");
            } else {
                assert!(!a.contains(&"--help".into()));
            }
            assert!(!a.contains(&"--model".into()));
            assert!(a.contains(&"/tmp/project with spaces".into()));
            assert!(!a.contains(&"--effort".into()));
            let a = args(
                provider,
                "test-model",
                Some("low"),
                None,
                Path::new("/tmp"),
                "hello",
                None,
            )
            .unwrap();
            assert!(a.windows(2).any(|a| a == ["--model", "test-model"]));
            assert!(a.windows(2).any(|a| a == ["--effort", "low"]));
        }
    }

    #[test]
    fn grok_gets_a_chosen_effort_only_where_its_levels_are_known() {
        use crate::types::ThinkingLevel::*;
        for (id, level, expected) in [
            ("grok-4.7", Some(Off), Some("low")),
            ("grok-4.7", Some(Medium), Some("medium")),
            ("grok-4.7", Some(Max), Some("xhigh")),
            ("grok-4.6", Some(Xhigh), Some("xhigh")),
            ("grok-4.5", Some(Xhigh), Some("high")),
            ("grok-4.7", None, None),
            ("auto", Some(High), None),
            ("grok-4.7-build-fast", Some(High), None),
        ] {
            let model = Model::openai_compat("grok", id, "", 1, 1);
            let options = StreamOptions {
                reasoning: level,
                ..Default::default()
            };
            let effort = effort_option(&model, id, &options);
            assert_eq!(effort, expected, "{id} {level:?}");
        }
    }

    #[test]
    fn every_offered_effort_changes_the_command() {
        let providers = ["grok", "antigravity"];
        super::super::assert_offered_efforts_differ(&providers, |model, _, options| {
            serde_json::json!(effort_option(model, &model.id, options))
        });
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
                Ok((agy.clone(), None))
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
            (1200, 52, 800, 12, 1252)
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

        for (said, expected) in [
            ("Error: authentication required", ANTIGRAVITY_SIGN_IN),
            (
                "Error: You have exhausted your quota on this model.",
                ANTIGRAVITY_QUOTA_SPENT,
            ),
            ("Error: private failure", EXITED),
        ] {
            fs::write(&agy, format!("#!/bin/sh\necho '{said}' >&2\nexit 1\n")).unwrap();
            let error = run().try_collect::<Vec<_>>().await.unwrap_err();
            assert_eq!(error.to_string(), expected);
        }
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
    fn a_parser_remembers_the_events_it_does_not_know() {
        for (mut parser, known, unknown) in [
            (
                Parser::default(),
                r#"{"type":"auto_compact_started"}"#,
                r#"{"type":"turn_end <b>","data":"private text"}"#,
            ),
            (
                antigravity_parser(),
                r#"{"event":"init","init":{"cwd":"/private"}}"#,
                r#"{"event":"turn_end <b>","result":{"response":"private text"}}"#,
            ),
        ] {
            assert!(parser.line(known).unwrap().is_empty());
            assert!(parser.unknown_events.is_empty());
            assert!(parser.line(unknown).unwrap().is_empty());
            assert_eq!(parser.unknown_events, BTreeSet::from(["turn_endb".into()]));
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_run_without_an_answer_names_the_cli_that_may_have_changed() {
        use futures::TryStreamExt;
        use std::{fs, os::unix::fs::PermissionsExt};

        let _spawn = SPAWN_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().canonicalize().unwrap();
        let grok = cwd.join("grok");
        let model = Model::openai_compat("grok", "auto", "", 100, 100);
        let options = StreamOptions {
            native_cli_authorized: true,
            native_cli_cwd: Some(cwd.clone()),
            ..Default::default()
        };
        let new_event = r#"{"type":"turn_end","data":"private text"}"#;
        for (version, run, expected) in [
            (
                r"printf 'grok 9.1 (abc)\033 [unified]\nmore\n'",
                "echo \"error: unexpected argument '--no-memory' found\" >&2; exit 2".to_string(),
                format!("{EXITED}; its version is grok 9.1 (abc) [unified]"),
            ),
            (
                "echo 9.1",
                format!("echo '{new_event}'; echo '{new_event}'"),
                format!(
                    "invalid response from provider: {NO_RESULT}; its version is 9.1; \
                     Ocean does not know its events turn_end"
                ),
            ),
            (
                "echo 9.1",
                "echo 'Welcome to the new grok'".to_string(),
                "invalid response from provider: invalid native CLI JSON; its version is 9.1"
                    .to_string(),
            ),
            (
                "exit 1",
                "exit 0".to_string(),
                format!("invalid response from provider: {NO_RESULT}"),
            ),
        ] {
            let script =
                format!("#!/bin/sh\nif [ \"$1\" = --version ]; then {version}; exit; fi\n{run}\n");
            fs::write(&grok, script).unwrap();
            fs::set_permissions(&grok, fs::Permissions::from_mode(0o700)).unwrap();
            let events = stream_with_executable(&model, &Context::default(), &options, |_| {
                Ok((grok.clone(), None))
            })
            .unwrap();
            let error = events.try_collect::<Vec<_>>().await.unwrap_err();
            assert_eq!(error.to_string(), expected);
        }
    }

    /// Runs `script` as Grok and returns its events with the record of the run.
    #[cfg(unix)]
    async fn recorded(
        script: &str,
        context: &Context,
        stop_at_step: bool,
    ) -> (Vec<Result<AssistantMessageEvent>>, NativeRun) {
        use futures::StreamExt;
        use std::{fs, os::unix::fs::PermissionsExt};
        let _spawn = SPAWN_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().canonicalize().unwrap();
        let grok = cwd.join("grok");
        let version = "[ \"$1\" = --version ] && echo 'grok 9.1' && exit";
        fs::write(&grok, format!("#!/bin/sh\n{version}\n{script}\n")).unwrap();
        fs::set_permissions(&grok, fs::Permissions::from_mode(0o700)).unwrap();
        let help = "--output-format --cwd --permission-mode --sandbox --no-memory --no-subagents \
                    --model --effort --prompt-file";
        let abilities = NativeAbilities::from_help(Some("grok 9.1".into()), help);
        let log = NativeRunLog::default();
        let options = StreamOptions {
            native_cli_authorized: true,
            native_cli_cwd: Some(cwd),
            native_run: Some(log.clone()),
            reasoning: Some(ThinkingLevel::High),
            ..Default::default()
        };
        let model = Model::openai_compat("grok", "grok-4.7", "", 100, 100);
        let installed = |_: &str| Ok((grok, abilities));
        let mut stream = stream_with_executable(&model, context, &options, installed).unwrap();
        let mut events = vec![];
        let reads = async {
            while let Some(event) = stream.next().await {
                let is_step = matches!(event, Ok(AssistantMessageEvent::NativeToolStart { .. }));
                events.push(event);
                if stop_at_step && is_step {
                    break;
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(30), reads)
            .await
            .expect("the run ends");
        drop(stream);
        (events, *log.read().unwrap())
    }

    #[cfg(unix)]
    const GROK_STEPS: &str = r#"
step() { echo "{\"type\":\"tool_call\",\"toolCallId\":\"$1\",\"toolName\":\"$2\",\"rawInput\":{\"$3\":\"$4\"}}"; }
ends() { echo "{\"type\":\"tool_call_update\",\"toolCallId\":\"$1\",\"status\":\"$2\"}"; }
key="sk-$(printf fixture)0123456789abcdef"
step 1 run_terminal_command command "curl -H 'Authorization: Bearer $key' localhost"
ends 1 failed
step 2 search_replace file_path src/lib.rs
"#;

    #[cfg(unix)]
    #[tokio::test]
    async fn a_failed_run_is_on_record_without_its_keys() {
        use crate::native_run::NativeStepState::{Error as Failed, Unfinished};
        let script = format!(
            "{GROK_STEPS}\necho '{{\"type\":\"new_event\"}}'\necho \"refused key $key\" >&2\nexit 3"
        );
        let (events, run) = recorded(&script, &Context::default(), false).await;
        let error = events.last().unwrap().as_ref().unwrap_err().to_string();
        assert!(error.contains("exited unsuccessfully"), "{error}");
        assert_eq!(run.version.as_deref(), Some("grok 9.1"));
        assert_eq!(run.effort.as_deref(), Some("high"));
        assert_eq!(run.end, NativeRunEnd::Failed);
        assert_eq!((run.exit_code, run.signal), (Some(3), None));
        assert_eq!(run.unknown_events, BTreeSet::from(["new_event".into()]));
        assert_eq!(run.error_text.as_deref(), Some("refused key [redacted]"));
        let states: Vec<_> = run.steps.iter().map(|step| step.state).collect();
        assert_eq!(states, [Failed, Unfinished]);
        let saved = serde_json::to_string(&run).unwrap();
        assert!(
            saved.contains("curl -H") && !saved.contains("fixture01"),
            "{saved}"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn the_record_says_how_a_run_ended() {
        let end = r#"echo '{"type":"text","data":"done"}'; echo '{"type":"end","stopReason":"end_turn"}'"#;
        let (events, run) =
            recorded(&format!("{GROK_STEPS}\n{end}"), &Context::default(), false).await;
        let Some(Ok(AssistantMessageEvent::Done { message, .. })) = events.last() else {
            panic!("expected an answer: {events:?}");
        };
        assert_eq!(message.native_run.as_deref(), Some(&run));
        assert_eq!((run.end, run.exit_code), (NativeRunEnd::Finished, Some(0)));
        assert_eq!((run.steps.len(), &run.error_text), (2, &None));
        let launches = events
            .iter()
            .filter(|event| matches!(event, Ok(AssistantMessageEvent::NativeToolStart { .. })));
        assert_eq!(launches.count(), 2, "the launch is not a step");

        let (_, run) = recorded(
            r#"echo '{"type":"error","message":"no such model"}'; sleep 30"#,
            &Context::default(),
            false,
        )
        .await;
        assert_eq!((run.end, run.exit_code), (NativeRunEnd::Failed, None));
        assert_eq!(run.error_text.as_deref(), Some("no such model"));

        let (_, run) = recorded("kill -9 $$", &Context::default(), false).await;
        assert_eq!((run.exit_code, run.signal), (None, Some(9)));

        let (_, run) = recorded(
            &format!("{GROK_STEPS}\nsleep 30"),
            &Context::default(),
            true,
        )
        .await;
        assert_eq!((run.end, run.steps.len()), (NativeRunEnd::Stopped, 1));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn the_record_counts_what_the_program_did_not_get() {
        let result = |id: &str| {
            Message::ToolResult(ToolResultMessage {
                tool_call_id: id.into(),
                tool_name: "bash".into(),
                content: vec![Content::text("r".repeat(20_000))],
                is_error: false,
                timestamp: 0,
            })
        };
        let old = (0..60).map(|i| Message::user_text(format!("{i:<2000}")));
        let context = Context {
            messages: old
                .chain([result("a"), Message::user_text("now")])
                .collect(),
            ..Default::default()
        };
        let (_, run) = recorded("exit 0", &context, false).await;
        assert_eq!(run.shortened_messages, 1);
        assert!((10..30).contains(&run.removed_messages), "{run:?}");
    }

    #[test]
    fn antigravity_uses_text_fallback_once() {
        let mut parser = antigravity_parser();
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
    fn a_failed_antigravity_run_says_why_without_quoting_the_cli() {
        for (reason, expected) in [
            (
                "You have exhausted your quota on this model.",
                "antigravity quota exhausted",
            ),
            (
                "request failed (429): Individual quota reached. Resets in 144h3m2s, run 7",
                "antigravity quota exhausted; resets in 144h3m2s",
            ),
            (
                "You have exhausted your capacity on this model. \
                 Your quota will reset after 1h29m26s.",
                "antigravity quota exhausted; resets in 1h29m26s",
            ),
            ("Error: authentication required", ANTIGRAVITY_SIGN_IN),
            (
                "Your AI credits balance is too low to continue.",
                OUT_OF_CREDIT,
            ),
            (
                "Your organization's prepaid balance is insufficient.",
                OUT_OF_CREDIT,
            ),
            ("model private-model is not recognized", TURN_FAILED),
            ("", TURN_FAILED),
        ] {
            let result = serde_json::json!({"event": "result", "result": {
                "status": "ERROR", "response": "", "error": reason
            }});
            // A tool that ran before the refusal does not hide it.
            for tools in [BTreeMap::new(), BTreeMap::from([(1, None)])] {
                let mut parser = antigravity_parser();
                parser.antigravity_tools = tools;
                let error = parser.line(&result.to_string()).unwrap_err();
                assert_eq!(error.to_string(), expected, "{reason}");
            }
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
    fn grok_answers_only_when_the_run_finished() {
        for (reason, expected) in [
            ("end_turn", Ok(StopReason::Stop)),
            ("max_tokens", Ok(StopReason::Length)),
            ("error", Err(TURN_FAILED)),
            (
                "refusal",
                Err("native CLI stopped before it finished: refusal"),
            ),
            (
                "hook_blocked",
                Err("native CLI stopped before it finished: hook_blocked"),
            ),
            (
                "new <reason>",
                Err("native CLI stopped before it finished: newreason"),
            ),
        ] {
            let mut p = Parser::default();
            p.line(r#"{"type":"text","data":"Half an answer"}"#)
                .unwrap();
            let end = serde_json::json!({
                "type": "end", "stopReason": reason, "usage": {"input_tokens": 3, "output_tokens": 1}
            });
            let ended = p.line(&end.to_string()).map(|_| p.stop_reason());
            assert_eq!(
                ended.map_err(|error| error.to_string()),
                expected.map_err(str::to_string),
                "{reason}"
            );
            assert_eq!(p.done, expected.is_ok(), "{reason}");
            assert_eq!(p.usage.total_tokens, 4, "{reason}");
        }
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
    async fn a_grok_turn_passes_the_effort_on_and_says_when_it_was_cut_off() {
        use futures::TryStreamExt;
        use std::{fs, os::unix::fs::PermissionsExt};

        let _spawn = SPAWN_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().canonicalize().unwrap();
        let grok = cwd.join("grok");
        // Answers with its own arguments.
        fs::write(
            &grok,
            r#"#!/bin/sh
printf '{"type":"text","data":"%s"}\n' "$*"
printf '{"type":"end","stopReason":"max_tokens"}\n'
"#,
        )
        .unwrap();
        fs::set_permissions(&grok, fs::Permissions::from_mode(0o700)).unwrap();
        let model = Model::openai_compat("grok", "grok-4.7", "", 100, 100);
        let options = StreamOptions {
            native_cli_authorized: true,
            native_cli_cwd: Some(cwd.clone()),
            reasoning: Some(ThinkingLevel::High),
            ..Default::default()
        };
        let events = stream_with_executable(&model, &Context::default(), &options, |_| {
            Ok((grok.clone(), None))
        })
        .unwrap()
        .try_collect::<Vec<_>>()
        .await
        .unwrap();
        let Some(AssistantMessageEvent::Done { reason, message }) = events.last() else {
            panic!("{events:?}");
        };
        let arguments = message.content[0].as_text().unwrap();
        assert!(arguments.contains("--model grok-4.7 --effort high"));
        assert_eq!(*reason, StopReason::Length);
        assert_eq!(message.stop_reason, StopReason::Length);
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
            Ok((grok.clone(), None))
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
        let events = stream_with_executable(&model, &Context::default(), &options, |_| {
            Ok((grok.clone(), None))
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
        let events = stream_with_executable(&model, &Context::default(), &options, |_| {
            Ok((grok.clone(), None))
        })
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
            None,
            None,
            Path::new("/tmp"),
            "/tmp/ocean-native-x.txt",
            None,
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
    fn an_option_that_the_installed_help_does_not_name_is_never_sent() {
        let help = |text: &str| NativeAbilities::from_help(Some("7.1".into()), text).unwrap();
        let grok = include_str!("../../../ocean-providers/tests/fixtures/grok_1.0.116_help.txt");
        let agy = include_str!("../../../ocean-providers/tests/fixtures/agy_1.6.1_help.txt");
        let run = |provider, abilities: Option<&NativeAbilities>| {
            let cwd = Path::new("/tmp");
            args(
                provider,
                "a-model",
                Some("low"),
                None,
                cwd,
                "/tmp/p.txt",
                abilities,
            )
        };
        for (provider, text) in [("grok", grok), ("antigravity", agy)] {
            let all = run(provider, None).unwrap();
            assert_eq!(run(provider, Some(&help(text))).unwrap(), all, "{provider}");
        }

        let mut without_effort = run("grok", None).unwrap();
        let effort = without_effort.iter().position(|a| a == "--effort").unwrap();
        without_effort.drain(effort..effort + 2);
        let old = help(&grok.replace("[aliases: --effort]", ""));
        assert_eq!(run("grok", Some(&old)).unwrap(), without_effort);

        let old = help(&grok.replace("      --sandbox <PROFILE>", ""));
        let error = "the installed grok CLI has no --sandbox, which Ocean needs; \
                     its version is 7.1";
        assert_eq!(run("grok", Some(&old)).unwrap_err().to_string(), error);
        let options = StreamOptions {
            native_cli_authorized: true,
            native_cli_cwd: Some(std::env::temp_dir()),
            ..Default::default()
        };
        let model = Model::openai_compat("grok", "auto", "", 100, 100);
        let started = stream_with_executable(&model, &Context::default(), &options, |_| {
            Ok(("/never/started".into(), Some(old)))
        });
        assert_eq!(started.err().unwrap().to_string(), error);
    }

    #[test]
    fn grok_always_runs_in_its_kernel_sandbox() {
        let a = args(
            "grok",
            "auto",
            None,
            None,
            Path::new("/tmp"),
            "/tmp/p.txt",
            None,
        )
        .unwrap();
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

        let e = turn_failure("CLI exited: socket timeout, secret-run-id", EXITED);
        assert!(matches!(&e, Error::Other(text) if text == EXITED));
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

    /// The text a Cursor run shows while it streams.
    fn cursor_shows(p: &mut Parser, messages: &[&str]) -> String {
        let mut shown = String::new();
        for text in messages {
            let line = serde_json::json!({
                "type": "assistant", "message": {"content": [{"type": "text", "text": text}]}
            });
            for event in p.line(&line.to_string()).unwrap() {
                if let AssistantMessageEvent::TextDelta { delta, .. } = event {
                    shown.push_str(&delta);
                }
            }
        }
        shown
    }

    #[test]
    fn cursor_text_comes_once_and_in_paragraphs() {
        let mut p = Parser::default();
        for line in [
            r#"{"type":"system","subtype":"init","session_id":"s","model":"auto"}"#,
            r#"{"type":"user","message":{"role":"user","content":[{"type":"text","text":"list"}]}}"#,
            r#"{"type":"thinking","subtype":"delta","text":"Private.","session_id":"s"}"#,
        ] {
            assert!(p.line(line).unwrap().is_empty());
        }
        // Each message comes in chunks and then whole.
        let mut shown = cursor_shows(&mut p, &["Listing", " them.", "Listing them."]);
        p.line(r#"{"type":"tool_call","subtype":"started","call_id":"1","tool_call":{"shellToolCall":{"args":{"command":"ls"}}}}"#).unwrap();
        shown += &cursor_shows(&mut p, &["One file", ": a.rs", "One file: a.rs"]);
        p.line(r#"{"type":"result","subtype":"success","is_error":false,"result":"Listing them.One file: a.rs","usage":{"inputTokens":30,"outputTokens":7,"cacheReadTokens":60,"cacheWriteTokens":10}}"#).unwrap();
        assert_eq!(shown, "Listing them.\n\nOne file: a.rs");
        assert_eq!(p.final_text(), shown);
        assert_eq!(p.usage.total_tokens, 107);

        // A CLI that sends only whole messages.
        let mut p = Parser::default();
        assert_eq!(cursor_shows(&mut p, &["One.", " Two."]), "One. Two.");
        // The summary has the last word.
        p.line(r#"{"type":"result","result":"One. Three."}"#)
            .unwrap();
        assert_eq!(p.final_text(), "One. Three.");
    }

    #[test]
    fn cursor_tools_have_their_name_and_outcome() {
        for (call, name, arguments, result, is_error) in [
            (
                r#"{"shellToolCall":{"args":{"command":"ls"}},"startedAtMs":"1"}"#,
                "shellToolCall",
                serde_json::json!({"command": "ls"}),
                r#"{"shellToolCall":{"result":{"success":{},"isBackground":false}},"completedAtMs":"2"}"#,
                false,
            ),
            (
                r#"{"shellToolCall":{"args":{"command":"false"}}}"#,
                "shellToolCall",
                serde_json::json!({"command": "false"}),
                r#"{"shellToolCall":{"result":{"failure":{"exitCode":1}}},"completedAtMs":"2"}"#,
                true,
            ),
            (
                r#"{"readToolCall":{"args":{"path":"a.rs"}}}"#,
                "readToolCall",
                serde_json::json!({"path": "a.rs"}),
                r#"{"readToolCall":{"result":{"error":{"errorMessage":"x"}}}}"#,
                true,
            ),
            (
                r#"{"function":{"name":"web_search","arguments":"{\"query\":\"ocean\"}"}}"#,
                "web_search",
                serde_json::json!({"query": "ocean"}),
                r#"{"function":{"name":"web_search","result":{"success":"found"}}}"#,
                false,
            ),
        ] {
            let mut p = Parser::default();
            let mut event = |subtype: &str, call: &str| {
                let line = format!(
                    r#"{{"type":"tool_call","subtype":"{subtype}","call_id":"1","tool_call":{call}}}"#
                );
                p.line(&line).unwrap().remove(0)
            };
            let AssistantMessageEvent::NativeToolStart {
                id,
                name: started,
                arguments: given,
            } = event("started", call)
            else {
                panic!("{call}");
            };
            assert_eq!((&*id, &*started, given), ("1", name, arguments));
            let AssistantMessageEvent::NativeToolEnd {
                id,
                name: ended,
                is_error: failed,
            } = event("completed", result)
            else {
                panic!("{result}");
            };
            assert_eq!((&*id, &*ended, failed), ("1", name, is_error));
        }
    }
    #[test]
    fn errors_do_not_echo_provider_bodies() {
        let e = Parser::default()
            .line(r#"{"type":"result","is_error":true,"result":"synthetic-secret"}"#)
            .unwrap_err();
        assert!(!e.to_string().contains("synthetic-secret"));
        assert!(Parser::default().line("not json synthetic-secret").is_err());
    }
    #[cfg(unix)]
    #[tokio::test]
    async fn grok_and_cursor_receive_the_prompt_built_for_them() {
        use futures::StreamExt;
        use std::{fs, os::unix::fs::PermissionsExt};

        let _spawn = SPAWN_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().canonicalize().unwrap();
        let cli = cwd.join("cli");
        // Grok reads a prompt file and has no stdin; Cursor reads stdin.
        fs::write(
            &cli,
            "#!/bin/sh\n[ \"$1\" = --version ] && exit\ncat > prompt\nfor arg; do test -f \"$arg\" && cat \"$arg\" > prompt; done\nexit 1\n",
        )
        .unwrap();
        fs::set_permissions(&cli, fs::Permissions::from_mode(0o700)).unwrap();
        let context = Context {
            system_prompt: Some("s".repeat(70_000)),
            messages: (0..60)
                .map(|i| Message::user_text(format!("{i:<1000}")))
                .collect(),
            ..Default::default()
        };
        let options = StreamOptions {
            native_cli_authorized: true,
            native_cli_cwd: Some(cwd.clone()),
            ..Default::default()
        };
        for provider in ["grok", "cursor"] {
            let model = Model::openai_compat(provider, "auto", "", 100, 100);
            let events =
                stream_with_executable(&model, &context, &options, |_| Ok((cli.clone(), None)))
                    .unwrap();
            let _ = events.collect::<Vec<_>>().await;
            let received = fs::read_to_string(cwd.join("prompt")).unwrap();
            assert!(received.len() <= 98_000, "{} bytes", received.len());
            assert_eq!(
                received,
                super::super::native_prompt::build(provider, &context)
                    .unwrap()
                    .text
            );
            fs::remove_file(cwd.join("prompt")).unwrap();
        }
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
