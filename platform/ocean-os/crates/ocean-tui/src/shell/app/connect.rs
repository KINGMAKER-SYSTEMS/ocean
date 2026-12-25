//! `/connect`: let a phone or laptop use Ocean, or let Ocean ask a machine for
//! something. The daemon decides who comes in. This card asks the person and tells
//! them what the daemon says.

use std::{future::Future, time::Duration, time::Instant};

use chrono::{DateTime, Utc};
use crossterm::event::{Event as CrosstermEvent, KeyCode, KeyEvent, KeyEventKind};
use ocean_agent_sdk::AgentSessionId;
use qrcode::{Color as Module, EcLevel, QrCode};
use ratatui::{
    layout::Rect,
    style::{Color, Style},
    text::{Line, Span},
    Frame,
};
use tokio::task::JoinHandle;
use uuid::Uuid;

use super::{
    card::{bold, hint, said, text, Attention, Card},
    daemon_boot, sanitize_line, theme, Action, App,
};
use crate::shell::client::{
    Access, Asking, Code, DaemonClient, Devices, Joining, JoiningState, OwnerError,
};

/// How often the card looks whether a device asks and whether its code is still
/// good. An event about a device makes it look at once.
const LOOK_EVERY: Duration = Duration::from_secs(2);
/// The first visit to the address waits for its certificate. Later ones do not, and
/// some computers cannot visit their own address at all.
const FIRST_VISIT: Duration = Duration::from_secs(60);
const LATER_VISIT: Duration = Duration::from_secs(5);
const LONGEST_NAME: usize = 40;
pub(super) const SENDING: &str = "Sending means it can run any command on this computer.";
const LOOKING: &str = "Looking at Tailscale on this computer…";
const GETTING_READY: &str = "Getting ready… The first time this can take a minute.";

/// Each answer carries the id of its request. A card that does not wait for it
/// drops it.
#[derive(Debug, Clone)]
pub enum ConnectAction {
    Open,
    Answered(Uuid, Result<Answer, OwnerError>),
    Looked(Uuid, Result<Box<Devices>, OwnerError>),
}

#[derive(Debug, Clone)]
pub enum Answer {
    NoApp,
    /// Phone access is off. This is what turning it on would show.
    Off(Access),
    /// It is on.
    On,
    /// A device waits for its answer already.
    Asks(Asking, DateTime<Utc>),
    /// A machine got its yes, and the person there has to agree.
    Joins(Joining, DateTime<Utc>),
    Ready {
        access: Access,
        visited: bool,
        code: Code,
    },
    Connected(String),
    Accepted(Joining),
    Refused,
}

#[derive(Clone, Copy, PartialEq)]
enum For {
    /// A phone or laptop, and the chat that it opens first.
    Device(Option<AgentSessionId>),
    Machine,
}

/// The open card.
pub(super) struct Connect {
    what: For,
    step: Step,
    /// What the daemon does right now, and what the person reads meanwhile.
    busy: Option<(Request, &'static str)>,
    /// What went wrong with the last answer of the person.
    error: Option<String>,
    /// When the code of this card ends, for as long as it can be used or a device
    /// waits. It also tells the code from one that another window made.
    code_ends_at: Option<DateTime<Utc>>,
    look: Option<Request>,
    next_look: Instant,
    /// Why the last look failed.
    lost: Option<String>,
    pub(super) attention: Attention,
    /// Whether something starts Ocean after a restart of the computer.
    pub(super) starts_by_itself: bool,
}

enum Step {
    /// Nothing is known yet.
    Start,
    /// No phone or laptop could open anything here.
    NoApp,
    /// It cannot go on from here.
    Stop(String),
    /// It can go on once the person did something about this.
    Retry(String),
    TurnOn(Access),
    Code {
        access: Access,
        visited: bool,
        code: Code,
    },
    Number {
        device: Asking,
        typed: String,
    },
    Rights {
        device: Asking,
        number: u8,
    },
    Name {
        device: Asking,
        number: u8,
        send: bool,
        name: String,
    },
    /// The person at the machine reads what is added there.
    Joins(Joining),
    Connected(String),
    /// The code or the request is over.
    Over(String),
}

struct Request {
    id: Uuid,
    task: JoinHandle<()>,
}

impl Drop for Connect {
    /// What nobody waits for any more must not make a code.
    fn drop(&mut self) {
        let busy = self.busy.iter().map(|(request, _)| request);
        for request in busy.chain(&self.look) {
            request.task.abort();
        }
    }
}

impl App {
    pub(super) fn connect_action(&mut self, action: &ConnectAction) {
        match action {
            ConnectAction::Open => {
                self.connect = Some(Connect {
                    what: For::Device(self.session_id),
                    step: Step::Start,
                    busy: None,
                    error: None,
                    code_ends_at: None,
                    look: None,
                    next_look: Instant::now(),
                    lost: None,
                    attention: Attention::new(),
                    starts_by_itself: daemon_boot::login_service_installed(),
                });
                self.connect_ask(LOOKING, look_around);
            }
            ConnectAction::Answered(request, result) => {
                let Some(view) = &mut self.connect else {
                    return;
                };
                let mine = |(busy, _): &mut (Request, _)| busy.id == *request;
                if view.busy.take_if(mine).is_some() && view.answered(result) {
                    self.connect_ask(GETTING_READY, |client, what| {
                        get_ready(client, what, LATER_VISIT)
                    });
                }
            }
            ConnectAction::Looked(request, result) => {
                let Some(view) = &mut self.connect else {
                    return;
                };
                if view.look.take_if(|look| look.id == *request).is_some() {
                    view.looked(result);
                }
            }
        }
    }

    /// Look for a device that asks, if the card waits for one.
    pub(super) fn connect_tick(&mut self, now: Instant) {
        let Some(view) = &mut self.connect else {
            return;
        };
        let idle = view.busy.is_none() && view.look.is_none();
        if view.code_ends_at.is_none() || !idle || now < view.next_look {
            return;
        }
        view.next_look = now + LOOK_EVERY;
        let client = self.client.clone();
        let look = async move { client.devices().await.map(Box::new) };
        view.look = Some(request(&self.actions_tx, ConnectAction::Looked, look));
    }

    /// Something happened to a device, so what a look finds now is newer.
    pub(super) fn connect_look_now(&mut self) {
        if let Some(view) = &mut self.connect {
            view.look = None;
            view.next_look = Instant::now();
        }
    }

    fn connect_ask<F>(&mut self, meanwhile: &'static str, work: impl FnOnce(DaemonClient, For) -> F)
    where
        F: Future<Output = Result<Answer, OwnerError>> + Send + 'static,
    {
        if let Some(view) = &mut self.connect {
            let work = work(self.client.clone(), view.what);
            let request = request(&self.actions_tx, ConnectAction::Answered, work);
            view.busy = Some((request, meanwhile));
        }
    }

    /// Every event while the card is open. Nothing reaches the chat below.
    pub(super) fn connect_event(&mut self, event: &CrosstermEvent) {
        let Some(view) = &mut self.connect else {
            return;
        };
        match event {
            CrosstermEvent::Key(key) => self.connect_key(key),
            CrosstermEvent::Paste(_) if matches!(view.step, Step::Number { .. }) => {
                view.error =
                    Some("Type the two digits yourself. Pasted text does not count.".into());
            }
            _ => {}
        }
    }

    fn connect_key(&mut self, key: &KeyEvent) {
        let Some(view) = &mut self.connect else {
            return;
        };
        let deciding = matches!(view.step, Step::Rights { .. } | Step::Name { .. });
        if view.busy.is_some() && (deciding || key.code != KeyCode::Esc) {
            // The daemon has the person's answer already.
            return;
        }
        if key.code == KeyCode::Esc {
            let open = view.code_ends_at;
            self.connect = None;
            if let Some(ends_at) = open {
                let client = self.client.clone();
                tokio::spawn(async move { client.cancel_device_code(ends_at).await });
            }
            return;
        }
        if let Step::Name { name, .. } = &mut view.step {
            if key.kind == KeyEventKind::Repeat && key.code == KeyCode::Backspace {
                name.pop();
                return;
            }
        }
        if !view.attention.counts(key) {
            return;
        }
        match view.key(key.code) {
            Next::Stay => {}
            Next::Close => self.connect = None,
            Next::LookAround => self.connect_ask(LOOKING, look_around),
            Next::Machine => {
                // The code on the screen is no use to a machine. It ends with the next
                // one, or with Esc.
                let open = view.code_ends_at;
                view.go(Step::Start);
                view.code_ends_at = open;
                view.what = For::Machine;
                self.connect_ask(LOOKING, look_around);
            }
            Next::Copy(text) => self.dispatch(Action::CopyToClipboard(text)),
            Next::GetReady => self.connect_ask(GETTING_READY, |client, what| {
                get_ready(client, what, FIRST_VISIT)
            }),
            Next::Refuse(id) => self.connect_ask("Telling the device…", |client, _| async move {
                client.refuse_device(&id).await?;
                Ok(Answer::Refused)
            }),
            Next::LetIn {
                id,
                number,
                send,
                name,
            } => self.connect_ask("Connecting…", move |client, what| async move {
                if what == For::Machine {
                    client.connect_machine(&id, number, &name).await?;
                    let (state, message) = (JoiningState::Adding, None);
                    return Ok(Answer::Accepted(Joining {
                        id,
                        name,
                        state,
                        message,
                    }));
                }
                let name = client.connect_device(&id, number, send, &name).await?;
                Ok(Answer::Connected(name))
            }),
        }
    }
}

/// What a key asks for.
enum Next {
    Stay,
    Close,
    LookAround,
    GetReady,
    /// Connect a machine and no phone or laptop.
    Machine,
    Copy(String),
    Refuse(String),
    LetIn {
        id: String,
        number: u8,
        send: bool,
        name: String,
    },
}

fn request<T: Send + 'static>(
    actions: &tokio::sync::mpsc::UnboundedSender<Action>,
    done: fn(Uuid, T) -> ConnectAction,
    work: impl Future<Output = T> + Send + 'static,
) -> Request {
    let (id, actions) = (Uuid::new_v4(), actions.clone());
    let task = tokio::spawn(async move {
        let _ = actions.send(Action::Connect(done(id, work.await)));
    });
    Request { id, task }
}

/// Find out what there is to ask, without changing anything.
async fn look_around(client: DaemonClient, what: For) -> Result<Answer, OwnerError> {
    let now = client.devices().await?;
    if let Some(ends_at) = now.code_ends_at {
        let joins = |joining: Joining| Answer::Joins(joining, ends_at);
        let asks = |device: Asking| Answer::Asks(device, ends_at);
        if let Some(answer) = now.waiting.map(asks).or(now.joining.map(joins)) {
            return Ok(answer);
        }
    }
    if what != For::Machine {
        let health = client.health().await.map_err(|_| OwnerError::NoAnswer)?;
        if !health.web_app.ok_or(OwnerError::TooOld)? {
            return Ok(Answer::NoApp);
        }
    }
    let access = client.look_at_access().await?;
    Ok(if access.on {
        Answer::On
    } else {
        Answer::Off(access)
    })
}

/// Turn phone access on, or repair it, and make a code.
async fn get_ready(client: DaemonClient, what: For, visit: Duration) -> Result<Answer, OwnerError> {
    let access = client.set_access(true).await?;
    // The door knows better than `/health` whether it could load the app.
    if access.web_app == Some(false) && what != For::Machine {
        return Ok(Answer::NoApp);
    }
    let visited = client.visit(&page(&access), visit).await;
    let code = match what {
        For::Device(chat) => client.make_device_code(chat).await?,
        For::Machine => client.make_machine_code().await?,
    };
    Ok(Answer::Ready {
        access,
        visited,
        code,
    })
}

fn page(access: &Access) -> String {
    let address = access.address.as_deref().unwrap_or_default();
    format!("https://{}:4783/connect", sanitize_line(address))
}

/// What the person pastes on the machine.
fn line_to_paste(access: &Access, code: &Code) -> String {
    let code = sanitize_line(&code.code);
    format!("curl -fsSL {}/machine | sh -s {code}", page(access))
}

impl Connect {
    fn go(&mut self, step: Step) {
        let open = matches!(
            step,
            Step::Code { .. }
                | Step::Number { .. }
                | Step::Rights { .. }
                | Step::Name { .. }
                | Step::Joins(_)
        );
        if !open {
            self.code_ends_at = None;
        }
        self.step = step;
        self.error = None;
        self.lost = None;
        self.attention = Attention::new();
    }

    /// Takes the daemon's answer. Returns whether to get ready for a device.
    fn answered(&mut self, result: &Result<Answer, OwnerError>) -> bool {
        let answer = match result {
            Ok(answer) => answer.clone(),
            Err(error) => {
                let over = ["wrong_number", "request_ended", "already_answered"];
                match &self.step {
                    _ if over.iter().any(|code| error.is(code)) => {
                        self.go(Step::Over(error.to_string()));
                    }
                    // The request still waits, so the person can try again.
                    Step::Rights { .. } | Step::Name { .. } => self.error = Some(error.to_string()),
                    _ if error.may_pass() => self.go(Step::Retry(error.to_string())),
                    _ => self.go(Step::Stop(error.to_string())),
                }
                return false;
            }
        };
        match answer {
            Answer::On => return true,
            Answer::NoApp => self.go(Step::NoApp),
            Answer::Off(access) => self.go(Step::TurnOn(access)),
            Answer::Asks(device, ends_at) => {
                self.code_ends_at = Some(ends_at);
                self.ask_for_number(device);
            }
            Answer::Ready {
                access,
                visited,
                code,
            } => {
                self.code_ends_at = Some(code.ends_at);
                self.next_look = Instant::now();
                self.go(Step::Code {
                    access,
                    visited,
                    code,
                });
            }
            Answer::Joins(joining, ends_at) => {
                self.code_ends_at = Some(ends_at);
                self.what = For::Machine;
                self.joins(joining);
            }
            Answer::Accepted(joining) => self.joins(joining),
            Answer::Connected(name) => self.go(Step::Connected(name)),
            Answer::Refused => self.go(Step::Over("The device was not let in.".into())),
        }
        false
    }

    fn joins(&mut self, joining: Joining) {
        self.next_look = Instant::now();
        self.go(match joining.state {
            JoiningState::Adding | JoiningState::Checking => Step::Joins(joining),
            JoiningState::Connected => Step::Connected(joining.name),
            JoiningState::Failed => Step::Over(joining.message.unwrap_or_default()),
        });
    }

    fn ask_for_number(&mut self, device: Asking) {
        // Another window may have made a code of the other kind meanwhile.
        self.what = match self.what {
            _ if device.machine.is_some() => For::Machine,
            For::Machine => For::Device(None),
            phone => phone,
        };
        self.go(Step::Number {
            device,
            typed: String::new(),
        });
    }

    /// Takes what a look found: a device that asks, or that the code is over.
    fn looked(&mut self, result: &Result<Box<Devices>, OwnerError>) {
        // The answer to the person's yes says more than a look beside it.
        if self.busy.is_some() || self.code_ends_at.is_none() {
            return;
        }
        let now = match result {
            Ok(now) => now,
            Err(error) => {
                self.lost = Some(error.to_string());
                return;
            }
        };
        self.lost = None;
        if let (Step::Joins(shown), Some(joining)) = (&self.step, &now.joining) {
            if shown.id == joining.id {
                if shown.state != joining.state {
                    self.joins(joining.clone());
                }
                return;
            }
        }
        let device = match &self.step {
            Step::Number { device, .. }
            | Step::Rights { device, .. }
            | Step::Name { device, .. } => Some(device),
            _ => None,
        };
        let connected = |device: &Asking| now.devices.iter().any(|other| other.id == device.id);
        let over = if device.is_some_and(connected) {
            "Another window has let this device in."
        } else if !now.access.on {
            "Phone access is off now."
        } else if now.code_ends_at == self.code_ends_at {
            if let (None, Some(device)) = (device, &now.waiting) {
                self.ask_for_number(device.clone());
            }
            return;
        } else if self.code_ends_at <= Some(Utc::now()) {
            "The ten minutes of this code are over."
        } else {
            "This code no longer counts. Another window has made a new one or has answered, or \
             Ocean was restarted."
        };
        self.go(Step::Over(over.into()));
    }

    fn key(&mut self, key: KeyCode) -> Next {
        self.error = None;
        let letter = match key {
            KeyCode::Char(letter) => letter.to_ascii_lowercase(),
            KeyCode::Enter => '\n',
            KeyCode::Backspace => '\x08',
            _ => return Next::Stay,
        };
        match (&mut self.step, letter) {
            (Step::TurnOn(_), 'y') => Next::GetReady,
            (Step::TurnOn(_), 'n') => Next::Close,
            (Step::Code { .. }, 'm') if self.what != For::Machine => Next::Machine,
            (Step::NoApp, 'm') => Next::Machine,
            (Step::Code { access, code, .. }, 'c') if self.what == For::Machine => {
                Next::Copy(line_to_paste(access, code))
            }
            (Step::Retry(_), 'r') | (Step::Over(_), '\n') => Next::LookAround,
            (Step::Stop(_) | Step::NoApp | Step::Connected(_), '\n') => Next::Close,
            (Step::Number { typed, .. }, '0'..='9') if typed.len() < 2 => {
                typed.push(letter);
                Next::Stay
            }
            (Step::Number { typed, .. }, '\x08') => {
                typed.pop();
                Next::Stay
            }
            (Step::Number { device, typed }, '\n') if typed.len() == 2 => {
                if let Ok(number) = typed.parse() {
                    let device = device.clone();
                    let Some(machine) = &device.machine else {
                        self.go(Step::Rights { device, number });
                        return Next::Stay;
                    };
                    let name = sanitize_line(&machine.name);
                    self.go(Step::Name {
                        device,
                        number,
                        send: false,
                        name,
                    });
                    self.attention.resting_since = None;
                }
                Next::Stay
            }
            (Step::Rights { device, number }, '1' | '2') => {
                let step = Step::Name {
                    device: device.clone(),
                    number: *number,
                    send: letter == '1',
                    name: sanitize_line(&device.label),
                };
                self.go(step);
                // Somebody who types a name fast does not pause first.
                self.attention.resting_since = None;
                Next::Stay
            }
            (Step::Rights { device, .. }, 'n') => Next::Refuse(device.id.clone()),
            (Step::Name { name, .. }, '\x08') => {
                name.pop();
                Next::Stay
            }
            (
                Step::Name {
                    device,
                    number,
                    send,
                    name,
                },
                '\n',
            ) if !name.trim().is_empty() => Next::LetIn {
                id: device.id.clone(),
                number: *number,
                send: *send,
                name: name.clone(),
            },
            (Step::Name { name, .. }, _) => {
                if let KeyCode::Char(letter) = key {
                    if name.chars().count() < LONGEST_NAME && !letter.is_control() {
                        name.push(letter);
                    }
                }
                Next::Stay
            }
            _ => Next::Stay,
        }
    }

    pub(super) fn draw(&mut self, frame: &mut Frame) {
        let screen = frame.area();
        let mut cards = self.cards(screen).into_iter().peekable();
        while let Some(card) = cards.next() {
            if card.fits(screen) || cards.peek().is_none() {
                self.attention.shown = card.draw(frame, &self.attention) && self.busy.is_none();
                return;
            }
        }
    }

    /// The card for this step. The fullest comes first, for a window that has room.
    fn cards(&self, screen: Rect) -> Vec<Card> {
        let card = |mut lines: Vec<Line<'static>>, keys: &'static str| {
            for problem in self.lost.iter().chain(&self.error) {
                lines.push(Line::default());
                lines.push(text(problem, theme::RED));
            }
            let (title, widest) = match self.what {
                For::Device(_) => ("CONNECT A PHONE OR LAPTOP", 68),
                // The line to paste is long.
                For::Machine => ("CONNECT A MACHINE", 100),
            };
            Card {
                title,
                widest,
                lines,
                keys: self.busy.as_ref().map_or(keys, |(_, meanwhile)| meanwhile),
            }
        };
        let blank = Line::default;
        vec![match &self.step {
            Step::Start => {
                let why = match self.what {
                    For::Device(_) => "Use Ocean from another of your devices.",
                    For::Machine => "Let Ocean ask one of your machines for its status.",
                };
                card(vec![said(why)], "")
            }
            Step::NoApp => card(
                vec![said(
                    "This Ocean has no web app that a phone could open. The npm package of Ocean \
                     has it. If you build Ocean yourself, make sure that Trunk is installed, \
                     then run ops/install-ocean-daemon.sh again. ops/README.md says how.",
                )],
                "m connect a machine · esc close",
            ),
            Step::Stop(why) => card(vec![said(why)], "esc close"),
            Step::Retry(why) => card(vec![said(why)], "r try again · esc close"),
            Step::TurnOn(access) => {
                let who = match &access.sign_in {
                    Some(sign_in) => format!(
                        "Only devices that are signed in to it as {sign_in} can ask to connect, \
                         and you confirm each one here."
                    ),
                    None => "Every device in this network can ask to connect, and you confirm \
                             each one here."
                        .into(),
                };
                let name = access.address.as_deref().unwrap_or_default();
                let lines = vec![
                    said(
                        "Phones and laptops reach this computer over Tailscale, a private \
                         network between your own devices.",
                    ),
                    blank(),
                    said(&who),
                    blank(),
                    said(&format!(
                        "The computer's name, {name}, will appear in a public list of \
                         certificates."
                    )),
                    blank(),
                    text("Turn phone access on?", bold(theme::FG)),
                ];
                card(lines, "y turn on · n leave it off")
            }
            Step::Code {
                access,
                visited,
                code,
            } => {
                let page = page(access);
                let left = (code.ends_at - Utc::now()).num_seconds().max(0) / 60 + 1;
                let minutes = if left == 1 { "minute" } else { "minutes" };
                let left = format!("{} {minutes} left", left.min(10));
                if self.what == For::Machine {
                    let account = match &access.sign_in {
                        Some(sign_in) => format!(", signed in as {sign_in} or by a tag,"),
                        None => String::new(),
                    };
                    let lines = vec![
                        said(&format!(
                            "1. The machine needs Tailscale{account} and ssh. Paste this into a \
                             terminal there:"
                        )),
                        blank(),
                        text(&line_to_paste(access, code), bold(theme::CYAN)),
                        hint(&left),
                        blank(),
                        said("2. The machine shows a number then. Type it here."),
                    ];
                    return vec![card(lines, "c copy the line · esc cancel")];
                }
                let type_it = vec![
                    text(&page, bold(theme::CYAN)),
                    Line::from(vec![
                        Span::styled(sanitize_line(&code.code), bold(theme::FG)),
                        Span::styled(format!("   {left}"), theme::COMMENT),
                    ]),
                ];
                let account = match &access.sign_in {
                    Some(sign_in) => format!("sign in there as {sign_in}"),
                    None => "sign in there to the network of this computer".into(),
                };
                let first = said(&format!(
                    "1. On the phone or laptop, get Tailscale (tailscale.com/download) and \
                     {account}."
                ));
                let mut last = vec![
                    blank(),
                    said("3. The device shows a number then. Type it here."),
                ];
                if !visited {
                    last.push(hint("The first visit can take a minute."));
                }
                let keys = "m connect a machine instead · esc cancel";
                let mut cards = Vec::new();
                let picture = qr(&format!("{page}#{}", code.code));
                let columns = card(Vec::new(), keys).columns(screen);
                let larger = if picture.first().map_or(0, Line::width) <= columns.into() {
                    let scan = said(
                        "2. On a phone, scan this with the camera. On a laptop, open the address \
                         below it and type the code.",
                    );
                    let steps = vec![first.clone(), scan];
                    let lines = [steps, picture, type_it.clone(), last.clone()].concat();
                    cards.push(card(lines, keys));
                    hint("Make this window taller to see the QR code.")
                } else {
                    hint("Make this window larger to see the QR code.")
                };
                let steps = vec![first, said("2. Open this address there and type the code:")];
                last.push(larger);
                cards.push(card([steps, type_it.clone(), last].concat(), keys));
                cards.push(card(type_it, keys));
                return cards;
            }
            Step::Number { device, typed } => {
                let mut lines = vec![text(
                    &format!(
                        "{}, signed in as {}, wants to connect.",
                        device.label, device.sign_in
                    ),
                    bold(theme::FG),
                )];
                if let Some(machine) = &device.machine {
                    lines.push(said(&format!(
                        "Ocean will use the account {} there.",
                        machine.user
                    )));
                }
                lines.extend([
                    blank(),
                    Line::from(vec![
                        Span::raw("Type the number on its screen:  "),
                        Span::styled(format!("{typed:_<2}"), bold(theme::CYAN)),
                    ]),
                    blank(),
                    hint("If this is not your device, press esc."),
                ]);
                card(lines, "enter next · esc cancel")
            }
            Step::Rights { device, .. } => card(
                vec![
                    text(&format!("What may {} do?", device.label), bold(theme::FG)),
                    blank(),
                    said("1  Read, approve and send"),
                    hint(&format!("   {SENDING}")),
                    blank(),
                    said("2  Read and approve only"),
                    hint("   It sees all chats and rooms, answers approvals, stops work."),
                    blank(),
                    said("n  No, do not let it in"),
                ],
                "1, 2 or n · esc cancel",
            ),
            Step::Name {
                device, send, name, ..
            } => card(
                vec![
                    said(match (&device.machine, send) {
                        (Some(_), _) => "Ocean may ask it for: status.",
                        (None, true) => "It may read, approve and send.",
                        (None, false) => "It may read and approve.",
                    }),
                    blank(),
                    Line::from(vec![
                        Span::raw("Its name in your list:  "),
                        Span::styled(format!("{name}_"), bold(theme::CYAN)),
                    ]),
                ],
                "enter connect · esc cancel",
            ),
            Step::Joins(joining) => card(
                vec![said(&match joining.state {
                    JoiningState::Checking => format!("Ocean tries {}…", joining.name),
                    _ => format!(
                        "Now go back to {}. It shows what is added there and asks y or n.",
                        joining.name
                    ),
                })],
                "esc cancel",
            ),
            Step::Connected(name) if self.what == For::Machine => card(
                vec![
                    text(
                        &format!("{name} is connected. Ocean may ask for: status."),
                        bold(theme::GREEN),
                    ),
                    said(&format!("Ask in a chat: \"Is {name} free?\"")),
                    said("See or remove it with /devices."),
                ],
                "enter close",
            ),
            Step::Connected(name) => {
                let mut lines = vec![
                    text(&format!("{name} is connected."), bold(theme::GREEN)),
                    said("See or remove it with /devices."),
                ];
                if !self.starts_by_itself {
                    lines.push(blank());
                    lines.push(said(
                        "After a restart of this computer, open Ocean once; then your phone works \
                         again.",
                    ));
                }
                card(lines, "enter close")
            }
            Step::Over(why) => card(
                vec![said(why), said("Press Enter for a new code.")],
                "enter new code · esc close",
            ),
        }]
    }
}

/// A QR code with its white edge, two rows of it in each line. The colours are
/// fixed entries of the terminal's palette, because a camera needs dark on light
/// whatever the theme is.
fn qr(content: &str) -> Vec<Line<'static>> {
    const EDGE: i32 = 4;
    let Ok(code) = QrCode::with_error_correction_level(content, EcLevel::L) else {
        return Vec::new();
    };
    let width = code.width() as i32;
    let modules = code.to_colors();
    let color = |x: i32, y: i32| {
        let inside = (0..width).contains(&x) && (0..width).contains(&y);
        if inside && modules[(y * width + x) as usize] == Module::Dark {
            Color::Indexed(16)
        } else {
            Color::Indexed(231)
        }
    };
    let across = -EDGE..width + EDGE;
    let line = |y: i32| {
        let cells = across.clone().map(|x| {
            let style = Style::default().fg(color(x, y)).bg(color(x, y + 1));
            Span::styled("▀", style)
        });
        Line::from(cells.collect::<Vec<_>>())
    };
    across.clone().step_by(2).map(line).collect()
}
