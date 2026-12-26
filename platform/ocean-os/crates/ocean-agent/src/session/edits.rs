//! Which files a session's edit tools wrote.
//!
//! Earlier versions dropped the rows that hold the edits as a session grew, so the
//! record keeps the files by itself. The text of an edit is only in its row.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};

use ocean_spawn::folder::{ask_about_files, NoAnswer};

use super::*;

/// How often the edit tools wrote each file, by its whole path.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct EditRecord {
    files: BTreeMap<String, u32>,
    /// The folders they ran in, which their rows do not name.
    folders: BTreeSet<String>,
    /// Rows had been dropped before the record began, and their edits with them.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    incomplete: bool,
}

impl EditRecord {
    /// The record of a session stored without one.
    pub(super) fn of_rows(rows: &[Message], cwd: &Path, incomplete: bool) -> Self {
        let mut record = Self {
            incomplete,
            ..Self::default()
        };
        record.add(rows, cwd);
        record
    }

    /// Adds the edits in `rows`, which were made in `cwd`.
    pub(crate) fn add(&mut self, rows: &[Message], cwd: &Path) {
        for (path, _) in edits_in(rows) {
            self.folders.insert(cwd.to_string_lossy().into_owned());
            let file = cwd.join(path).to_string_lossy().into_owned();
            *self.files.entry(file).or_default() += 1;
        }
    }
}

/// What a comparison of a session's folder needs of the session.
#[derive(Debug, Clone, Default)]
pub struct SessionWork {
    pub folder: Option<PathBuf>,
    /// The commit the folder was at when the session started.
    pub start_commit: Option<String>,
    pub created_ms: i64,
    /// Each file its edit tools wrote.
    pub edits: BTreeMap<PathBuf, FileEdits>,
    /// Whether edits from before the record began may be missing.
    pub edits_incomplete: bool,
    /// How many files are left out of `edits` because their disk does not answer.
    pub silent: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FileEdits {
    pub count: u32,
    /// The newest of them as lines of a diff, as far as they are still stored
    /// and surely belong to this file.
    pub stored: Vec<String>,
}

impl SessionWork {
    pub(crate) fn folder_of(session: &Session) -> Option<&Path> {
        let folder = session.cwd.as_ref().or(session.workspace_root.as_ref());
        folder.map(Path::new)
    }

    /// Asks the disks with the folder and the files, which can be on others. This blocks.
    pub(crate) fn of(session: &Session) -> Result<Self, NoAnswer> {
        let folder = Self::folder_of(session).map(|folder| ask_one(folder, settled));
        let folder = folder.transpose()?;
        let record = &session.edits.files;
        let real = ask_about_files(record.keys().map(PathBuf::from).collect(), settled);
        let mut edits: BTreeMap<PathBuf, FileEdits> = BTreeMap::new();
        let mut silent = 0;
        for (file, count) in record {
            match real.get(Path::new(file)) {
                Some(real) => edits.entry(real.clone()).or_default().count += count,
                None => silent += 1,
            }
        }
        for (path, lines) in edits_in(&session.messages) {
            // A session that moved may have written this name in two folders.
            let folders = session.edits.folders.iter();
            let files = folders.map(|folder| Path::new(folder).join(&path));
            let files = files.filter(|file| record.contains_key(&*file.to_string_lossy()));
            let files: Option<BTreeSet<_>> = files.map(|file| real.get(&file)).collect();
            if let [file] = Vec::from_iter(files.unwrap_or_default()).as_slice() {
                let edits = edits.entry(file.to_path_buf()).or_default();
                edits.stored.push(lines);
            }
        }
        Ok(Self {
            folder,
            start_commit: session.git_commit.clone(),
            created_ms: session.created_ms,
            edits,
            edits_incomplete: session.edits.incomplete,
            silent,
        })
    }
}

/// `path` without symbolic links, as far as it exists.
pub(super) fn settled(path: &Path) -> PathBuf {
    if let Ok(real) = path.canonicalize() {
        return real;
    }
    match (path.parent(), path.file_name()) {
        (Some(folder), Some(name)) => settled(folder).join(name),
        _ => path.to_path_buf(),
    }
}

/// The successful edits in `rows`: the file as the tool named it, and the change
/// as lines of a diff.
fn edits_in(rows: &[Message]) -> Vec<(String, String)> {
    let calls = successful_calls(rows).into_iter();
    calls
        .flat_map(|(call, result)| written_by(&call, &result))
        .collect()
}

/// Each call in `rows` that succeeded, with what its tool said.
pub(crate) fn successful_calls(rows: &[Message]) -> Vec<(SessionToolContext, String)> {
    let mut unanswered: HashMap<String, VecDeque<SessionToolContext>> = HashMap::new();
    let mut answered = Vec::new();
    for row in with_targets(rows).iter().flat_map(tool_context_entries) {
        let calls = unanswered.entry(row.tool_call_id.clone()).or_default();
        if row.kind == "call" {
            calls.push_back(row);
        } else if let Some(call) = calls.pop_front().filter(|_| row.is_error != Some(true)) {
            answered.push((call, row.text));
        }
    }
    answered
}

/// The files a successful call wrote, each with the change as lines of a diff.
pub(crate) fn written_by(call: &SessionToolContext, result: &str) -> Vec<(String, String)> {
    let argument = |name: &str| {
        let value = call.arguments.as_ref().and_then(|args| args[name].as_str());
        value.unwrap_or_default().to_string()
    };
    match call.tool_name.as_str() {
        "write" => vec![(argument("path"), signed('+', &argument("content")))],
        "edit" if result.starts_with("nothing to change") => Vec::new(),
        "edit" => vec![(
            argument("path"),
            signed('-', &argument("old_string")) + &signed('+', &argument("new_string")),
        )],
        "hashline_edit" => {
            let mut files: Vec<(String, String)> = Vec::new();
            for line in argument("patch").lines() {
                let header = line.trim_end().strip_prefix('[').and_then(|line| {
                    let (path, _hash) = line.strip_suffix(']')?.rsplit_once('#')?;
                    Some(path.to_string())
                });
                if let Some(path) = header {
                    files.push((path, String::new()));
                } else if let Some((_, lines)) = files.last_mut() {
                    let sigil = if line.starts_with('+') { "" } else { " " };
                    lines.push_str(&format!("{sigil}{line}\n"));
                }
            }
            files
        }
        // It applies a preview, so the call says nothing about the change.
        "ast_edit_apply" => serde_json::from_str::<Value>(result)
            .ok()
            .and_then(|result| result["path"].as_str().map(str::to_string))
            .map(|path| (path, " rewritten by ast_edit\n".to_string()))
            .into_iter()
            .collect(),
        // Its changes may touch files the call does not name.
        "lsp" if result.starts_with("renamed ") || result.starts_with("applied ") => {
            let lines = result.lines().skip(1);
            let lines = lines.filter_map(|line| line.rsplit_once(": "));
            let said = |what: &str| format!(" lsp {}, {what}\n", argument("action"));
            let files = lines.flat_map(|(path, what)| match what.strip_prefix("moved from ") {
                Some(old) => vec![
                    (old.to_string(), said("moved away")),
                    (path.to_string(), said(what)),
                ],
                None if what.ends_with(" edit(s) applied") => {
                    vec![(path.to_string(), said(what))]
                }
                None => Vec::new(),
            });
            files.collect()
        }
        _ => Vec::new(),
    }
}

fn signed(sigil: char, text: &str) -> String {
    text.lines()
        .map(|line| format!("{sigil}{line}\n"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ocean_agent_sdk::turn_notes::hook_context;
    use serde_json::json;

    fn call(id: &str, tool: &str, arguments: Value) -> Message {
        Message::Assistant(AssistantMessage {
            content: vec![Content::ToolCall {
                id: id.into(),
                name: tool.into(),
                arguments,
                thought_signature: None,
            }],
            api: "test".into(),
            provider: "test".into(),
            model: "test".into(),
            usage: Usage::default(),
            stop_reason: StopReason::ToolUse,
            error_message: None,
            native_run: None,
            timestamp: 1,
        })
    }

    fn result(id: &str, is_error: bool, text: &str) -> Message {
        Message::ToolResult(ocean_protocol::ToolResultMessage {
            tool_call_id: id.into(),
            tool_name: "tool".into(),
            content: vec![Content::text(text)],
            is_error,
            timestamp: 1,
        })
    }

    fn write(path: &str) -> [Message; 2] {
        let arguments = json!({"path": path, "content": path});
        [call("c", "write", arguments), result("c", false, "wrote")]
    }

    fn session(cwd: &Path) -> Session {
        let mut session = Session::new(&Model::anthropic_claude_sonnet_4_6());
        session.cwd = Some(cwd.display().to_string());
        session
    }

    /// What a daemon without the record would have stored.
    fn stored_before(session: &Session) -> Session {
        let mut stored = serde_json::to_value(session).unwrap();
        let fields = stored.as_object_mut().unwrap();
        assert!(fields.remove("edits").is_some() && fields.remove("rows_dropped").is_some());
        serde_json::from_value(stored).unwrap()
    }

    #[test]
    fn every_edit_tool_is_read() {
        let mut rows = Vec::new();
        for (tool, arguments, text) in [
            (
                "hashline_edit",
                json!({"patch": "[a.rs#1A2B]\nSWAP 2.=3:\n+new\n+\n[sub/b.rs#FFFF]\nDEL 4\n"}),
                "",
            ),
            (
                "edit",
                json!({"path": "c.rs", "old_string": "a\nb", "new_string": "c"}),
                "edited c.rs: 1 replacement(s)",
            ),
            (
                "edit",
                json!({"path": "no.rs", "old_string": "x", "new_string": "x"}),
                "nothing to change in no.rs: the new text is the same as the old one",
            ),
            ("ast_edit", json!({"path": "no.rs"}), "{}"),
            (
                "ast_edit_apply",
                json!({"preview_id": "x"}),
                r#"{"applied":true,"path":"d.rs","after_version":"v"}"#,
            ),
            ("read", json!({"path": "no.rs"}), "text"),
            (
                "lsp",
                json!({"action": "rename"}),
                "renamed → new\n/w/f.rs: 2 edit(s) applied\nWarning: f.rs has: other names\n",
            ),
            (
                "lsp",
                json!({"action": "rename_file"}),
                "renamed /w/g.rs → /w/h.rs\n/w/h.rs: moved from /w/g.rs\n/w/f.rs: 1 edit(s) applied",
            ),
            (
                "lsp",
                json!({"action": "apply"}),
                "applied 2. Fix it\n/w/f.rs: 1 edit(s) applied",
            ),
            (
                "lsp",
                json!({"action": "rename"}),
                "rename preview → old\n/w/no.rs: 2 edit(s) applied\n",
            ),
        ] {
            let mut result = result("c", false, text);
            if let Message::ToolResult(result) = &mut result {
                let hook = hook_context(&["hook `check`: not formatted".into()]);
                result.content.push(Content::text(hook));
            }
            rows.extend([call("c", tool, arguments), result]);
        }
        let expected = [
            ("a.rs", " SWAP 2.=3:\n+new\n+\n"),
            ("sub/b.rs", " DEL 4\n"),
            ("c.rs", "-a\n-b\n+c\n"),
            ("d.rs", " rewritten by ast_edit\n"),
            ("/w/f.rs", " lsp rename, 2 edit(s) applied\n"),
            ("/w/g.rs", " lsp rename_file, moved away\n"),
            ("/w/h.rs", " lsp rename_file, moved from /w/g.rs\n"),
            ("/w/f.rs", " lsp rename_file, 1 edit(s) applied\n"),
            ("/w/f.rs", " lsp apply, 1 edit(s) applied\n"),
        ];
        assert_eq!(
            edits_in(&rows),
            expected.map(|(name, edit)| (name.to_string(), edit.to_string()))
        );
    }

    /// Some providers use a call id again, and a turn may stop before a result.
    #[test]
    fn a_result_belongs_to_the_oldest_open_call_with_its_id() {
        let open = |path: &str| call("c", "write", json!({"path": path, "content": ""}));
        let answered = |is_error| result("c", is_error, "");
        let rows = [
            open("a.rs"),
            open("b.rs"),
            open("c.rs"),
            answered(false),
            answered(true),
            answered(false),
            open("a.rs"),
        ];
        let named: Vec<_> = edits_in(&rows).into_iter().map(|(path, _)| path).collect();
        assert_eq!(named, ["a.rs", "c.rs"]);
    }

    #[test]
    fn a_relative_path_keeps_the_folder_it_was_written_in() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let mut session = session(&root);
        for (cwd, path) in [
            (root.join("crates"), "src/a.rs"),
            (root.clone(), "b.rs"),
            (root.join("crates"), "both.rs"),
            (root.clone(), "both.rs"),
        ] {
            let rows = write(path);
            session.edits.add(&rows, &cwd);
            session.messages.extend(rows);
        }
        let work = SessionWork::of(&session).unwrap();
        let listed: Vec<_> = work.edits.into_iter().collect();
        let edit = |stored: &[&str]| FileEdits {
            count: 1,
            stored: stored.iter().map(|path| format!("+{path}\n")).collect(),
        };
        assert_eq!(
            listed,
            [
                (root.join("b.rs"), edit(&["b.rs"])),
                (root.join("both.rs"), edit(&[])),
                (root.join("crates/both.rs"), edit(&[])),
                (root.join("crates/src/a.rs"), edit(&["src/a.rs"])),
            ],
            "nothing says which file the two texts of both.rs belong to"
        );
    }

    /// A file on another disk that is gone takes nothing away from the others.
    #[test]
    fn a_file_whose_disk_does_not_answer_is_left_out_and_counted() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let mut session = session(&root);
        let there = root.join("dead-edits/there.rs");
        for path in ["here.rs", there.to_str().unwrap()] {
            let rows = write(path);
            session.edits.add(&rows, &root);
            session.messages.extend(rows);
        }
        let _disk = ocean_spawn::folder::dead_disk::DeadDisk::with("/dead-edits");
        let work = SessionWork::of(&session).unwrap();
        assert_eq!(work.silent, 1);
        assert_eq!(Vec::from_iter(work.edits.keys()), [&root.join("here.rs")]);
    }

    /// What is left out of a handover stays left out.
    #[test]
    fn a_file_whose_disk_has_to_wake_up_is_waited_for() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let mut session = session(&root);
        let there = root.join("waking-edits/there.rs");
        session.edits.add(&write(there.to_str().unwrap()), &root);
        let five_seconds = std::time::Duration::from_secs(5);
        let _disk = ocean_spawn::folder::dead_disk::DeadDisk::waking("/waking-edits", five_seconds);
        let work = SessionWork::of(&session).unwrap();
        assert_eq!(Vec::from_iter(work.edits.keys()), [&there]);
        assert_eq!(work.silent, 0);
    }

    #[test]
    fn a_session_stored_before_the_record_gets_one_from_its_rows() {
        let folder = Path::new("/work");
        let mut session = session(folder);
        session.messages = vec![Message::user_text("go")];
        session.messages.extend(write("a.rs"));
        session.messages.extend(write("a.rs"));
        let read = stored_before(&session);
        assert_eq!(read.edits.files, BTreeMap::from([("/work/a.rs".into(), 2)]));
        assert!(!read.edits.incomplete && !read.rows_dropped);

        // Rows are gone: the notice of a compaction, a cut before an answer or a
        // runtime note, and as many rows as a session kept.
        let mut compacted = session.clone();
        compacted.messages[0] = Message::user_text(COMPACTED_NOTICE);
        let mut cut = session.clone();
        cut.messages.remove(0);
        let mut full = session.clone();
        full.messages.resize(200, Message::user_text("more"));
        let mut noted = session.clone();
        noted.messages[0] = Message::runtime_note("3 more rounds.");
        for session in [&compacted, &cut, &noted, &full] {
            let read = stored_before(session);
            assert!(read.edits.incomplete && read.rows_dropped);
        }
        // Checkpoint history keeps every row, however many there are.
        full.context_history = Some(Default::default());
        assert!(!stored_before(&full).rows_dropped);
    }
}
