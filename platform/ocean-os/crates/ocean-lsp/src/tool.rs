//! The `lsp` agent tool: one tool, action-dispatched (oh-my-pi's shape).
//!
//! Actions: `status`, `diagnostics`, `definition`, `references`, `hover`,
//! `symbols`, `rename`, `rename_file`, `fixes`, `apply`, `reload`. Positions are
//! addressed model-friendly — by `file` + `line` (1-based) + `symbol` substring on
//! that line — never by character column, which models reliably get wrong.
//!
//! Starting a server needs permission, because it can run build scripts of the
//! project, and so does a call that writes. Whether a server runs is known when
//! permission is asked for and can change before the call, so a call starts one only
//! if its own question said so.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::Duration;

use async_trait::async_trait;
use ocean_runtime::types::{AgentTool, AgentToolResult, ToolExecutionResult};
use ocean_runtime::ToolProgress;
use ocean_spawn::folder::ask_one;
use serde_json::{json, Value};

use crate::client::{path_from_uri, uri_for, utf16_col, LspClient, STOPPED};
use crate::ledger::DiagnosticsLedger;
use crate::running::{key, Key, Servers, AT_ONCE};
use crate::servers::{server_for_file, ServerDef};

mod fixes;
mod rename;

use fixes::Offers;

/// How long a `diagnostics` action waits for the server to publish before
/// answering with what is known.
const DIAGNOSTICS_WAIT: Duration = Duration::from_secs(4);
/// How long a query waits for a server to finish indexing (rust-analyzer answers
/// `null` to questions asked mid-index).
const QUIESCENT_WAIT: Duration = Duration::from_secs(45);
/// Cap on locations/symbols/diagnostics rendered into one result.
const MAX_ROWS: usize = 50;

/// Session-scoped diagnostics ledgers. Keyed by session id so dedupe never
/// bleeds across sessions (a new session sees the full picture again).
fn ledgers() -> &'static Mutex<HashMap<String, DiagnosticsLedger>> {
    static LEDGERS: OnceLock<Mutex<HashMap<String, DiagnosticsLedger>>> = OnceLock::new();
    LEDGERS.get_or_init(|| Mutex::new(HashMap::new()))
}

pub struct LspTool {
    servers: Arc<Servers>,
    cwd: PathBuf,
    /// Ledger key; "adhoc" when the turn has no session.
    session_key: String,
    /// The servers that the calls whose permission was asked for last may start.
    may_start: Mutex<HashSet<Key>>,
    /// What `apply` can choose from.
    offers: Mutex<Offers>,
}

impl LspTool {
    pub fn new(cwd: PathBuf, session_id: Option<String>) -> Self {
        Self::among(Servers::shared(), cwd, session_id)
    }

    pub fn among(servers: Arc<Servers>, cwd: PathBuf, session_id: Option<String>) -> Self {
        Self {
            servers,
            cwd,
            session_key: session_id.unwrap_or_else(|| "adhoc".into()),
            may_start: Mutex::default(),
            offers: Mutex::default(),
        }
    }

    /// None while the disk does not answer. A call is asked about before its disk is.
    fn detect(&self) -> Vec<(&'static ServerDef, PathBuf)> {
        let servers = Arc::clone(&self.servers);
        ask_one(&self.cwd, move |cwd| servers.detect(cwd)).unwrap_or_default()
    }

    fn server_for(&self, path: &Path) -> Result<(&'static ServerDef, PathBuf), String> {
        let detected = self.detect();
        server_for_file(&detected, path)
            .cloned()
            .ok_or_else(|| format!("no language server available for {}", path.display()))
    }

    /// The servers that a symbol search asks, and those for which there is no room.
    fn servers_for_symbols(&self) -> (Vec<(&'static ServerDef, PathBuf)>, Vec<&'static str>) {
        let mut asked = self.detect();
        asked.sort_by_key(|(def, root)| self.servers.find(def, root).is_none());
        let left_out = asked.split_off(AT_ONCE.min(asked.len()));
        let left_out = left_out.iter().map(|(def, _)| def.name).collect();
        (asked, left_out)
    }

    /// The servers that a call needs.
    fn needed_by(&self, action: &str, args: &Value) -> Vec<(&'static ServerDef, PathBuf)> {
        match action {
            "symbols" => self.servers_for_symbols().0,
            "diagnostics" | "definition" | "references" | "hover" | "rename" | "rename_file"
            | "fixes" => {
                let server = self.resolve_file(args, "file");
                let server = server.and_then(|path| self.server_for(&path));
                server.into_iter().collect()
            }
            _ => Vec::new(),
        }
    }

    fn may_start(&self) -> MutexGuard<'_, HashSet<Key>> {
        self.may_start.lock().unwrap_or_else(|p| p.into_inner())
    }

    async fn client(&self, def: &'static ServerDef, root: &Path) -> Result<Arc<LspClient>, String> {
        if let Some(client) = self.servers.find(def, root) {
            return Ok(client);
        }
        if let Some(why) = self.servers.refusal(def, root) {
            return Err(why);
        }
        if !self.may_start().remove(&key(def, root)) {
            return Err(format!(
                "{} has stopped; repeat the call to start it again",
                def.name
            ));
        }
        self.servers.get_or_start(def, root).await
    }

    /// A client that knows its open files as they are now, and what to say if it has not
    /// loaded the project.
    async fn ready(
        &self,
        def: &'static ServerDef,
        root: &Path,
    ) -> Result<(Arc<LspClient>, String), String> {
        let client = self.client(def, root).await?;
        let doubt = match client.wait_quiescent(QUIESCENT_WAIT).await {
            true => String::new(),
            false => format!(
                "\n({} is still loading the project, so this may be incomplete)",
                client.server
            ),
        };
        client.refresh_open().await.map_err(|e| e.to_string())?;
        Ok((client, doubt))
    }

    /// The same for a question about `path`.
    async fn ready_for(&self, path: &Path) -> Result<(Arc<LspClient>, String), String> {
        let (def, root) = self.server_for(path)?;
        let (client, doubt) = self.ready(def, &root).await?;
        client.ensure_open(path).await.map_err(|e| e.to_string())?;
        Ok((client, doubt))
    }

    fn resolve_file(&self, args: &Value, name: &str) -> Result<PathBuf, String> {
        let file = args
            .get(name)
            .and_then(|v| v.as_str())
            .ok_or_else(|| format!("missing '{name}'"))?;
        let p = Path::new(file);
        Ok(if p.is_absolute() {
            p.to_path_buf()
        } else {
            self.cwd.join(p)
        })
    }
}

/// Whether a rename writes, or only shows what it would change.
fn applies(args: &Value) -> bool {
    args["apply"].as_bool().unwrap_or(false)
}

/// What a call names in a file.
#[derive(Clone, Copy)]
struct Symbol<'a> {
    /// From 1 on.
    line: usize,
    name: &'a str,
    /// Which one of that name on the line, from 1 on.
    occurrence: usize,
}

impl<'a> Symbol<'a> {
    fn of(args: &'a Value) -> Result<Self, String> {
        let line = args["line"].as_u64().ok_or("missing 'line' (1-based)")?;
        let name = args["symbol"].as_str();
        Ok(Self {
            line: line as usize,
            name: name.ok_or("missing 'symbol' (a substring of the target line)")?,
            occurrence: args["occurrence"].as_u64().unwrap_or(1).max(1) as usize,
        })
    }

    /// Where it is in the `text` of the file `path`, as a server counts. When it is not
    /// there, that is an error and never a guess: the model has to read the file again.
    fn position(self, path: &Path, text: &str) -> Result<Value, String> {
        let Self {
            line: number,
            name,
            occurrence,
        } = self;
        let path = path.display();
        let at = number.checked_sub(1);
        let line = at.and_then(|at| text.lines().nth(at));
        let line = line.ok_or_else(|| format!("{path} has no line {number}"))?;
        let Some((col, _)) = line.match_indices(name).nth(occurrence - 1) else {
            return Err(format!(
                "symbol {name:?} not found {occurrence} time(s) on line {number} of {path} \
                 (line is: {line:?}); re-read the file"
            ));
        };
        Ok(json!({ "line": number - 1, "character": utf16_col(line, col) }))
    }
}

#[async_trait]
impl AgentTool for LspTool {
    fn places(&self, args: &Value) -> Vec<PathBuf> {
        let named = ["file", "new_file"].map(|name| self.resolve_file(args, name).ok());
        let named = named.into_iter().flatten();
        std::iter::once(self.cwd.clone()).chain(named).collect()
    }
    fn name(&self) -> &str {
        "lsp"
    }
    fn description(&self) -> &str {
        "Code intelligence via the project's language servers (rust-analyzer, typescript, pyright, gopls — auto-detected). \
         action ∈ {status, diagnostics, definition, references, hover, symbols, rename, rename_file, fixes, apply, reload}. \
         Positions are file + line (1-based) + symbol (a substring on that line). \
         diagnostics: pass file; only NEW problems since the last check are shown (all:true for everything). \
         rename: pass new_name; preview by default, apply:true to write. \
         rename_file: pass file and new_file; moves the file and changes the imports that name it, all or nothing; \
         preview by default, apply:true to write. \
         fixes: numbered diffs that the server offers, nothing is written; pass file and line (and symbol) for repairs \
         there, or file alone for its imports and formatting. \
         apply: writes one of those; pass its number and the same file. \
         symbols: pass query for a workspace symbol search."
    }
    fn requires_permission(&self) -> bool {
        true
    }
    fn permission_for(&self, args: &Value) -> Option<String> {
        let action = args["action"].as_str()?;
        let mut starts = Vec::new();
        for (def, root) in self.needed_by(action, args) {
            let key = key(def, &root);
            // A server that gets no other try answers with why.
            let runs = self.servers.find(def, &root).is_some();
            if runs || self.servers.refusal(def, &root).is_some() {
                self.may_start().remove(&key);
            } else {
                self.may_start().insert(key);
                starts.push(def.name);
            }
        }
        let start = (!starts.is_empty()).then(|| format!("start {}", starts.join(" and ")));
        let other = match action {
            "rename" | "rename_file" if applies(args) => Some(action.to_owned()),
            "apply" => Some("apply".to_owned()),
            // Other chats use the servers too.
            "reload" => Some("reload".to_owned()),
            _ => None,
        };
        let asked: Vec<_> = start.into_iter().chain(other).collect();
        (!asked.is_empty()).then(|| format!("lsp {}", asked.join(" and ")))
    }
    /// A question can take minutes while a server loads the project, and the undo record
    /// of other chats waits for calls that write.
    fn writes_files_for(&self, args: &Value) -> bool {
        match args["action"].as_str() {
            Some("rename" | "rename_file") => applies(args),
            action => action == Some("apply"),
        }
    }
    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "action": {"type": "string", "enum": ["status", "diagnostics", "definition", "references", "hover", "symbols", "rename", "rename_file", "fixes", "apply", "reload"]},
                "file": {"type": "string", "description": "Path (absolute or cwd-relative)"},
                "line": {"type": "integer", "description": "1-based line of the symbol"},
                "symbol": {"type": "string", "description": "Substring of the target line naming the symbol"},
                "occurrence": {"type": "integer", "description": "Nth occurrence of symbol on the line (default 1)"},
                "query": {"type": "string", "description": "symbols: workspace symbol query"},
                "new_name": {"type": "string", "description": "rename: the new identifier"},
                "new_file": {"type": "string", "description": "rename_file: the new path"},
                "apply": {"type": "boolean", "description": "rename, rename_file: write the edits (default false = preview)"},
                "number": {"type": "integer", "description": "apply: which of the changes that fixes listed"},
                "all": {"type": "boolean", "description": "diagnostics: include already-reported problems (default false)"}
            },
            "required": ["action"]
        })
    }

    async fn execute(&self, id: &str, args: Value) -> Result<AgentToolResult, String> {
        self.execute_reporting(id, args, ToolProgress::default())
            .await
            .map(ToolExecutionResult::into_result)
    }

    async fn execute_reporting(
        &self,
        _id: &str,
        args: Value,
        progress: ToolProgress,
    ) -> Result<ToolExecutionResult, String> {
        self.run(args, &progress)
            .await
            .map(ToolExecutionResult::plain)
    }
}

impl LspTool {
    async fn run(&self, args: Value, progress: &ToolProgress) -> Result<AgentToolResult, String> {
        let action = args
            .get("action")
            .and_then(|v| v.as_str())
            .ok_or("missing 'action'")?;
        match action {
            "status" => {
                let detected = self.detect();
                if detected.is_empty() {
                    return Ok(AgentToolResult::text(
                        "no language servers detected (no root marker + binary pair found)",
                    ));
                }
                let rows = detected.iter().map(|(def, root)| {
                    let status = self.servers.status(def, root);
                    format!("{}\troot={}\t{status}\n", def.name, root.display())
                });
                Ok(AgentToolResult::text(rows.collect::<String>()))
            }
            "reload" => {
                let count = self.servers.close_in(&self.cwd).await;
                Ok(AgentToolResult::text(format!(
                    "closed {count} server(s); the next call that needs one starts it"
                )))
            }
            "diagnostics" => {
                let path = self.resolve_file(&args, "file")?;
                let (client, mut doubt) = self.ready_for(&path).await?;
                let diags = client.wait_for_diagnostics(&path, DIAGNOSTICS_WAIT).await;
                if client.fresh_report(&path).is_none() {
                    if client.stopped_at().is_some() {
                        return Err(STOPPED.into());
                    }
                    if client.last_report(&path).is_none() {
                        return Ok(AgentToolResult::text(format!(
                            "{} has reported nothing on this file yet, neither that it is fine \
                             nor that it is not{doubt}",
                            client.server
                        )));
                    }
                    doubt.push_str("\n(the last report, there is none on the present text yet)");
                }
                let all = args.get("all").and_then(|v| v.as_bool()).unwrap_or(false);
                let mut ledgers = ledgers().lock().unwrap_or_else(|p| p.into_inner());
                let ledger = ledgers.entry(self.session_key.clone()).or_default();
                let shown = if all {
                    ledger.reset(&path);
                    let _ = ledger.reduce(&path, &diags); // record for next time
                    diags.clone()
                } else {
                    ledger.reduce(&path, &diags)
                };
                if shown.is_empty() {
                    return Ok(AgentToolResult::text(if diags.is_empty() {
                        format!("no diagnostics{doubt}")
                    } else {
                        format!(
                            "no NEW diagnostics ({} known problem(s) already reported; pass all:true to see them){doubt}",
                            diags.len()
                        )
                    }));
                }
                let mut out = String::new();
                for d in shown.iter().take(MAX_ROWS) {
                    out.push_str(&format!("line {} {}: {}\n", d.line, d.severity, d.message));
                }
                if shown.len() > MAX_ROWS {
                    out.push_str(&format!("[+{} more]\n", shown.len() - MAX_ROWS));
                }
                out.push_str(doubt.trim_start());
                Ok(AgentToolResult::text(out))
            }
            "definition" | "references" | "hover" => {
                let path = self.resolve_file(&args, "file")?;
                let symbol = Symbol::of(&args)?;
                let (client, doubt) = self.ready_for(&path).await?;
                let text = client.current(&path).await.map_err(|e| format!("{e:#}"))?;
                let method = match action {
                    "definition" => "textDocument/definition",
                    "references" => "textDocument/references",
                    _ => "textDocument/hover",
                };
                let mut params = json!({
                    "textDocument": { "uri": uri_for(&path) },
                    "position": symbol.position(&path, &text)?
                });
                if action == "references" {
                    params["context"] = json!({ "includeDeclaration": true });
                }
                let result = client.request(method, params).await?;
                let answer = match action {
                    "hover" => render_hover(&result),
                    _ => render_locations(&result),
                };
                Ok(AgentToolResult::text(answer + &doubt))
            }
            "symbols" => {
                let query = args
                    .get("query")
                    .and_then(|v| v.as_str())
                    .ok_or("missing 'query'")?;
                let (asked, left_out) = self.servers_for_symbols();
                if asked.is_empty() {
                    return Err("no language server available in this workspace".into());
                }
                let (mut found, mut notes) = (Vec::new(), String::new());
                let mut failures = 0;
                for (def, root) in &asked {
                    let answer = async {
                        let (client, doubt) = self.ready(def, root).await?;
                        let params = json!({ "query": query });
                        let symbols = client.request("workspace/symbol", params).await?;
                        Ok::<_, String>((symbols, doubt))
                    };
                    match answer.await {
                        Ok((symbols, doubt)) => {
                            found.extend(symbols.as_array().into_iter().flatten().cloned());
                            notes.push_str(&doubt);
                        }
                        Err(error) => {
                            failures += 1;
                            notes.push_str(&format!("\n({} did not answer: {error})", def.name));
                        }
                    }
                }
                if failures == asked.len() {
                    return Err(notes.trim_start().to_owned());
                }
                if !left_out.is_empty() {
                    let names = left_out.join(", ");
                    notes.push_str(&format!(
                        "\n(not asked: {names}; only {AT_ONCE} servers run at once)"
                    ));
                }
                let rows = render_symbols(&Value::Array(found));
                Ok(AgentToolResult::text(rows.trim_end().to_owned() + &notes))
            }
            "rename" => self.rename(&args, progress).await,
            "rename_file" => self.rename_file(&args, progress).await,
            "fixes" => self.fixes(&args).await,
            "apply" => self.apply(&args, progress).await,
            other => Err(format!("unknown action: {other}")),
        }
    }
}

/// Render Location | Location[] | LocationLink[] as `path:line` rows.
fn render_locations(result: &Value) -> String {
    let mut rows: Vec<String> = Vec::new();
    let mut push_loc = |v: &Value| {
        let uri = v
            .get("uri")
            .or_else(|| v.get("targetUri"))
            .and_then(|u| u.as_str());
        let range = v.get("range").or_else(|| v.get("targetSelectionRange"));
        if let (Some(uri), Some(range)) = (uri, range) {
            if let (Some(path), Some(line)) = (
                path_from_uri(uri),
                range
                    .get("start")
                    .and_then(|s| s.get("line"))
                    .and_then(|l| l.as_u64()),
            ) {
                rows.push(format!("{}:{}", path.display(), line + 1));
            }
        }
    };
    match result {
        Value::Array(arr) => arr.iter().for_each(&mut push_loc),
        Value::Null => {}
        one => push_loc(one),
    }
    rows.dedup();
    if rows.is_empty() {
        return "(no results)".into();
    }
    let total = rows.len();
    let mut out = rows
        .into_iter()
        .take(MAX_ROWS)
        .collect::<Vec<_>>()
        .join("\n");
    if total > MAX_ROWS {
        out.push_str(&format!("\n[+{} more]", total - MAX_ROWS));
    }
    out
}

/// Render a Hover result's contents to plain text.
fn render_hover(result: &Value) -> String {
    fn content_text(v: &Value) -> String {
        match v {
            Value::String(s) => s.clone(),
            Value::Object(o) => o
                .get("value")
                .and_then(|x| x.as_str())
                .unwrap_or_default()
                .to_string(),
            Value::Array(arr) => arr.iter().map(content_text).collect::<Vec<_>>().join("\n"),
            _ => String::new(),
        }
    }
    let text = result.get("contents").map(content_text).unwrap_or_default();
    if text.trim().is_empty() {
        return "(no hover info)".into();
    }
    const MAX: usize = 4000;
    if text.len() > MAX {
        let mut cut = MAX;
        while cut > 0 && !text.is_char_boundary(cut) {
            cut -= 1;
        }
        format!("{}…", &text[..cut])
    } else {
        text
    }
}

/// Render workspace/symbol results.
fn render_symbols(result: &Value) -> String {
    let Some(arr) = result.as_array() else {
        return "(no results)".into();
    };
    if arr.is_empty() {
        return "(no results)".into();
    }
    const KINDS: &[&str] = &[
        "?",
        "file",
        "module",
        "namespace",
        "package",
        "class",
        "method",
        "property",
        "field",
        "constructor",
        "enum",
        "interface",
        "function",
        "variable",
        "constant",
        "string",
        "number",
        "boolean",
        "array",
        "object",
        "key",
        "null",
        "enum-member",
        "struct",
        "event",
        "operator",
        "type-param",
    ];
    let mut out = String::new();
    for s in arr.iter().take(MAX_ROWS) {
        let name = s.get("name").and_then(|n| n.as_str()).unwrap_or("?");
        let kind = s
            .get("kind")
            .and_then(|k| k.as_u64())
            .and_then(|k| KINDS.get(k as usize))
            .unwrap_or(&"?");
        let loc = s.get("location").map(render_locations).unwrap_or_default();
        out.push_str(&format!("{kind}\t{name}\t{loc}\n"));
    }
    if arr.len() > MAX_ROWS {
        out.push_str(&format!("[+{} more]\n", arr.len() - MAX_ROWS));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn render_locations_handles_all_shapes() {
        // Single Location
        let one = json!({ "uri": "file:///w/a.rs", "range": { "start": { "line": 4, "character": 0 }, "end": { "line": 4, "character": 5 } } });
        assert_eq!(render_locations(&one), "/w/a.rs:5");
        // Array of LocationLink
        let links = json!([{ "targetUri": "file:///w/b.rs", "targetSelectionRange": { "start": { "line": 0, "character": 0 }, "end": { "line": 0, "character": 1 } } }]);
        assert_eq!(render_locations(&links), "/w/b.rs:1");
        assert_eq!(render_locations(&Value::Null), "(no results)");

        let path = std::env::temp_dir().join("café #100%20?.rs");
        let encoded =
            json!({ "uri": uri_for(&path), "range": { "start": { "line": 0, "character": 0 } } });
        assert_eq!(render_locations(&encoded), format!("{}:1", path.display()));
    }

    #[test]
    fn render_hover_extracts_contents_from_all_shapes() {
        // MarkedString: bare string.
        assert_eq!(render_hover(&json!({ "contents": "plain" })), "plain");
        // HoverContents object: only `value` is kept.
        assert_eq!(
            render_hover(&json!({ "contents": { "kind": "markdown", "value": "md" } })),
            "md"
        );
        // MarkedString array: strings and objects join line-wise.
        assert_eq!(
            render_hover(&json!({ "contents": ["a", { "value": "b" }] })),
            "a\nb"
        );
    }

    #[test]
    fn render_hover_reports_blank_or_missing_contents() {
        assert_eq!(render_hover(&json!({})), "(no hover info)");
        assert_eq!(
            render_hover(&json!({ "contents": null })),
            "(no hover info)"
        );
        assert_eq!(
            render_hover(&json!({ "contents": " \n\t" })),
            "(no hover info)"
        );
    }

    #[test]
    fn render_hover_truncates_long_text_on_a_char_boundary() {
        // Plain ASCII is cut at exactly 4000 bytes.
        let ascii = "a".repeat(5000);
        let expected = format!("{}…", "a".repeat(4000));
        assert_eq!(render_hover(&json!({ "contents": ascii })), expected);

        // Byte 4000 falls inside the two-byte 'é'; the cut must back up to
        // the previous char boundary instead of slicing mid-char.
        let multibyte = format!("{}é…", "a".repeat(3999));
        assert_eq!(multibyte.len(), 4004);
        assert!(!multibyte.is_char_boundary(4000));
        let expected = format!("{}…", "a".repeat(3999));
        assert_eq!(render_hover(&json!({ "contents": multibyte })), expected);
    }

    #[test]
    fn render_symbols_renders_kind_name_and_location() {
        // Non-array results and an empty array report no results.
        assert_eq!(render_symbols(&Value::Null), "(no results)");
        assert_eq!(render_symbols(&json!({ "foo": "bar" })), "(no results)");
        assert_eq!(render_symbols(&json!([])), "(no results)");

        assert_eq!(
            render_symbols(&json!([{
                "name": "foo",
                "kind": 12,
                "location": {
                    "uri": "file:///w/a.rs",
                    "range": { "start": { "line": 4, "character": 0 } }
                }
            }])),
            "function\tfoo\t/w/a.rs:5\n"
        );

        // kind 0, an unknown kind and a missing kind all render "?"; so does
        // a missing name, and a missing location leaves the column empty.
        let loc = || json!({ "uri": "file:///w/a.rs", "range": { "start": { "line": 0, "character": 0 } } });
        assert_eq!(
            render_symbols(&json!([
                { "name": "a", "kind": 0, "location": loc() },
                { "name": "b", "kind": 99, "location": loc() },
                { "name": "c", "location": loc() },
                { "kind": 12, "location": loc() },
                { "name": "d", "kind": 12 }
            ])),
            concat!(
                "?\ta\t/w/a.rs:1\n",
                "?\tb\t/w/a.rs:1\n",
                "?\tc\t/w/a.rs:1\n",
                "function\t?\t/w/a.rs:1\n",
                "function\td\t\n"
            )
        );
    }

    #[test]
    fn render_symbols_caps_rows_at_fifty() {
        let sym = |name: String| {
            json!({
                "name": name,
                "kind": 12,
                "location": { "uri": "file:///w/a.rs", "range": { "start": { "line": 0 } } }
            })
        };
        let many: Vec<Value> = (0..51).map(|i| sym(format!("s{}", i))).collect();
        let expected = (0..50)
            .map(|i| format!("function\ts{}\t/w/a.rs:1\n", i))
            .chain(std::iter::once("[+1 more]\n".to_string()))
            .collect::<String>();
        assert_eq!(render_symbols(&Value::Array(many)), expected);
    }

    fn tool_in(cwd: &Path) -> LspTool {
        LspTool::new(cwd.to_path_buf(), None)
    }

    #[test]
    fn resolve_file_keeps_absolute_path() {
        let cwd = std::env::temp_dir().join("ocean-lsp-cwd");
        let abs = std::env::temp_dir().join("elsewhere").join("a.rs");
        let got = tool_in(&cwd)
            .resolve_file(&json!({ "file": abs.to_str().unwrap() }), "file")
            .unwrap();
        assert_eq!(got, abs);
    }

    #[test]
    fn resolve_file_joins_relative_path_to_cwd() {
        let cwd = std::env::temp_dir().join("ocean-lsp-cwd");
        let got = tool_in(&cwd)
            .resolve_file(&json!({ "file": "src/a.rs" }), "file")
            .unwrap();
        assert_eq!(got, cwd.join("src/a.rs"));
    }

    #[test]
    fn resolve_file_errors_when_file_missing_or_not_a_string() {
        let tool = tool_in(&std::env::temp_dir());
        assert_eq!(
            tool.resolve_file(&json!({}), "file"),
            Err("missing 'file'".to_string())
        );
        assert_eq!(
            tool.resolve_file(&json!({ "file": 42 }), "file"),
            Err("missing 'file'".to_string())
        );
    }
}
