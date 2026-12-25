//! The popup of `/connect`, `/devices`, `/logout` and `/memory`: a card that asks a person
//! something, and what makes a key press an answer to it.

use std::time::{Duration, Instant};

use crossterm::event::{KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::{
    layout::Rect,
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Clear, Paragraph, Wrap},
    Frame,
};

use super::{sanitize_line, theme, App};

/// How long the keyboard has to rest after a new card comes up. Keys that were
/// meant for the card before it and pasted text do not pause. A held key does
/// before it repeats, often for more than half a second.
const REST: Duration = Duration::from_secs(1);

/// Whether the person can mean the card on the screen with the next key.
pub(in crate::shell) struct Attention {
    /// The card is on the screen, with every word.
    pub(in crate::shell) shown: bool,
    /// The last key that did not count, or when the card came.
    pub(in crate::shell) resting_since: Option<Instant>,
    /// The last key came too early, and the keyboard has not rested since.
    hurried: bool,
}

impl Attention {
    pub(in crate::shell) fn new() -> Self {
        Self {
            shown: false,
            resting_since: Some(Instant::now()),
            hurried: false,
        }
    }

    pub(in crate::shell) fn counts(&mut self, key: &KeyEvent) -> bool {
        let plain = key.kind == KeyEventKind::Press
            && !key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER);
        let rested = self.rested();
        let counts = plain && rested && self.shown;
        self.hurried = plain && !rested && self.shown;
        self.resting_since = (!rested || !self.shown).then(Instant::now);
        counts
    }

    pub(in crate::shell) fn hurried(&self) -> bool {
        self.hurried
    }

    fn rested(&self) -> bool {
        self.resting_since
            .is_none_or(|since| since.elapsed() >= REST)
    }
}

impl App {
    /// Of every card, and of the question that the editor asks.
    pub(super) fn attentions(&mut self) -> impl Iterator<Item = &mut Attention> {
        let connect = self.connect.iter_mut().map(|view| &mut view.attention);
        let devices = self.devices.iter_mut().map(|view| &mut view.attention);
        let forget = self.forget.iter_mut().map(|view| &mut view.attention);
        let logout = self.logout.iter_mut().map(|view| &mut view.attention);
        let cards = connect.chain(devices).chain(logout).chain(forget);
        cards.chain(self.editor.question())
    }

    /// Once the keyboard has rested, a card stops asking for that. Returns whether
    /// one has just done so.
    pub(super) fn card_tick(&mut self) -> bool {
        self.attentions().fold(false, |dirty, card| {
            let over = card.hurried && card.rested();
            card.hurried &= !over;
            dirty | over
        })
    }
}

pub(super) struct Card {
    pub(super) title: &'static str,
    pub(super) widest: u16,
    pub(super) lines: Vec<Line<'static>>,
    /// The keys that do something here, Esc last.
    pub(super) keys: &'static str,
}

impl Card {
    /// The cells that a line of text gets.
    pub(super) fn columns(&self, screen: Rect) -> u16 {
        self.widest.min(screen.width.saturating_sub(2)) - 4
    }

    /// The rows that the text can have.
    pub(super) fn room(&self, screen: Rect) -> usize {
        let keys = wrapped(vec![hint(self.keys)]).line_count(self.columns(screen));
        usize::from(screen.height).saturating_sub(keys + 3)
    }

    /// The rows that the text takes.
    pub(super) fn rows(&self, screen: Rect) -> usize {
        wrapped(self.lines.clone()).line_count(self.columns(screen))
    }

    pub(super) fn fits(&self, screen: Rect) -> bool {
        self.rows(screen) <= self.room(screen)
    }

    /// Draws the card whole or not at all, and returns whether it did: nobody
    /// can say yes to half a sentence. Tells somebody whose key came too early what
    /// to do, unless only Esc does something here.
    pub(super) fn draw(mut self, frame: &mut Frame, attention: &Attention) -> bool {
        let screen = frame.area();
        let whole = self.fits(screen);
        if !whole {
            self.lines = vec![said("Make this window larger.")];
            self.keys = "esc close";
        } else if attention.hurried && !self.keys.starts_with("esc") {
            self.keys = "One moment, then press the key again.";
        }
        let columns = self.columns(screen);
        let text = wrapped(self.lines);
        let keys = wrapped(vec![hint(self.keys)]);
        let (rows, key_rows) = (text.line_count(columns), keys.line_count(columns));
        let [rows, key_rows] = [rows, key_rows].map(|rows| rows as u16);
        let (width, height) = (columns + 4, (rows + key_rows + 3).min(screen.height));
        let area = Rect::new(
            screen.x + (screen.width - width) / 2,
            screen.y + (screen.height - height) / 2,
            width,
            height,
        );
        let bed = Style::default().bg(theme::SLATE);
        let title = Span::styled(format!(" {} ", self.title), bold(theme::CYAN));
        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(bed.fg(theme::EDGE))
            .style(bed)
            .title(title);
        let inner = block.inner(area);
        frame.render_widget(Clear, area);
        frame.render_widget(block, area);
        let body = Rect::new(inner.x + 1, inner.y, columns, rows);
        frame.render_widget(text, body.intersection(inner));
        let foot = Rect::new(body.x, body.bottom() + 1, columns, key_rows);
        frame.render_widget(keys, foot.intersection(inner));
        whole
    }
}

fn wrapped(lines: Vec<Line<'static>>) -> Paragraph<'static> {
    Paragraph::new(lines).wrap(Wrap { trim: false })
}

pub(super) fn bold(color: Color) -> Style {
    Style::default().fg(color).add_modifier(Modifier::BOLD)
}

pub(super) fn text(text: &str, style: impl Into<Style>) -> Line<'static> {
    Line::styled(sanitize_line(text), style)
}

pub(super) fn said(words: &str) -> Line<'static> {
    text(words, theme::FG)
}

pub(super) fn hint(words: &str) -> Line<'static> {
    text(words, theme::COMMENT)
}
