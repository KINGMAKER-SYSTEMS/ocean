//! `TurnEnd` and `Notification`: hooks that are told about a turn. What they
//! answer changes nothing.

use futures::future::join_all;
use ocean_core::SessionKind;
use serde::{Deserialize, Serialize};

use crate::{process, HookCommand, HookEvent, HooksConfig};

/// How a turn ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Completed,
    Failed,
    /// Somebody stopped it.
    Cancelled,
    /// It used up its model rounds.
    MaxTurns,
    /// It kept repeating the same step.
    Repeat,
    /// Ocean itself stopped, and noticed when it started again.
    Interrupted,
}

impl Outcome {
    pub const ALL: [Self; 6] = [
        Self::Completed,
        Self::Failed,
        Self::Cancelled,
        Self::MaxTurns,
        Self::Repeat,
        Self::Interrupted,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::MaxTurns => "max_turns",
            Self::Repeat => "repeat",
            Self::Interrupted => "interrupted",
        }
    }
}

/// Why a running turn needs a person.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Waiting {
    /// A tool may not run until somebody allows it.
    PermissionPrompt,
    /// A form or a choice is open.
    Question,
    /// Nothing was heard of the turn for a long time.
    Silent,
}

impl Waiting {
    pub const ALL: [Self; 3] = [Self::PermissionPrompt, Self::Question, Self::Silent];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::PermissionPrompt => "permission_prompt",
            Self::Question => "question",
            Self::Silent => "silent",
        }
    }
}

/// What happened, with the fields that only its event has.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "hook_event_name")]
pub enum News {
    TurnEnd { outcome: Outcome },
    Notification { notification_type: Waiting },
}

impl News {
    pub fn event(self) -> HookEvent {
        match self {
            Self::TurnEnd { .. } => HookEvent::TurnEnd,
            Self::Notification { .. } => HookEvent::Notification,
        }
    }

    /// What `match` compares.
    fn subject(self) -> &'static str {
        match self {
            Self::TurnEnd { outcome } => outcome.as_str(),
            Self::Notification { notification_type } => notification_type.as_str(),
        }
    }
}

/// JSON payload written to the hook's stdin. It holds no text of the chat but
/// its title.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnPayload {
    pub version: u32,
    #[serde(flatten)]
    pub news: News,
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
    /// How long the turn ran, or has run so far. An interrupted turn ran at least
    /// this long.
    pub duration_ms: u64,
}

impl HookCommand {
    /// Whether this entry runs for such news of a turn that has lasted
    /// `duration_ms`.
    pub fn wants(&self, news: News, kind: SessionKind, duration_ms: u64) -> bool {
        let subject = news.subject();
        let interrupted = News::TurnEnd {
            outcome: Outcome::Interrupted,
        };
        self.enabled
            && (self.matches.is_empty() || self.matches.iter().any(|name| name == subject))
            && (self.kinds.is_empty() || self.kinds.contains(&kind))
            && (news == interrupted || duration_ms >= self.min_secs.saturating_mul(1000))
    }
}

/// Run the hooks that want to hear this, side by side, and return what went
/// wrong.
pub async fn tell(config: &HooksConfig, payload: &TurnPayload) -> Vec<String> {
    let event = payload.news.event();
    let hooks = config.commands_for(event).iter();
    let hooks = hooks.filter(|hook| hook.wants(payload.news, payload.kind, payload.duration_ms));
    let runs = hooks.map(|hook| async {
        let run = process::run(hook, event, &payload.cwd, payload).await;
        let error = run.err()?;
        Some(format!("hook `{}` failed: {error:#}", hook.command))
    });
    join_all(runs).await.into_iter().flatten().collect()
}
