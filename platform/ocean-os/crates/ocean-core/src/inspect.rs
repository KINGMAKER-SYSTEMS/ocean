//! What a client can show about a session besides its transcript: what fills
//! the model's window, which files steer it, what it changed in its folder, and
//! the handover the next session starts from.

use serde::{Deserialize, Serialize};

/// What filled the model's window at a session's latest answer
/// ([`crate::SessionDetail::context`]).
///
/// Providers count a request as a whole. How it divides into `parts` is Ocean's
/// estimate, in proportion to what was sent, so the parts add up to
/// `prompt_tokens`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ContextBreakdown {
    pub measured_ms: i64,
    pub model: String,
    pub context_window: u64,
    pub prompt_tokens: u64,
    /// Tokens of the answer, which stay in the window for the next request.
    pub reply_tokens: u64,
    /// Whether the provider counted the two totals. If not they are estimates
    /// too: it reported nothing, or the session was compacted since.
    pub counted: bool,
    /// Absent when the provider reported no use of its cache.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache: Option<CacheTokens>,
    pub parts: ContextParts,
    /// The size of the prompt over its token count, to estimate at until the
    /// next answer.
    pub bytes_per_token: f64,
    pub tools_offered: u64,
    pub tools_total: u64,
    pub messages_sent: u64,
    pub messages_total: u64,
}

impl ContextBreakdown {
    /// Tokens the window holds after the answer.
    pub fn used_tokens(&self) -> u64 {
        self.prompt_tokens.saturating_add(self.reply_tokens)
    }
}

/// Prompt tokens a provider read from its cache and wrote to it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CacheTokens {
    pub read: u64,
    pub written: u64,
}

/// Estimated tokens of each part of a prompt.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextParts {
    /// Ocean's own instructions, what it says about the client, the environment
    /// and memory.
    pub system: u64,
    /// The files `GET /v1/agent/rules` lists, and a folder agent's own
    /// instructions.
    pub rules: u64,
    /// Definitions of the offered tools.
    pub tools: u64,
    /// What was said, by either side, and Ocean's notes to the model.
    pub conversation: u64,
    /// Tool calls and their results.
    pub tool_use: u64,
    pub images: u64,
}

/// One instruction file of `GET /v1/agent/rules`, which lists them in the order
/// the model reads them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RulesFile {
    /// The folder, when Ocean could not use the file it has.
    pub path: String,
    /// Its size on disk.
    pub bytes: u64,
    /// How much of it the model gets.
    pub loaded_bytes: u64,
    /// Why that is not the whole file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
}

/// `GET /v1/agent/rules`: what a turn in a folder loads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FolderRules {
    pub files: Vec<RulesFile>,
    /// Absent when there are none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub untrusted_skills: Option<UntrustedSkills>,
}

/// Skills that a project has and that Ocean leaves out until the owner trusts
/// the project. `root` and `sources` are the body of
/// `POST /v1/agent/rules/trust`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UntrustedSkills {
    pub root: String,
    pub count: u64,
    /// `codex`, `claude`, `opencode`: whose files in the project count then.
    pub sources: Vec<String>,
}

/// A saved note, for its owner to read (`GET /v1/memory`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedNote {
    pub id: String,
    /// `POST /v1/memory/{id}/forget` names it, so that nobody forgets a text that
    /// they have not seen.
    pub revision: u64,
    /// `fact`, `preference`, `relationship`, `event`, `skill`.
    pub kind: String,
    pub text: String,
    /// In Unix seconds.
    pub updated_at: i64,
    /// The name of the project it belongs to. None for one of the owner's own, which
    /// count in every project.
    pub project: Option<String>,
    /// It comes from a chat that stays on its owner's own computers, and only such chats
    /// are told of it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub local_only: bool,
}

/// What `POST /v1/memory` did, and the note that is there now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoteAnswer {
    pub result: NoteResult,
    pub memory: SavedNote,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NoteResult {
    Saved,
    /// This note says the same already.
    Known,
    /// Nothing is saved, because this note says nearly the same.
    Similar,
}

/// What a session changed in its folder (`GET /v1/sessions/{id}/diff`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionDiff {
    /// The folder the file paths are relative to.
    pub root: String,
    /// What the files are compared with. Absent without a Git commit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<DiffBase>,
    /// The files this session's edit tools wrote, then the others.
    pub files: Vec<DiffFile>,
    /// What the list leaves out or cannot tell, and why.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffBase {
    pub commit: String,
    /// Whether that is the commit the session started at.
    pub session_start: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffFile {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub renamed_from: Option<String>,
    pub change: FileChange,
    /// Whether the session's record says that its edit tools wrote it. If not,
    /// a command it ran or somebody else changed the file since the session
    /// started; `notes` says when the record itself has a gap.
    pub by_session: bool,
    /// Lines added and removed, where Git counted them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lines: Option<LineCounts>,
    /// The hunks of a unified diff.
    #[serde(default)]
    pub patch: String,
    /// What to know about `patch`, such as why it is empty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LineCounts {
    pub added: u64,
    pub removed: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileChange {
    Added,
    Modified,
    Deleted,
}

/// Body of `POST /v1/sessions/{id}/handoff`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandoffRequest {
    /// What the next session should do, in the user's words.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// A handover another session can continue from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandoffFile {
    pub path: String,
    /// What the session was about.
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_branch: Option<String>,
    pub written_ms: i64,
    /// Statements in it that the folder no longer bears out.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub outdated: Vec<String>,
}
