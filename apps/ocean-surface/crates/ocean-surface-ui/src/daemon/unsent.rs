//! Messages that Ocean has not answered yet.
//!
//! A phone often loses its network between a message and the answer, and then
//! nobody here knows whether the work runs. So every message has an id of its own
//! and the same bytes go out again until Ocean answers: it starts one id once. An
//! Ocean that does not know the ids gets each message only once, and what happens
//! after a lost answer is up to the person.

use gloo_net::http::Request;
use leptos::prelude::*;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use wasm_bindgen_futures::spawn_local;

use super::{
    clear_persisted_session, surface_turn_failure, take_echoed_user_turn,
    AgentSessionCreateResponse, AgentTurnResponse, Daemon, DecisionGrant, RequestCancelResponse,
    TurnImage, SESSION_BUSY_MARKER, VOICE_CLIENT_TYPE,
};
use crate::device::{in_time, within, ANSWER_TIMEOUT_MS};

/// The pauses before a message goes again by itself.
const PAUSES_MS: [u32; 4] = [1_000, 2_000, 4_000, 8_000];

/// Before the id of the message, in the storage of this tab.
const SAVED: &str = "ocean.unsent.";
const SAVED_BYTES: usize = 1024 * 1024;

/// Ocean's words for an id that names another message.
const CONFLICT: &str = "message_id_conflict";
/// Ocean's words when it cannot tell whether it has the message.
const LOOKUP_FAILED: &str = "message_lookup_failed";

const CANNOT_TELL: &str = "The connection broke while this was sent, and the Ocean that runs now \
                           cannot tell whether it arrived. Look at the chat before you send it again.";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Stand {
    /// It is on its way, or goes again after a pause.
    Sending,
    /// It goes again once the connection is back.
    Waiting,
    /// It goes again only if the person says so.
    Held,
    /// The person pressed Stop. As held, and the work must not go on if Ocean has
    /// started it.
    Stopped,
    /// The person removed it, so nobody sees it any more. It is here until Ocean
    /// does not run it, whether Ocean has it or not.
    Removed,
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
    stand: Stand,
    /// The message has opened a new chat because Ocean did not have its own.
    #[serde(skip)]
    is_retry: bool,
    /// Ocean has stopped it, and never runs it again under this id.
    #[serde(default)]
    id_is_spent: bool,
    /// Ocean may have it.
    #[serde(skip, default = "yes")]
    sent: bool,
    /// Counts the times it was started, so that an old round ends.
    #[serde(skip)]
    round: u32,
    /// The newest round has not ended, so a try may still reach Ocean.
    #[serde(skip)]
    trying: bool,
    /// Ocean was told to stop it and has not answered, so nobody knows whether the id
    /// is spent.
    #[serde(skip)]
    stop_unanswered: bool,
    /// A request that tells Ocean so is under way.
    #[serde(skip)]
    cancelling: bool,
}

fn yes() -> bool {
    true
}

/// What this app needs back out of a request.
#[derive(Deserialize)]
struct Sent {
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
            stand: Stand::Held,
            id_is_spent: false,
            sent: false,
            round: 0,
            trying: false,
            stop_unanswered: false,
            cancelling: false,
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

    fn request(&self) -> Sent {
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

    /// After a reload nothing goes out by itself.
    fn from_saved(text: &str) -> Option<Self> {
        let mut message: Self = serde_json::from_str(text).ok()?;
        if !message.is_unwanted() {
            message.stand = Stand::Held;
        }
        Some(message)
    }

    /// The same words as a message that Ocean does not know.
    fn renew(&mut self, id: String) {
        forget(&self.id);
        let mut request: Value =
            serde_json::from_str(&self.body).expect("this app wrote the request");
        request["message_id"] = json!(id);
        self.body = request.to_string();
        self.id = id;
        self.id_is_spent = false;
        self.sent = false;
    }

    /// The person wants it again, and Ocean has to answer to the stop first.
    fn waits_for_an_answer_to_the_stop(&self) -> bool {
        self.stop_unanswered && self.stand == Stand::Waiting
    }

    /// Whether Ocean must be told to stop it. One that may still be on its way waits
    /// for the end of its round.
    fn needs_cancel(&self) -> bool {
        let nobody_wants_it = self.is_unwanted() || self.waits_for_an_answer_to_the_stop();
        let ocean_may_run_it = self.sent && !self.id_is_spent;
        nobody_wants_it && ocean_may_run_it && !self.trying && !self.cancelling
    }

    /// The person has stopped or removed it.
    fn is_unwanted(&self) -> bool {
        matches!(self.stand, Stand::Stopped | Stand::Removed)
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

/// The words of somebody who says no.
fn refusal(status: u16, text: &str) -> String {
    let reason: Value = serde_json::from_str(text).unwrap_or_default();
    let words = reason["message"].as_str().or(reason["error"].as_str());
    words.map_or_else(|| format!("{status}: {text}"), String::from)
}

/// Whether an Ocean with this `/health` starts one message once. The proxy says
/// null when it got no answer from Ocean, and then nobody knows.
fn starts_once(health: &Value) -> Option<bool> {
    match health.as_object()?.get("session_messages") {
        Some(Value::Null) => None,
        level => Some(level.and_then(Value::as_u64) >= Some(1)),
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
#[cfg(test)]
pub(super) use tests::new_id;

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

/// The way to Ocean.
trait Wire {
    /// Whether this Ocean starts one message once. None without an answer.
    async fn starts_once(&self) -> Option<bool>;
    async fn post(&self, body: String) -> Reply;
    /// Stop what Ocean may have started of a message. None without an answer, true
    /// if Ocean has stopped it, false if there was nothing to stop.
    async fn cancel(&self, id: &str) -> Option<bool>;
    /// Until the time is over or the connection is back.
    async fn pause(&self, ms: u32);
}

impl Wire for Daemon {
    async fn starts_once(&self) -> Option<bool> {
        let url = format!("{}/health", self.url.get_untracked().trim_end_matches('/'));
        let answer = in_time(Request::get(&url)).await?;
        if answer.status() != 200 {
            return None;
        }
        let text = answer.text().await.ok()?;
        starts_once(&serde_json::from_str(&text).ok()?)
    }

    async fn post(&self, body: String) -> Reply {
        // Even a slow connection carries 50 bytes in a millisecond.
        let limit_ms = 15_000 + (body.len() / 50) as u32;
        match self.post_json("/v1/agent/turns", body, limit_ms).await {
            Ok((status, text)) => read_answer(status, &text),
            Err(error) => Reply::Lost(error),
        }
    }

    async fn cancel(&self, id: &str) -> Option<bool> {
        let path = format!("/v1/requests/{id}/cancel");
        let answer = self.post_json(&path, String::new(), ANSWER_TIMEOUT_MS);
        let (status, text) = answer.await.ok()?;
        let answer: RequestCancelResponse = serde_json::from_str(&text).ok()?;
        // The second answer of an Ocean whose first one was lost.
        let stopped = matches!(answer.state.as_str(), "cancelling" | "cancelled");
        (status == 200).then_some(answer.ok || stopped)
    }

    async fn pause(&self, ms: u32) {
        self.device.wait(ms).await;
    }
}

/// The unanswered messages, at most one for each chat that is not removed.
#[derive(Clone, Copy)]
pub(super) struct Outbox {
    messages: RwSignal<Vec<Unsent>>,
    /// What Ocean last said about ids. None after every new connection, because
    /// another Ocean may answer now.
    starts_once: RwSignal<Option<bool>>,
}

/// What a chat says about its unanswered message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct UnsentHere {
    pub(crate) id: String,
    pub(crate) stand: Stand,
    pub(crate) pictures_lost: bool,
}

impl Outbox {
    /// With what this tab had not sent before it was loaded again.
    pub(super) fn new() -> Self {
        Self {
            messages: RwSignal::new(saved_messages()),
            starts_once: RwSignal::new(None),
        }
    }

    /// A chat with an unanswered message.
    pub(super) fn any_chat(self) -> Option<String> {
        self.messages.with_untracked(|all| {
            let message = all.iter().find(|message| message.stand != Stand::Removed)?;
            Some(message.session_id.clone())
        })
    }

    /// The message of a chat, as the transcript shows it.
    pub(super) fn display(self, chat: &str) -> Option<String> {
        self.messages
            .with_untracked(|all| Some(of_chat(all, chat)?.display.clone()))
    }

    pub(super) fn is_sending(self, chat: &str) -> bool {
        self.messages
            .with_untracked(|all| of_chat(all, chat).is_some_and(|it| it.stand == Stand::Sending))
    }

    pub(super) fn new_connection(self) {
        self.starts_once.set(None);
    }

    pub(super) fn put(self, message: Unsent) {
        self.messages.update(|all| all.push(message));
    }

    /// Put a message that goes out now. Returns its id and its first round.
    pub(super) fn begin(self, message: Unsent) -> (String, u32) {
        let id = message.id.clone();
        self.put(message);
        self.start(&id).expect("a new message rests")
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

    fn is(self, id: &str, test: impl Fn(&Unsent) -> bool) -> bool {
        self.messages
            .with_untracked(|all| all.iter().any(|message| message.id == id && test(message)))
    }

    fn change<R>(self, id: &str, change: impl FnOnce(&mut Unsent) -> R) -> Option<R> {
        self.messages
            .try_update(|all| all.iter_mut().find(|message| message.id == id).map(change))
            .flatten()
    }

    /// Start a round of tries, under a new id if Ocean has stopped the message. None
    /// if a round is under way. None too if Ocean must answer to a stop first: the
    /// message waits then, and `cancel` says when it can go.
    fn start(self, id: &str) -> Option<(String, u32)> {
        self.change(id, |message| {
            if matches!(message.stand, Stand::Sending | Stand::Removed) {
                return None;
            }
            if message.stop_unanswered {
                message.stand = Stand::Waiting;
                return None;
            }
            if message.id_is_spent {
                message.renew(new_id());
            }
            message.stand = Stand::Sending;
            message.trying = true;
            message.round += 1;
            save(message);
            Some((message.id.clone(), message.round))
        })
        .flatten()
    }

    fn goes_on(self, id: &str, round: u32) -> bool {
        self.is(id, |message| {
            message.round == round && message.stand == Stand::Sending
        })
    }

    /// The person wants the message of this chat no more. True if it was to go out.
    fn stop(self, chat: &str) -> bool {
        let stopped = self.messages.try_update(|all| {
            let mut all = all.iter_mut();
            let message = all.find(|message| {
                message.session_id == chat
                    && matches!(message.stand, Stand::Sending | Stand::Waiting)
            })?;
            message.stand = Stand::Stopped;
            save(message);
            Some(())
        });
        stopped.flatten().is_some()
    }

    /// The person removes a message. Returns its chat.
    fn remove(self, id: &str) -> Option<String> {
        let (chat, may_run) = self.change(id, |message| {
            message.stand = Stand::Removed;
            save(message);
            let may_run = message.sent && !message.id_is_spent;
            (message.session_id.clone(), may_run)
        })?;
        if !may_run {
            self.take(id);
        }
        Some(chat)
    }

    /// The messages that Ocean must be told to stop.
    fn to_cancel(self) -> Vec<String> {
        self.messages.with_untracked(|all| {
            let unwanted = all.iter().filter(|message| message.needs_cancel());
            unwanted.map(|message| message.id.clone()).collect()
        })
    }

    /// Tell Ocean to stop one of them. A removed one is forgotten once Ocean has
    /// answered. True if the person has tried it again meanwhile and it can go now.
    async fn cancel(self, wire: &impl Wire, id: &str) -> bool {
        let goes = self.change(id, |message| {
            let goes = message.needs_cancel();
            message.cancelling |= goes;
            message.stop_unanswered |= goes;
            goes
        });
        if goes != Some(true) {
            return false;
        }
        let answer = wire.cancel(id).await;
        let stand = self.change(id, |message| {
            message.cancelling = false;
            message.stop_unanswered = answer.is_none();
            message.id_is_spent = answer == Some(true);
            message.stand
        });
        if answer.is_none() {
            return false;
        }
        if stand == Some(Stand::Removed) {
            self.take(id);
        }
        self.change(id, |message| save(message));
        stand == Some(Stand::Waiting)
    }

    /// Send the message until Ocean answers. None if it stays unanswered.
    async fn deliver(self, wire: &impl Wire, id: &str, round: u32) -> Option<Reply> {
        let answer = self.try_until_answered(wire, id, round).await;
        self.change(id, |message| message.trying &= message.round != round);
        answer
    }

    async fn try_until_answered(self, wire: &impl Wire, id: &str, round: u32) -> Option<Reply> {
        let mut pauses = PAUSES_MS.into_iter();
        while self.goes_on(id, round) {
            match self.try_once(wire, id, round).await? {
                Reply::Lost(why) => log::warn!("a message has no answer: {why}"),
                answer => return Some(answer),
            }
            if !self.goes_on(id, round) {
                break;
            }
            match pauses.next() {
                Some(ms) => wire.pause(ms).await,
                None => {
                    self.change(id, |message| message.stand = Stand::Waiting);
                }
            }
        }
        None
    }

    async fn try_once(self, wire: &impl Wire, id: &str, round: u32) -> Option<Reply> {
        let sent = self.change(id, |message| message.sent)?;
        // A repeat is only safe with the Ocean that answers now.
        let known = self.starts_once.get_untracked().filter(|_| !sent);
        let once = match known {
            Some(_) => known,
            None => wire.starts_once().await,
        };
        self.starts_once.set(once);
        if !self.goes_on(id, round) {
            return None;
        }
        let Some(once) = once else {
            return Some(Reply::Lost("Ocean did not say what it knows".into()));
        };
        if sent && !once {
            return Some(Reply::Refused(CANNOT_TELL.into()));
        }
        let body = self.change(id, |message| {
            message.sent = true;
            message.body.clone()
        })?;
        if once {
            return Some(wire.post(body).await);
        }
        Some(match wire.post(without_id(&body)).await {
            Reply::Lost(why) => Reply::Refused(why),
            answer => answer,
        })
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
        let text = answer.text().await.map_err(|error| error.to_string())?;
        Ok((answer.status(), text))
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
        let chat = message.session_id.clone();
        let (id, round) = self.outbox.begin(message);
        let generation = self.sse_generation.get_untracked();
        let daemon = self.clone();
        spawn_local(async move {
            if first {
                if let Err(error) = daemon.await_streams_ready(&chat, generation).await {
                    // The connection is bad, or the person is in another chat. A
                    // stream that opens late loads the chat first.
                    log::warn!("session stream not ready: {error}");
                }
            }
            daemon.deliver(&id, round).await;
        });
    }

    fn send_unsent(&self, id: &str) {
        let Some((id, round)) = self.outbox.start(id) else {
            // Perhaps Ocean must answer to a stop first.
            self.cancel_unwanted();
            return;
        };
        let daemon = self.clone();
        spawn_local(async move { daemon.deliver(&id, round).await });
    }

    async fn deliver(&self, id: &str, round: u32) {
        match self.outbox.deliver(self, id, round).await {
            Some(answer) => self.answered(id, answer),
            None => {
                self.rests(id);
                self.cancel_unwanted();
            }
        }
    }

    /// Nothing is under way in the open chat if its message waits.
    fn rests(&self, id: &str) {
        let here = self.unsent_untracked();
        if here.is_some_and(|here| here.id == id && here.stand == Stand::Waiting) {
            self.streaming.set(false);
        }
    }

    /// Send a message that waits, now that nothing is in its way.
    fn send_waiting(&self, id: &str) {
        if self.unsent_untracked().is_some_and(|here| here.id == id) {
            self.streaming.set(true);
        }
        self.send_unsent(id);
    }

    /// The unanswered message of the open chat.
    pub(crate) fn unsent_here(&self) -> Option<UnsentHere> {
        self.session_id.with(|open| {
            let open = open.as_deref().unwrap_or_default();
            self.outbox.messages.with(|all| {
                let message = of_chat(all, open)?;
                Some(UnsentHere {
                    id: message.id.clone(),
                    stand: message.stand,
                    pictures_lost: message.pictures_lost,
                })
            })
        })
    }

    pub(super) fn unsent_untracked(&self) -> Option<UnsentHere> {
        untrack(|| self.unsent_here())
    }

    /// Send the unanswered message of the open chat again, now.
    pub(crate) fn send_again(&self, id: &str) {
        self.streaming.set(true);
        if self.session_id.with_untracked(Option::is_some) {
            self.send_unsent(id);
        } else if let Some(message) = self.outbox.take(id) {
            let (prompt, client_type) = self.unpack(&message);
            self.dispatch_prompt(prompt, message.is_retry, client_type);
        }
    }

    /// The first message of a new chat, once the request for the chat has ended.
    /// None if the person has stopped the message or is in another chat.
    pub(super) fn take_first(&self, id: &str) -> Option<(String, &'static str, bool)> {
        let stand = self.outbox.change(id, |message| message.stand)?;
        if stand != Stand::Sending {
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
        let Some(chat) = self.outbox.remove(id) else {
            return;
        };
        self.turns.update(|turns| {
            take_echoed_user_turn(turns);
        });
        self.streaming.set(false);
        self.cancel_unwanted();
        self.load_again(chat, None);
    }

    /// Tell Ocean to stop what the person does not want any more, each message by
    /// itself, so that none waits for another.
    fn cancel_unwanted(&self) {
        for id in self.outbox.to_cancel() {
            let daemon = self.clone();
            spawn_local(async move {
                if daemon.outbox.cancel(&daemon, &id).await {
                    daemon.send_waiting(&id);
                } else {
                    daemon.rests(&id);
                }
            });
        }
    }

    /// End the repeats of the open chat. True if there was a message to stop.
    pub(super) fn stop_unsent(&self) -> bool {
        let open = self.session_id.get_untracked();
        self.outbox.stop(&open.unwrap_or_default())
    }

    /// The network, the stream or the person came back.
    pub(crate) fn connection_is_back(&self) {
        self.device.wake();
        let waiting = self.outbox.messages.with_untracked(|all| {
            let waiting = all.iter().filter(|one| one.stand == Stand::Waiting);
            waiting.map(|one| one.id.clone()).collect::<Vec<_>>()
        });
        for id in waiting {
            self.send_waiting(&id);
        }
        self.cancel_unwanted();
    }

    /// Ocean named these turns, so it has the messages with their ids.
    pub(super) fn hears_of(&self, turns: &[String], runs: bool) {
        for turn in turns {
            // Ocean's answer to the stop says whether this turn is what the person wants.
            let waits = Unsent::waits_for_an_answer_to_the_stop;
            if !self.outbox.is(turn, waits) {
                self.arrived(turn, turn, runs);
            }
        }
    }

    fn arrived(&self, id: &str, turn_id: &str, runs: bool) {
        if let Some(turn) = self.settle(id, turn_id, runs) {
            self.cancel_request(turn);
        }
    }

    /// Ocean has the message, as this turn. Returns the turn if it still `runs`
    /// though the person has stopped or removed it.
    fn settle(&self, id: &str, turn_id: &str, runs: bool) -> Option<String> {
        let message = self.outbox.take(id)?;
        let unwanted = message.is_unwanted();
        self.queue_busy_retries.set(0);
        if !runs {
            return None;
        }
        // The turn's id is the request id of its questions (TASK-44, finding 4), so
        // only they can be answered with the token of this message.
        let grant = DecisionGrant {
            token: message.request().decision_token,
            session_id: message.session_id,
        };
        self.decision_authority.update(|authority| {
            authority.insert(turn_id.to_owned(), grant);
        });
        unwanted.then(|| turn_id.to_owned())
    }

    pub(super) fn answered(&self, id: &str, answer: Reply) {
        let known = self
            .outbox
            .change(id, |message| (message.session_id.clone(), message.stand));
        let Some((chat, stand)) = known else {
            return;
        };
        let open = self.session_id.get_untracked().as_deref() == Some(&chat);
        let (turn_id, error) = match answer {
            Reply::Ocean(turn) if turn.ok => {
                let runs = matches!(turn.status.as_str(), "queued" | "running");
                self.arrived(id, &turn.turn_id, runs);
                if open {
                    // A snapshot that Ocean took before the message is out of date.
                    self.activity_revision
                        .update(|revision| *revision = revision.wrapping_add(1));
                }
                if open && turn.repeated {
                    // Some of the reply, or all of it, came while nobody listened.
                    let stopped = turn.status == "cancelled";
                    self.load_again(chat, stopped.then_some("this message was stopped"));
                }
                return;
            }
            Reply::Ocean(turn) => (turn.turn_id, turn.error.unwrap_or_default()),
            Reply::Refused(error) | Reply::Lost(error) => (id.to_owned(), error),
        };
        if stand == Stand::Removed {
            self.outbox.take(id);
        } else if stand == Stand::Stopped {
            // It did not go, and it shall not go.
        } else if !open {
            // Whoever opens the chat finds the message there and can try again.
            self.outbox.change(id, |message| {
                message.stand = Stand::Held;
                save(message);
            });
        } else if let Some(message) = self.outbox.take(id) {
            self.refused(message, &turn_id, error);
        }
    }

    /// Ocean does not run the message of the open chat.
    fn refused(&self, message: Unsent, turn_id: &str, mut error: String) {
        if error == CONFLICT {
            if message.pictures_lost {
                // Ocean has it with its pictures.
                self.load_again(message.session_id, None);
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

    /// Load a chat, and say something about it afterwards.
    fn load_again(&self, chat: String, words: Option<&'static str>) {
        let generation = self.sse_generation.get_untracked();
        let daemon = self.clone();
        spawn_local(async move {
            daemon.load_session_projection(&chat, generation).await;
            let open = daemon.session_id.get_untracked().as_deref() == Some(&chat);
            if let Some(words) = words.filter(|_| open) {
                daemon.status.set(words.into());
            }
        });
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
        .find(|message| message.session_id == chat && message.stand != Stand::Removed)
}

#[cfg(not(test))]
use tab_storage as storage;
#[cfg(test)]
use tests::storage;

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
mod tests {
    use super::super::is_session_id;
    use super::*;
    use futures_util::FutureExt as _;
    use std::cell::{Cell, RefCell};
    use std::collections::BTreeMap;

    const ID: &str = "0194f6a3-9d6b-41d0-8236-b56c5f59b7e6";
    const NEW_ID: &str = "0194f6a3-9d6b-41d0-8236-b56c5f59b7e7";

    pub(in crate::daemon) fn new_id() -> String {
        NEW_ID.into()
    }

    /// Answers a try, if Ocean hears it.
    type Ocean = Box<dyn Fn(&Value) -> Reply>;

    /// A connection that a test can break.
    struct Fake {
        /// What `/health` says to each question, and the last one from then on.
        once: Vec<Option<bool>>,
        asked: Cell<usize>,
        ocean: Ocean,
        posts: RefCell<Vec<String>>,
        pauses: RefCell<Vec<u32>>,
        cancels: RefCell<Vec<String>>,
        answers_cancel: Box<dyn Fn() -> Option<bool>>,
    }

    impl Fake {
        fn new(ocean: impl Fn(&Value) -> Reply + 'static) -> Self {
            Self {
                once: vec![Some(true)],
                asked: Cell::new(0),
                ocean: Box::new(ocean),
                posts: RefCell::default(),
                pauses: RefCell::default(),
                cancels: RefCell::default(),
                answers_cancel: Box::new(|| Some(true)),
            }
        }

        fn posts(&self) -> Vec<String> {
            self.posts.borrow().clone()
        }
    }

    impl Wire for Fake {
        async fn starts_once(&self) -> Option<bool> {
            let question = self.asked.replace(self.asked.get() + 1);
            self.once[question.min(self.once.len() - 1)]
        }

        async fn post(&self, body: String) -> Reply {
            let request = serde_json::from_str(&body).unwrap();
            self.posts.borrow_mut().push(body);
            (self.ocean)(&request)
        }

        async fn cancel(&self, id: &str) -> Option<bool> {
            self.cancels.borrow_mut().push(id.into());
            (self.answers_cancel)()
        }

        async fn pause(&self, ms: u32) {
            self.pauses.borrow_mut().push(ms);
        }
    }

    fn lost() -> Reply {
        Reply::Lost("no answer".into())
    }

    fn turn(fields: Value) -> String {
        let mut answer = json!({
            "ok": true, "turn_id": ID, "session_id": "s1", "status": "running",
            "event_id_prefix": "p", "message_id": ID,
        });
        let fields = fields.as_object().unwrap().clone();
        answer.as_object_mut().unwrap().extend(fields);
        answer.to_string()
    }

    fn body(images: &[TurnImage]) -> String {
        let mut body = json!({
            "message_id": ID, "prompt": "ship it", "cwd": "/w", "session_id": "s1",
            "client_type": "surface-web", "decision_token": "secret",
        });
        if !images.is_empty() {
            body["images"] = json!(images);
        }
        body.to_string()
    }

    fn picture(bytes: usize) -> TurnImage {
        TurnImage {
            mime_type: "image/png".into(),
            data: "A".repeat(bytes),
        }
    }

    fn message(body: String) -> Unsent {
        Unsent::new(ID.into(), "s1".into(), body, "ship it".into(), false)
    }

    thread_local! {
        static TAB: RefCell<BTreeMap<String, String>> = RefCell::default();
    }

    /// The storage of a tab, for a test without a browser.
    pub(super) struct Tab;

    pub(super) fn storage() -> Option<Tab> {
        Some(Tab)
    }

    impl Tab {
        pub(super) fn set_item(&self, key: &str, text: &str) -> Result<(), ()> {
            TAB.with_borrow_mut(|tab| tab.insert(key.into(), text.into()));
            Ok(())
        }

        pub(super) fn remove_item(&self, key: &str) -> Result<(), ()> {
            TAB.with_borrow_mut(|tab| tab.remove(key));
            Ok(())
        }

        pub(super) fn get_item(&self, key: &str) -> Result<Option<String>, ()> {
            Ok(TAB.with_borrow(|tab| tab.get(key).cloned()))
        }

        pub(super) fn length(&self) -> Result<u32, ()> {
            Ok(TAB.with_borrow(BTreeMap::len) as u32)
        }

        pub(super) fn key(&self, index: u32) -> Result<Option<String>, ()> {
            Ok(TAB.with_borrow(|tab| tab.keys().nth(index as usize).cloned()))
        }
    }

    /// The app after its page was loaded again, with the chat open.
    fn reloaded() -> Daemon {
        let daemon = Daemon::dummy();
        daemon.session_id.set(Some("s1".into()));
        daemon
    }

    /// An app that shows a chat with this message in it, in a new tab.
    fn app(message: Unsent) -> Daemon {
        TAB.with_borrow_mut(BTreeMap::clear);
        let daemon = Daemon::dummy();
        daemon.session_id.set(Some("s1".into()));
        daemon
            .turns
            .update(|turns| turns.push(crate::model::Turn::user(&message.display)));
        daemon.streaming.set(true);
        daemon.outbox.put(message);
        daemon
    }

    /// One round, as `send_unsent` runs it.
    fn round(daemon: &Daemon, wire: &Fake) -> Option<Reply> {
        let (id, round) = daemon.outbox.start(ID).expect("no round is under way");
        let round = daemon.outbox.deliver(wire, &id, round);
        round.now_or_never().expect("the fake never waits")
    }

    /// As the app does it. Returns what goes out again.
    fn cancel_unwanted(daemon: &Daemon, wire: &Fake) -> Vec<String> {
        let mut ids = daemon.outbox.to_cancel();
        ids.retain(|id| {
            let goes = daemon.outbox.cancel(wire, id).now_or_never();
            goes.expect("the fake never waits")
        });
        ids
    }

    fn stand(daemon: &Daemon) -> Option<Stand> {
        daemon.unsent_untracked().map(|unsent| unsent.stand)
    }

    #[test]
    fn a_lost_answer_is_followed_by_the_same_bytes() {
        let daemon = app(message(body(&[])));
        let tries = Cell::new(0);
        let wire = Fake::new(move |_| {
            tries.set(tries.get() + 1);
            match tries.get() {
                1 => lost(),
                _ => read_answer(200, &turn(json!({}))),
            }
        });
        let answer = round(&daemon, &wire).expect("an answer");
        assert_eq!(wire.posts(), [body(&[]), body(&[])]);
        assert_eq!(*wire.pauses.borrow(), [1_000]);
        assert_eq!(stand(&daemon), Some(Stand::Sending));

        daemon.answered(ID, answer);
        assert_eq!(stand(&daemon), None);
        let authority = daemon.decision_authority.get_untracked();
        assert_eq!(authority[ID].token, "secret");
        assert_eq!(authority[ID].session_id, "s1");
    }

    #[test]
    fn a_message_without_any_answer_waits_and_can_go_again() {
        let daemon = app(message(body(&[])));
        let silent = Fake::new(|_| lost());
        assert!(round(&daemon, &silent).is_none());
        assert_eq!(*silent.pauses.borrow(), PAUSES_MS);
        assert_eq!(silent.posts().len(), PAUSES_MS.len() + 1);
        assert_eq!(stand(&daemon), Some(Stand::Waiting));

        // What the person writes meanwhile is a message of its own, behind this one.
        daemon.streaming.set(false);
        assert!(daemon.session_is_busy());
        daemon.enqueue_prompt("ship it now".into(), "ship it now".into(), "surface-web");
        daemon.drain_queued_prompt();
        assert_eq!(daemon.queued_prompts.get_untracked().len(), 1);

        let wire = Fake::new(|_| read_answer(200, &turn(json!({}))));
        assert!(round(&daemon, &wire).is_some());
        assert_eq!(wire.posts(), [body(&[])]);
    }

    #[test]
    fn an_ocean_that_knows_no_ids_gets_a_message_once_and_without_one() {
        for (health, once) in [
            (json!({ "ok": true }), Some(false)),
            (json!({ "session_messages": 0 }), Some(false)),
            (json!({ "session_messages": 1 }), Some(true)),
            // Nobody asked Ocean itself.
            (json!({ "session_messages": null }), None),
            (json!("Sign in"), None),
        ] {
            assert_eq!(starts_once(&health), once, "{health}");
        }

        let daemon = app(message(body(&[])));
        let mut wire = Fake::new(|_| lost());
        wire.once = vec![Some(false)];
        let answer = round(&daemon, &wire);
        assert!(matches!(answer, Some(Reply::Refused(_))), "{answer:?}");
        let [sent] = &wire.posts()[..] else {
            panic!("{:?}", wire.posts());
        };
        let sent: Value = serde_json::from_str(sent).unwrap();
        assert_eq!(sent.get("message_id"), None);
        assert_eq!(sent["prompt"], "ship it");
    }

    #[test]
    fn nothing_is_repeated_to_an_older_ocean_that_took_over() {
        let daemon = app(message(body(&[])));
        let mut wire = Fake::new(|_| lost());
        // It starts, does not answer, and is the older one then.
        wire.once = vec![Some(true), None, Some(false)];
        let answer = round(&daemon, &wire);
        assert!(matches!(&answer, Some(Reply::Refused(why)) if why == CANNOT_TELL));
        assert_eq!(wire.posts().len(), 1);
        daemon.answered(ID, answer.unwrap());
        assert!(daemon.status.get_untracked().starts_with("turn failed"));
    }

    #[test]
    fn a_conflict_is_shown_and_ends_it() {
        let images = [picture(8)];
        let daemon = app(message(body(&images)));
        let refusal = json!({ "ok": false, "status": "failed", "error": CONFLICT });
        let wire = Fake::new(move |_| read_answer(409, &turn(refusal.clone())));
        let answer = round(&daemon, &wire).unwrap();
        assert_eq!(wire.posts().len(), 1);
        daemon.answered(ID, answer);
        assert_eq!(stand(&daemon), None);
        assert!(!daemon.streaming.get_untracked());
        assert!(daemon.status.get_untracked().contains(CONFLICT));
        // The words and the pictures are still there.
        assert_eq!(daemon.turns.get_untracked().len(), 2);
        assert_eq!(daemon.pending_images.get_untracked(), images);
    }

    #[test]
    fn stop_ends_the_repeats_and_the_work_if_ocean_has_it() {
        let daemon = app(message(body(&[])));
        let stopping = daemon.clone();
        let wire = Fake::new(move |_| {
            assert!(stopping.stop_unsent());
            lost()
        });
        assert!(round(&daemon, &wire).is_none());
        assert_eq!(wire.posts().len(), 1);
        assert!(wire.pauses.borrow().is_empty());
        assert_eq!(stand(&daemon), Some(Stand::Stopped));
        assert!(!daemon.stop_unsent(), "nothing goes out any more");
        // Also after a reload Ocean is told to stop what it may have started.
        assert_eq!(reloaded().settle(ID, ID, true).as_deref(), Some(ID));

        // The person changes their mind before the answer to the first try.
        let daemon = app(message(body(&[])));
        let stopping = daemon.clone();
        let wire = Fake::new(move |_| {
            stopping.stop_unsent();
            read_answer(202, &turn(json!({})))
        });
        assert!(matches!(round(&daemon, &wire), Some(Reply::Ocean(_))));
        assert_eq!(daemon.settle(ID, ID, true).as_deref(), Some(ID));
        // What has ended needs no stop.
        let daemon = app(message(body(&[])));
        daemon.outbox.start(ID);
        daemon.stop_unsent();
        assert_eq!(daemon.settle(ID, ID, false), None);
        assert_eq!(stand(&daemon), None);
    }

    #[test]
    fn a_message_waits_for_an_ocean_that_is_starting() {
        let daemon = app(message(body(&[])));
        let tries = Cell::new(0);
        let mut wire = Fake::new(move |_| {
            tries.set(tries.get() + 1);
            match tries.get() {
                1 => lost(),
                _ => read_answer(200, &turn(json!({ "repeated": true }))),
            }
        });
        // The proxy is there before the daemon behind it is.
        let down = starts_once(&json!({ "ok": true, "session_messages": null }));
        wire.once = vec![Some(true), down, Some(true)];
        assert!(matches!(round(&daemon, &wire), Some(Reply::Ocean(_))));
        assert_eq!(wire.posts(), [body(&[]), body(&[])]);

        // And a first try does not go out without its id because of that.
        let daemon = app(message(body(&[])));
        let mut wire = Fake::new(|_| read_answer(200, &turn(json!({}))));
        wire.once = vec![down, Some(true)];
        assert!(round(&daemon, &wire).is_some());
        assert_eq!(wire.posts(), [body(&[])]);
    }

    #[test]
    fn a_removed_message_is_gone_here_and_stopped_in_ocean() {
        let removed = |sent: bool| {
            let daemon = app(message(body(&[])));
            daemon.outbox.change(ID, |message| message.sent = sent);
            daemon.outbox.start(ID);
            daemon.stop_unsent();
            daemon.outbox.change(ID, |message| message.trying = false);
            assert_eq!(daemon.outbox.remove(ID).as_deref(), Some("s1"));
            assert_eq!(daemon.unsent_untracked(), None);
            assert_eq!(daemon.outbox.display("s1"), None);
            assert_eq!(daemon.outbox.any_chat(), None);
            daemon
        };
        let kept = |daemon: &Daemon| daemon.outbox.messages.with_untracked(Vec::len);
        assert_eq!(kept(&removed(false)), 0, "Ocean cannot have it");

        // Ocean hears of it once the connection is back.
        let daemon = removed(true);
        let mut wire = Fake::new(|_| lost());
        wire.answers_cancel = Box::new(|| None);
        cancel_unwanted(&daemon, &wire);
        assert_eq!(kept(&daemon), 1);
        wire.answers_cancel = Box::new(|| Some(false));
        cancel_unwanted(&daemon, &wire);
        assert_eq!(kept(&daemon), 0);
        assert_eq!(*wire.cancels.borrow(), [ID, ID]);

        // Ocean names the turn first, also after a reload.
        removed(true);
        let daemon = reloaded();
        assert_eq!(daemon.outbox.any_chat(), None);
        assert_eq!(daemon.settle(ID, ID, true).as_deref(), Some(ID));
        assert_eq!(kept(&daemon), 0);

        // A try that is under way could reach Ocean after the cancel.
        let daemon = app(message(body(&[])));
        let person = daemon.clone();
        let mut wire = Fake::new(move |_| {
            person.stop_unsent();
            person.outbox.remove(ID);
            cancel_unwanted(&person, &Fake::new(|_| lost()));
            assert_eq!(person.outbox.messages.with_untracked(Vec::len), 1);
            lost()
        });
        wire.once = vec![Some(true)];
        assert!(round(&daemon, &wire).is_none());
        cancel_unwanted(&daemon, &wire);
        assert_eq!(kept(&daemon), 0);
        assert_eq!(*wire.cancels.borrow(), [ID]);
    }

    #[test]
    fn stopped_work_ends_in_ocean_without_its_chat() {
        let daemon = app(message(body(&[])));
        let person = daemon.clone();
        let lost_after = Fake::new(move |_| {
            person.stop_unsent();
            lost()
        });
        assert!(round(&daemon, &lost_after).is_none());
        daemon.select_session_state("s2", "Another".into());

        // Once the connection is back, though the person is elsewhere.
        let wire = Fake::new(|_| lost());
        cancel_unwanted(&daemon, &wire);
        assert_eq!(*wire.cancels.borrow(), [ID]);
        daemon.select_session_state("s1", "Chat".into());
        assert_eq!(
            stand(&daemon),
            Some(Stand::Stopped),
            "it can still go again"
        );

        // An older Ocean knew nothing of it, so the message may be in the chat.
        let mut older = Fake::new(|_| lost());
        older.once = vec![Some(false)];
        let answer = round(&daemon, &older);
        assert!(matches!(answer, Some(Reply::Refused(why)) if why == CANNOT_TELL));

        // Ocean cannot have a message that never went out.
        let daemon = app(message(body(&[])));
        daemon.outbox.start(ID);
        daemon.stop_unsent();
        daemon.outbox.change(ID, |message| message.trying = false);
        let wire = Fake::new(|_| lost());
        cancel_unwanted(&daemon, &wire);
        assert!(wire.cancels.borrow().is_empty());
    }

    #[test]
    fn a_stopped_message_that_goes_again_is_wanted_again() {
        let daemon = app(message(body(&[])));
        daemon.outbox.start(ID);
        daemon.stop_unsent();
        daemon.outbox.start(ID).expect("the person tries again");
        // The page is loaded again before the answer.
        let daemon = reloaded();
        assert_eq!(stand(&daemon), Some(Stand::Held));
        assert_eq!(daemon.settle(ID, ID, true), None);
    }

    /// An app whose message lost its answer before the person stopped it.
    fn stopped() -> Daemon {
        let daemon = app(message(body(&[])));
        let person = daemon.clone();
        let lost_after = Fake::new(move |_| {
            person.stop_unsent();
            lost()
        });
        assert!(round(&daemon, &lost_after).is_none());
        daemon
    }

    fn cancelled(_: &Value) -> Reply {
        let fields = json!({ "status": "cancelled", "repeated": true });
        read_answer(200, &turn(fields))
    }

    #[test]
    fn a_message_that_ocean_has_stopped_goes_again_as_a_new_one() {
        let daemon = stopped();
        let wire = Fake::new(cancelled);
        assert!(cancel_unwanted(&daemon, &wire).is_empty());
        cancel_unwanted(&daemon, &wire);
        assert_eq!(*wire.cancels.borrow(), [ID], "once is enough");

        let (id, _) = daemon.outbox.start(ID).unwrap();
        assert_eq!(id, NEW_ID);
        let sent = daemon.outbox.change(NEW_ID, |message| message.body.clone());
        let mut request: Value = serde_json::from_str(&sent.unwrap()).unwrap();
        assert_eq!(request["message_id"], NEW_ID);
        request["message_id"] = json!(ID);
        let old: Value = serde_json::from_str(&body(&[])).unwrap();
        assert_eq!(request, old, "nothing else is new");
        // A chat that is loaded now has the stopped turn, and this message.
        daemon.hears_of(&[ID.into()], false);
        assert_eq!(stand(&daemon), Some(Stand::Sending));
        let saved = TAB.with_borrow(|tab| tab.keys().cloned().collect::<Vec<_>>());
        assert_eq!(saved, [format!("{SAVED}{NEW_ID}")]);

        // Also after a reload between the two.
        let daemon = stopped();
        cancel_unwanted(&daemon, &wire);
        assert_eq!(reloaded().outbox.start(ID).unwrap().0, NEW_ID);
        // Who removes it instead need not wait for Ocean.
        assert!(daemon.outbox.remove(ID).is_some());
        assert_eq!(daemon.outbox.messages.with_untracked(Vec::len), 0);
    }

    #[test]
    fn what_somebody_stops_elsewhere_stays_stopped() {
        let daemon = stopped();
        let mut wire = Fake::new(cancelled);
        wire.answers_cancel = Box::new(|| Some(false));
        cancel_unwanted(&daemon, &wire);
        // Ocean did not have it. It gets it now, and the answer is lost until
        // somebody has stopped the turn on another screen.
        let answer = round(&daemon, &wire).unwrap();
        assert_eq!(wire.posts(), [body(&[])]);
        daemon.session_id.set(Some("s2".into()));
        daemon.answered(ID, answer);
        assert_eq!(daemon.outbox.messages.with_untracked(Vec::len), 0);
    }

    #[test]
    fn a_new_try_waits_for_the_answer_to_the_stop() {
        // Which id goes out, for each answer.
        for (answer, id) in [(true, NEW_ID), (false, ID)] {
            let daemon = stopped();
            let person = daemon.clone();
            let mut wire = Fake::new(cancelled);
            wire.answers_cancel = Box::new(move || {
                assert!(person.outbox.start(ID).is_none());
                // The chat is loaded before the answer is here.
                person.hears_of(&[ID.into()], true);
                person.hears_of(&[ID.into()], false);
                Some(answer)
            });
            assert_eq!(cancel_unwanted(&daemon, &wire), [ID]);
            assert_eq!(daemon.outbox.start(ID).unwrap().0, id, "{answer}");
        }

        // The first answer is lost. Ocean is asked once more before the new try.
        let daemon = stopped();
        let mut wire = Fake::new(cancelled);
        wire.answers_cancel = Box::new(|| None);
        assert!(cancel_unwanted(&daemon, &wire).is_empty());
        assert!(daemon.outbox.start(ID).is_none());
        assert_eq!(stand(&daemon), Some(Stand::Waiting));
        wire.answers_cancel = Box::new(|| Some(true));
        assert_eq!(cancel_unwanted(&daemon, &wire), [ID]);
        assert_eq!(daemon.outbox.start(ID).unwrap().0, NEW_ID);
        assert_eq!(*wire.cancels.borrow(), [ID, ID]);
    }

    #[test]
    fn a_new_try_that_is_taken_back_does_not_go_out() {
        for remove in [false, true] {
            let daemon = stopped();
            let person = daemon.clone();
            let mut wire = Fake::new(cancelled);
            wire.answers_cancel = Box::new(move || {
                person.outbox.start(ID);
                if remove {
                    person.outbox.remove(ID);
                } else {
                    assert!(person.stop_unsent());
                }
                Some(true)
            });
            assert!(cancel_unwanted(&daemon, &wire).is_empty());
            let kept = daemon.outbox.messages.with_untracked(Vec::len);
            assert_eq!(kept, usize::from(!remove));
            assert_eq!(stand(&daemon), (!remove).then_some(Stand::Stopped));
        }
        // Nothing brings a removed message back while Ocean has not answered.
        let daemon = stopped();
        daemon.outbox.remove(ID);
        assert!(daemon.outbox.start(ID).is_none());
        assert_eq!(daemon.unsent_untracked(), None);
    }

    #[test]
    fn a_refused_new_chat_is_not_asked_for_again() {
        let refused = |status, text: &str| match read_new_chat(status, text) {
            Reply::Refused(words) => words,
            answer => panic!("{status} {text}: {answer:?}"),
        };
        let sign_in = "authentication required";
        assert_eq!(refused(401, sign_in), format!("401: {sign_in}"));
        let door = json!({ "error": "device_may_not_send", "message": "Read only." });
        assert_eq!(refused(403, &door.to_string()), "Read only.");
        let daemon = json!({ "ok": false, "session_id": null, "error": "no such folder" });
        assert_eq!(refused(400, &daemon.to_string()), "no such folder");

        for (status, text) in [
            (502, "daemon unreachable"),
            (503, "{}"),
            (200, "<html>Sign in</html>"),
        ] {
            let answer = read_new_chat(status, text);
            assert!(matches!(answer, Reply::Lost(_)), "{status} {text}");
        }
        let chat = r#"{"ok":true,"session_id":"s1"}"#;
        assert!(matches!(read_new_chat(200, chat), Reply::Ocean(chat) if chat.ok));
    }

    #[test]
    fn only_ocean_ends_the_tries() {
        let refusal = |error: &str| turn(json!({ "ok": false, "error": error }));
        for (status, text) in [
            (200, "<html>Sign in</html>".to_string()),
            (502, r#"{"ok":false,"error":"daemon unreachable"}"#.into()),
            (502, String::new()),
            (503, refusal(LOOKUP_FAILED)),
        ] {
            let answer = read_answer(status, &text);
            assert!(matches!(answer, Reply::Lost(_)), "{status} {text}");
        }
        for (status, error) in [(503, "message_not_saved"), (409, CONFLICT), (429, "busy")] {
            let answer = read_answer(status, &refusal(error));
            assert!(matches!(answer, Reply::Ocean(turn) if turn.error.as_deref() == Some(error)));
        }
        let door = json!({ "error": "device_may_not_send", "message": "Read only." });
        let answer = read_answer(403, &door.to_string());
        assert!(matches!(answer, Reply::Refused(words) if words == "Read only."));
        assert!(matches!(read_answer(413, "too large"), Reply::Refused(_)));
    }

    #[test]
    fn a_reload_keeps_the_message_and_sends_nothing_by_itself() {
        let images = [picture(1_000)];
        let daemon = app(message(body(&images)));
        daemon.outbox.start(ID);
        let daemon = reloaded();
        assert_eq!(stand(&daemon), Some(Stand::Held));
        assert_eq!(daemon.outbox.any_chat().as_deref(), Some("s1"));

        // Ocean may have it, so the first question is who answers now.
        let mut wire = Fake::new(|_| read_answer(200, &turn(json!({ "repeated": true }))));
        wire.once = vec![Some(false)];
        daemon.outbox.starts_once.set(Some(true));
        assert!(matches!(round(&daemon, &wire), Some(Reply::Refused(_))));
        assert!(wire.posts().is_empty());

        wire.once = vec![Some(true)];
        daemon
            .outbox
            .change(ID, |message| message.stand = Stand::Held);
        assert!(round(&daemon, &wire).is_some());
        assert_eq!(wire.posts(), [body(&images)]);
    }

    #[test]
    fn pictures_that_are_too_large_to_save_are_left_out_and_missed() {
        let large = message(body(&[picture(SAVED_BYTES)]));
        let saved = large.to_save().unwrap();
        assert!(saved.len() < 1_000);
        let kept = Unsent::from_saved(&saved).unwrap();
        assert!(kept.pictures_lost);
        assert_eq!(kept.id, ID);
        let request: Value = serde_json::from_str(&kept.body).unwrap();
        assert_eq!(request["message_id"], ID);
        assert_eq!(request.get("images"), None);

        let words = message(body(&[]).replace("ship it", &"long ".repeat(SAVED_BYTES)));
        assert!(words.to_save().is_none());
    }

    #[test]
    fn every_message_has_a_random_uuid() {
        let token = "0194f6a39d6b71d09236b56c5f59b7e6aaaaaaaa";
        let id = uuid(token).unwrap();
        assert_eq!(id, "0194f6a3-9d6b-41d0-8236-b56c5f59b7e6");
        assert!(is_session_id(&id));
        assert_ne!(uuid(&token.replace('0', "1")).unwrap(), id);
        assert_eq!(uuid("CRYPTO_UNAVAILABLE"), None);
        assert_eq!(uuid(&"x".repeat(64)), None);
    }

    #[test]
    fn a_refusal_in_another_chat_waits_there() {
        let daemon = app(message(body(&[])));
        daemon.outbox.start(ID);
        daemon.session_id.set(Some("s2".into()));
        assert_eq!(daemon.unsent_untracked(), None);
        daemon.answered(ID, Reply::Refused("busy".into()));
        assert_eq!(
            daemon.turns.get_untracked().len(),
            1,
            "nothing is shown here"
        );
        // Its chat shows it before Ocean says anything.
        daemon.select_session_state("s1", "Chat".into());
        assert_eq!(stand(&daemon), Some(Stand::Held));
        assert_eq!(daemon.turns.get_untracked().len(), 1);
        assert!(!daemon.streaming.get_untracked());
    }
}
