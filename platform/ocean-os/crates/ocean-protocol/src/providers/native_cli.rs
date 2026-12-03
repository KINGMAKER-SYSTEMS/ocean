//! Native coding hosts. Execution is an explicitly unrestricted delegation,
//! not a substitute for Ocean's per-tool approval path. Never retry a launch.
use crate::{types::*, AssistantMessageEventStream, Error, Result};
use serde_json::Value;
use std::{
    path::{Path, PathBuf},
    process::Stdio,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::Command,
};

const MAX_LINE: usize = 1024 * 1024;
const MAX_TEXT: usize = 8 * 1024 * 1024;

fn executable(provider: &str) -> Result<PathBuf> {
    let name = match provider {
        "grok" => "grok",
        "cursor" => "cursor-agent",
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
            "--always-approve",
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
        _ => return Err(Error::UnsupportedProvider(provider.into())),
    };
    if model != "auto" {
        args.extend(["--model".into(), model.into()]);
    }
    if provider == "grok" {
        args.extend(["--prompt-file".into(), prompt.into()]);
    } else {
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
    tools: std::collections::BTreeMap<String, String>,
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
    fn line(&mut self, line: &str) -> Result<Vec<AssistantMessageEvent>> {
        let v: Value = serde_json::from_str(line)
            .map_err(|_| Error::InvalidResponse("invalid native CLI JSON".into()))?;
        let mut out = vec![];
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
                if std::mem::take(&mut self.after_tool)
                    && !data.is_empty()
                    && !self.text.is_empty()
                    && !self.text.ends_with('\n')
                {
                    self.text("\n\n", &mut out)?;
                }
                self.text(data, &mut out)?;
            }
            "thought" | "usage" | "available_commands" => {}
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
                let stop = v["stopReason"].as_str().unwrap_or("end_turn");
                if matches!(stop, "error" | "refusal") {
                    return Err(Error::Other(
                        "native CLI turn failed (check CLI login/status)".into(),
                    ));
                }
                self.read_usage(&v["usage"]);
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
                if v["is_error"] == true
                    || matches!(
                        v["subtype"].as_str(),
                        Some("error" | "error_during_execution" | "error_max_turns")
                    )
                {
                    return Err(Error::Other(
                        "native CLI turn failed (check CLI login/status)".into(),
                    ));
                }
                let result = v["result"].as_str().unwrap_or("");
                if self.text.is_empty() {
                    self.text(result, &mut out)?;
                } else if !result.is_empty() && result.trim() != self.text.trim() {
                    // Streamed chunks and the terminal summary disagree (snapshot
                    // repeats or missed deltas): keep the CLI's summary as final.
                    self.final_text = Some(result.to_owned());
                }
                self.read_usage(&v["usage"]);
                self.done = true;
            }
            "error" => {
                return Err(Error::Other(
                    "native CLI error (check CLI login/status)".into(),
                ))
            }
            // Init/user/heartbeat and future metadata do not contain assistant text.
            _ => {}
        }
        Ok(out)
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
    let prompt = serde_json::to_string(&serde_json::json!({
        "system": context.system_prompt, "conversation": context.messages,
        "instruction": "Continue this Ocean conversation. Use your native tools as needed."
    }))?;
    // NamedTempFile is create-new, mode 0600, and removes its owned file on drop.
    // grok parses `*.json` prompt files as ACP content blocks; force plain text.
    let mut prompt_file = tempfile::Builder::new()
        .prefix("ocean-native-")
        .suffix(".txt")
        .tempfile()?;
    if model.provider == "grok" {
        use std::io::Write;
        prompt_file.write_all(prompt.as_bytes())?;
        prompt_file.flush()?;
    }
    let prompt_path = prompt_file
        .path()
        .to_str()
        .ok_or_else(|| Error::Other("native prompt path requires UTF-8".into()))?;
    let mut cmd = Command::new(executable(&model.provider)?);
    cmd.args(args(&model.provider, &model.id, cwd, prompt_path)?)
        .current_dir(cwd)
        .stdin(if model.provider == "cursor" {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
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
        let _prompt_file = prompt_file; // keep private input alive through execution
        if let Some(mut stdin) = child.stdin.take() {
            let write = async { stdin.write_all(prompt.as_bytes()).await?; stdin.shutdown().await };
            let result = tokio::select! {
                biased;
                _ = cancel.cancelled() => Err(Error::Cancelled),
                result = tokio::time::timeout(std::time::Duration::from_secs(10), write) =>
                    result.map_err(|_| Error::Other("native CLI input timeout".into())).and_then(|r| r.map_err(Error::Io)),
            };
            result?;
        }
        let mut reader = BufReader::new(child.stdout.take().expect("piped stdout"));
        let mut parser = Parser { cursor: model.provider == "cursor", ..Default::default() };
        let mut line = Vec::new();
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
            for event in parser.line(line)? { yield event; }
        }
        let status = tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(Error::Cancelled),
            status = child.wait() => status.map_err(Error::Io),
        }?;
        if !status.success() { Err(Error::Other("native CLI exited unsuccessfully (check CLI login/status)".into()))?; }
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
    #[test]
    fn commands_are_headless_and_prompt_is_not_an_option() {
        for provider in ["grok", "cursor"] {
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
