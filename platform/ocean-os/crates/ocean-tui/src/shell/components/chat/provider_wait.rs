//! A chat that waits until a provider can serve it, on the line above the composer.

use chrono::{DateTime, Local, Utc};

use super::*;

/// The event that tells what the chat waits for.
const EXTENSION: &str = "ocean.turn_waiting";

/// `14:20`, with the day if that is not today.
fn clock(until_ms: i64) -> String {
    let Some(until) = DateTime::<Utc>::from_timestamp_millis(until_ms) else {
        return "later".into();
    };
    let until = until.with_timezone(&Local);
    let today = until.date_naive() == Local::now().date_naive();
    let format = if today { "%H:%M" } else { "%a %H:%M" };
    until.format(format).to_string()
}

fn note(wait: &ProviderWait) -> String {
    format!(
        "{} {} cannot answer now. This chat goes on by itself at {}.",
        g("◷", "~"),
        wait.provider,
        clock(wait.until_ms)
    )
}

impl ChatComponent {
    /// What this chat waits for. Nothing while a turn runs, whatever was heard last.
    pub fn waits_for(&self) -> Option<&ProviderWait> {
        self.provider_wait.as_ref().filter(|_| !self.busy)
    }

    pub fn set_provider_wait(&mut self, wait: Option<ProviderWait>) {
        let ended = self.waits_for().is_some() && wait.is_none();
        let begins = self.provider_wait.is_none();
        self.provider_wait = wait;
        if begins {
            self.show_that_it_waits();
        }
        if ended && !self.queued_prompts.is_empty() {
            // They were to follow the turn that waited. Enter sends the next one.
            self.pause_queued_prompts_for_terminal();
        }
    }

    /// Take the state of the chat from an extension event, if it is about that.
    pub(super) fn hear_provider_wait(&mut self, extension: &str, payload: &serde_json::Value) {
        if extension == EXTENSION {
            // Damaged or null: it does not wait.
            self.set_provider_wait(serde_json::from_value(payload["waiting"].clone()).ok());
        }
    }

    /// The words in the transcript for a turn that ended to wait.
    pub(super) fn wait_note(&self, turn_id: AgentTurnId) -> Option<String> {
        let wait = self.provider_wait.as_ref()?;
        (wait.turn == turn_id.0).then(|| note(wait))
    }

    /// A chat that is opened again says that its last turn failed, because it hears only
    /// then that this turn waits.
    pub(super) fn show_that_it_waits(&mut self) {
        let Some(words) = self.waits_for().map(note) else {
            return;
        };
        let mut rows = self.turns.iter_mut().rev();
        let last = rows.find(|row| !matches!(row, Turn::Queued(_)));
        if let Some(Turn::ErrorNotice { note }) = last {
            *note = words;
        }
    }

    /// Esc on an empty composer, and `/stop`.
    pub(super) fn cancel_wait(&self) -> Option<Action> {
        self.waits_for()
            .map(|_| Action::ProviderWait(WaitAction::Cancel))
    }

    /// The line that is drawn, and nothing if the chat does not wait.
    pub(super) fn wait_rows(&self) -> u16 {
        u16::from(self.waits_for().is_some())
    }

    /// Draw the line at the top of `area` and return the rest.
    pub(super) fn draw_wait(&self, frame: &mut Frame, area: Rect) -> Rect {
        let Some(wait) = self.waits_for() else {
            return area;
        };
        let rows = Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).split(area);
        let provider = sanitize_line(&wait.provider);
        let until = clock(wait.until_ms);
        let line = Line::from(vec![
            Span::styled(
                format!("  {} waiting for {provider} until {until}", g("◷", "~")),
                Style::default().fg(theme::YELLOW),
            ),
            Span::styled(
                " · Esc cancels · /now goes on · /model with another",
                Style::default().fg(theme::COMMENT),
            ),
        ]);
        frame.render_widget(Paragraph::new(line), rows[0]);
        rows[1]
    }
}
