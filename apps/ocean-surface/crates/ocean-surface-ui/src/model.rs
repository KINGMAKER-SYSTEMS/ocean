//! Client-side conversation model.
//!
//! These types mirror what the TUI uses (`PmTurn` / `PmBlock` in
//! crates/ocean-tui/src/main.rs) so the rendering semantics stay consistent
//! across surfaces. They're shaped from the daemon's `AgentTurnEvent` stream.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::live_output::LiveCall;

pub type TurnId = String;
pub type CallId = String;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Role {
    User,
    Assistant,
    /// Ocean went on with the chat by itself. The text says why.
    Ocean,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ToolStatus {
    Running,
    Ok,
    Err,
}

/// Where a rendered component should appear in the surface. Most components
/// render inline in the transcript (`Inline`, the default). A `Pinned`
/// component docks into the persistent pinned rail instead — it stays visible
/// across turns, outside the chat scroll. Parsed from the component payload's
/// `props.placement` (see `daemon::component_placement`); defaults to inline so
/// every existing render is unchanged.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ComponentPlacement {
    #[default]
    Inline,
    Pinned,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Block {
    Text(String),
    Thinking {
        content: String,
        expanded: bool,
    },
    ToolCall {
        call_id: CallId,
        name: String,
        args_preview: String,
        output: String,
        status: ToolStatus,
        expanded: bool,
        /// Only while the daemon says that the call is running.
        #[serde(default)]
        live: Option<LiveCall>,
    },
    /// A live UI component rendered by the agent.
    Component {
        component_id: String,
        kind: String,
        props: Value,
    },
    /// One line from Ocean itself, which the model did not write.
    Notice(String),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Turn {
    pub turn_id: Option<TurnId>,
    pub role: Role,
    pub blocks: Vec<Block>,
}

impl Turn {
    pub fn user(text: impl Into<String>) -> Self {
        Self {
            turn_id: None,
            role: Role::User,
            blocks: vec![Block::Text(text.into())],
        }
    }

    /// Why Ocean went on by itself.
    pub fn wake(why: &str) -> Self {
        Self {
            role: Role::Ocean,
            ..Self::user(format!("Ocean goes on: {why}"))
        }
    }

    /// What another chat gave this one to do.
    pub fn task(task: &str) -> Self {
        Self {
            role: Role::Ocean,
            ..Self::user(format!("Task from another chat: {task}"))
        }
    }

    /// What was written in it.
    pub fn text(&self) -> String {
        let texts = self.blocks.iter().filter_map(|block| match block {
            Block::Text(text) => Some(text.as_str()),
            _ => None,
        });
        texts.collect::<Vec<_>>().join("\n")
    }

    pub fn assistant(turn_id: TurnId) -> Self {
        Self {
            turn_id: Some(turn_id),
            role: Role::Assistant,
            blocks: Vec::new(),
        }
    }

    #[allow(dead_code)] // used by model-swap / status messages in later phases
    pub fn system(text: impl Into<String>) -> Self {
        Self {
            turn_id: None,
            role: Role::Assistant,
            blocks: vec![Block::Text(text.into())],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `Turn::user` renders as the user's own message: no daemon turn id, a
    /// `User` role, and exactly one text block carrying the typed input.
    #[test]
    fn user_turn_is_user_role_with_single_text_block() {
        let turn = Turn::user("hi");
        assert_eq!(turn.role, Role::User);
        assert_eq!(turn.turn_id, None);
        match turn.blocks.as_slice() {
            [Block::Text(text)] => assert_eq!(text, "hi"),
            other => panic!("expected one text block, got {other:?}"),
        }
    }

    /// `Turn::assistant` opens an assistant turn under the daemon's id: the id
    /// is kept and the turn starts empty — blocks arrive over the event stream.
    #[test]
    fn assistant_turn_keeps_id_and_starts_empty() {
        let turn = Turn::assistant("turn-7".to_string());
        assert_eq!(turn.role, Role::Assistant);
        assert_eq!(turn.turn_id.as_deref(), Some("turn-7"));
        assert!(turn.blocks.is_empty());
    }

    /// `Turn::system` surfaces daemon status as an assistant-authored note:
    /// no turn id, one text block, so it renders like a spoken line.
    #[test]
    fn system_turn_is_assistant_role_with_single_text_block() {
        let turn = Turn::system("note");
        assert_eq!(turn.role, Role::Assistant);
        assert_eq!(turn.turn_id, None);
        match turn.blocks.as_slice() {
            [Block::Text(text)] => assert_eq!(text, "note"),
            other => panic!("expected one text block, got {other:?}"),
        }
    }

    /// `ComponentPlacement` defaults to inline (so every existing render is
    /// unchanged) and speaks the lowercase wire form `props.placement` uses.
    #[test]
    fn component_placement_defaults_to_inline_lowercase_wire_form() {
        assert_eq!(ComponentPlacement::default(), ComponentPlacement::Inline);
        assert_eq!(
            serde_json::to_string(&ComponentPlacement::default()).expect("serialize placement"),
            "\"inline\""
        );
        assert_eq!(
            serde_json::from_str::<ComponentPlacement>("\"pinned\"")
                .expect("deserialize placement"),
            ComponentPlacement::Pinned
        );
    }
}
