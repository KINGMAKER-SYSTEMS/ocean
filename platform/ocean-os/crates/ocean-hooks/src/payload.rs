//! What a hook reads on stdin. The names are those of Claude Code where it has the
//! same thing, so its scripts work here.

use ocean_core::SessionKind;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{HookEvent, PAYLOAD_VERSION};

/// Fieldless values with the name each has in a payload and in `match`.
macro_rules! named {
    ($(#[$doc:meta])* $name:ident { $($(#[$about:meta])* $value:ident = $text:literal,)* }) => {
        $(#[$doc])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
        pub enum $name {
            $($(#[$about])* #[serde(rename = $text)] $value,)*
        }

        impl $name {
            pub const ALL: &'static [Self] = &[$(Self::$value,)*];
            pub(crate) const NAMES: &'static [&'static str] = &[$($text,)*];

            pub fn as_str(self) -> &'static str {
                match self {
                    $(Self::$value => $text,)*
                }
            }
        }
    };
}

named! {
    /// How a turn ended.
    Outcome {
        Completed = "completed",
        Failed = "failed",
        /// Somebody stopped it.
        Cancelled = "cancelled",
        /// It used up its model rounds.
        MaxTurns = "max_turns",
        /// It kept repeating the same step.
        Repeat = "repeat",
        /// Ocean itself stopped, and noticed when it started again.
        Interrupted = "interrupted",
    }
}

named! {
    /// Why a running turn needs a person.
    Waiting {
        /// A tool may not run until somebody allows it.
        PermissionPrompt = "permission_prompt",
        /// A form or a choice is open.
        Question = "question",
        /// Nothing was heard of the turn for a long time.
        Silent = "silent",
    }
}

named! {
    /// How a chat came to start.
    Source {
        /// This is its first turn.
        Startup = "startup",
        /// It was idle for so long that it had ended.
        Resume = "resume",
    }
}

named! {
    /// Why a chat ended. Claude Code has no name for a chat that was left idle.
    EndReason {
        Other = "other",
    }
}

named! {
    /// What asked for a summary of the older messages.
    Trigger {
        Manual = "manual",
    }
}

/// A call of a tool.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolUse {
    /// Claude Code's name for the tool, if it has the same one.
    pub tool_name: String,
    pub tool_input: Value,
    pub tool_use_id: String,
    /// Ocean's name for it, which `match` accepts too.
    #[serde(skip)]
    pub own_name: String,
}

/// What happened, with the fields that only its event has.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "hook_event_name")]
pub enum News {
    SessionStart {
        source: Source,
    },
    SessionEnd {
        reason: EndReason,
    },
    UserPromptSubmit {
        prompt: String,
    },
    PreToolUse {
        #[serde(flatten)]
        call: ToolUse,
    },
    PostToolUse {
        #[serde(flatten)]
        call: ToolUse,
        tool_response: Value,
        /// How long the tool ran.
        duration_ms: u64,
    },
    PostToolUseFailure {
        #[serde(flatten)]
        call: ToolUse,
        error: String,
        /// How long the tool ran.
        duration_ms: u64,
    },
    PreCompact {
        trigger: Trigger,
    },
    Stop {
        /// Whether a `Stop` hook has started the current round.
        stop_hook_active: bool,
        last_assistant_message: String,
        /// How long the turn has run so far.
        duration_ms: u64,
    },
    TurnEnd {
        outcome: Outcome,
        /// How long the turn ran. An interrupted one ran at least this long.
        duration_ms: u64,
    },
    Notification {
        notification_type: Waiting,
        /// How long the turn has run so far.
        duration_ms: u64,
    },
}

impl News {
    pub fn event(&self) -> HookEvent {
        match self {
            Self::SessionStart { .. } => HookEvent::SessionStart,
            Self::SessionEnd { .. } => HookEvent::SessionEnd,
            Self::UserPromptSubmit { .. } => HookEvent::UserPromptSubmit,
            Self::PreToolUse { .. } => HookEvent::PreToolUse,
            Self::PostToolUse { .. } => HookEvent::PostToolUse,
            Self::PostToolUseFailure { .. } => HookEvent::PostToolUseFailure,
            Self::PreCompact { .. } => HookEvent::PreCompact,
            Self::Stop { .. } => HookEvent::Stop,
            Self::TurnEnd { .. } => HookEvent::TurnEnd,
            Self::Notification { .. } => HookEvent::Notification,
        }
    }

    pub fn call(&self) -> Option<&ToolUse> {
        match self {
            Self::PreToolUse { call }
            | Self::PostToolUse { call, .. }
            | Self::PostToolUseFailure { call, .. } => Some(call),
            _ => None,
        }
    }

    pub fn call_mut(&mut self) -> Option<&mut ToolUse> {
        match self {
            Self::PreToolUse { call }
            | Self::PostToolUse { call, .. }
            | Self::PostToolUseFailure { call, .. } => Some(call),
            _ => None,
        }
    }

    /// What `match` compares. It fits when one of these does.
    pub(crate) fn subjects(&self) -> [&str; 2] {
        match self {
            Self::SessionStart { source } => [source.as_str(); 2],
            Self::SessionEnd { reason } => [reason.as_str(); 2],
            Self::PreToolUse { call }
            | Self::PostToolUse { call, .. }
            | Self::PostToolUseFailure { call, .. } => [&call.tool_name, &call.own_name],
            Self::PreCompact { trigger } => [trigger.as_str(); 2],
            Self::TurnEnd { outcome, .. } => [outcome.as_str(); 2],
            Self::Notification {
                notification_type, ..
            } => [notification_type.as_str(); 2],
            Self::UserPromptSubmit { .. } | Self::Stop { .. } => [""; 2],
        }
    }

    /// Whether it lasted for `secs`. The real length of an interrupted turn is
    /// unknown, so that always did.
    pub(crate) fn lasted(&self, secs: u64) -> bool {
        match self {
            Self::TurnEnd {
                outcome: Outcome::Interrupted,
                ..
            } => true,
            Self::PostToolUse { duration_ms, .. }
            | Self::PostToolUseFailure { duration_ms, .. }
            | Self::Stop { duration_ms, .. }
            | Self::TurnEnd { duration_ms, .. }
            | Self::Notification { duration_ms, .. } => *duration_ms >= secs.saturating_mul(1000),
            _ => secs == 0,
        }
    }
}

/// Where and in which turn it happened. The turn can also be the last one of a chat
/// that is idle.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct About {
    pub cwd: String,
    pub session_id: String,
    /// Empty for a chat that has no title yet.
    pub session_title: String,
    pub turn_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_type: Option<String>,
    pub kind: SessionKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    pub model: String,
    /// `default`, or `bypassPermissions` for a turn that asks for no approval.
    /// Only for what a turn waits for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_mode: Option<String>,
}

/// The whole JSON document.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Payload {
    pub version: u32,
    #[serde(flatten)]
    pub news: News,
    #[serde(flatten)]
    pub about: About,
}

impl Payload {
    pub fn new(news: News, about: About) -> Self {
        Self {
            version: PAYLOAD_VERSION,
            news,
            about,
        }
    }
}
