//! What a saved factory job was asked and what it changed, for programs that
//! measure Ocean on past work. Reading one changes nothing.

use std::collections::BTreeSet;

use super::edits::settled;
use super::*;

/// A factory job in a session file.
#[derive(Debug, PartialEq, Eq)]
pub struct SavedJob {
    pub id: SessionId,
    /// `None` when the first message is not stored any more.
    pub task: Option<String>,
    /// The commit its worktree was at when it started.
    pub start_commit: Option<String>,
    /// The files its edit tools wrote, as paths from the top of the worktree.
    pub changed: BTreeSet<String>,
}

impl SavedJob {
    /// `None` for the session of another client.
    pub fn read(file: &Path) -> anyhow::Result<Option<Self>> {
        let session = read_session(file)?;
        if session.client_type.as_deref() != Some("factory") {
            return Ok(None);
        }
        let root = session.workspace_root.as_ref().or(session.cwd.as_ref());
        let root = root.map(|root| settled(Path::new(root)));
        let work = SessionWork::of(&session)?;
        let inside = |path: &PathBuf| {
            let path = path.strip_prefix(root.as_ref()?).ok()?;
            Some(path.to_str()?.to_string())
        };
        let mut messages = session.messages.iter();
        Ok(Some(Self {
            id: session.id,
            task: messages
                .find_map(real_user_text)
                .filter(|_| !session.rows_dropped),
            changed: work.edits.keys().filter_map(inside).collect(),
            start_commit: work.start_commit,
        }))
    }
}

/// The session files in `folder` and in the folders right below it.
pub fn session_files(folder: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    let mut add = |path: PathBuf| {
        if path
            .extension()
            .is_some_and(|extension| extension == "json")
        {
            files.push(path);
        }
    };
    for entry in folder.read_dir()? {
        let path = entry?.path();
        match path.read_dir() {
            Ok(below) => below.flatten().for_each(|entry| add(entry.path())),
            Err(_) => add(path),
        }
    }
    files.sort();
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_job_is_its_words_its_start_and_its_edits() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("gone/worktree");
        let mut session = Session::new(&Model::anthropic_claude_sonnet_4_6());
        session.client_type = Some("factory".into());
        session.workspace_root = Some(root.display().to_string());
        session.cwd = Some(root.join("crates").display().to_string());
        session.git_commit = Some("abc1234".into());
        let line = turn_notes::workspace_line(&root.join("crates"), &root, None, Some("abc1234"));
        let top = root.join("b.rs").display().to_string();
        let written = ["src/a.rs", &top, "/elsewhere/c.rs"];
        session.messages = vec![
            Message::user_text(format!("[?] {line}Fix it.")),
            Message::Assistant(AssistantMessage {
                content: written
                    .map(|path| Content::ToolCall {
                        id: path.into(),
                        name: "write".into(),
                        arguments: json!({"path": path, "content": ""}),
                        thought_signature: None,
                    })
                    .into(),
                api: "test".into(),
                provider: "test".into(),
                model: "test".into(),
                usage: Usage::default(),
                stop_reason: StopReason::ToolUse,
                error_message: None,
                native_run: None,
                timestamp: 1,
            }),
        ];
        for path in written {
            session
                .messages
                .push(Message::ToolResult(ocean_protocol::ToolResultMessage {
                    tool_call_id: path.into(),
                    tool_name: "write".into(),
                    content: vec![Content::text("wrote")],
                    is_error: false,
                    timestamp: 1,
                }));
        }
        session.edits.add(&session.messages, &root.join("crates"));
        let file = dir.path().join("job.json");
        let read = |session: &Session| {
            std::fs::write(&file, serde_json::to_string(session).unwrap()).unwrap();
            SavedJob::read(&file).unwrap()
        };
        let expected = SavedJob {
            id: session.id,
            task: Some("Fix it.".into()),
            start_commit: Some("abc1234".into()),
            changed: BTreeSet::from(["b.rs".into(), "crates/src/a.rs".into()]),
        };
        assert_eq!(read(&session), Some(expected));
        session.rows_dropped = true;
        assert_eq!(read(&session).unwrap().task, None);
        session.client_type = Some("tui".into());
        assert_eq!(read(&session), None);
    }
}
