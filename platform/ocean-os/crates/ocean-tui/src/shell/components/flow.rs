//! The FLOW rail: what needs a person, what runs now and the sessions of other
//! programs, each by its title, with the machine's cards below. Enter opens the
//! selected one.

use std::{ops::Range, path::Path};

use chrono::{DateTime, Utc};
use crossterm::event::{KeyCode, KeyEvent, MouseButton, MouseEvent, MouseEventKind};
use ocean_agent_sdk::AgentSessionId;
use ratatui::{
    layout::Rect,
    style::{Color, Style},
    text::{Line, Span},
    widgets::Paragraph,
    Frame,
};
use unicode_width::UnicodeWidthStr;

use super::{chat::sanitize_line, editor::wrap_ranges};
use crate::shell::{
    action::{Action, Nav},
    component::Component,
    flow_panel::{self, dim, elapsed_label, heading, FactoryCounts, HostStatus},
    helpers::{self, Helper},
    panel,
    rail::{self, RowState},
    running::{Need, NeedsYou, NoList, ProgramSession, RunningList, RunningTurn},
    sessions::age,
    theme,
};

/// The cards give way when the list would get fewer lines than this.
const MIN_LIST_LINES: usize = 6;

/// How far the daemon's list can be trusted.
#[derive(Clone, Copy, Default, PartialEq)]
enum Source {
    #[default]
    Asking,
    Current,
    /// The daemon did not answer, so this is what it last said.
    Stale,
    /// The daemon is older than the list.
    Older,
}

#[derive(Default)]
pub struct FlowComponent {
    list: RunningList,
    source: Source,
    programs: Vec<ProgramSession>,
    /// Last sample of the daemon machine; `None` until the daemon answers.
    pub host: Option<HostStatus>,
    /// AgentsWorld counts; `None` hides the factory line.
    pub factory: Option<FactoryCounts>,
    pub focused: bool,
    /// The chat on screen beside the rail.
    pub open_chat: Option<AgentSessionId>,
    selected: usize,
    /// What a person selected, so that it stays selected in a new list. The top
    /// row is until then.
    selected_key: Option<String>,
    /// The first line of the list that is on screen.
    scroll: usize,
    /// Where each visible row was drawn.
    hits: Vec<(Rect, usize)>,
    /// The text of those rows that the clock changes.
    painted_clock: Vec<(String, String)>,
}

#[derive(Clone, Copy)]
enum Row<'a> {
    Need(&'a NeedsYou),
    Turn(&'a RunningTurn),
    Program(&'a ProgramSession),
}

/// One part of the list, from top to bottom.
enum Part<'a> {
    Blank,
    Heading(String),
    Note(&'static str),
    Row(usize, Row<'a>),
}

fn back_in(until_ms: i64, now: DateTime<Utc>) -> String {
    let left = (until_ms - now.timestamp_millis()).max(0) as u64 / 1000;
    // Rounded up, so that it counts minutes to the end.
    format!("back in {}", age((left + 59).max(60)))
}

impl Row<'_> {
    fn key(&self) -> String {
        match self {
            Self::Need(entry) => entry.id.clone(),
            Self::Turn(turn) => turn.turn.clone(),
            Self::Program(session) => format!("{}/{}", session.program, session.id),
        }
    }

    fn mark(&self) -> (&'static str, Color) {
        match self {
            Self::Need(entry) => match entry.kind {
                Need::Question | Need::Other => ("◆", theme::YELLOW),
                Need::Failed => ("✗", theme::RED),
                Need::Stuck => ("◷", theme::YELLOW),
                Need::PlanEmpty => ("○", theme::MAGENTA),
            },
            Self::Turn(turn) => match turn.state.as_str() {
                "queued" => ("○", theme::COMMENT),
                "waiting_for_permission" => ("◆", theme::YELLOW),
                "waiting" => ("◷", theme::MAGENTA),
                _ => ("●", theme::BLUE),
            },
            Self::Program(session) if session.active => ("●", theme::GREEN),
            Self::Program(_) => ("○", theme::COMMENT),
        }
    }

    fn name(&self) -> String {
        let (title, folder) = match self {
            Self::Need(entry) => (entry.title.as_str(), entry.folder.as_deref()),
            Self::Turn(turn) => (turn.title.as_str(), turn.folder.as_deref()),
            Self::Program(session) => (
                session.title.as_deref().unwrap_or_default(),
                Some(session.folder.as_path()),
            ),
        };
        let title = Some(sanitize_line(title.trim())).filter(|title| !title.is_empty());
        title
            .or_else(|| folder.and_then(last_name))
            .unwrap_or_else(|| "untitled".into())
    }

    /// How long it runs, waits or rests.
    fn clock(&self, now: DateTime<Utc>) -> String {
        let since = |ms: i64| ((now.timestamp_millis() - ms) / 1000).max(0) as u64;
        match self {
            Self::Need(entry) => age(since(entry.since_ms)),
            Self::Turn(turn) => turn
                .started_ms
                .map(|started| elapsed_label(since(started)))
                .unwrap_or_default(),
            Self::Program(session) => age(since(session.updated_ms as i64)),
        }
    }

    fn detail(&self, now: DateTime<Utc>) -> String {
        let parts = match self {
            Self::Need(entry) => {
                let back = entry.until_ms.map(|until| back_in(until, now));
                [back, Some(entry.text.replace('`', "")), None]
            }
            Self::Turn(RunningTurn {
                waiting: Some(wait),
                wake,
                ..
            }) => {
                let back = back_in(wait.until_ms, now);
                let waits = began(*wake, &format!("waits for {}", wait.provider));
                [Some(waits), Some(back), None]
            }
            Self::Turn(turn) => {
                let doing = turn.tool.as_deref().unwrap_or(match turn.state.as_str() {
                    "queued" => "queued",
                    "waiting_for_permission" => "waits for an answer",
                    "cancelling" => "stopping",
                    _ => "working",
                });
                let folder = turn.folder.as_deref().and_then(last_name);
                [turn.model.clone(), Some(began(turn.wake, doing)), folder]
            }
            Self::Program(session) => {
                let program = match session.program.as_str() {
                    "claude" => "Claude Code",
                    "codex" => "Codex",
                    "pi" => "Pi",
                    other => other,
                };
                [Some(program.to_owned()), last_name(&session.folder), None]
            }
        };
        let parts: Vec<String> = parts.into_iter().flatten().collect();
        sanitize_line(&parts.join(" · "))
    }

    fn open(&self) -> Action {
        let (chat, folder) = match self {
            Self::Program(session) => {
                return Action::ResumeProgram {
                    folder: session.folder.clone(),
                    command: session.resume.clone(),
                }
            }
            Self::Need(entry) => (entry.chat, &entry.folder),
            Self::Turn(turn) => (turn.chat, &turn.folder),
        };
        match chat {
            Some(id) => Action::OpenChat {
                id,
                folder: folder.clone(),
            },
            None => Action::Status("there is no chat to open for this one".into()),
        }
    }
}

/// What a turn does, and that nobody wrote it if it is a `wake`.
fn began(wake: bool, doing: &str) -> String {
    match wake {
        true => format!("woken by Ocean, {doing}"),
        false => doing.to_owned(),
    }
}

fn last_name(folder: &Path) -> Option<String> {
    let name = folder.file_name()?.to_string_lossy();
    Some(sanitize_line(&name))
}

impl FlowComponent {
    /// Take a new list. Returns whether it has something that a hidden rail
    /// should open for: the first turn that runs, or something new for a person.
    /// What already waited when this terminal started does not count, nor what
    /// the chat on screen shows by itself.
    pub fn set_running(&mut self, answer: Result<RunningList, NoList>) -> bool {
        let had_list = matches!(self.source, Source::Current | Source::Stale);
        let (list, source) = match answer {
            Ok(list) => (list, Source::Current),
            Err(NoList::Older) => (RunningList::default(), Source::Older),
            Err(NoList::Unreachable) if had_list => (std::mem::take(&mut self.list), Source::Stale),
            Err(NoList::Unreachable) => return false,
        };
        let known = |entry: &NeedsYou| {
            self.is_shown_by_chat(entry) || self.list.needs_you.iter().any(|old| old.id == entry.id)
        };
        let news = source == Source::Current
            && (self.list.running.is_empty() && !list.running.is_empty()
                || had_list && !list.needs_you.iter().all(known));
        self.list = list;
        self.source = source;
        self.keep_selection();
        news
    }

    /// The helpers of this chat that are at work.
    pub fn helpers_of(&self, chat: Option<AgentSessionId>) -> Vec<Helper> {
        helpers::of_chat(&self.list.helpers, chat)
    }

    /// Take off the list what the chat on screen shows by itself. Returns whether
    /// there was something.
    pub fn forget_open_chat(&mut self) -> bool {
        let mut needs_you = std::mem::take(&mut self.list.needs_you);
        let before = needs_you.len();
        needs_you.retain(|entry| !self.is_shown_by_chat(entry));
        self.list.needs_you = needs_you;
        self.keep_selection();
        self.list.needs_you.len() < before
    }

    fn is_shown_by_chat(&self, entry: &NeedsYou) -> bool {
        self.open_chat
            .is_some_and(|chat| entry.is_over_when_seen_in(chat))
    }

    /// Whether [`Self::set_running`] would change anything that can be seen.
    pub fn differs(&self, answer: &Result<RunningList, NoList>) -> bool {
        match answer {
            Ok(list) => self.source != Source::Current || *list != self.list,
            Err(NoList::Older) => self.source != Source::Older,
            Err(NoList::Unreachable) => self.source == Source::Current,
        }
    }

    pub fn programs(&self) -> &[ProgramSession] {
        &self.programs
    }

    pub fn set_programs(&mut self, programs: Vec<ProgramSession>) {
        self.programs = programs;
        self.keep_selection();
    }

    /// A chat that needs somebody is listed there and not a second time among
    /// the running ones.
    fn rows(&self) -> Vec<Row<'_>> {
        let needs = self.list.needs_you.iter().map(Row::Need);
        let programs = self.programs.iter().map(Row::Program);
        let turns = self.turns().map(Row::Turn);
        needs.chain(turns).chain(programs).collect()
    }

    fn turns(&self) -> impl Iterator<Item = &RunningTurn> {
        let needy = |turn: &RunningTurn| {
            let mut needs = self.list.needs_you.iter();
            turn.chat.is_some() && needs.any(|entry| entry.chat == turn.chat)
        };
        self.list.running.iter().filter(move |turn| !needy(turn))
    }

    fn parts(&self) -> Vec<Part<'_>> {
        let needs = self.list.needs_you.len();
        let turns = self.turns().count();
        let mut rows = self.rows().into_iter().enumerate();
        let mut parts = Vec::new();
        let section = |parts: &mut Vec<Part<'_>>, name: &str, count: usize| {
            if !parts.is_empty() {
                parts.push(Part::Blank);
            }
            let count = if count > 0 {
                format!(" {count}")
            } else {
                String::new()
            };
            parts.push(Part::Heading(format!("{name}{count}")));
        };
        if needs > 0 {
            section(&mut parts, "NEEDS YOU", needs);
            parts.extend(
                rows.by_ref()
                    .take(needs)
                    .map(|(at, row)| Part::Row(at, row)),
            );
        }
        if turns > 0 || self.list.running.is_empty() {
            section(&mut parts, "RUNNING", turns);
        }
        if self.list.running.is_empty() {
            parts.push(Part::Note(match self.source {
                Source::Asking => "asking the daemon",
                Source::Current => "nothing runs",
                Source::Stale => "the daemon does not answer",
                Source::Older => {
                    "This daemon is older and cannot list what runs. Update Ocean and restart it."
                }
            }));
        }
        parts.extend(
            rows.by_ref()
                .take(turns)
                .map(|(at, row)| Part::Row(at, row)),
        );
        if !self.programs.is_empty() {
            section(&mut parts, "OTHER PROGRAMS", self.programs.len());
            parts.extend(rows.map(|(at, row)| Part::Row(at, row)));
        }
        parts
    }

    fn keep_selection(&mut self) {
        let Some(key) = &self.selected_key else {
            return;
        };
        let kept = self.rows().iter().position(|row| row.key() == *key);
        self.select(kept.unwrap_or(self.selected));
    }

    fn select(&mut self, row: usize) {
        let rows = self.rows();
        let row = row.min(rows.len().saturating_sub(1));
        let key = rows.get(row).map(Row::key);
        self.selected = row;
        self.selected_key = key;
    }

    fn open_selected(&self) -> Option<Action> {
        self.rows().get(self.selected).map(Row::open)
    }

    fn clock_text(&self, now: DateTime<Utc>) -> Vec<(String, String)> {
        let Some((first, last)) = self.hits.first().zip(self.hits.last()) else {
            return Vec::new();
        };
        let rows = self.rows();
        let visible = rows.iter().skip(first.1).take(last.1 + 1 - first.1);
        visible
            .map(|row| (row.clock(now), row.detail(now)))
            .collect()
    }

    /// Whether the clock alone has changed what is on screen since the last
    /// frame. A turn's label counts seconds for an hour and minutes after, so a
    /// long run changes once a minute.
    pub fn clock_moved(&self, now: DateTime<Utc>) -> bool {
        self.clock_text(now) != self.painted_clock
    }

    /// Record the text as painted at `now`, as `draw` does.
    pub fn mark_clock_painted(&mut self, now: DateTime<Utc>) {
        self.painted_clock = self.clock_text(now);
    }

    /// The lines of one part, in `width` cells.
    fn part_lines(&self, part: &Part<'_>, width: usize, now: DateTime<Utc>) -> Vec<Line<'static>> {
        let (at, row) = match part {
            Part::Blank => return vec![Line::default()],
            Part::Heading(text) => return vec![heading(&panel::fit_cells(text, width))],
            Part::Note(text) => {
                let lines = wrapped(text, width).into_iter();
                return lines
                    .map(|line| Line::from(Span::styled(line, dim())))
                    .collect();
            }
            Part::Row(at, row) => (*at, row),
        };
        let selected = at == self.selected;
        let state = RowState::new(selected, self.focused);
        let (mark, color) = row.mark();
        let clock = row.clock(now);
        let room = width.saturating_sub(2 + clock.width() + 1);
        let name = panel::fit_cells(&row.name(), room);
        let gap = " ".repeat(room.saturating_sub(name.width()) + 1);
        let name_style = Style::default()
            .fg(theme::FG)
            .add_modifier(state.text_modifier());
        let mut lines = vec![Line::from(vec![
            Span::styled(format!("{mark} "), Style::default().fg(color)),
            Span::styled(name, name_style),
            Span::raw(gap),
            Span::styled(clock, dim()),
        ])];
        // The selected row says everything; the others say what fits.
        let detail = row.detail(now);
        let room = width.saturating_sub(2);
        let details = if selected {
            wrapped(&detail, room)
        } else {
            vec![panel::fit_cells(&detail, room)]
        };
        lines.extend(
            details
                .into_iter()
                .map(|line| Line::from(vec![Span::raw("  "), Span::styled(line, dim())])),
        );
        lines
    }

    /// Draw the list into `area`, scrolled so that the selected row is in it.
    fn draw_list(&mut self, frame: &mut Frame, area: Rect, now: DateTime<Utc>) {
        let width = (area.width as usize).saturating_sub(1);
        let view = area.height as usize;
        let parts = self.parts();
        // Every part but the selected row and the note has a fixed height, so
        // only what is on screen gets its text.
        let mut top = 0;
        let mut spans: Vec<Range<usize>> = Vec::with_capacity(parts.len());
        for part in &parts {
            let height = match part {
                Part::Blank | Part::Heading(_) => 1,
                Part::Row(at, _) if *at != self.selected => 2,
                _ => self.part_lines(part, width, now).len(),
            };
            spans.push(top..top + height);
            top += height;
        }
        let total = top;
        // The last line says how many more there are.
        let view = view - usize::from(total > view && view > 0);
        let selected = parts
            .iter()
            .position(|part| matches!(part, Part::Row(at, _) if *at == self.selected));
        let mut scroll = self.scroll.min(total.saturating_sub(view));
        if let Some(at) = selected {
            let after_heading = matches!(parts.get(at.wrapping_sub(1)), Some(Part::Heading(_)));
            let start = spans[at - usize::from(after_heading)].start;
            scroll = scroll.max(spans[at].end.saturating_sub(view)).min(start);
        }

        let mut hits = Vec::new();
        let mut below = 0;
        for (part, span) in parts.iter().zip(&spans) {
            let on_screen = span.start.max(scroll)..span.end.min(scroll + view);
            if on_screen.is_empty() {
                below += usize::from(span.start >= scroll && matches!(part, Part::Row(..)));
                continue;
            }
            let state = match part {
                Part::Row(at, _) => {
                    let y = area.y + (on_screen.start - scroll) as u16;
                    let height = on_screen.len() as u16;
                    hits.push((Rect::new(area.x, y, area.width, height), *at));
                    RowState::new(*at == self.selected, self.focused)
                }
                _ => RowState::Normal,
            };
            let lines = self.part_lines(part, width, now).into_iter().enumerate();
            for (offset, line) in lines {
                let at = span.start + offset;
                if on_screen.contains(&at) {
                    let y = area.y + (at - scroll) as u16;
                    rail::draw_row(frame, area.x, y, area.width, state, line);
                }
            }
        }
        if below > 0 {
            let line = Line::from(Span::styled(format!("+{below} more"), dim()));
            let y = area.y + view as u16;
            rail::draw_row(frame, area.x, y, area.width, RowState::Normal, line);
        }
        self.scroll = scroll;
        self.hits = hits;
    }
}

fn wrapped(text: &str, width: usize) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    let lines = wrap_ranges(text, width.max(1)).into_iter();
    lines
        .map(|(from, to)| chars[from..to].iter().collect::<String>())
        .map(|line| line.trim_end().to_owned())
        .collect()
}

impl Component for FlowComponent {
    fn handle_key(&mut self, key: KeyEvent) -> Option<Action> {
        if !self.focused {
            return None;
        }
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => self.select(self.selected.saturating_sub(1)),
            KeyCode::Down | KeyCode::Char('j') => self.select(self.selected + 1),
            KeyCode::Enter => return self.open_selected(),
            KeyCode::Char('x') => {
                if let Some(Row::Need(entry)) = self.rows().get(self.selected) {
                    return Some(Action::SeeEntry(entry.id.clone()));
                }
            }
            KeyCode::Char('g') => return Some(Action::OpenWorkflowGraph),
            KeyCode::Char('f') => return Some(Action::Navigate(Nav::Files)),
            _ => {}
        }
        None
    }

    /// A click selects a row, and a click on the selected one opens it, as in
    /// the session rail.
    fn handle_mouse(&mut self, mouse: MouseEvent) -> Option<Action> {
        match mouse.kind {
            MouseEventKind::ScrollUp => self.select(self.selected.saturating_sub(1)),
            MouseEventKind::ScrollDown => self.select(self.selected + 1),
            MouseEventKind::Down(MouseButton::Left) => {
                let mut hits = self.hits.iter();
                let at = hits.find(|(rect, _)| rail::contains(*rect, mouse.column, mouse.row))?;
                if at.1 == self.selected {
                    return self.open_selected();
                }
                self.select(at.1);
            }
            _ => {}
        }
        None
    }

    fn draw(&mut self, frame: &mut Frame, area: Rect) {
        let state = (self.source == Source::Stale).then_some("stale");
        let body = panel::draw(frame, area, "FLOW", state, self.focused);
        if body.width == 0 || body.height == 0 {
            return;
        }
        let now = Utc::now();
        let width = (body.width as usize).saturating_sub(1);
        let mut cards = flow_panel::cards(self.host.as_ref(), self.factory, width);
        if (body.height as usize) < cards.len() + 1 + MIN_LIST_LINES {
            cards.clear();
        }
        let below = cards.len() as u16;
        let list = body.height - below - u16::from(below > 0);
        self.draw_list(frame, Rect::new(body.x, body.y, body.width, list), now);
        self.mark_clock_painted(now);
        frame.render_widget(
            Paragraph::new(cards).style(Style::default().bg(theme::SLATE)),
            Rect::new(body.x + 1, body.bottom() - below, body.width - 1, below),
        );
        let hint = match self.rows().get(self.selected) {
            Some(Row::Need(_)) => "enter open · x seen",
            Some(_) => "enter open · g graph",
            None => "g graph · f files",
        };
        panel::footer(frame, area, hint);
    }
}

#[cfg(test)]
mod tests;
