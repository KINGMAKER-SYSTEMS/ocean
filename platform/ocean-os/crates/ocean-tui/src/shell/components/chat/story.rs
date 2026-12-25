//! The transcript of a session that is read, not watched: the daemon's rows as the
//! turns that the live chat showed. Opening a chat, finding back to it after a gap
//! and scrolling into its past all go through [`Story::of_session`].

use std::collections::BTreeSet;

use ocean_agent_sdk::ToolCallId;
use ocean_core::{
    wake, SessionDetail, SessionRunState, SessionToolContext, SessionTranscriptEntry,
    TranscriptCursor, NOTICE_ROLE,
};
use ratatui::{
    style::Style,
    text::{Line, Span},
};
use serde_json::Value;

use super::{ChatComponent, LiveCall, ToolStatus, Turn, ANSWERABLE_KINDS};
use crate::shell::{
    action::Action,
    diff, errfmt,
    sessions::HistoryMsg,
    theme::{self, g},
};

/// Rows by which a page that was just loaded comes into view, at most.
const PEEK_ROWS: usize = 10;

#[derive(Default)]
pub struct Story {
    pub(super) turns: Vec<Turn>,
    pub(super) pinned: Option<Turn>,
    pub(super) older: Option<Older>,
    /// When the newest tool result in here was saved. Calls that began before it
    /// are in here too.
    pub(super) calls_until: Option<u64>,
}

/// The messages before the first one that is loaded.
pub(super) struct Older {
    before: TranscriptCursor,
    asked: bool,
}

impl Older {
    fn of(session: &SessionDetail) -> Option<Self> {
        let before = session.transcript_start.filter(|_| session.has_older)?;
        Some(Self {
            before,
            asked: false,
        })
    }

    pub(super) fn line(&self) -> Line<'static> {
        let count = self.before.row;
        let messages = if count == 1 { "message" } else { "messages" };
        let text = if self.asked {
            format!("  loading {count} earlier {messages}{}", g("…", "..."))
        } else {
            format!("  {count} earlier {messages}, PageUp loads them")
        };
        Line::from(Span::styled(text, Style::default().fg(theme::COMMENT)))
    }
}

/// Text alone: a saved file, or the answer of a daemon that sends no more.
impl From<Vec<HistoryMsg>> for Story {
    fn from(messages: Vec<HistoryMsg>) -> Self {
        let turns = messages.into_iter().map(|message| {
            if message.role == "user" {
                begun_with(message.text)
            } else {
                Turn::Assistant(message.text)
            }
        });
        Self {
            turns: turns.collect(),
            ..Self::default()
        }
    }
}

impl Story {
    /// The newest part of a session, with how its last turn ended.
    pub fn of_session(session: &SessionDetail) -> Self {
        let mut story = Self::page(session);
        // Of what was drawn before, only the pinned slot is still in view.
        let mut drawn = session.components.iter().filter_map(component);
        let pinned = drawn.rfind(|(pinned, _)| *pinned);
        story.pinned = story.pinned.or(pinned.map(|(_, turn)| turn));
        story.turns.extend(match session.state {
            SessionRunState::Cancelled => Some(Turn::Interrupted),
            SessionRunState::Errored => Some(failed(session.last_turn_error.as_deref())),
            _ => None,
        });
        story
    }

    /// Any part of a session.
    fn page(session: &SessionDetail) -> Self {
        let mut story = Self {
            older: Older::of(session),
            ..Self::default()
        };
        let answered: BTreeSet<usize> = session.transcript.iter().filter_map(|e| e.call).collect();
        // The result of a component that is gone is left out on purpose.
        let lost = |(at, call): &(usize, &SessionToolContext)| {
            !answered.contains(at) && !call.tool_name.starts_with("component_")
        };
        let calls = session.tool_context.iter().enumerate();
        let mut lost = calls.filter(lost).peekable();
        for entry in &session.transcript {
            if entry.role == "tool" {
                while let Some((_, call)) = lost.next_if(|(at, _)| Some(*at) < entry.call) {
                    story.turns.push(without_result(call));
                }
                story.add_result(entry, &session.tool_context);
            } else {
                story.turns.extend(said(entry));
            }
        }
        story
            .turns
            .extend(lost.map(|(_, call)| without_result(call)));
        story
    }

    fn add_result(&mut self, entry: &SessionTranscriptEntry, calls: &[SessionToolContext]) {
        let call = entry.call.and_then(|at| calls.get(at));
        let failed = entry.is_error.unwrap_or_default();
        let mut card = Turn::tool(
            ToolCallId::new_v4(),
            entry.tool_name.clone().unwrap_or_else(|| "tool".into()),
            call.and_then(|call| call.arguments.clone())
                .unwrap_or_default(),
            None,
        );
        if let Turn::Tool { output, status, .. } = &mut card {
            *output = entry.text.clone();
            *status = if failed {
                ToolStatus::Err
            } else {
                ToolStatus::Ok
            };
        }
        self.turns.push(card);
        self.calls_until = entry.timestamp_ms.and_then(|ms| ms.try_into().ok());
        match call.filter(|_| !failed).and_then(component) {
            Some((true, turn)) => self.pinned = Some(turn),
            Some((false, turn)) => self.turns.push(turn),
            None => {}
        }
    }
}

impl Turn {
    /// A tool call that has no result yet. An edit gets its card from its
    /// arguments; a malformed payload falls back to the plain output card.
    pub(super) fn tool(
        id: ToolCallId,
        name: String,
        args_json: Value,
        live: Option<LiveCall>,
    ) -> Self {
        let diff = diff::is_edit_tool(&name)
            .then(|| diff::edit_tool_diff(&name, &args_json))
            .flatten();
        Self::Tool {
            id,
            name,
            args_json,
            output: String::new(),
            status: ToolStatus::Running,
            diff,
            expanded: false,
            live,
        }
    }
}

/// A turn that ended in an error, live or later.
pub(super) fn failed(error: Option<&str>) -> Turn {
    let why = match error {
        // The daemon's word for a turn that it did not outlive.
        Some("daemon_restarted") => "Ocean was restarted".into(),
        Some(error) => errfmt::humanize_confirmed_turn_failure(error),
        None => "no error detail".into(),
    };
    Turn::ErrorNotice {
        note: format!("{} turn failed — {why}", g("✗", "X")),
    }
}

/// The message that began a turn. Not every one is from a person.
fn begun_with(message: String) -> Turn {
    match (wake::why(&message), wake::task(&message)) {
        (Some(why), _) => Turn::Woken(why.to_owned()),
        (_, Some(task)) => Turn::Task(task.to_owned()),
        (None, None) => Turn::User(message),
    }
}

fn said(entry: &SessionTranscriptEntry) -> Option<Turn> {
    let mut text = entry.text.clone();
    if text.trim().is_empty() {
        if entry.images.is_empty() {
            return None;
        }
        text = "[image attachment]".into();
    }
    match entry.role.as_str() {
        "user" => Some(begun_with(text)),
        "assistant" => Some(Turn::Assistant(text)),
        NOTICE_ROLE => Some(Turn::Aside(text)),
        _ => None,
    }
}

/// The call of a result that was cut off or never came.
fn without_result(call: &SessionToolContext) -> Turn {
    let mut card = Turn::tool(
        ToolCallId::new_v4(),
        call.tool_name.clone(),
        call.arguments.clone().unwrap_or_default(),
        None,
    );
    if let Turn::Tool { status, .. } = &mut card {
        *status = ToolStatus::NotKept;
    }
    card
}

/// What a `component_render` drew, and whether in the pinned slot. A question is
/// not asked again: nobody waits for its answer any more.
fn component(call: &SessionToolContext) -> Option<(bool, Turn)> {
    let arguments = call.arguments.as_ref()?;
    let field = |name| arguments.get(name)?.as_str().map(str::to_owned);
    let kind = field("kind")?;
    if call.tool_name != "component_render" || ANSWERABLE_KINDS.contains(&kind.as_str()) {
        return None;
    }
    let props = arguments.get("props").cloned().unwrap_or_default();
    let pinned = props["pinned"].as_bool().unwrap_or_default();
    let turn = Turn::Component {
        id: field("id")?,
        kind,
        props,
        resolved: None,
    };
    Some((pinned, turn))
}

impl ChatComponent {
    /// Ask for the messages before the loaded ones when `rows` more would leave
    /// the top of the transcript.
    pub(super) fn reach_back(&mut self, rows: usize) -> Option<Action> {
        self.scroll_back += rows;
        let above = self.last_wrapped_rows.unwrap_or_default();
        let above = above.saturating_sub(self.last_viewport_rows.unwrap_or_default().into());
        let older = self.older.as_mut().filter(|older| !older.asked)?;
        if self.scroll_back < above {
            return None;
        }
        older.asked = true;
        Some(Action::LoadOlder(older.before))
    }

    /// The answer to [`Action::LoadOlder`]. False when nothing here waits for it.
    pub fn load_older(&mut self, before: TranscriptCursor, page: Option<&SessionDetail>) -> bool {
        let Some(older) = self.older.as_mut().filter(|older| older.before == before) else {
            return false;
        };
        let Some(page) = page else {
            older.asked = false;
            return true;
        };
        let mut page = Story::page(page);
        self.older = page.older;
        self.turns.splice(..0, page.turns.drain(..));
        // The place on the screen counts from the end, and that has not moved.
        self.last_wrapped_rows = None;
        let height = usize::from(self.last_viewport_rows.unwrap_or_default());
        self.scroll_back += PEEK_ROWS.min(height.saturating_sub(2));
        true
    }
}

#[cfg(test)]
mod tests;
