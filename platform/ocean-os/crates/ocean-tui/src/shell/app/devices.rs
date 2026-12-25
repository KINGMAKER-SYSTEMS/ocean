//! `/devices`: the phones and laptops that may use Ocean, what each may do, and
//! how to cut one off.

use chrono::{DateTime, Local, Utc};
use crossterm::event::{Event as CrosstermEvent, KeyCode, MouseEventKind};
use ratatui::{style::Style, text::Line, Frame};
use uuid::Uuid;

use super::{
    card::{bold, hint, said, text, Attention, Card},
    connect::SENDING,
    theme, truncate_str, Action, App,
};
use crate::shell::client::{Device, Devices, OwnerError};

/// An answer carries the id of its request, the error of the change that was
/// asked for, and the list as it is afterwards.
#[derive(Debug, Clone)]
pub enum DevicesAction {
    Open,
    Answered(Uuid, Option<OwnerError>, Result<Box<Devices>, OwnerError>),
}

/// The open card.
pub(super) struct DevicesView {
    now: Option<Box<Devices>>,
    selected: usize,
    step: Step,
    busy: Option<(Uuid, Change)>,
    /// What came of the last change, and whether that is an error.
    news: Option<(String, bool)>,
    pub(super) attention: Attention,
}

#[derive(Clone, Copy, PartialEq)]
enum Step {
    List,
    /// The selected device, or a question about it.
    Device,
    LetSend,
    Remove,
    /// The last device is gone.
    TurnOff,
}

#[derive(Clone)]
enum Change {
    /// Only read the list again.
    None,
    Send(Device, bool),
    Remove(Device),
    TurnOff,
}

impl App {
    pub(super) fn devices_action(&mut self, action: &DevicesAction) {
        match action {
            DevicesAction::Open => {
                self.devices = Some(DevicesView {
                    now: None,
                    selected: 0,
                    step: Step::List,
                    busy: None,
                    news: None,
                    attention: Attention::new(),
                });
                self.change_devices(Change::None);
            }
            DevicesAction::Answered(request, failed, now) => {
                let Some(view) = &mut self.devices else {
                    return;
                };
                if let Some((_, change)) = view.busy.take_if(|(id, _)| id == request) {
                    view.answered(change, failed.as_ref(), now);
                }
            }
        }
    }

    /// Something happened to a device. A change that runs reads the list itself.
    pub(super) fn devices_look_now(&mut self) {
        if self
            .devices
            .as_ref()
            .is_some_and(|view| view.busy.is_none())
        {
            self.change_devices(Change::None);
        }
    }

    fn change_devices(&mut self, change: Change) {
        let Some(view) = &mut self.devices else {
            return;
        };
        let id = Uuid::new_v4();
        view.busy = Some((id, change.clone()));
        let (client, tx) = (self.client.clone(), self.actions_tx.clone());
        tokio::spawn(async move {
            let done = match &change {
                Change::None => Ok(()),
                Change::Send(device, send) => client.let_device_send(&device.id, *send).await,
                Change::Remove(device) => client.remove_device(&device.id).await,
                Change::TurnOff => client.set_access(false).await.map(drop),
            };
            let now = client.devices().await;
            let answer = DevicesAction::Answered(id, done.err(), now.map(Box::new));
            let _ = tx.send(Action::Devices(answer));
        });
    }

    /// Every event while the card is open. Nothing reaches the chat below.
    pub(super) fn devices_event(&mut self, event: &CrosstermEvent) {
        let Some(view) = &mut self.devices else {
            return;
        };
        let key = match event {
            CrosstermEvent::Key(key) => key,
            CrosstermEvent::Mouse(mouse) => {
                match mouse.kind {
                    MouseEventKind::ScrollUp => view.select(-1),
                    MouseEventKind::ScrollDown => view.select(1),
                    _ => {}
                }
                return;
            }
            _ => return,
        };
        match (view.step, key.code) {
            (Step::List, KeyCode::Esc) => self.devices = None,
            (_, KeyCode::Esc) => view.back(),
            (_, KeyCode::Up) => view.select(-1),
            (_, KeyCode::Down) => view.select(1),
            _ if view.busy.is_some() || !view.attention.counts(key) => {}
            _ => {
                if let Some(change) = view.key(key.code) {
                    self.change_devices(change);
                }
            }
        }
    }
}

impl DevicesView {
    fn device(&self) -> Option<&Device> {
        self.now.as_ref()?.devices.get(self.selected)
    }

    fn go(&mut self, step: Step) {
        self.step = step;
        self.attention = Attention::new();
    }

    /// Leave a question or a device. The answer to a change that runs still comes.
    fn back(&mut self) {
        self.news = None;
        self.go(match self.step {
            Step::LetSend | Step::Remove => Step::Device,
            _ => Step::List,
        });
    }

    fn select(&mut self, by: isize) {
        if let (Step::List, Some(now)) = (self.step, &self.now) {
            let last = now.devices.len().saturating_sub(1);
            self.selected = self.selected.saturating_add_signed(by).min(last);
        }
    }

    fn key(&mut self, key: KeyCode) -> Option<Change> {
        let letter = match key {
            KeyCode::Char(letter) => letter.to_ascii_lowercase(),
            KeyCode::Enter => '\n',
            _ => return None,
        };
        let device = self.device().cloned();
        match (self.step, letter, device) {
            (Step::List, '\n', Some(_)) => {
                self.news = None;
                self.go(Step::Device);
            }
            (Step::List, 'o', _) if self.can_turn_off() => return Some(Change::TurnOff),
            (Step::Device, 's', Some(device)) if device.send => {
                return Some(Change::Send(device, false));
            }
            (Step::Device, 's', Some(_)) => self.go(Step::LetSend),
            (Step::Device, 'r', Some(_)) => self.go(Step::Remove),
            (Step::LetSend, 'y', Some(device)) => return Some(Change::Send(device, true)),
            (Step::Remove, 'y', Some(device)) => return Some(Change::Remove(device)),
            (Step::TurnOff, 'y', _) => return Some(Change::TurnOff),
            (Step::LetSend | Step::Remove | Step::TurnOff, 'n', _) => self.back(),
            _ => {}
        }
        None
    }

    fn can_turn_off(&self) -> bool {
        let access = self.now.as_ref().map(|now| &now.access);
        access.is_some_and(|access| access.on || access.problem.is_some())
    }

    fn answered(
        &mut self,
        change: Change,
        failed: Option<&OwnerError>,
        now: &Result<Box<Devices>, OwnerError>,
    ) {
        let before = self.device().map(|device| device.id.clone());
        match now {
            Ok(now) => self.now = Some(now.clone()),
            Err(error) => self.news = Some((error.to_string(), true)),
        }
        let devices = self.now.iter().flat_map(|now| &now.devices);
        let same = devices
            .map(|device| Some(&device.id))
            .position(|id| id == before.as_ref());
        self.selected = same.unwrap_or(0);

        let step = match (&change, failed) {
            (Change::None, _) => self.step,
            (Change::Send(..), _) | (Change::Remove(_), Some(_)) => Step::Device,
            (Change::Remove(_), None) if now.as_ref().is_ok_and(|now| none_left(now)) => {
                Step::TurnOff
            }
            (Change::Remove(_) | Change::TurnOff, _) => Step::List,
        };
        let about_device = matches!(step, Step::Device | Step::LetSend | Step::Remove);
        let step = if about_device && same.is_none() {
            Step::List
        } else {
            step
        };
        // Reading the list again must not take back what the person just typed.
        if step != self.step {
            self.go(step);
        }

        let done = match (change, failed) {
            (Change::None, _) => return,
            (_, Some(error)) => {
                self.news = Some((error.to_string(), true));
                return;
            }
            (Change::Send(device, true), _) => format!("{} may send now.", device.name),
            (Change::Send(device, false), _) => format!(
                "{} may no longer send. Work that it started goes on.",
                device.name
            ),
            (Change::Remove(device), _) => format!("{} is removed.", device.name),
            (Change::TurnOff, _) => String::new(),
        };
        if now.is_ok() {
            self.news = (!done.is_empty()).then_some((done, false));
        }
    }

    pub(super) fn draw(&mut self, frame: &mut Frame) {
        let mut card = Card {
            title: "CONNECTED DEVICES",
            widest: 76,
            lines: Vec::new(),
            keys: match &self.busy {
                Some((_, Change::None)) if self.now.is_none() => "reading the list…",
                Some((_, Change::Send(..) | Change::Remove(_) | Change::TurnOff)) => "one moment…",
                _ => self.keys(),
            },
        };
        let news = self.news.iter().flat_map(|(news, is_error)| {
            let color = if *is_error { theme::RED } else { theme::GREEN };
            [text(news, color), Line::default()]
        });
        card.lines.extend(news);
        match (self.step, self.device(), &self.now) {
            (Step::List, _, Some(now)) => {
                let screen = frame.area();
                let columns = card.columns(screen).into();
                let above = card.lines.len();
                card.lines.extend(access(now));
                let free = card.room(screen).saturating_sub(card.rows(screen));
                let shown = (free / 2).max(1);
                let first = (self.selected + 1).saturating_sub(shown);
                let devices = now.devices.iter().enumerate().skip(first).take(shown);
                let rows = devices.flat_map(|(n, device)| row(device, n == self.selected, columns));
                card.lines.splice(above..above, rows);
            }
            (Step::Device, Some(device), _) => card.lines.extend([
                text(&device.name, bold(theme::FG)),
                said(rights(device)),
                said(&format!("Signed in to Tailscale as {}.", device.sign_in)),
                said(&format!("{}.", capital(&used(device.last_seen_at)))),
                said(&format!(
                    "Its connection ends on {}, or after 30 days without use.",
                    day(device.ends_at)
                )),
            ]),
            (Step::LetSend, Some(device), _) => card.lines.extend([
                text(&format!("Let {} send?", device.name), bold(theme::FG)),
                said(SENDING),
            ]),
            (Step::Remove, Some(device), _) => card.lines.extend([
                text(
                    &format!("Remove {}? It is cut off at once.", device.name),
                    bold(theme::FG),
                ),
                said("What it approved or wrote before stays."),
                said("Lost it? Remove it in Tailscale as well."),
            ]),
            (Step::TurnOff, ..) => card.lines.extend([
                said("No device is connected any more."),
                text("Turn phone access off as well?", bold(theme::FG)),
            ]),
            _ => {}
        }
        self.attention.shown = card.draw(frame, &self.attention) && self.busy.is_none();
    }

    fn keys(&self) -> &'static str {
        match (self.step, self.device()) {
            (Step::List, Some(_)) => "↑↓ choose · enter open · esc close",
            (Step::Device, Some(device)) if device.send => {
                "s stop it from sending · r remove · esc back"
            }
            (Step::Device, _) => "s let it send · r remove · esc back",
            (Step::List, None) if self.can_turn_off() => "o turn phone access off · esc close",
            (Step::List, None) => "esc close",
            _ => "y yes · n no",
        }
    }
}

fn none_left(now: &Devices) -> bool {
    now.devices.is_empty() && now.access.on
}

/// What stands below the list.
fn access(now: &Devices) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    if now.devices.is_empty() {
        lines.push(said("No device is connected. Connect one with /connect."));
    } else {
        lines.push(Line::default());
        lines.push(hint("Lost one? Remove it here and in Tailscale as well."));
    }
    lines.push(match (&now.access.on, &now.access.problem) {
        (true, _) => hint("Phone access: on. Press o to turn it off for all."),
        (false, None) => hint("Phone access: off. Turn it on with /connect."),
        (false, Some(problem)) => text(
            &format!(
                "Phone access: off, with a problem. {} To turn it on use /connect, to turn it \
                 off press o.",
                problem.message
            ),
            theme::YELLOW,
        ),
    });
    lines
}

fn row(device: &Device, selected: bool, columns: usize) -> [Line<'static>; 2] {
    let (mark, style) = match selected {
        true => ("› ", bold(theme::FG).bg(theme::BG_HL)),
        false => ("  ", Style::default().fg(theme::FG)),
    };
    let ends = day(device.ends_at);
    let about = format!(
        "  {}, {}, ends {ends}",
        if device.send {
            "may send"
        } else {
            "reads and approves"
        },
        used(device.last_seen_at)
    );
    [
        text(
            &truncate_str(&format!("{mark}{}", device.name), columns),
            style,
        ),
        hint(&truncate_str(&about, columns)),
    ]
}

fn rights(device: &Device) -> &'static str {
    if device.send {
        "It may read, approve and send. Sending means it can run any command on this computer."
    } else {
        "It may read and approve, but not send."
    }
}

/// Ocean writes the date of the last use at most once an hour, so the use itself
/// can be up to an hour younger.
fn used(last_seen: DateTime<Utc>) -> String {
    let hours = (Utc::now() - last_seen).num_hours().max(0) + 1;
    match (hours, hours / 24) {
        (1, _) => "used in the last hour".into(),
        (_, 0) => format!("used in the last {hours} hours"),
        (_, 1) => "last used a day ago".into(),
        (_, days) => format!("last used {days} days ago"),
    }
}

fn day(date: DateTime<Utc>) -> String {
    date.with_timezone(&Local).format("%-d %b %Y").to_string()
}

fn capital(words: &str) -> String {
    let mut letters = words.chars();
    let first = letters.next().map(|letter| letter.to_ascii_uppercase());
    first.into_iter().chain(letters).collect()
}
