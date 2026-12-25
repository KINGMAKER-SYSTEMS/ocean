//! `/logout`: the logins of providers that Ocean has saved, and how to sign out of
//! one. The daemon does it, and this card says what came of it.

use crossterm::event::{Event as CrosstermEvent, KeyCode, MouseEventKind};
use ocean_oauth::RemoteRevocation;
use ratatui::{
    style::{Color, Style},
    text::Line,
    Frame,
};
use uuid::Uuid;

use super::{
    card::{bold, hint, said, text, Attention, Card},
    theme, truncate_str, Action, App,
};
use crate::shell::client::{OwnerError, ProviderLogins, SignedOut};

/// An answer carries the id of its request, what the sign-out came to if one was
/// asked for, and the logins as they are afterwards.
#[derive(Debug, Clone)]
pub enum LogoutAction {
    Open,
    Answered(
        Uuid,
        Option<Result<SignedOut, OwnerError>>,
        Result<Vec<ProviderLogins>, OwnerError>,
    ),
}

/// The open card.
pub(super) struct LogoutView {
    now: Option<Vec<ProviderLogins>>,
    selected: usize,
    /// The question about the selected login is on the screen.
    asks: bool,
    /// The request that runs, and the login that it signs out.
    busy: Option<(Uuid, Option<Login>)>,
    news: Option<(String, Color)>,
    pub(super) attention: Attention,
}

/// A login that Ocean can sign out.
#[derive(Clone, PartialEq)]
struct Login {
    provider: String,
    /// The label of a backup.
    account: Option<String>,
    name: String,
}

impl App {
    pub(super) fn logout_action(&mut self, action: &LogoutAction) {
        match action {
            LogoutAction::Open => {
                self.logout = Some(LogoutView {
                    now: None,
                    selected: 0,
                    asks: false,
                    busy: None,
                    news: None,
                    attention: Attention::new(),
                });
                self.sign_out(None);
            }
            LogoutAction::Answered(request, done, now) => {
                if done.is_some() {
                    self.refresh_welcome_provider_line();
                }
                if let Some(view) = &mut self.logout {
                    if let Some((_, login)) = view.busy.take_if(|(id, _)| id == request) {
                        view.answered(login.zip(done.as_ref()), now);
                    }
                }
            }
        }
    }

    /// Sign out of `login`, if there is one, and read the list.
    fn sign_out(&mut self, login: Option<Login>) {
        let Some(view) = &mut self.logout else {
            return;
        };
        let id = Uuid::new_v4();
        view.busy = Some((id, login.clone()));
        let (client, tx) = (self.client.clone(), self.actions_tx.clone());
        tokio::spawn(async move {
            let done = match login {
                Some(login) => Some(
                    client
                        .sign_out(&login.provider, login.account.as_deref())
                        .await,
                ),
                None => None,
            };
            let now = client.provider_logins().await;
            let _ = tx.send(Action::Logout(LogoutAction::Answered(id, done, now)));
        });
    }

    /// Every event while the card is open. Nothing reaches the chat below.
    pub(super) fn logout_event(&mut self, event: &CrosstermEvent) {
        let Some(view) = &mut self.logout else {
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
        match key.code {
            KeyCode::Esc if view.asks => view.go(false),
            KeyCode::Esc => self.logout = None,
            KeyCode::Up => view.select(-1),
            KeyCode::Down => view.select(1),
            _ if view.busy.is_some() || !view.attention.counts(key) => {}
            KeyCode::Enter if !view.asks && view.login().is_some() => {
                view.news = None;
                view.go(true);
            }
            KeyCode::Char('y' | 'Y') if view.asks => {
                let login = view.login();
                self.sign_out(login);
            }
            KeyCode::Char('n' | 'N') if view.asks => view.go(false),
            _ => {}
        }
    }
}

impl LogoutView {
    fn logins(&self) -> Vec<Login> {
        let providers = self.now.iter().flatten();
        providers.flat_map(saved_logins).collect()
    }

    fn login(&self) -> Option<Login> {
        self.logins().get(self.selected).cloned()
    }

    fn go(&mut self, asks: bool) {
        self.asks = asks;
        self.attention = Attention::new();
    }

    fn select(&mut self, by: isize) {
        if !self.asks {
            let last = self.logins().len().saturating_sub(1);
            self.selected = self.selected.saturating_add_signed(by).min(last);
        }
    }

    fn answered(
        &mut self,
        done: Option<(Login, &Result<SignedOut, OwnerError>)>,
        now: &Result<Vec<ProviderLogins>, OwnerError>,
    ) {
        if done.is_some() {
            self.go(false);
        }
        self.news = done.map(|(login, done)| outcome(&login.name, done));
        match now {
            Ok(now) => self.now = Some(now.clone()),
            Err(error) => {
                self.now = None;
                let said = || (error.to_string(), theme::RED);
                self.news.get_or_insert_with(said);
            }
        }
        self.select(0);
    }

    pub(super) fn draw(&mut self, frame: &mut Frame) {
        let logins = self.logins();
        let mut card = Card {
            title: "SIGN OUT",
            widest: 76,
            lines: Vec::new(),
            keys: match &self.busy {
                Some((_, None)) => "reading the logins…",
                Some((_, Some(_))) => "one moment…",
                None if self.asks => "y yes · n no",
                None if logins.is_empty() => "esc close",
                None => "↑↓ choose · enter sign out · esc close",
            },
        };
        if let Some((news, color)) = &self.news {
            card.lines.extend([text(news, *color), Line::default()]);
        }
        match (logins.get(self.selected), &self.now) {
            (Some(login), _) if self.asks => card.lines.extend([
                text(&format!("Sign out of {}?", login.name), bold(theme::FG)),
                said(&format!(
                    "Ocean removes this login. Chats that need it cannot go on until you sign in \
                     again with /login {}.",
                    [Some(&login.provider), login.account.as_ref()]
                        .into_iter()
                        .flatten()
                        .map(String::as_str)
                        .collect::<Vec<_>>()
                        .join(" ")
                )),
            ]),
            (_, Some(now)) => {
                let screen = frame.area();
                let columns = card.columns(screen).into();
                let above = card.lines.len();
                card.lines.extend(now.iter().filter_map(elsewhere));
                if logins.is_empty() {
                    card.lines.push(said("Ocean has saved no login."));
                }
                let shown = card.room(screen).saturating_sub(card.rows(screen)).max(1);
                let first = (self.selected + 1).saturating_sub(shown);
                let rows = logins.iter().enumerate().skip(first).take(shown);
                let rows = rows.map(|(n, login)| {
                    let (mark, style) = match n == self.selected {
                        true => ("› ", bold(theme::FG).bg(theme::BG_HL)),
                        false => ("  ", Style::default().fg(theme::FG)),
                    };
                    text(
                        &truncate_str(&format!("{mark}{}", login.name), columns),
                        style,
                    )
                });
                card.lines.splice(above..above, rows);
            }
            _ => {}
        }
        self.attention.shown = card.draw(frame, &self.attention) && self.busy.is_none();
    }
}

/// The main login and the backups. An account whose name is no label belongs to
/// another program.
fn saved_logins(provider: &ProviderLogins) -> Vec<Login> {
    let main = provider.stored.present.then_some(None);
    let labels = provider.accounts.iter().map(|account| &account.account);
    let backups = labels
        .filter(|label| ocean_oauth::valid_account_label(label))
        .map(|label| Some(label.clone()));
    main.into_iter()
        .chain(backups)
        .map(|account| Login {
            provider: provider.provider.clone(),
            name: match &account {
                Some(label) => format!("{}, account {label}", provider.label),
                None => provider.label.clone(),
            },
            account,
        })
        .collect()
}

/// Why a provider works, or could, although nothing in the list says so.
fn elsewhere(provider: &ProviderLogins) -> Option<Line<'static>> {
    let label = &provider.label;
    if provider.stored.error.is_some() {
        let unread = format!("{label}: Ocean cannot read its file of logins.");
        return Some(text(&unread, theme::YELLOW));
    }
    let from = match provider.source.as_deref()? {
        "codex_cli" => "the login of the Codex program. Sign out there.",
        "claude_cli" | "claude_keychain" => "the login of Claude Code. Sign out there.",
        "env" => "a login from its environment. Remove it there.",
        _ => return None,
    };
    Some(hint(&format!("{label}: Ocean uses {from}")))
}

fn outcome(name: &str, done: &Result<SignedOut, OwnerError>) -> (String, Color) {
    let done = match done {
        Ok(done) => done,
        Err(error) => return (error.to_string(), theme::RED),
    };
    match (done.removed, done.remote_revocation) {
        (false, _) => (
            format!("Ocean had saved no login for {name}. Nothing changed."),
            theme::YELLOW,
        ),
        (true, RemoteRevocation::Confirmed) => (
            format!("Signed out of {name}. The provider confirmed it."),
            theme::GREEN,
        ),
        (true, RemoteRevocation::NotRequired) => (
            format!("Signed out of {name}. Ocean did not tell the provider."),
            theme::GREEN,
        ),
        (true, RemoteRevocation::Unconfirmed) => (
            format!(
                "Signed out of {name} here, but the provider did not confirm it. Disconnect Ocean \
                 in the settings of your account there as well."
            ),
            theme::YELLOW,
        ),
    }
}
