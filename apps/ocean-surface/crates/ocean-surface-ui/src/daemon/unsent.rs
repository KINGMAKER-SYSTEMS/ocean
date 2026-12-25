//! Messages that Ocean has not answered yet.
//!
//! A phone often loses its network between a message and the answer, and then
//! nobody here knows whether the work runs. So every message has an id of its own
//! and the same bytes go out again until Ocean answers: it starts one id once. An
//! Ocean that does not know the ids gets each message only once, and what happens
//! after a lost answer is up to the person.
//!
//! Each message has one worker, [`Daemon::work`], which does one thing at a time.
//! Nobody else sends the message or a cancel for it. What the person or the page
//! does meanwhile changes the message, and the worker looks at it again after
//! everything that it has waited for.

use std::future::Future;
use std::pin::pin;

use futures_util::future::{select, Either};
use gloo_net::http::{Request, Response};
use gloo_timers::future::TimeoutFuture;
use leptos::prelude::*;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::{
    clear_persisted_session, echoed_user_text, surface_turn_failure, take_echoed_user_turn,
    AgentSessionCreateResponse, AgentTurnResponse, Daemon, DecisionGrant, RequestCancelResponse,
    TurnImage, SESSION_BUSY_MARKER, SESSION_PROJECTION_RETIRED, VOICE_CLIENT_TYPE,
};
use crate::device::{in_time, within, ANSWER_TIMEOUT_MS};
use crate::model::Turn;

/// The pauses before a message goes again by itself.
const PAUSES_MS: [u32; 4] = [1_000, 2_000, 4_000, 8_000];

/// How long the app waits for a chat to load before it takes the next message.
const LOAD_LIMIT_MS: u32 = 30_000;

/// Before the id of the message, in the storage of this tab.
const SAVED: &str = "ocean.unsent.";
const SAVED_BYTES: usize = 1024 * 1024;

/// Ocean's words for an id that names another message.
const CONFLICT: &str = "message_id_conflict";
/// Ocean's words when it cannot tell whether it has the message.
const LOOKUP_FAILED: &str = "message_lookup_failed";

const CANNOT_TELL: &str = "The connection broke while this was sent, and the Ocean that runs now \
                           cannot tell whether it arrived. Look at the chat before you send it again.";
const WAS_STOPPED: &str = "this message was stopped";
const IS_THERE: &str = "Ocean already has this message, with its pictures";

/// What the person wants. The saved names are those of the version before.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
enum Wish {
    #[serde(rename = "Sending")]
    Send,
    /// Nothing goes out before the person says so: the page was loaded again, or
    /// Ocean said no while another chat was open.
    #[serde(rename = "Held", alias = "Waiting")]
    Hold,
    #[serde(rename = "Stopped")]
    Stop,
    /// Nobody sees the message any more. It is here until Ocean does not run it.
    #[serde(rename = "Removed")]
    Remove,
}

/// Whether Ocean must be told to stop the message.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
enum Stop {
    No,
    /// The person does not want it, and it was sent.
    #[default]
    Due,
    /// A cancel has gone out and has no answer yet, so nobody knows whether the id
    /// can still run.
    Asked,
}

/// How the message has gone out under its present id, if it has.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
enum Sent {
    No,
    #[default]
    WithId,
    /// To an Ocean that knows no ids, so it must never go out again.
    WithoutId,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Unsent {
    /// Its `message_id`.
    id: String,
    /// Empty as long as there is no chat.
    session_id: String,
    /// The request, the same for every try.
    body: String,
    /// What the transcript shows of it.
    display: String,
    /// The pictures were too large to be saved, so `body` has none.
    pictures_lost: bool,
    #[serde(rename = "stand")]
    wish: Wish,
    #[serde(default)]
    stop: Stop,
    #[serde(default)]
    sent: Sent,
    /// Ocean has stopped the id and never runs it again.
    #[serde(default)]
    spent: bool,
    /// What Ocean calls the turn that is to stop, if it has said so.
    #[serde(default)]
    turn: Option<String>,
    /// The message has opened a new chat because Ocean did not have its own.
    #[serde(skip)]
    is_retry: bool,
    /// It has a worker. The first message of a chat has the request for the chat.
    #[serde(skip)]
    working: bool,
    /// Tries since anybody has answered, spoken or come back.
    #[serde(skip)]
    tries: usize,
    /// A try has stayed without an answer since the person last sent the message.
    #[serde(skip)]
    unanswered: bool,
}

/// What this app needs back out of a request.
#[derive(Deserialize)]
struct Body {
    prompt: String,
    client_type: String,
    decision_token: String,
    #[serde(default)]
    images: Vec<TurnImage>,
}

impl Unsent {
    pub(super) fn new(
        id: String,
        session_id: String,
        body: String,
        display: String,
        is_retry: bool,
    ) -> Self {
        Self {
            id,
            session_id,
            body,
            display,
            is_retry,
            pictures_lost: false,
            wish: Wish::Send,
            stop: Stop::No,
            sent: Sent::No,
            spent: false,
            turn: None,
            working: false,
            tries: 0,
            unanswered: false,
        }
    }

    /// The first message of a new chat, until Ocean has made the chat. Only then
    /// it gets its request, so this one is never sent or saved.
    pub(super) fn first(
        id: String,
        prompt: &str,
        client_type: &str,
        images: Vec<TurnImage>,
        display: String,
        is_retry: bool,
    ) -> Self {
        let body = json!({
            "prompt": prompt,
            "client_type": client_type,
            "decision_token": "",
            "images": images,
        });
        Self::new(id, String::new(), body.to_string(), display, is_retry)
    }

    fn request(&self) -> Body {
        serde_json::from_str(&self.body).expect("this app wrote the request")
    }

    /// As it is saved, without its pictures if they are too large.
    fn to_save(&self) -> Option<String> {
        let text = |message: &Self| {
            let text = serde_json::to_string(message).expect("texts and flags are JSON");
            (text.len() <= SAVED_BYTES).then_some(text)
        };
        text(self).or_else(|| {
            let mut request: Value = serde_json::from_str(&self.body).ok()?;
            request.as_object_mut()?.remove("images")?;
            text(&Self {
                body: request.to_string(),
                pictures_lost: true,
                ..self.clone()
            })
        })
    }

    /// What can change of all that is saved. A new `body` has a new `id`.
    fn saved_state(&self) -> impl PartialEq {
        let names = (self.id.clone(), self.turn.clone());
        (names, self.wish, self.stop, self.sent, self.spent)
    }

    /// After a reload nothing goes out by itself.
    fn from_saved(text: &str) -> Option<Self> {
        let mut message: Self = serde_json::from_str(text).ok()?;
        if message.wish == Wish::Send {
            message.wish = Wish::Hold;
        }
        // The version before did not save this, and it meant the unwanted ones.
        if !message.is_unwanted() && message.stop == Stop::Due {
            message.stop = Stop::No;
        }
        Some(message)
    }

    /// The person has stopped or removed it.
    fn is_unwanted(&self) -> bool {
        matches!(self.wish, Wish::Stop | Wish::Remove)
    }

    fn is_sending(&self) -> bool {
        self.working && self.wish == Wish::Send
    }

    /// Take in what the person says.
    fn hear(&mut self, wish: Wish) {
        let was_wanted = !self.is_unwanted();
        self.wish = wish;
        if !self.is_unwanted() {
            self.unanswered = false;
            if self.stop == Stop::Due {
                self.stop = Stop::No;
            }
        } else if was_wanted && self.stop == Stop::No && self.sent == Sent::WithId && !self.spent {
            self.stop = Stop::Due;
        }
    }

    /// The person wants it again since it was stopped, so what became of the old id
    /// says nothing about it.
    fn goes_anew(&self) -> bool {
        !self.is_unwanted() && (self.spent || self.stop == Stop::Asked)
    }

    /// The same words as a message that Ocean does not know.
    fn renew(&mut self, id: String) {
        forget(&self.id);
        let mut request: Value =
            serde_json::from_str(&self.body).expect("this app wrote the request");
        request["message_id"] = json!(id);
        self.body = request.to_string();
        self.id = id;
        self.sent = Sent::No;
        self.spent = false;
    }
}

/// One answer to one request.
#[derive(Debug)]
pub(super) enum Reply<T = AgentTurnResponse> {
    Ocean(T),
    /// Somebody on the way said no, so Ocean does not have it.
    Refused(String),
    /// Nothing from Ocean, which may have the message or not.
    Lost(String),
}

fn read_answer(status: u16, text: &str) -> Reply {
    match serde_json::from_str::<AgentTurnResponse>(text) {
        Ok(turn) if turn.error.as_deref() == Some(LOOKUP_FAILED) => {
            Reply::Lost(LOOKUP_FAILED.into())
        }
        Ok(turn) => Reply::Ocean(turn),
        Err(_) if (400..500).contains(&status) => Reply::Refused(refusal(status, text)),
        Err(_) => Reply::Lost(format!("{status}: {text}")),
    }
}

/// The answer to the request for a new chat. A server on the way speaks JSON too,
/// so the status says who answered.
fn read_new_chat(status: u16, text: &str) -> Reply<AgentSessionCreateResponse> {
    match serde_json::from_str(text) {
        _ if (400..500).contains(&status) => Reply::Refused(refusal(status, text)),
        Ok(answer) if status < 500 => Reply::Ocean(answer),
        _ => Reply::Lost(format!("{status}: {text}")),
    }
}

/// What Ocean says to a cancel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Cancelled {
    Stopped,
    /// The turn had ended by itself.
    Ended,
    /// Nothing runs under this id.
    Unknown,
}

fn read_cancel(status: u16, text: &str) -> Option<Cancelled> {
    let answer: RequestCancelResponse = serde_json::from_str(text).ok()?;
    match answer.state.as_str() {
        _ if status != 200 => None,
        // The last two are what a cancel says after one whose answer was lost.
        _ if answer.ok => Some(Cancelled::Stopped),
        "cancelling" | "cancelled" => Some(Cancelled::Stopped),
        "errored" if answer.message == "request not found" => Some(Cancelled::Unknown),
        "completed" | "errored" => Some(Cancelled::Ended),
        _ => None,
    }
}

/// The words of somebody who says no.
fn refusal(status: u16, text: &str) -> String {
    let reason: Value = serde_json::from_str(text).unwrap_or_default();
    let words = reason["message"].as_str().or(reason["error"].as_str());
    words.map_or_else(|| format!("{status}: {text}"), String::from)
}

/// Whether an Ocean with this `/health` starts one message once, and goes on with it
/// after a restart as it does without an id. The proxy says null when it got no
/// answer from Ocean, and then nobody knows.
fn starts_once(health: &Value) -> Option<bool> {
    match health.as_object()?.get("session_messages") {
        Some(Value::Null) => None,
        level => Some(level.and_then(Value::as_u64) >= Some(5)),
    }
}

fn without_id(body: &str) -> String {
    let mut request: Value = serde_json::from_str(body).expect("this app wrote the request");
    if let Some(fields) = request.as_object_mut() {
        fields.remove("message_id");
    }
    request.to_string()
}

/// Every message has an id of its own, even with the words of an older one.
#[cfg(not(test))]
pub(super) fn new_id() -> String {
    uuid(&super::mint_decision_token()).unwrap_or_default()
}

/// A random version 4 UUID out of 32 random hex digits.
fn uuid(digits: &str) -> Option<String> {
    let digits = digits.get(..32)?;
    let hex = digits.bytes().all(|digit| digit.is_ascii_hexdigit());
    hex.then(|| {
        format!(
            "{}-{}-4{}-8{}-{}",
            &digits[..8],
            &digits[8..12],
            &digits[13..16],
            &digits[17..20],
            &digits[20..]
        )
    })
}

/// The text of an answer. The network can also go away in the middle of it.
async fn read(answer: Response) -> Result<String, String> {
    let limit = TimeoutFuture::new(ANSWER_TIMEOUT_MS);
    match select(pin!(answer.text()), limit).await {
        Either::Left((text, _)) => text.map_err(|error| error.to_string()),
        Either::Right(_) => Err("the answer broke off".into()),
    }
}

/// The way to Ocean.
pub(super) trait Wire {
    /// Whether this Ocean starts one message once. None without an answer.
    async fn starts_once(&self) -> Option<bool>;
    /// Tell Ocean what the next message of this chat needs to be known first.
    async fn prepare(&self, _chat: &str) {}
    async fn post(&self, body: String) -> Reply;
    /// Stop what Ocean may have started of a message. None without an answer.
    async fn cancel(&self, id: &str) -> Option<Cancelled>;
    /// Until the time is over or somebody comes back.
    async fn pause(&self, ms: u32);
    /// Load the open chat with [`Daemon::show_loaded`].
    fn load(&self, chat: String, words: Option<&'static str>);
}

impl Wire for Daemon {
    async fn starts_once(&self) -> Option<bool> {
        let url = format!("{}/health", self.url.get_untracked().trim_end_matches('/'));
        let answer = in_time(Request::get(&url)).await?;
        if answer.status() != 200 {
            return None;
        }
        starts_once(&serde_json::from_str(&read(answer).await.ok()?).ok()?)
    }

    async fn prepare(&self, chat: &str) {
        self.save_chosen_model(chat).await;
    }

    async fn post(&self, body: String) -> Reply {
        // Even a slow connection carries 50 bytes in a millisecond.
        let limit_ms = 15_000 + (body.len() / 50) as u32;
        match self.post_json("/v1/agent/turns", body, limit_ms).await {
            Ok((status, text)) => read_answer(status, &text),
            Err(error) => Reply::Lost(error),
        }
    }

    async fn cancel(&self, id: &str) -> Option<Cancelled> {
        let path = format!("/v1/requests/{id}/cancel");
        let answer = self.post_json(&path, String::new(), ANSWER_TIMEOUT_MS);
        let (status, text) = answer.await.ok()?;
        read_cancel(status, &text)
    }

    async fn pause(&self, ms: u32) {
        self.device.wait(ms).await;
    }

    fn load(&self, chat: String, words: Option<&'static str>) {
        let daemon = self.clone();
        let generation = self.sse_generation.get_untracked();
        spawn(async move {
            let load = daemon.recover_session_projection(&chat, generation);
            let limit = TimeoutFuture::new(LOAD_LIMIT_MS);
            daemon
                .show_loaded(&chat, generation, words, load, limit)
                .await;
        });
    }
}

/// The unanswered messages, at most one for each chat that is not removed.
#[derive(Clone, Copy)]
pub(super) struct Outbox {
    messages: RwSignal<Vec<Unsent>>,
    /// What Ocean last said about ids. None after every new connection, because
    /// another Ocean may answer now.
    starts_once: RwSignal<Option<bool>>,
    /// Counts the messages.
    begun: RwSignal<u32>,
}

/// What a chat says about its unanswered message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct UnsentHere {
    pub(crate) id: String,
    /// It is on its way, or goes again after a pause.
    pub(crate) sending: bool,
    pub(crate) pictures_lost: bool,
}

/// What the worker of a message does next.
enum Step {
    Cancel,
    Post,
}

impl Outbox {
    /// With what this tab had not sent before it was loaded again.
    pub(super) fn new() -> Self {
        Self {
            messages: RwSignal::new(saved_messages()),
            starts_once: RwSignal::new(None),
            begun: RwSignal::new(0),
        }
    }

    /// A chat with an unanswered message.
    pub(super) fn any_chat(self) -> Option<String> {
        self.messages.with_untracked(|all| {
            let message = all.iter().find(|message| message.wish != Wish::Remove)?;
            Some(message.session_id.clone())
        })
    }

    /// Whether there is a message that waits for its new chat. It is not saved yet.
    pub(super) fn has_first(self) -> bool {
        self.messages
            .with(|all| all.iter().any(|message| message.session_id.is_empty()))
    }

    /// The message of a chat, as the transcript shows it.
    pub(super) fn display(self, chat: &str) -> Option<String> {
        self.messages
            .with_untracked(|all| Some(of_chat(all, chat)?.display.clone()))
    }

    pub(super) fn is_sending(self, chat: &str) -> bool {
        self.messages
            .with_untracked(|all| of_chat(all, chat).is_some_and(Unsent::is_sending))
    }

    pub(super) fn new_connection(self) {
        self.starts_once.set(None);
    }

    /// Put a message that goes out now.
    pub(super) fn begin(self, mut message: Unsent) {
        message.working = true;
        save(&message);
        self.begun.update(|begun| *begun += 1);
        self.messages.update(|all| all.push(message));
    }

    /// The person went to another chat, and the message for a new one stays behind.
    pub(super) fn forget_first(self) {
        self.messages
            .update(|all| all.retain(|message| !message.session_id.is_empty()));
    }

    /// The one way out: whoever takes a message says what became of it.
    fn take(self, id: &str) -> Option<Unsent> {
        let place = self
            .messages
            .with_untracked(|all| all.iter().position(|message| message.id == id))?;
        let message = self.messages.try_update(|all| all.remove(place))?;
        forget(&message.id);
        Some(message)
    }

    fn get<R>(self, id: &str, get: impl FnOnce(&Unsent) -> R) -> Option<R> {
        self.messages
            .with_untracked(|all| all.iter().find(|message| message.id == id).map(get))
    }

    fn is(self, id: &str, test: impl FnOnce(&Unsent) -> bool) -> bool {
        self.get(id, test) == Some(true)
    }

    /// Change a message, and keep the change over a reload. To save a large message
    /// takes time, so it happens only if there is something to keep.
    fn change<R>(self, id: &str, change: impl FnOnce(&mut Unsent) -> R) -> Option<R> {
        let changed = self.messages.try_update(|all| {
            let message = all.iter_mut().find(|message| message.id == id)?;
            let before = message.saved_state();
            let result = change(message);
            if message.saved_state() != before {
                save(message);
            }
            Some(result)
        });
        changed.flatten()
    }

    /// What the worker of a message does next, and the id of the message from now
    /// on. None if there is nothing left to do.
    fn next(self, id: &str) -> Option<(String, Step)> {
        let next = self.change(id, |message| {
            let step = if message.stop != Stop::No {
                // Saved before it goes out: a lost answer must not be forgotten.
                message.stop = Stop::Asked;
                Step::Cancel
            } else if message.wish == Wish::Send {
                if message.spent {
                    message.renew(new_id());
                }
                Step::Post
            } else {
                message.working = false;
                return None;
            };
            message.tries += 1;
            Some((message.id.clone(), step))
        });
        if self.is(id, |message| {
            !message.working && message.wish == Wish::Remove
        }) {
            self.take(id);
        }
        next.flatten()
    }
}

impl Daemon {
    /// Post JSON to Ocean. The error is why there is no answer.
    async fn post_json(
        &self,
        path: &str,
        body: String,
        limit_ms: u32,
    ) -> Result<(u16, String), String> {
        let url = self.url.get_untracked();
        let request = Request::post(&format!("{}{path}", url.trim_end_matches('/')))
            .header("content-type", "application/json");
        let answer = within(limit_ms, request, |request| request.body(body)).await;
        let answer = answer.map_err(|error| error.to_string())?;
        if matches!(answer.status(), 401 | 403) {
            // This device may have lost the right to send.
            self.device.look_for_computer();
        }
        Ok((answer.status(), read(answer).await?))
    }

    pub(super) async fn post_new_chat(&self, body: String) -> Reply<AgentSessionCreateResponse> {
        match self.post_json("/v1/agent/sessions", body, 30_000).await {
            Ok((status, text)) => read_new_chat(status, &text),
            Err(error) => Reply::Lost(error),
        }
    }

    /// Send a message that a person has just written. The `first` one of a chat
    /// waits for the streams of the chat, because they repeat nothing.
    pub(super) fn send_new(&self, message: Unsent, first: bool) {
        let (id, chat) = (message.id.clone(), message.session_id.clone());
        self.outbox.begin(message);
        let generation = self.sse_generation.get_untracked();
        let daemon = self.clone();
        spawn(async move {
            if first {
                if let Err(error) = daemon.await_streams_ready(&chat, generation).await {
                    // The connection is bad, or the person is in another chat. A
                    // stream that opens late loads the chat first.
                    log::warn!("session stream not ready: {error}");
                }
            }
            daemon.work(&wire(&daemon), id).await;
        });
    }

    /// Let the worker of a message look at it now. It gets one if it has none.
    fn start(&self, id: &str) {
        let starts = self.outbox.change(id, |message| {
            message.tries = 0;
            let has_a_request = !message.session_id.is_empty();
            has_a_request && !std::mem::replace(&mut message.working, true)
        });
        if starts == Some(true) {
            let (daemon, id) = (self.clone(), id.to_owned());
            spawn(async move { daemon.work(&wire(&daemon), id).await });
        }
    }

    /// The one worker of a message. It ends when there is nothing left to do, or when
    /// nobody answers.
    async fn work(&self, wire: &impl Wire, mut id: String) {
        while let Some((now, step)) = self.outbox.next(&id) {
            id = now;
            let answered = match step {
                Step::Cancel => self.cancel_once(wire, &id).await,
                Step::Post => self.post_once(wire, &id).await,
            };
            let tries = self.outbox.change(&id, |message| {
                if answered {
                    message.tries = 0;
                }
                message.tries
            });
            // At 0 it goes on at once: it has an answer, or somebody spoke or came
            // back while it waited for one.
            let Some(earlier) = tries.unwrap_or(0).checked_sub(1) else {
                continue;
            };
            let Some(ms) = PAUSES_MS.get(earlier) else {
                self.rest(&id);
                return;
            };
            wire.pause(*ms).await;
        }
    }

    /// The message waits until the connection is back.
    fn rest(&self, id: &str) {
        self.outbox.change(id, |message| message.working = false);
        let waits_here =
            |message: &Unsent| message.wish == Wish::Send && self.shows(&message.session_id);
        if self.outbox.is(id, waits_here) {
            self.streaming.set(false);
        }
    }

    /// Tell Ocean once to stop a message. False without an answer.
    async fn cancel_once(&self, wire: &impl Wire, id: &str) -> bool {
        let known = |message: &Unsent| (message.turn.clone(), message.session_id.clone());
        let Some((turn, chat)) = self.outbox.get(id, known) else {
            return true;
        };
        let Some(answer) = wire.cancel(turn.as_deref().unwrap_or(id)).await else {
            return false;
        };
        self.outbox.change(id, |message| {
            // Ocean may have named the turn after it did not know the message.
            let came_later = answer == Cancelled::Unknown && message.turn != turn;
            message.stop = if came_later { Stop::Due } else { Stop::No };
            message.spent = answer == Cancelled::Stopped;
        });
        if answer == Cancelled::Ended {
            self.arrived(id, id, false);
            if self.shows(&chat) {
                wire.load(chat, None);
            }
        }
        true
    }

    /// Send a message once. False without an answer.
    async fn post_once(&self, wire: &impl Wire, id: &str) -> bool {
        let known = |message: &Unsent| (message.sent, message.session_id.clone());
        let Some((sent, chat)) = self.outbox.get(id, known) else {
            return true;
        };
        // A repeat is only safe with the Ocean that answers now.
        let known = self.outbox.starts_once.get_untracked();
        let once = match known.filter(|_| sent == Sent::No) {
            Some(once) => Some(once),
            None => wire.starts_once().await,
        };
        self.outbox.starts_once.set(once);
        if once.is_some() {
            wire.prepare(&chat).await;
        }
        let goes = |message: &Unsent| message.wish == Wish::Send && message.stop == Stop::No;
        let Some(once) = once.filter(|_| self.outbox.is(id, goes)) else {
            return false;
        };
        let answer = if sent == Sent::WithoutId || (sent == Sent::WithId && !once) {
            Reply::Refused(CANNOT_TELL.into())
        } else {
            let body = self.outbox.change(id, |message| {
                message.sent = if once { Sent::WithId } else { Sent::WithoutId };
                message.body.clone()
            });
            let body = body.expect("nobody has taken it since the line above");
            if once {
                wire.post(body).await
            } else {
                match wire.post(without_id(&body)).await {
                    Reply::Lost(why) => Reply::Refused(why),
                    answer => answer,
                }
            }
        };
        if let Reply::Lost(why) = &answer {
            log::warn!("a message has no answer: {why}");
            self.outbox.change(id, |message| message.unanswered = true);
            return false;
        }
        self.answered(wire, id, answer);
        true
    }

    /// Whether this chat is the open one.
    fn shows(&self, chat: &str) -> bool {
        self.session_id
            .with_untracked(|open| open.as_deref() == Some(chat))
    }

    /// The unanswered message of the open chat.
    pub(crate) fn unsent_here(&self) -> Option<UnsentHere> {
        self.session_id.with(|open| {
            let open = open.as_deref().unwrap_or_default();
            self.outbox.messages.with(|all| {
                let message = of_chat(all, open)?;
                Some(UnsentHere {
                    id: message.id.clone(),
                    sending: message.is_sending(),
                    pictures_lost: message.pictures_lost,
                })
            })
        })
    }

    pub(super) fn unsent_untracked(&self) -> Option<UnsentHere> {
        untrack(|| self.unsent_here())
    }

    /// The person says what becomes of a message.
    fn hear(&self, id: &str, wish: Wish) {
        self.outbox.change(id, |message| message.hear(wish));
        self.device.wake();
        self.start(id);
    }

    /// Send the unanswered message of the open chat again, now.
    pub(crate) fn send_again(&self, id: &str) {
        if !self.outbox.is(id, |_| true) {
            return;
        }
        self.streaming.set(true);
        if self.session_id.with_untracked(Option::is_some) {
            self.hear(id, Wish::Send);
        } else if let Some(message) = self.outbox.take(id) {
            let (prompt, client_type) = self.unpack(&message);
            self.dispatch_prompt(prompt, message.is_retry, client_type);
        }
    }

    /// The first message of a new chat, once the request for the chat has ended.
    /// None if the person has stopped the message or is in another chat.
    pub(super) fn take_first(&self, id: &str) -> Option<(String, &'static str, bool)> {
        if !self.outbox.is(id, |message| message.wish == Wish::Send) {
            return None;
        }
        let message = self.outbox.take(id)?;
        let (prompt, client_type) = self.unpack(&message);
        Some((prompt, client_type, message.is_retry))
    }

    /// The words of a message and who sends them. Its pictures ride on the next
    /// try, so nobody has to pick them again.
    fn unpack(&self, message: &Unsent) -> (String, &'static str) {
        let request = message.request();
        self.pending_images.update(|staged| {
            staged.splice(0..0, request.images);
        });
        let names = [VOICE_CLIENT_TYPE, "surface-extension", "surface-tauri"];
        let client_type = names.into_iter().find(|name| *name == request.client_type);
        (request.prompt, client_type.unwrap_or("surface-web"))
    }

    /// Give up the unanswered message of the open chat. If Ocean has it after all,
    /// Ocean stops it, and the chat shows how far it got.
    pub(crate) fn drop_unsent(&self, id: &str) {
        let Some(chat) = self.outbox.get(id, |message| message.session_id.clone()) else {
            return;
        };
        self.turns.update(|turns| {
            take_echoed_user_turn(turns);
        });
        self.streaming.set(false);
        if chat.is_empty() {
            self.outbox.take(id);
        } else {
            self.hear(id, Wish::Remove);
            wire(self).load(chat, None);
        }
    }

    /// The person presses Stop in the open chat. True if a message was to go out.
    pub(super) fn stop_unsent(&self) -> bool {
        let open = self.session_id.get_untracked().unwrap_or_default();
        let id = self.outbox.messages.with_untracked(|all| {
            let message = of_chat(all, &open).filter(|message| message.wish == Wish::Send);
            message.map(|message| message.id.clone())
        });
        if let Some(id) = &id {
            self.hear(id, Wish::Stop);
        }
        id.is_some()
    }

    /// The network, the stream or the person came back.
    pub(crate) fn connection_is_back(&self) {
        self.device.wake();
        let unfinished = self.outbox.messages.with_untracked(|all| {
            let unfinished = all.iter().filter(|message| {
                message.stop != Stop::No || matches!(message.wish, Wish::Send | Wish::Remove)
            });
            unfinished
                .map(|message| message.id.clone())
                .collect::<Vec<_>>()
        });
        for id in unfinished {
            self.start(&id);
        }
        let open = self.session_id.get_untracked();
        if open.is_some_and(|open| self.outbox.is_sending(&open)) {
            self.streaming.set(true);
        }
    }

    /// Ocean named these turns, so it has the messages with their ids.
    pub(super) fn hears_of(&self, turns: &[String], runs: bool) {
        for turn in turns {
            if !self.outbox.is(turn, Unsent::goes_anew) {
                self.arrived(turn, turn, runs);
            }
        }
    }

    /// Show what a turn says that began before Ocean had the message of the open chat,
    /// such as a wake: above that message, or it would look like the answer to it.
    pub(super) fn show_above_unsent(&self, show: impl FnOnce()) {
        let open = self.session_id.get_untracked().unwrap_or_default();
        let unsent = self.outbox.display(&open);
        let row = unsent.and_then(|unsent| {
            let take = |turns: &mut Vec<Turn>| {
                let is_last = echoed_user_text(turns).as_ref() == Some(&unsent);
                is_last.then(|| turns.pop()).flatten()
            };
            self.turns.try_update(take).flatten()
        });
        show();
        if let Some(row) = row {
            self.turns.update(|turns| turns.push(row));
        }
    }

    /// Ocean has the message, as this turn, so it is part of the chat. If it still
    /// `runs` and the person does not want it, only the stop is left here.
    fn arrived(&self, id: &str, turn_id: &str, runs: bool) {
        let known = self.outbox.change(id, |message| {
            let must_stop = runs && message.is_unwanted() && !message.spent;
            if must_stop {
                message.wish = Wish::Remove;
                message.turn = Some(turn_id.to_owned());
                if message.stop == Stop::No {
                    message.stop = Stop::Due;
                }
            }
            // The turn's id is the request id of its questions (TASK-44, finding 4),
            // so only they can be answered with the token of this message.
            let grant = DecisionGrant {
                token: message.request().decision_token,
                session_id: message.session_id.clone(),
            };
            (must_stop, grant)
        });
        let Some((must_stop, grant)) = known else {
            return;
        };
        self.queue_busy_retries.set(0);
        if runs {
            self.decision_authority.update(|authority| {
                authority.insert(turn_id.to_owned(), grant);
            });
        }
        if must_stop {
            self.start(id);
        } else {
            self.outbox.take(id);
        }
    }

    /// Load the open chat, say these words, and see to it that the app stops waiting
    /// for a turn that has ended. The end of the waiting is when the app reads the
    /// reply aloud, so the reply must be there first: a load that succeeds ends the
    /// waiting itself, together with the new transcript.
    async fn show_loaded(
        &self,
        chat: &str,
        generation: u64,
        words: Option<&'static str>,
        load: impl Future<Output = Result<(), String>>,
        limit: impl Future<Output = ()>,
    ) {
        let begun = self.outbox.begun.get_untracked();
        let stop_waiting = || {
            let runs = self.active_turn_id.with_untracked(Option::is_some);
            if !runs && self.outbox.begun.get_untracked() == begun && self.shows(chat) {
                self.streaming.set(false);
            }
        };
        let load = pin!(async {
            let loaded = load.await;
            self.finish_session_projection(chat, generation, loaded.clone());
            // The load has a line of its own.
            if let Some(words) = words.filter(|_| self.shows(chat)) {
                self.status.set(words.into());
            }
            loaded
        });
        let limit = pin!(async {
            limit.await;
            stop_waiting();
        });
        let first = select(load, limit).await;
        match first {
            Either::Left((Ok(()), _)) => {}
            // A newer load has taken over, and nobody here hears whether it succeeds.
            Either::Left((Err(error), limit)) if error == SESSION_PROJECTION_RETIRED => {
                limit.await;
            }
            Either::Left((Err(_), _)) => stop_waiting(),
            Either::Right(((), load)) => {
                let _ = load.await;
            }
        }
    }

    /// Take in what Ocean, or somebody on the way, says to a message.
    pub(super) fn answered(&self, wire: &impl Wire, id: &str, answer: Reply) {
        let known = |message: &Unsent| {
            let chat = message.session_id.clone();
            (chat, message.is_unwanted(), message.unanswered)
        };
        let Some((chat, unwanted, unanswered)) = self.outbox.get(id, known) else {
            return;
        };
        let open = self.shows(&chat);
        let (turn_id, error) = match answer {
            Reply::Ocean(turn) if turn.ok && turn.status == "cancelled" => {
                // As the answer to the first try since the person sent it, this is
                // about a stop before that. Later it can be somebody else's stop.
                if unanswered && !unwanted {
                    self.outbox.take(id);
                    if open {
                        wire.load(chat, Some(WAS_STOPPED));
                    }
                    return;
                }
                self.outbox.change(id, |message| {
                    message.spent = true;
                    message.stop = Stop::No;
                });
                return;
            }
            Reply::Ocean(turn) if turn.ok => {
                let runs = matches!(turn.status.as_str(), "queued" | "running");
                self.arrived(id, &turn.turn_id, runs);
                if open {
                    // A snapshot that Ocean took before the message is out of date.
                    self.activity_revision
                        .update(|revision| *revision = revision.wrapping_add(1));
                }
                if open && (turn.repeated || !runs) {
                    // The start and some of the reply came while nobody listened.
                    if runs && !unwanted {
                        self.active_turn_id.set(Some(turn.turn_id));
                    }
                    wire.load(chat, None);
                }
                return;
            }
            Reply::Ocean(turn) => {
                let error = turn.error.unwrap_or_default();
                if error != CONFLICT {
                    self.outbox.change(id, |message| {
                        message.sent = Sent::No;
                        message.stop = Stop::No;
                    });
                }
                (turn.turn_id, error)
            }
            Reply::Refused(error) | Reply::Lost(error) => (id.to_owned(), error),
        };
        if unwanted {
            // It did not go, and it shall not go.
        } else if !open {
            // Whoever opens the chat finds the message there and can try again.
            self.outbox.change(id, |message| message.wish = Wish::Hold);
        } else if let Some(message) = self.outbox.take(id) {
            self.refused(wire, message, &turn_id, error);
        }
    }

    /// Ocean does not run the message of the open chat.
    fn refused(&self, wire: &impl Wire, message: Unsent, turn_id: &str, mut error: String) {
        if error == CONFLICT {
            if message.pictures_lost {
                // Ocean has it with its pictures.
                wire.load(message.session_id, Some(IS_THERE));
                return;
            }
            error = format!("Ocean has another message with the id of this one ({CONFLICT}).");
        }
        let (prompt, client_type) = self.unpack(&message);
        if !message.is_retry && error.contains("session not found") {
            // Ocean does not have this chat any more, so the message opens a new
            // one. Nothing of the old one may go along (TASK-69).
            self.session_id.set(None);
            clear_persisted_session();
            self.reset_token_stats();
            self.retire_permission_state();
            self.older_turns.meet(None, false);
            self.status.set("session expired — starting fresh".into());
            self.dispatch_prompt(prompt, true, client_type);
            return;
        }
        if error.contains(SESSION_BUSY_MARKER)
            && self.requeue_send(
                &prompt,
                client_type,
                "session is busy — will send when it frees",
            )
        {
            return;
        }
        surface_turn_failure(
            self.turns,
            self.status,
            self.status_detail,
            turn_id,
            "turn failed",
            &error,
        );
        self.streaming.set(false);
    }
}

/// The storage of this tab. Another tab has its own messages.
pub(crate) fn tab_storage() -> Option<web_sys::Storage> {
    #[cfg(target_arch = "wasm32")]
    {
        window().session_storage().ok().flatten()
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        None
    }
}

/// The message that a chat shows.
fn of_chat<'a>(all: &'a [Unsent], chat: &str) -> Option<&'a Unsent> {
    all.iter()
        .find(|message| message.session_id == chat && message.wish != Wish::Remove)
}

#[cfg(not(test))]
pub(super) use tab_storage as storage;
#[cfg(not(test))]
use wasm_bindgen_futures::spawn_local as spawn;

#[cfg(not(test))]
fn wire(daemon: &Daemon) -> Daemon {
    daemon.clone()
}

#[cfg(test)]
pub(super) use tests::{new_id, storage};
#[cfg(test)]
use tests::{spawn, wire};

fn save(message: &Unsent) {
    let Some(storage) = storage().filter(|_| !message.session_id.is_empty()) else {
        return;
    };
    let key = format!("{SAVED}{}", message.id);
    let saved = message
        .to_save()
        .is_some_and(|text| storage.set_item(&key, &text).is_ok());
    if !saved {
        log::warn!("this tab cannot keep an unanswered message over a reload");
        let _ = storage.remove_item(&key);
    }
}

fn forget(id: &str) {
    if let Some(storage) = storage() {
        let _ = storage.remove_item(&format!("{SAVED}{id}"));
    }
}

fn saved_messages() -> Vec<Unsent> {
    let Some(storage) = storage() else {
        return Vec::new();
    };
    let count = storage.length().unwrap_or(0);
    (0..count)
        .filter_map(|index| storage.key(index).ok()?)
        .filter(|key| key.starts_with(SAVED))
        .filter_map(|key| Unsent::from_saved(&storage.get_item(&key).ok()??))
        .collect()
}

#[cfg(test)]
pub(super) mod tests;
