//! `/rewind`: pick a turn, see what taking it back will do to the project, and
//! press Enter. The daemon makes the plan and carries out exactly that one.

use crossterm::event::{Event as CrosstermEvent, KeyCode, KeyEventKind, MouseEventKind};
use ocean_agent_sdk::undo::{SessionChanges, TurnChanges, UndoAction, UndoPlan, UndoRequest};
use ocean_agent_sdk::AgentSessionId;
use ratatui::{
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Clear, Paragraph, Wrap},
    Frame,
};
use uuid::Uuid;

use super::{sanitize_line, theme, truncate_str, Action, App};

/// An answer carries the id of its request. When the person has closed the overlay
/// meanwhile, it must not show up in the next one.
#[derive(Debug, Clone)]
pub enum RewindAction {
    Open,
    Listed(Uuid, Result<SessionChanges, String>),
    Planned(Uuid, Result<UndoPlan, String>),
    Done(Uuid, Result<UndoPlan, String>),
}

/// The open overlay.
pub(super) struct Rewind {
    session: AgentSessionId,
    changes: SessionChanges,
    selected: usize,
    /// The plan for the selected turn.
    plan: Option<UndoPlan>,
    scroll: u16,
    /// The request that the daemon is still answering, and what the person reads
    /// meanwhile. Only Esc works then.
    waiting: Option<(Uuid, &'static str)>,
    error: Option<String>,
}

impl App {
    pub(super) fn rewind_action(&mut self, action: &RewindAction) {
        match action {
            RewindAction::Open => self.open_rewind(),
            RewindAction::Listed(request, result) => {
                let Some(view) = self.rewind_for(*request) else {
                    return;
                };
                match result {
                    Ok(changes) => view.changes = changes.clone(),
                    Err(error) => view.error = Some(error.clone()),
                }
            }
            RewindAction::Planned(request, result) => {
                let Some(view) = self.rewind_for(*request) else {
                    return;
                };
                view.scroll = 0;
                match result {
                    Ok(plan) => view.plan = Some(plan.clone()),
                    Err(error) => view.error = Some(error.clone()),
                }
            }
            RewindAction::Done(request, result) => match result {
                Ok(done) => {
                    if self.rewind_for(*request).is_some() {
                        self.rewind = None;
                    }
                    self.set_notice(notice(done));
                }
                Err(error) => match self.rewind_for(*request) {
                    // The project may be different now, so the plan is no longer good.
                    Some(view) => {
                        view.plan = None;
                        view.error = Some(error.clone());
                    }
                    None => self.set_notice(format!("/rewind failed · {error}")),
                },
            },
        }
    }

    /// The overlay, if it waits for the answer to `request`. It no longer does.
    fn rewind_for(&mut self, request: Uuid) -> Option<&mut Rewind> {
        let view = self.rewind.as_mut()?;
        view.waiting.take_if(|(id, _)| *id == request)?;
        Some(view)
    }

    fn open_rewind(&mut self) {
        let Some(session) = self.session_id else {
            self.set_notice("no session yet — send a message first".into());
            return;
        };
        let id = Uuid::new_v4();
        self.rewind = Some(Rewind {
            session,
            changes: SessionChanges {
                off: None,
                turns: Vec::new(),
            },
            selected: 0,
            plan: None,
            scroll: 0,
            waiting: Some((id, "reading what the turns changed…")),
            error: None,
        });
        let (client, tx) = (self.client.clone(), self.actions_tx.clone());
        tokio::spawn(async move {
            let changes = client.session_changes(session).await;
            let _ = tx.send(Action::Rewind(RewindAction::Listed(id, changes)));
        });
    }

    /// Keys and mouse while the overlay is open. Nothing reaches the chat below.
    pub(super) fn rewind_event(&mut self, event: &CrosstermEvent) {
        let key = match event {
            CrosstermEvent::Key(key) if key.kind != KeyEventKind::Release => key.code,
            CrosstermEvent::Mouse(mouse) if mouse.kind == MouseEventKind::ScrollUp => KeyCode::Up,
            CrosstermEvent::Mouse(mouse) if mouse.kind == MouseEventKind::ScrollDown => {
                KeyCode::Down
            }
            _ => return,
        };
        let Some(view) = &mut self.rewind else { return };
        if key == KeyCode::Esc {
            match view.plan.take_if(|_| view.waiting.is_none()) {
                Some(_) => view.error = None,
                None => self.rewind = None,
            }
            return;
        }
        if view.waiting.is_some() {
            return;
        }
        match (key, &view.plan) {
            (KeyCode::Up, Some(_)) => view.scroll = view.scroll.saturating_sub(1),
            (KeyCode::Down, Some(_)) => view.scroll = view.scroll.saturating_add(1),
            (KeyCode::Up, None) => view.selected = view.selected.saturating_sub(1),
            (KeyCode::Down, None) => {
                let last = view.changes.turns.len().saturating_sub(1);
                view.selected = (view.selected + 1).min(last);
            }
            (KeyCode::Enter, _) => {
                if let Some((waiting, request)) = view.request() {
                    let id = Uuid::new_v4();
                    view.waiting = Some((id, waiting));
                    view.error = None;
                    let session = view.session;
                    self.send_undo(id, session, request);
                }
            }
            _ => {}
        }
    }

    fn send_undo(&self, id: Uuid, session: AgentSessionId, request: UndoRequest) {
        let (client, tx) = (self.client.clone(), self.actions_tx.clone());
        tokio::spawn(async move {
            let result = client.undo_turns(session, &request).await;
            let action = match request.digest {
                Some(_) => RewindAction::Done(id, result),
                None => RewindAction::Planned(id, result),
            };
            let _ = tx.send(Action::Rewind(action));
        });
    }
}

impl Rewind {
    /// What Enter asks the daemon for: a plan for the selected turn, or to carry
    /// out the plan on the screen.
    fn request(&self) -> Option<(&'static str, UndoRequest)> {
        if let Some(plan) = &self.plan {
            let request = UndoRequest {
                turns: plan.turns.clone(),
                digest: Some(plan.digest.clone()),
            };
            return (!plan.files.is_empty()).then_some(("taking it back…", request));
        }
        let turn = self.changes.turns.get(self.selected)?;
        let request = UndoRequest {
            turns: vec![turn.turn_id],
            digest: None,
        };
        Some(("looking at the project…", request))
    }

    pub(super) fn draw(&mut self, frame: &mut Frame) {
        let full = frame.area();
        let width = 90.min(full.width.saturating_sub(4));
        let height = full.height.saturating_sub(4).min(30);
        let area = Rect::new(
            full.x + (full.width - width) / 2,
            full.y + (full.height - height) / 2,
            width,
            height,
        );
        let bed = Style::default().bg(theme::SLATE);
        let title = match &self.plan {
            Some(_) => " TAKE THIS BACK ",
            None => " REWIND ",
        };
        let title = Span::styled(title, bold(theme::CYAN));
        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(bed.fg(theme::EDGE))
            .style(bed)
            .title(title);
        let inner = block.inner(area);
        frame.render_widget(Clear, area);
        frame.render_widget(block, area);
        if inner.height < 3 {
            return;
        }
        let body = Rect::new(
            inner.x + 1,
            inner.y,
            inner.width.saturating_sub(2),
            inner.height - 2,
        );
        let foot = Rect::new(body.x, inner.bottom() - 1, body.width, 1);
        let foot_line = match (&self.error, self.waiting) {
            (_, Some((_, waiting))) => Span::styled(waiting, bed.fg(theme::COMMENT)),
            (Some(error), None) => Span::styled(sanitize_line(error), bed.fg(theme::RED)),
            (None, None) => Span::styled(self.keys(), bed.fg(theme::COMMENT)),
        };
        frame.render_widget(Paragraph::new(foot_line), foot);
        match &self.plan {
            Some(plan) => {
                let turn = self.changes.turns.get(self.selected);
                let text = Paragraph::new(plan_lines(turn, plan)).wrap(Wrap { trim: false });
                let rows = text.line_count(body.width) as u16;
                self.scroll = self.scroll.min(rows.saturating_sub(body.height));
                frame.render_widget(text.scroll((self.scroll, 0)), body);
            }
            None => self.draw_turns(frame, body),
        }
    }

    fn keys(&self) -> &'static str {
        match &self.plan {
            Some(plan) if plan.files.is_empty() => "nothing to take back · esc back",
            Some(_) => "enter take back · esc back",
            None if self.changes.turns.is_empty() => "esc close",
            None => "enter show the plan · esc close",
        }
    }

    fn draw_turns(&self, frame: &mut Frame, body: Rect) {
        let mut lines = Vec::new();
        if let Some(off) = &self.changes.off {
            let off = format!("Ocean does not record changes here: {off}.");
            lines.push(Line::styled(
                sanitize_line(&off),
                Style::default().fg(theme::YELLOW),
            ));
        }
        if self.changes.turns.is_empty() && self.waiting.is_none() && self.error.is_none() {
            let none = "No turn of this chat changed a file.";
            lines.push(Line::styled(none, Style::default().fg(theme::COMMENT)));
        }
        let rows = usize::from(body.height).saturating_sub(lines.len()).max(1);
        let first = self.selected.saturating_sub(rows - 1);
        let turns = self.changes.turns.iter().enumerate();
        for (n, turn) in turns.skip(first).take(rows) {
            let row = truncate_str(&turn_row(turn), body.width.into());
            let style = match n == self.selected {
                true => bold(theme::FG).bg(theme::BG_HL),
                false if turn.taken_back => Style::default().fg(theme::COMMENT),
                false => Style::default().fg(theme::FG),
            };
            lines.push(Line::styled(row, style));
        }
        frame.render_widget(Paragraph::new(lines), body);
    }
}

fn bold(color: ratatui::style::Color) -> Style {
    Style::default().fg(color).add_modifier(Modifier::BOLD)
}

fn turn_row(turn: &TurnChanges) -> String {
    let at = i64::try_from(turn.started_ms).unwrap_or(0);
    let at = chrono::DateTime::from_timestamp_millis(at).unwrap_or_default();
    let at = at.with_timezone(&chrono::Local).format("%b %d %H:%M");
    let state = if turn.taken_back {
        "taken back".to_string()
    } else if let (Some(why), true) = (&turn.not_recorded, turn.files.is_empty()) {
        format!("not recorded: {why}")
    } else {
        files(turn.files.len())
    };
    let undo = if turn.undoes.is_empty() {
        ""
    } else {
        "undo of "
    };
    sanitize_line(&format!("{at}  {state}  {undo}{}", turn.prompt))
}

fn files(count: usize) -> String {
    match count {
        1 => "1 file".into(),
        n => format!("{n} files"),
    }
}

fn plan_lines(turn: Option<&TurnChanges>, plan: &UndoPlan) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    if let Some(turn) = turn {
        lines.push(Line::styled(turn_row(turn), bold(theme::FG)));
        lines.push(Line::default());
    }
    for file in &plan.files {
        let (action, color) = match file.action {
            UndoAction::Restore => ("restore", theme::GREEN),
            UndoAction::Merge => ("restore, keep later edits", theme::GREEN),
            UndoAction::Delete => ("delete", theme::RED),
        };
        lines.push(Line::from(vec![
            Span::styled(format!("{action}  "), Style::default().fg(color)),
            Span::styled(sanitize_line(&file.path), Style::default().fg(theme::FG)),
        ]));
    }
    lines.push(Line::default());
    lines.push(Line::styled("Does not come back", bold(theme::YELLOW)));
    for file in &plan.left_alone {
        lines.push(Line::from(vec![
            Span::styled(sanitize_line(&file.path), Style::default().fg(theme::FG)),
            Span::styled(
                format!("  {}", sanitize_line(&file.reason)),
                Style::default().fg(theme::COMMENT),
            ),
        ]));
    }
    let stays = plan.stays.iter().map(|text| sanitize_line(text));
    lines.extend(stays.map(|text| Line::styled(text, Style::default().fg(theme::COMMENT))));
    lines
}

fn notice(done: &UndoPlan) -> String {
    let left = match done.left_alone.len() {
        0 => String::new(),
        n => format!(", {n} left alone"),
    };
    format!(
        "took back {}{left} · /rewind can undo this too",
        files(done.files.len())
    )
}
