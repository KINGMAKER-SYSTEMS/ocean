//! What the turns of a chat changed in its project, and how to take that back:
//! `GET /v1/sessions/{id}/changes` and `POST /v1/sessions/{id}/undo`.
//!
//! A client shows a plan first and then sends its digest. The daemon carries out
//! exactly that plan or nothing.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionChanges {
    /// Why nothing is recorded in the chat's folder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub off: Option<String>,
    /// The turns that changed something, or that could not be recorded, newest
    /// first.
    pub turns: Vec<TurnChanges>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnChanges {
    pub turn_id: Uuid,
    /// When the first recorded tool of the turn began, in milliseconds since 1970.
    pub started_ms: u64,
    /// The first line of what the person wrote.
    pub prompt: String,
    pub files: Vec<ChangedFile>,
    /// This turn is an undo, and it took these turns back.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub undoes: Vec<Uuid>,
    /// A later undo took this turn back.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub taken_back: bool,
    /// Why Ocean cannot tell for sure what this turn changed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unsure: Option<String>,
    /// Why something in this turn was not recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub not_recorded: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangedFile {
    /// Relative to the top of the project.
    pub path: String,
    pub change: FileChange,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileChange {
    Created,
    Changed,
    Deleted,
}

/// Body of `POST /v1/sessions/{id}/undo`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UndoRequest {
    pub turns: Vec<Uuid>,
    /// The digest of the plan to carry out. Without it the plan is only made.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub digest: Option<String>,
}

/// What an undo will write, or has written when `undo_turn_id` is set.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UndoPlan {
    pub turns: Vec<Uuid>,
    /// The top of the project.
    pub folder: String,
    pub files: Vec<PlannedFile>,
    /// What is not taken back, and why.
    pub left_alone: Vec<LeftAlone>,
    /// Sentences about everything else that does not come back.
    pub stays: Vec<String>,
    /// Stands for this plan and for the state of the project that it was made for.
    pub digest: String,
    /// The turn that takes the undo itself back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub undo_turn_id: Option<Uuid>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlannedFile {
    pub path: String,
    pub action: UndoAction,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UndoAction {
    /// The file becomes what it was before the turn.
    Restore,
    /// Only the turn's own changes go. Later edits stay.
    Merge,
    /// The turn created the file.
    Delete,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeftAlone {
    /// A folder ends with `/` and stands for everything in it.
    pub path: String,
    pub reason: String,
    /// Other chats that may have changed the file at the same time.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub chats: Vec<Uuid>,
}
