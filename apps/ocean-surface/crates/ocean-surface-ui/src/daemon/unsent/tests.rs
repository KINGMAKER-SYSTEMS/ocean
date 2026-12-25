//! The unsent messages against a model of Ocean, with a network whose every answer
//! a test can hold back or lose.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::future::{poll_fn, Future};
use std::pin::Pin;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};

use leptos::reactive::effect::ImmediateEffect;

use super::super::{is_session_id, SnapshotSettle};
use super::*;
use crate::model::{Block, Turn as Row};
use crate::voice::narrator::last_reply;

type Task = Pin<Box<dyn Future<Output = ()>>>;

/// What Ocean says, or None if nobody hears it.
type Answer = Option<(u16, Value)>;

thread_local! {
    static TAB: RefCell<BTreeMap<String, String>> = RefCell::default();
    static TASKS: RefCell<Vec<Task>> = RefCell::default();
    static CALLS: RefCell<Vec<Call>> = RefCell::default();
    /// Counts what the tasks do, so that `World::run` knows when all of them wait.
    static STEPS: Cell<u32> = const { Cell::new(0) };
    static IDS: Cell<u32> = const { Cell::new(0) };
    /// How often a message was saved.
    static SAVES: Cell<u32> = const { Cell::new(0) };
    /// How often the time for all loads was over.
    static TIMES: Cell<u32> = const { Cell::new(0) };
    /// The chats that Ocean was prepared for, each with the posts under way.
    static PREPARED: RefCell<Vec<(String, usize)>> = RefCell::default();
}

/// The storage of a tab, for a test without a browser.
pub(in crate::daemon) struct Tab;

pub(in crate::daemon) fn storage() -> Option<Tab> {
    Some(Tab)
}

impl Tab {
    pub(in crate::daemon) fn set_item(&self, key: &str, text: &str) -> Result<(), ()> {
        TAB.with_borrow_mut(|tab| tab.insert(key.into(), text.into()));
        SAVES.set(SAVES.get() + 1);
        Ok(())
    }

    pub(in crate::daemon) fn remove_item(&self, key: &str) -> Result<(), ()> {
        TAB.with_borrow_mut(|tab| tab.remove(key));
        Ok(())
    }

    pub(in crate::daemon) fn get_item(&self, key: &str) -> Result<Option<String>, ()> {
        Ok(TAB.with_borrow(|tab| tab.get(key).cloned()))
    }

    pub(in crate::daemon) fn length(&self) -> Result<u32, ()> {
        Ok(TAB.with_borrow(BTreeMap::len) as u32)
    }

    pub(in crate::daemon) fn key(&self, index: u32) -> Result<Option<String>, ()> {
        Ok(TAB.with_borrow(|tab| tab.keys().nth(index as usize).cloned()))
    }
}

pub(in crate::daemon) fn new_id() -> String {
    let next = IDS.get() + 1;
    IDS.set(next);
    uuid(&format!("{next:032x}")).unwrap()
}

fn step() {
    STEPS.set(STEPS.get() + 1);
}

pub(super) fn spawn(task: impl Future<Output = ()> + 'static) {
    step();
    TASKS.with_borrow_mut(|tasks| tasks.push(Box::pin(task)));
}

#[derive(Debug, Clone)]
enum What {
    Health,
    Post(Value),
    Cancel(String),
    Pause(u32),
    Load(String),
}

impl What {
    fn name(&self) -> &'static str {
        match self {
            Self::Health => "health",
            Self::Post(_) => "post",
            Self::Cancel(_) => "cancel",
            Self::Pause(_) => "pause",
            Self::Load(_) => "load",
        }
    }
}

/// Something that the app waits for.
struct Call {
    what: What,
    /// What Ocean has said, still on its way to the app.
    reached: Answer,
    /// Where the app looks for the answer.
    answer: Rc<Cell<Option<Answer>>>,
    /// The run has seen it.
    noted: bool,
    /// The last word of the person about the message when it went out.
    word: u32,
}

async fn call(what: What, given_up: impl Fn() -> bool) -> Answer {
    let answer = Rc::new(Cell::new(None));
    CALLS.with_borrow_mut(|calls| {
        calls.push(Call {
            what,
            reached: None,
            answer: Rc::clone(&answer),
            noted: false,
            word: 0,
        });
    });
    step();
    let result = poll_fn(|_| match answer.take() {
        Some(answer) => Poll::Ready(answer),
        None if given_up() => Poll::Ready(None),
        None => Poll::Pending,
    });
    let result = result.await;
    CALLS.with_borrow_mut(|calls| calls.retain(|call| !Rc::ptr_eq(&call.answer, &answer)));
    step();
    result
}

pub(super) struct Net(Daemon);

pub(super) fn wire(daemon: &Daemon) -> Net {
    Net(daemon.clone())
}

/// Load a chat with the real code.
async fn read_chat(daemon: &Daemon, chat: &str, generation: u64) -> Result<(), String> {
    let read = || async {
        let answer = call(What::Load(chat.into()), || false).await;
        let (_, detail) = answer.ok_or("no answer")?;
        let detail = serde_json::from_value(detail).unwrap();
        Ok((detail, SnapshotSettle::Fresh(Vec::new())))
    };
    let quiet = || std::future::ready(());
    let load = daemon.recover_session_projection_with(chat, generation, read, quiet);
    load.await
}

impl Wire for Net {
    async fn starts_once(&self) -> Option<bool> {
        let (_, health) = call(What::Health, || false).await?;
        starts_once(&health)
    }

    async fn prepare(&self, chat: &str) {
        let is_post = |call: &&Call| matches!(call.what, What::Post(_));
        let posts = CALLS.with_borrow(|calls| calls.iter().filter(is_post).count());
        PREPARED.with_borrow_mut(|all| all.push((chat.into(), posts)));
    }

    async fn post(&self, body: String) -> Reply {
        let request = serde_json::from_str(&body).unwrap();
        match call(What::Post(request), || false).await {
            Some((status, answer)) => read_answer(status, &answer.to_string()),
            None => Reply::Lost("no answer".into()),
        }
    }

    async fn cancel(&self, id: &str) -> Option<Cancelled> {
        let (status, answer) = call(What::Cancel(id.into()), || false).await?;
        read_cancel(status, &answer.to_string())
    }

    async fn pause(&self, ms: u32) {
        let returns = self.0.device.returns;
        let before = returns.get_untracked();
        call(What::Pause(ms), || returns.get_untracked() != before).await;
    }

    fn load(&self, chat: String, words: Option<&'static str>) {
        let daemon = self.0.clone();
        let generation = daemon.sse_generation.get_untracked();
        let times = TIMES.get();
        let limit = poll_fn(move |_| {
            if TIMES.get() == times {
                return Poll::Pending;
            }
            step();
            Poll::Ready(())
        });
        spawn(async move {
            let load = read_chat(&daemon, &chat, generation);
            daemon
                .show_loaded(&chat, generation, words, load, limit)
                .await;
        });
    }
}

#[derive(Debug, Clone)]
struct OceanTurn {
    words: String,
    chat: String,
    state: &'static str,
    /// The word of the person that a try which has reached it goes back to.
    word: u32,
    /// An Ocean that knows no ids has started it.
    nameless: bool,
    /// Somebody has stopped it on another screen.
    stopped_elsewhere: bool,
}

/// As the daemon does it: it starts one id once, runs one turn in a chat, and keeps
/// the turns but not the list of requests over a restart.
struct Ocean {
    knows_ids: bool,
    turns: BTreeMap<String, OceanTurn>,
    requests: BTreeSet<String>,
    /// Chats where somebody else's turn runs.
    busy: BTreeSet<String>,
}

impl Ocean {
    fn take(&mut self, what: &What, word: u32) -> (u16, Value) {
        match what {
            What::Health => (
                200,
                json!({ "session_messages": if self.knows_ids { 5 } else { 0 } }),
            ),
            What::Post(request) => self.start(request, word),
            What::Cancel(id) => (200, self.cancel(id)),
            What::Load(chat) => (200, self.show(chat)),
            What::Pause(_) => (200, Value::Null),
        }
    }

    fn start(&mut self, request: &Value, word: u32) -> (u16, Value) {
        let text = |name: &str| request[name].as_str().unwrap().to_owned();
        let (words, chat) = (text("prompt"), text("session_id"));
        let id = request["message_id"].as_str().filter(|_| self.knows_ids);
        let nameless = format!("nameless-{}", self.turns.len());
        let id = id.unwrap_or(&nameless).to_owned();
        if let Some(turn) = self.turns.get_mut(&id) {
            assert_eq!(turn.words, words, "new words under an old id");
            turn.word = word;
            return (
                200,
                turn_answer(&id, json!({ "status": turn.state, "repeated": true })),
            );
        }
        let mut turns = self.turns.values();
        if self.busy.contains(&chat) || turns.any(|it| it.chat == chat && it.state == "running") {
            let refusal = json!({ "ok": false, "status": "failed", "error": SESSION_BUSY_MARKER });
            return (409, turn_answer(&id, refusal));
        }
        self.requests.insert(id.clone());
        let nameless = id == nameless;
        let turn = OceanTurn {
            words,
            chat,
            state: "running",
            word,
            nameless,
            stopped_elsewhere: false,
        };
        self.turns.insert(id.clone(), turn);
        (202, turn_answer(&id, json!({})))
    }

    fn cancel(&mut self, id: &str) -> Value {
        let known = self.turns.get_mut(id);
        let Some(turn) = known.filter(|_| self.requests.contains(id)) else {
            return json!({ "ok": false, "state": "errored", "message": "request not found" });
        };
        let ok = turn.state == "running";
        let state = match turn.state {
            "running" => "cancelling",
            "failed" => "errored",
            state => state,
        };
        if ok {
            turn.state = "cancelled";
        }
        json!({ "ok": ok, "state": state, "message": "as it is" })
    }

    fn show(&self, chat: &str) -> Value {
        let known = |id: &&String| self.requests.contains(*id) && self.turns[*id].chat == chat;
        let (active, finished): (Vec<_>, Vec<_>) = self
            .turns
            .keys()
            .filter(known)
            .partition(|id| self.turns[*id].state == "running");
        let mut transcript = Vec::new();
        for turn in self.turns.values().filter(|turn| turn.chat == chat) {
            transcript.push(json!({ "role": "user", "text": turn.words }));
            if turn.state == "completed" {
                transcript.push(json!({ "role": "assistant", "text": reply_to(&turn.words) }));
            }
        }
        json!({
            "id": chat, "title": "Chat", "model": "", "transcript": transcript,
            "state": if active.is_empty() { "stored" } else { "running" },
            "active_requests": active, "finished_requests": finished,
        })
    }

    /// The states of all turns with these words.
    fn states(&self, words: &str) -> Vec<&'static str> {
        let turns = self.turns.values().filter(|turn| turn.words == words);
        turns.map(|turn| turn.state).collect()
    }
}

fn reply_to(words: &str) -> String {
    format!("Done: {words}")
}

fn turn_answer(id: &str, fields: Value) -> Value {
    let mut answer = json!({
        "ok": true, "turn_id": id, "session_id": "s1", "status": "running",
        "event_id_prefix": "p", "message_id": id,
    });
    let fields = fields.as_object().unwrap().clone();
    answer.as_object_mut().unwrap().extend(fields);
    answer
}

/// What became of a message, as the person knows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Last {
    Send,
    /// Sent, and the page was loaded again before the end.
    Hold,
    Stop,
    Remove,
    /// Ocean has it, and the app knows.
    Arrived,
    /// The app has said that it did not go.
    Told,
}

#[derive(Debug)]
struct Message {
    last: Last,
    /// Counts what the person has said about it.
    word: u32,
    /// Somebody has stopped it elsewhere after a try of the last word.
    stopped_elsewhere: bool,
}

struct World {
    daemon: Daemon,
    ocean: Ocean,
    messages: BTreeMap<String, Message>,
    /// Every line that the status has had.
    shown: Arc<Mutex<Vec<String>>>,
    /// How many of them `look` has seen.
    seen: usize,
    screen: ImmediateEffect,
}

const WORDS: &str = "ship it";

impl World {
    fn new() -> Self {
        TAB.with_borrow_mut(BTreeMap::clear);
        CALLS.with_borrow_mut(Vec::clear);
        TASKS.with_borrow_mut(Vec::clear);
        let daemon = page("s1");
        let shown = Arc::default();
        Self {
            screen: screen(&daemon, &shown),
            daemon,
            ocean: Ocean {
                knows_ids: true,
                turns: BTreeMap::new(),
                requests: BTreeSet::new(),
                busy: BTreeSet::new(),
            },
            messages: BTreeMap::new(),
            shown,
            seen: 0,
        }
    }

    /// A chat whose message goes out now.
    fn sending() -> Self {
        let mut world = Self::new();
        world.send(WORDS, &[]);
        world
    }

    fn send(&mut self, words: &str, images: &[TurnImage]) {
        let chat = self.open();
        let id = new_id();
        let mut body = json!({
            "message_id": id, "prompt": words, "cwd": "/w", "session_id": chat,
            "client_type": "surface-web", "decision_token": "secret",
        });
        if !images.is_empty() {
            body["images"] = json!(images);
        }
        let daemon = &self.daemon;
        daemon.turns.update(|turns| turns.push(Row::user(words)));
        // The turn before has ended, or this message would wait in the queue.
        daemon.active_turn_id.set(None);
        daemon.streaming.set(true);
        let message = Unsent::new(id, chat, body.to_string(), words.into(), false);
        daemon.send_new(message, false);
        let message = Message {
            last: Last::Send,
            word: 1,
            stopped_elsewhere: false,
        };
        self.messages.insert(words.into(), message);
        self.run();
    }

    fn open(&self) -> String {
        self.daemon.session_id.get_untracked().unwrap()
    }

    fn unsent(&self) -> Option<UnsentHere> {
        self.daemon.unsent_untracked()
    }

    /// None without a message in the open chat.
    fn sends(&self) -> Option<bool> {
        self.unsent().map(|unsent| unsent.sending)
    }

    fn says(&mut self, last: Last) {
        let display = self.daemon.outbox.display(&self.open()).unwrap();
        let message = self.messages.get_mut(&display).unwrap();
        message.last = last;
        message.word += 1;
        message.stopped_elsewhere = false;
    }

    // What the person does. Each button is there only when the app shows it.

    fn stop(&mut self) {
        if self.sends() == Some(true) {
            self.says(Last::Stop);
            // Another turn that runs here gets a cancel of its own, from the browser.
            self.daemon.active_turn_id.set(None);
            self.daemon.halt();
            assert!(!self.daemon.streaming.get_untracked());
        }
        self.run();
    }

    fn try_again(&mut self) {
        if let Some(unsent) = self.unsent().filter(|unsent| !unsent.sending) {
            self.says(Last::Send);
            self.daemon.send_again(&unsent.id);
            assert_eq!(self.sends(), Some(true));
            assert!(self.daemon.streaming.get_untracked());
        }
        self.run();
    }

    fn remove(&mut self) {
        if let Some(unsent) = self.unsent().filter(|unsent| !unsent.sending) {
            self.says(Last::Remove);
            self.daemon.drop_unsent(&unsent.id);
            assert_eq!(self.unsent(), None);
        }
        self.run();
    }

    fn go_to(&mut self, chat: &str) {
        self.daemon.select_session_state(chat, "Chat".into());
        wire(&self.daemon).load(chat.into(), None);
        self.run();
    }

    fn reload(&mut self) {
        CALLS.with_borrow_mut(Vec::clear);
        TASKS.with_borrow_mut(Vec::clear);
        self.daemon = page(&self.open());
        self.screen = screen(&self.daemon, &self.shown);
        for message in self.messages.values_mut() {
            if message.last == Last::Send {
                message.last = Last::Hold;
            }
        }
        self.run();
    }

    fn come_back(&mut self) {
        self.daemon.connection_is_back();
        self.run();
    }

    /// The stream of the open chat opens again, and loads the chat before that.
    fn stream_loads(&mut self) {
        let (daemon, chat) = (self.daemon.clone(), self.open());
        spawn(async move {
            let generation = daemon.sse_generation.get_untracked();
            let _ = read_chat(&daemon, &chat, generation).await;
        });
        self.run();
    }

    /// The daemon stops and another one starts, which `knows_ids` or does not.
    fn restart(&mut self, resumes: bool, knows_ids: bool) {
        for turn in self.ocean.turns.values_mut() {
            if turn.state == "running" && !resumes {
                turn.state = "failed";
            }
        }
        let turns = &self.ocean.turns;
        self.ocean
            .requests
            .retain(|id| turns[id].state == "running");
        self.ocean.knows_ids = knows_ids;
        self.daemon.outbox.new_connection();
        CALLS.with_borrow_mut(|calls| {
            for call in calls {
                if call.what.name() != "pause" {
                    call.answer.set(Some(None));
                }
            }
        });
        self.run();
    }

    fn stop_elsewhere(&mut self, id: &str) {
        let turn = self.ocean.turns.get_mut(id).unwrap();
        turn.state = "cancelled";
        turn.stopped_elsewhere = true;
        let message = self.messages.get_mut(&turn.words).unwrap();
        message.stopped_elsewhere = message.last == Last::Send && turn.word == message.word;
    }

    // What the network does with the first call of this name.

    fn find(&self, name: &str) -> usize {
        let place =
            CALLS.with_borrow(|calls| calls.iter().position(|call| call.what.name() == name));
        place.unwrap_or_else(|| panic!("no {name} among {:?}", self.waits_for()))
    }

    fn reach(&mut self, name: &str) {
        self.reach_at(self.find(name));
    }

    fn reach_at(&mut self, place: usize) {
        let (what, word) = CALLS.with_borrow(|calls| {
            let call = &calls[place];
            (call.what.clone(), call.word)
        });
        if CALLS.with_borrow(|calls| calls[place].reached.is_some()) {
            return;
        }
        let before = self.ocean.turns.clone();
        let answer = self.ocean.take(&what, word);
        for (id, turn) in &self.ocean.turns {
            let message = &self.messages[&turn.words];
            match before.get(id) {
                None => assert!(!message.stopped_elsewhere, "it runs again: {turn:?}"),
                Some(old) if old.state != turn.state => {
                    assert_ne!(message.last, Last::Arrived, "nobody has stopped {turn:?}");
                }
                Some(_) => {}
            }
        }
        CALLS.with_borrow_mut(|calls| calls[place].reached = Some(answer));
    }

    fn answer(&mut self, name: &str) {
        self.answer_at(self.find(name));
    }

    fn answer_at(&mut self, place: usize) {
        self.reach_at(place);
        let answer = CALLS.with_borrow_mut(|calls| calls[place].reached.take());
        self.hand_over(place, answer);
    }

    fn lose(&mut self, name: &str) {
        self.hand_over(self.find(name), None);
    }

    /// Something else than the model says.
    fn answer_with(&mut self, name: &str, status: u16, answer: Value) {
        self.hand_over(self.find(name), Some((status, answer)));
    }

    fn hand_over(&mut self, place: usize, answer: Answer) {
        CALLS.with_borrow(|calls| calls[place].answer.set(Some(answer)));
        self.run();
    }

    /// Every load that has begun has had its time.
    fn time_is_over(&mut self) {
        TIMES.set(TIMES.get() + 1);
        self.run();
    }

    /// Lose every call until the message rests.
    fn lose_all(&mut self) {
        while let Some(name) = self.waits_for().first().copied() {
            self.lose(name);
        }
    }

    fn waits_for(&self) -> Vec<&'static str> {
        CALLS.with_borrow(|calls| calls.iter().map(|call| call.what.name()).collect())
    }

    /// Let every task go on until it waits for something, and look at what it does.
    fn run(&mut self) {
        loop {
            let before = STEPS.get();
            let tasks = TASKS.take();
            for mut task in tasks {
                let mut context = Context::from_waker(std::task::Waker::noop());
                if task.as_mut().poll(&mut context).is_pending() {
                    TASKS.with_borrow_mut(|tasks| tasks.push(task));
                }
            }
            if STEPS.get() == before {
                break;
            }
        }
        self.look();
    }

    fn look(&mut self) {
        let mut busy = BTreeSet::new();
        CALLS.with_borrow_mut(|calls| {
            for call in calls {
                let id = match &call.what {
                    What::Post(request) => {
                        let words = request["prompt"].as_str().unwrap();
                        let message = &self.messages[words];
                        if !call.noted {
                            assert_eq!(message.last, Last::Send, "nobody wants {request}");
                            call.word = message.word;
                        }
                        request["message_id"].as_str().unwrap_or(words)
                    }
                    What::Cancel(id) => id,
                    _ => continue,
                };
                call.noted = true;
                assert!(busy.insert(id.to_owned()), "two calls at once for {id}");
            }
        });
        let queued = self.daemon.queued_prompts.get_untracked();
        self.daemon.queued_prompts.set(Vec::new());
        let failed = {
            let shown = self.shown.lock().unwrap();
            let new = &shown[std::mem::replace(&mut self.seen, shown.len())..];
            new.iter().any(|line| line.starts_with("turn failed"))
        };
        let ocean = &self.ocean;
        let there = |words: &str| {
            let mut turns = ocean.turns.values().filter(|turn| turn.words == words);
            turns.any(|turn| turn.state != "cancelled" || turn.stopped_elsewhere)
        };
        for (words, message) in &mut self.messages {
            let states = self.ocean.states(words);
            let alive = states.iter().filter(|state| **state != "cancelled").count();
            assert!(alive <= 1, "{words} runs {alive} times");
            if message.last != Last::Send || in_outbox(&self.daemon, words).is_some() {
                continue;
            }
            message.last = if failed || queued.iter().any(|queued| queued.prompt == *words) {
                Last::Told
            } else {
                // Also if the app says that somebody has stopped it.
                assert!(there(words), "{words} is lost, or our own stop is blamed");
                Last::Arrived
            };
        }
    }

    /// Everything is well again. Look at what the person has in the end.
    fn end(&mut self) {
        self.ocean.busy.clear();
        for _ in 0..3 {
            self.daemon.outbox.new_connection();
            self.come_back();
            let mut calls = 0;
            while !self.waits_for().is_empty() {
                self.answer_at(0);
                calls += 1;
                assert!(calls < 100, "it never ends: {:?}", self.waits_for());
            }
            self.time_is_over();
        }
        assert!(TASKS.with_borrow(Vec::is_empty));
        for (words, message) in &self.messages {
            let turns = self.ocean.turns.values().filter(|it| it.words == *words);
            let alive: Vec<_> = turns.filter(|turn| turn.state != "cancelled").collect();
            let kept = in_outbox(&self.daemon, words);
            let kept = kept.map(|kept| (kept.wish, kept.stop, kept.working));
            let runs = alive
                .iter()
                .any(|turn| turn.state == "running" && !turn.nameless);
            match message.last {
                Last::Send => assert_eq!(kept, Some((Wish::Hold, Stop::No, false)), "{words}"),
                Last::Stop => {
                    assert!(!runs, "nobody wants {words}");
                    let rests = Some((Wish::Stop, Stop::No, false));
                    assert!(kept.is_none() || kept == rests, "{words}: {kept:?}");
                }
                Last::Remove => {
                    assert!(!runs, "nobody wants {words}");
                    assert_eq!(kept, None, "{words}");
                }
                Last::Hold => {
                    let rests = Some((Wish::Hold, Stop::No, false));
                    assert!(kept.is_none() || kept == rests, "{words}: {kept:?}");
                    assert!(kept.is_some() || !self.ocean.states(words).is_empty());
                }
                Last::Arrived | Last::Told => assert_eq!(kept, None, "{words}"),
            }
        }
        let saved = TAB.with_borrow(|tab| tab.keys().filter(|key| key.starts_with(SAVED)).count());
        assert_eq!(saved, self.daemon.outbox.messages.with_untracked(Vec::len));
    }

    fn states(&self) -> Vec<&'static str> {
        self.ocean.states(WORDS)
    }

    fn status(&self) -> String {
        self.daemon.status.get_untracked()
    }

    fn has_shown(&self, words: &str) -> bool {
        let shown = self.shown.lock().unwrap();
        shown.iter().any(|line| line.contains(words))
    }
}

/// Writes down every line of the status.
fn screen(daemon: &Daemon, shown: &Arc<Mutex<Vec<String>>>) -> ImmediateEffect {
    let (status, shown) = (daemon.status, Arc::clone(shown));
    ImmediateEffect::new_isomorphic(move || shown.lock().unwrap().push(status.get()))
}

/// The app after its page was loaded, with this chat open.
fn page(chat: &str) -> Daemon {
    let daemon = Daemon::dummy();
    daemon.session_id.set(Some(chat.into()));
    // A retry of the queue waits for a timer, which only a browser has.
    daemon.queue_retry_pending.set(true);
    daemon
}

fn in_outbox(daemon: &Daemon, words: &str) -> Option<Unsent> {
    daemon.outbox.messages.with_untracked(|all| {
        let message = all.iter().find(|message| message.display == words);
        message.cloned()
    })
}

/// What went out as posts, once `World::reach` has the turns: the bodies now.
fn posted() -> Value {
    CALLS.with_borrow(|calls| {
        let posts = calls.iter().filter_map(|call| match &call.what {
            What::Post(request) => Some(request.clone()),
            _ => None,
        });
        let posts: Vec<_> = posts.collect();
        assert_eq!(posts.len(), 1);
        posts[0].clone()
    })
}

fn picture(bytes: usize) -> TurnImage {
    TurnImage {
        mime_type: "image/png".into(),
        data: "A".repeat(bytes),
    }
}

/// The page dies while a message goes out, and the chat has it again afterwards.
fn sent_before_a_reload(images: &[TurnImage]) -> World {
    let mut world = World::new();
    world.send(WORDS, images);
    world.answer("health");
    world.reload();
    world
}

// The orders that the readers of the first two versions have found.

#[test]
fn a_message_that_ocean_has_stopped_goes_again_as_a_new_one() {
    let mut world = World::sending();
    world.answer("health");
    let old = posted();
    world.reach("post");
    world.stop();
    world.lose("post");
    world.answer("cancel");
    assert_eq!(world.states(), ["cancelled"]);
    assert_eq!(world.sends(), Some(false));
    assert!(world.waits_for().is_empty());

    world.try_again();
    let mut new = posted();
    assert_ne!(new["message_id"], old["message_id"]);
    new["message_id"] = old["message_id"].clone();
    assert_eq!(new, old, "nothing else is new");
    let saved = TAB.with_borrow(|tab| tab.keys().cloned().collect::<Vec<_>>());
    let id = posted()["message_id"].as_str().unwrap().to_owned();
    assert_eq!(saved, [format!("{SAVED}{id}")]);
    world.answer("post");
    world.end();
    assert_eq!(world.states(), ["cancelled", "running"]);
}

/// The model that somebody chose for the chat has to be saved when the message comes.
#[test]
fn ocean_is_prepared_before_each_try() {
    PREPARED.with_borrow_mut(Vec::clear);
    let prepared = || PREPARED.with_borrow(Vec::clone);
    let first = ("s1".to_owned(), 0);
    let mut world = World::sending();
    assert!(prepared().is_empty(), "nobody has answered yet");
    world.answer("health");
    assert_eq!(
        (world.waits_for(), prepared()),
        (vec!["post"], vec![first.clone()])
    );
    world.lose("post");
    world.end();
    let tries = prepared();
    assert!(
        tries.len() > 1 && tries.iter().all(|it| *it == first),
        "{tries:?}"
    );
}

#[test]
fn a_new_try_waits_for_the_slow_one() {
    let mut world = World::sending();
    world.answer("health");
    world.stop();
    world.try_again();
    assert_eq!(world.waits_for(), ["post"], "nothing goes out beside it");
    // Another turn holds the chat, so the first one is refused.
    world.ocean.busy.insert("s1".into());
    world.answer("post");
    assert_eq!(world.messages[WORDS].last, Last::Told, "it is in the queue");
    world.end();
    assert!(world.states().is_empty());
}

#[test]
fn a_stop_that_was_taken_back_in_time_stops_nothing() {
    let mut world = World::sending();
    world.answer("health");
    world.reach("post");
    world.stop();
    world.try_again();
    world.lose("post");
    // The try had begun before the last word, so it goes on as if nothing was said.
    assert_eq!(world.waits_for(), ["health"]);
    world.end();
    assert_eq!(world.states(), ["running"]);
}

#[test]
fn a_cancel_does_not_overtake_the_message() {
    for removed in [false, true] {
        let mut world = World::sending();
        world.answer("health");
        world.stop();
        world.try_again();
        world.stop();
        if removed {
            world.remove();
            world.lose("load");
        }
        assert_eq!(world.waits_for(), ["post"]);
        world.reach("post");
        world.lose("post");
        assert_eq!(world.waits_for(), ["cancel"]);
        world.end();
        assert_eq!(world.states(), ["cancelled"]);
    }
}

#[test]
fn a_lost_cancel_goes_again_by_itself() {
    let mut world = World::sending();
    world.answer("health");
    world.reach("post");
    world.stop();
    world.lose("post");
    world.lose("cancel");
    assert_eq!(world.waits_for(), ["pause"]);
    world.answer("pause");
    world.answer("cancel");
    assert_eq!(world.states(), ["cancelled"]);
    assert!(world.waits_for().is_empty());
    world.end();
}

#[test]
fn what_somebody_stops_elsewhere_stays_stopped() {
    for open in [true, false] {
        let mut world = World::sending();
        world.answer("health");
        world.reach("post");
        world.lose("post");
        let id = world.ocean.turns.keys().next().unwrap().clone();
        world.stop_elsewhere(&id);
        if !open {
            world.go_to("s2");
            world.answer("load");
        }
        world.answer("pause");
        world.answer("health");
        world.answer("post");
        if open {
            world.answer("load");
            assert_eq!(world.status(), WAS_STOPPED);
        } else {
            // The chat has the message and its stopped turn.
            assert!(world.waits_for().is_empty());
            world.go_to("s1");
            assert!(world.daemon.turns.get_untracked().is_empty(), "not twice");
        }
        assert_eq!(world.unsent(), None);
        world.end();
        assert_eq!(world.states(), ["cancelled"]);
    }
}

/// The answer to the message was lost, and the next try hears what became of it.
fn repeated(state: &'static str) -> World {
    let mut world = World::sending();
    world.answer("health");
    world.reach("post");
    world.lose("post");
    let id = world.ocean.turns.keys().next().unwrap().clone();
    if state == "cancelled" {
        world.stop_elsewhere(&id);
    }
    world.ocean.turns.get_mut(&id).unwrap().state = state;
    world.answer("pause");
    world.answer("health");
    world.answer("post");
    world
}

/// The chat could not be loaded after the last answer to a message.
#[test]
fn the_app_waits_for_no_turn_that_has_ended() {
    let ended_before_the_cancel = || {
        let mut world = World::sending();
        world.answer("health");
        world.reach("post");
        world.stop();
        world.lose("post");
        world.ocean.turns.values_mut().next().unwrap().state = "completed";
        world.reach("cancel");
        world.try_again();
        world.answer("cancel");
        world
    };
    let lost_pictures = || {
        let mut world = sent_before_a_reload(&[picture(SAVED_BYTES)]);
        world.try_again();
        world.answer("health");
        world.reach("post");
        let conflict = json!({ "ok": false, "status": "failed", "error": CONFLICT });
        world.answer_with("post", 409, turn_answer("x", conflict));
        world
    };
    let cases: [(&str, &dyn Fn() -> World); 5] = [
        ("stopped elsewhere", &|| repeated("cancelled")),
        ("completed", &|| repeated("completed")),
        ("failed", &|| repeated("failed")),
        ("ended before the cancel", &ended_before_the_cancel),
        ("lost pictures", &lost_pictures),
    ];
    let overtaken = "the stream loads the chat instead, and that is lost";
    for (case, world) in cases {
        for load in ["lost", "no answer", overtaken] {
            let mut world = world();
            assert!(world.daemon.streaming.get_untracked(), "{case}");
            match load {
                "lost" => world.lose("load"),
                "no answer" => world.time_is_over(),
                _ => {
                    world.stream_loads();
                    world.answer("load");
                    world.lose("load");
                    world.time_is_over();
                }
            }
            assert_eq!(world.unsent(), None, "{case}, {load}");
            assert!(!world.daemon.streaming.get_untracked(), "{case}, {load}");
        }
    }

    // One that runs can be stopped, and its end is seen.
    let mut world = repeated("running");
    world.lose("load");
    assert!(world.daemon.streaming.get_untracked());
    let id = world.ocean.turns.keys().next().cloned();
    assert_eq!(world.daemon.active_turn_id.get_untracked(), id);
}

/// When the waiting ends, the app reads the last reply aloud.
#[test]
fn the_waiting_ends_with_the_reply_and_not_before() {
    let heard_by = |world: &World| {
        let (streaming, turns) = (world.daemon.streaming, world.daemon.turns);
        let heard = Arc::new(Mutex::new(Vec::new()));
        let hears = Arc::clone(&heard);
        let reader = ImmediateEffect::new_isomorphic(move || {
            if !streaming.get() {
                let reply = turns.with_untracked(|turns| {
                    let blocks = last_reply(turns)?.blocks.first().cloned();
                    blocks.and_then(|block| match block {
                        Block::Text(text) => Some(text),
                        _ => None,
                    })
                });
                hears.lock().unwrap().push(reply);
            }
        });
        (heard, reader)
    };
    for (overtaken, loads) in [(false, true), (true, true), (false, false)] {
        let mut world = repeated("completed");
        let old = [Row::user("before"), Row::assistant("old".into())];
        world
            .daemon
            .turns
            .update(|turns| drop(turns.splice(0..0, old)));
        let (heard, _reader) = heard_by(&world);
        if overtaken {
            world.stream_loads();
            world.answer("load");
            assert!(heard.lock().unwrap().is_empty());
        }
        if loads {
            world.answer("load");
        } else {
            world.lose("load");
        }
        let reply = loads.then(|| reply_to(WORDS));
        assert_eq!(*heard.lock().unwrap(), [reply]);

        // The time for the load does not end the waiting for the next message.
        world.send("and that", &[]);
        world.answer("post");
        world.time_is_over();
        assert!(world.daemon.streaming.get_untracked());
    }
}

#[test]
fn a_turn_that_somebody_else_runs_goes_on_in_the_app() {
    let mut world = World::sending();
    world.answer("health");
    world.reach("post");
    world.lose("post");
    let id = world.ocean.turns.keys().next().unwrap().clone();
    world.stop_elsewhere(&id);
    // The stream names the turn that has begun since.
    world.daemon.active_turn_id.set(Some("theirs".into()));
    world.answer("pause");
    world.answer("health");
    world.answer("post");
    world.lose("load");
    assert_eq!(world.unsent(), None);
    assert!(world.daemon.streaming.get_untracked());
}

#[test]
fn a_restart_between_a_cancel_and_its_answer_loses_nothing() {
    for (again, states) in [
        (false, &["cancelled"][..]),
        (true, &["cancelled", "running"]),
    ] {
        let mut world = World::sending();
        world.answer("health");
        world.reach("post");
        world.stop();
        world.lose("post");
        world.reach("cancel");
        world.restart(true, true);
        assert_eq!(world.waits_for(), ["pause"]);
        world.answer("pause");
        if again {
            world.try_again();
        }
        assert_eq!(world.waits_for(), ["cancel"]);
        world.answer("cancel");
        world.end();
        assert_eq!(world.states(), states);
    }
}

// Every order of one word of the person and one answer.

#[test]
fn whatever_the_person_does_while_the_worker_waits_ends_well() {
    type Act = fn(&mut World);
    let first: [(&str, Act); 9] = [
        ("health", |_| ()),
        ("post", |world| world.answer("health")),
        ("reached post", |world| {
            world.answer("health");
            world.reach("post");
        }),
        ("pause", |world| {
            world.answer("health");
            world.reach("post");
            world.lose("post");
        }),
        ("second health", |world| {
            world.answer("health");
            world.lose("post");
            world.answer("pause");
        }),
        ("cancel", |world| {
            world.answer("health");
            world.reach("post");
            world.stop();
            world.lose("post");
        }),
        ("reached cancel", |world| {
            world.answer("health");
            world.reach("post");
            world.stop();
            world.lose("post");
            world.reach("cancel");
        }),
        ("pause after a cancel", |world| {
            world.answer("health");
            world.reach("post");
            world.stop();
            world.lose("post");
            world.lose("cancel");
        }),
        ("nothing", World::lose_all),
    ];
    let then: [(&str, Act); 8] = [
        ("stop", World::stop),
        ("try again", World::try_again),
        ("remove", |world| {
            world.stop();
            world.remove();
        }),
        ("stop and try again", |world| {
            world.stop();
            world.try_again();
        }),
        ("try again and stop", |world| {
            world.try_again();
            world.stop();
        }),
        ("reload", World::reload),
        ("reload and try again", |world| {
            world.reload();
            world.try_again();
        }),
        ("go away and back", |world| {
            world.go_to("s2");
            world.go_to("s1");
        }),
    ];
    let ocean: [(&str, Act); 4] = [
        ("runs it", |_| ()),
        ("has done it", |world| {
            for turn in world.ocean.turns.values_mut() {
                if turn.state == "running" {
                    turn.state = "completed";
                }
            }
        }),
        ("restarts", |world| world.restart(true, true)),
        ("is older", |world| world.restart(false, false)),
    ];
    for (waits, wait) in &first {
        for (does, act) in &then {
            for (has, happen) in &ocean {
                for lost in [false, true] {
                    let _case = Case(format!("{waits}, {does}, Ocean {has}, lost: {lost}"));
                    let mut world = World::sending();
                    wait(&mut world);
                    act(&mut world);
                    happen(&mut world);
                    if let Some(name) = world.waits_for().first().copied() {
                        match lost {
                            true => world.lose(name),
                            false => world.answer(name),
                        }
                    }
                    world.end();
                }
            }
        }
    }
}

/// Says which case has failed.
struct Case(String);

impl Drop for Case {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!("in the case: {}", self.0);
        }
    }
}

struct Random(u64);

impl Random {
    /// A number below `end`.
    fn below(&mut self, end: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % end as u64) as usize
    }
}

#[test]
fn a_few_thousand_random_orders_end_well() {
    for seed in 1..=4_000 {
        // A failure prints all that has happened.
        let mut case = Case(format!("seed {seed}:"));
        let mut random = Random(0x9E37_79B9_7F4A_7C15_u64.wrapping_mul(seed));
        for _ in 0..8 {
            random.below(2);
        }
        let mut world = World::new();
        world.send("m0", &[]);
        for _ in 0..random.below(80) {
            something(&mut world, &mut random, &mut case.0);
        }
        world.end();
    }
}

/// Something that the person, the network or Ocean does.
fn something(world: &mut World, random: &mut Random, log: &mut String) {
    let calls = world.waits_for();
    let turns = world.ocean.turns.iter();
    let running = turns.filter(|(_, turn)| turn.state == "running");
    let running: Vec<_> = running.map(|(id, _)| id.clone()).collect();
    let open = world.open();
    let event = loop {
        let event = random.below(20);
        let can_be = match event {
            0..=3 => world.unsent().is_some() || world.messages.len() < 4,
            9 | 10 => !running.is_empty(),
            12.. => !calls.is_empty(),
            _ => true,
        };
        if can_be {
            break event;
        }
    };
    log.push_str(&format!(
        "\n{event} in {open} with {:?} and {calls:?}",
        world.unsent()
    ));
    match event {
        0..=3 => match world.sends() {
            None => world.send(&format!("m{}", world.messages.len()), &[]),
            Some(true) => world.stop(),
            Some(false) if event == 3 => world.remove(),
            Some(false) => world.try_again(),
        },
        4 => world.go_to(if open == "s1" { "s2" } else { "s1" }),
        5 => {
            wire(&world.daemon).load(open, None);
            world.run();
        }
        6 => {
            for place in 0..calls.len() {
                if random.below(2) == 0 {
                    world.reach_at(place);
                }
            }
            world.reload();
        }
        7 => {
            world.stream_loads();
            world.come_back();
        }
        8 => {
            let resumes = random.below(2) == 0;
            let knows_ids = random.below(6) != 0;
            world.restart(resumes, knows_ids);
        }
        9 | 10 => {
            let id = &running[random.below(running.len())];
            match random.below(4) {
                0 => world.stop_elsewhere(id),
                1 => world.ocean.turns.get_mut(id).unwrap().state = "failed",
                2 => world.ocean.turns.get_mut(id).unwrap().state = "completed",
                _ if world.ocean.turns[id].chat == open => {
                    // The stream of the open chat.
                    world.daemon.hears_of(std::slice::from_ref(id), true);
                    world.run();
                }
                _ => {}
            }
        }
        11 if random.below(2) == 0 => world.time_is_over(),
        11 => {
            if !world.ocean.busy.remove(&open) {
                world.ocean.busy.insert(open);
            }
        }
        _ => {
            let place = random.below(calls.len());
            log.push_str(&format!(", call {place}"));
            match event {
                12 | 13 => world.reach_at(place),
                14..=16 => world.hand_over(place, None),
                _ => world.answer_at(place),
            }
        }
    }
}

// What is saved.

/// What a page finds in the storage of its tab, and what it does then.
#[test]
fn a_reload_goes_on_from_what_is_saved() {
    const NOTHING: &[&str] = &[];
    let all = [
        // The version before has saved the first five.
        (json!({ "stand": "Sending" }), NOTHING, Some(false)),
        (json!({ "stand": "Waiting" }), NOTHING, Some(false)),
        (json!({ "stand": "Held" }), NOTHING, Some(false)),
        (json!({ "stand": "Stopped" }), &["cancel"], Some(false)),
        (json!({ "stand": "Removed" }), &["cancel"], None),
        (
            json!({ "stand": "Sending", "stop": "No", "sent": "No" }),
            NOTHING,
            Some(false),
        ),
        (
            json!({ "stand": "Sending", "stop": "Asked" }),
            &["cancel"],
            Some(false),
        ),
        (
            json!({ "stand": "Held", "stop": "Asked" }),
            &["cancel"],
            Some(false),
        ),
        (
            json!({ "stand": "Stopped", "stop": "No", "spent": true }),
            NOTHING,
            Some(false),
        ),
        (
            json!({ "stand": "Stopped", "stop": "Due" }),
            &["cancel"],
            Some(false),
        ),
        (
            json!({ "stand": "Stopped", "stop": "Asked" }),
            &["cancel"],
            Some(false),
        ),
        (
            json!({ "stand": "Removed", "stop": "Due" }),
            &["cancel"],
            None,
        ),
        (
            json!({ "stand": "Removed", "stop": "Asked" }),
            &["cancel"],
            None,
        ),
        (json!({ "stand": "Removed", "stop": "No" }), NOTHING, None),
    ];
    for (fields, calls, rests) in all {
        for state in [None, Some("running"), Some("completed"), Some("cancelled")] {
            // Ocean does not run what it was seen to stop, or not to know.
            let nothing_runs = fields["stop"] == "No" && state == Some("running");
            if nothing_runs || (fields["spent"] == true && state == Some("completed")) {
                continue;
            }
            let _case = Case(format!("{fields} with {state:?} in Ocean"));
            let mut world = sent_before_a_reload(&[]);
            let key = TAB.with_borrow(|tab| tab.keys().next().unwrap().clone());
            let id = key.strip_prefix(SAVED).unwrap();
            let saved = storage().unwrap().get_item(&key).unwrap().unwrap();
            let mut saved: Value = serde_json::from_str(&saved).unwrap();
            let saved = saved.as_object_mut().unwrap();
            for field in ["stop", "sent", "spent", "turn"] {
                assert!(saved.remove(field).is_some());
            }
            saved.extend(fields.as_object().unwrap().clone());
            let saved = serde_json::to_string(saved).unwrap();
            storage().unwrap().set_item(&key, &saved).unwrap();
            if let Some(state) = state {
                let turn = OceanTurn {
                    words: WORDS.into(),
                    chat: "s1".into(),
                    state,
                    word: 0,
                    nameless: false,
                    stopped_elsewhere: false,
                };
                world.ocean.requests.insert(id.into());
                world.ocean.turns.insert(id.into(), turn);
            }
            world.messages.get_mut(WORDS).unwrap().last = match fields["stand"].as_str().unwrap() {
                "Stopped" => Last::Stop,
                "Removed" => Last::Remove,
                _ => Last::Hold,
            };
            world.reload();
            assert_eq!(world.waits_for(), NOTHING, "nothing goes out by itself");
            assert_eq!(world.sends(), rests);
            world.come_back();
            assert_eq!(world.waits_for(), calls);
            // Once more, with a cancel on its way.
            world.reload();
            world.end();

            // Whoever wants it then gets it once.
            world.try_again();
            world.end();
            if rests.is_some() {
                let alive = world.states();
                let alive = alive.iter().filter(|state| **state != "cancelled");
                assert_eq!(alive.count(), 1);
            }
        }
    }
}

/// A photo of many megabytes makes each save slow.
#[test]
fn a_message_is_saved_only_when_there_is_something_to_keep() {
    SAVES.set(0);
    let mut world = World::sending();
    assert_eq!(SAVES.get(), 1);
    world.answer("health");
    assert_eq!(SAVES.get(), 2, "that it goes out");
    world.lose("post");
    world.come_back();
    world.answer("health");
    world.lose("post");
    world.lose_all();
    world.come_back();
    assert_eq!(SAVES.get(), 2);
    world.stop();
    assert_eq!(SAVES.get(), 3);
    world.end();
}

/// As the version before reads it.
#[test]
fn the_version_before_can_read_what_is_saved() {
    #[derive(Debug, PartialEq, Deserialize)]
    enum Stand {
        Sending,
        Held,
        Stopped,
        Removed,
    }
    #[derive(Deserialize)]
    struct Before {
        id: String,
        session_id: String,
        body: String,
        display: String,
        pictures_lost: bool,
        stand: Stand,
    }
    let saved = || {
        let text = TAB.with_borrow(|tab| tab.values().next().unwrap().clone());
        serde_json::from_str::<Before>(&text).unwrap()
    };
    let mut world = World::sending();
    assert_eq!(saved().stand, Stand::Sending);
    world.answer("health");
    world.stop();
    assert_eq!(saved().stand, Stand::Stopped);
    world.remove();
    let last = saved();
    assert_eq!(last.stand, Stand::Removed);
    assert_eq!((&*last.session_id, &*last.display), ("s1", WORDS));
    assert!(last.body.contains(&last.id) && !last.pictures_lost);
    world.lose("post");
    world.lose("cancel");
    let mut world = sent_before_a_reload(&[]);
    world.try_again();
    world.answer("health");
    world.ocean.busy.insert("s1".into());
    world.go_to("s2");
    world.answer("post");
    assert_eq!(saved().stand, Stand::Held);
}

// One worker and Ocean, without a person.

#[test]
fn a_lost_answer_is_followed_by_the_same_bytes() {
    let mut world = World::sending();
    world.answer("health");
    let first = posted();
    world.reach("post");
    world.lose("post");
    let pause = CALLS.with_borrow(|calls| calls[0].what.clone());
    assert!(matches!(pause, What::Pause(1_000)));
    assert_eq!(world.sends(), Some(true));
    world.answer("pause");
    world.answer("health");
    assert_eq!(posted(), first);
    world.answer("post");
    assert_eq!(world.unsent(), None);
    let id = first["message_id"].as_str().unwrap();
    let authority = world.daemon.decision_authority.get_untracked();
    assert_eq!(authority[id].token, "secret");
    assert_eq!(authority[id].session_id, "s1");
    world.end();
    assert_eq!(world.states(), ["running"]);
}

#[test]
fn a_message_without_any_answer_waits_and_can_go_again() {
    let mut world = World::sending();
    let mut pauses = Vec::new();
    let mut posts = 0;
    while let Some(name) = world.waits_for().first().copied() {
        assert_eq!(world.sends(), Some(true));
        CALLS.with_borrow(|calls| match calls[0].what {
            What::Pause(ms) => pauses.push(ms),
            What::Post(_) => posts += 1,
            _ => {}
        });
        match name {
            "health" => world.answer(name),
            _ => world.lose(name),
        }
    }
    assert_eq!(pauses, PAUSES_MS);
    assert_eq!(posts, PAUSES_MS.len() + 1);
    assert_eq!(world.sends(), Some(false));
    assert!(!world.daemon.streaming.get_untracked());

    // What the person writes meanwhile is a message of its own, behind this one.
    assert!(world.daemon.session_is_busy());

    world.come_back();
    assert_eq!(world.sends(), Some(true));
    assert!(world.daemon.streaming.get_untracked());
    world.end();
    assert_eq!(world.states(), ["running"]);
}

#[test]
fn a_connection_that_is_back_before_a_try_has_failed_counts() {
    let mut world = World::sending();
    for _ in PAUSES_MS {
        world.lose("health");
        world.answer("pause");
    }
    world.come_back();
    world.lose("health");
    assert_eq!(world.waits_for(), ["health"], "at once, and not the end");
}

#[test]
fn a_word_of_the_person_ends_a_pause() {
    let mut world = World::sending();
    world.answer("health");
    world.lose("post");
    assert_eq!(world.waits_for(), ["pause"]);
    world.stop();
    assert_eq!(world.waits_for(), ["cancel"]);
}

#[test]
fn one_message_does_not_wait_for_another() {
    let mut world = World::sending();
    world.answer("health");
    world.stop();
    world.go_to("s2");
    world.lose("load");
    world.send("and that", &[]);
    assert_eq!(world.waits_for(), ["post", "post"]);
    world.answer_at(1);
    assert_eq!(world.messages["and that"].last, Last::Arrived);
    assert_eq!(world.waits_for(), ["post"]);
    world.end();
}

#[test]
fn a_stop_after_the_message_has_arrived_reaches_its_turn() {
    // The answer names the turn, or the stream of the chat does.
    for answered in [true, false] {
        let mut world = World::sending();
        world.answer("health");
        world.reach("post");
        world.stop();
        if answered {
            world.answer("post");
        } else {
            let id = posted()["message_id"].as_str().unwrap().to_owned();
            world.daemon.hears_of(&[id], true);
            world.lose("post");
        }
        // It is part of the chat now, and only the stop is left.
        assert_eq!(world.unsent(), None);
        world.lose("cancel");
        world.reload();
        assert_eq!(world.states(), ["running"]);
        world.end();
        assert_eq!(world.states(), ["cancelled"]);
    }
}

#[test]
fn a_turn_that_starts_after_the_answer_to_the_cancel_is_stopped() {
    let mut world = World::sending();
    world.answer("health");
    world.stop();
    let request = What::Post(posted());
    world.lose("post");
    world.reach("cancel");
    // The message was still on its way, and the stream is faster than the answer.
    world.ocean.take(&request, 0);
    let id = world.ocean.turns.keys().next().unwrap().clone();
    world.daemon.hears_of(&[id], true);
    world.answer("cancel");
    world.end();
    assert_eq!(world.states(), ["cancelled"]);
}

#[test]
fn a_chat_that_names_the_stopped_turn_does_not_take_the_new_try() {
    let mut world = World::sending();
    world.answer("health");
    world.reach("post");
    let id = posted()["message_id"].as_str().unwrap().to_owned();
    world.stop();
    world.lose("post");
    world.reach("cancel");
    world.try_again();
    for runs in [true, false] {
        world.daemon.hears_of(std::slice::from_ref(&id), runs);
        assert_eq!(world.sends(), Some(true));
    }
    world.answer("cancel");
    world.end();
    assert_eq!(world.states(), ["cancelled", "running"]);
}

#[test]
fn work_that_has_ended_before_the_stop_is_in_the_chat() {
    for again in [false, true] {
        let mut world = World::sending();
        world.answer("health");
        world.reach("post");
        world.stop();
        world.lose("post");
        for turn in world.ocean.turns.values_mut() {
            turn.state = "completed";
        }
        world.reach("cancel");
        if again {
            world.try_again();
        }
        world.answer("cancel");
        assert_eq!(world.unsent(), None);
        assert_eq!(world.waits_for(), ["load"]);
        world.end();
        assert_eq!(world.states(), ["completed"]);
    }
}

/// The end of an older turn takes `streaming` with it while the next message goes out.
#[test]
fn a_message_on_its_way_can_be_stopped_whatever_the_turn_before_does() {
    let mut world = World::sending();
    world.answer("health");
    world.reach("post");
    world.stop();
    world.lose("post");
    for turn in world.ocean.turns.values_mut() {
        turn.state = "completed";
    }
    world.remove();
    world.send("and that", &[]);
    world.answer("cancel");
    world.lose("load");
    world.lose("load");
    assert_eq!(world.sends(), Some(true));
    assert!(!world.daemon.streaming.get_untracked());
    assert!(world.daemon.can_stop());
    world.stop();
    assert!(!world.daemon.can_stop());
    world.end();
}

#[test]
fn a_message_that_never_went_out_is_removed_without_ocean() {
    let mut world = World::sending();
    world.stop();
    world.remove();
    world.lose("load");
    world.lose("health");
    assert!(world.waits_for().is_empty());
    world.end();
    assert!(world.ocean.turns.is_empty());
}

// An Ocean that knows no ids.

#[test]
fn an_ocean_that_knows_no_ids_gets_a_message_once_and_without_one() {
    for (health, once) in [
        (json!({ "ok": true }), Some(false)),
        (json!({ "session_messages": 0 }), Some(false)),
        (json!({ "session_messages": 4 }), Some(false)),
        (json!({ "session_messages": 5 }), Some(true)),
        // Nobody asked Ocean itself.
        (json!({ "session_messages": null }), None),
        (json!("Sign in"), None),
    ] {
        assert_eq!(starts_once(&health), once, "{health}");
    }

    let mut world = World::new();
    world.ocean.knows_ids = false;
    world.send(WORDS, &[]);
    world.answer("health");
    assert_eq!(posted().get("message_id"), None);
    assert_eq!(posted()["prompt"], WORDS);
    world.reach("post");
    world.lose("post");
    assert_eq!(world.unsent(), None);
    assert!(world.has_shown("turn failed"));
    world.end();
}

#[test]
fn a_lost_answer_of_an_older_ocean_is_an_error_after_a_stop_too() {
    // Also if the page was loaded again and a newer Ocean runs then.
    for newer in [false, true] {
        let mut world = World::new();
        world.ocean.knows_ids = false;
        world.send(WORDS, &[]);
        world.answer("health");
        world.reach("post");
        world.stop();
        world.lose("post");
        assert_eq!(world.sends(), Some(false));
        if newer {
            world.reload();
            world.restart(false, true);
        }
        world.try_again();
        world.answer("health");
        assert!(world.waits_for().is_empty());
        let detail = world.daemon.status_detail.get_untracked();
        assert!(detail.is_some_and(|(_, detail)| detail.contains(CANNOT_TELL)));
        world.end();
    }
}

#[test]
fn a_stop_reaches_the_turn_of_an_older_ocean_that_has_answered() {
    let mut world = World::new();
    world.ocean.knows_ids = false;
    world.send(WORDS, &[]);
    world.answer("health");
    world.stop();
    world.remove();
    world.lose("load");
    world.answer("post");
    world.answer("cancel");
    assert_eq!(world.states(), ["cancelled"]);
    world.end();
}

#[test]
fn nothing_is_repeated_to_an_older_ocean_that_took_over() {
    let mut world = World::sending();
    world.answer("health");
    world.reach("post");
    world.restart(false, false);
    world.answer("pause");
    world.answer("health");
    assert!(world.waits_for().is_empty());
    assert!(world.has_shown("turn failed"));
    world.end();
    assert_eq!(world.states(), ["failed"]);
}

#[test]
fn a_message_waits_for_an_ocean_that_is_starting() {
    // The proxy is there before the daemon behind it is.
    let down = json!({ "ok": true, "session_messages": null });
    let mut world = World::sending();
    world.answer_with("health", 200, down);
    assert_eq!(world.waits_for(), ["pause"]);
    world.answer("pause");
    world.answer("health");
    assert!(posted().get("message_id").is_some());
}

// Refusals.

#[test]
fn a_conflict_is_shown_and_ends_it() {
    let images = [picture(8)];
    let mut world = World::new();
    world.send(WORDS, &images);
    world.answer("health");
    let conflict = json!({ "ok": false, "status": "failed", "error": CONFLICT });
    world.answer_with("post", 409, turn_answer("x", conflict));
    assert_eq!(world.unsent(), None);
    assert!(!world.daemon.streaming.get_untracked());
    assert!(world.has_shown(CONFLICT));
    // The words and the pictures are still there.
    assert_eq!(world.daemon.turns.get_untracked().len(), 2);
    assert_eq!(world.daemon.pending_images.get_untracked(), images);
}

#[test]
fn a_refusal_in_another_chat_waits_there() {
    let mut world = World::sending();
    world.answer("health");
    world.go_to("s2");
    world.lose("load");
    assert_eq!(world.unsent(), None);
    world.ocean.busy.insert("s1".into());
    world.answer("post");
    assert!(
        world.daemon.turns.get_untracked().is_empty(),
        "nothing is shown here"
    );
    // Its chat shows it before Ocean says anything.
    world.go_to("s1");
    assert_eq!(world.sends(), Some(false));
    assert_eq!(world.daemon.turns.get_untracked().len(), 1);
    assert!(!world.daemon.streaming.get_untracked());
    world.end();
}

#[test]
fn a_refusal_after_a_stop_is_not_shown() {
    let mut world = World::sending();
    world.answer("health");
    world.stop();
    world.ocean.busy.insert("s1".into());
    world.answer("post");
    assert_eq!(world.sends(), Some(false));
    assert!(world.waits_for().is_empty(), "there is nothing to stop");
    assert!(world.daemon.queued_prompts.get_untracked().is_empty());
    world.end();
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
    let refusal =
        |error: &str| turn_answer("x", json!({ "ok": false, "error": error })).to_string();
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
fn only_ocean_answers_a_cancel() {
    let says = |ok: bool, state: &str, message: &str| {
        let answer = json!({ "ok": ok, "request_id": "x", "state": state, "message": message });
        read_cancel(200, &answer.to_string())
    };
    assert_eq!(says(true, "cancelling", ""), Some(Cancelled::Stopped));
    assert_eq!(says(false, "cancelled", ""), Some(Cancelled::Stopped));
    assert_eq!(says(false, "completed", ""), Some(Cancelled::Ended));
    let ended = "request is already terminal (Errored); cancel ignored";
    assert_eq!(says(false, "errored", ended), Some(Cancelled::Ended));
    let unknown = "request not found";
    assert_eq!(says(false, "errored", unknown), Some(Cancelled::Unknown));
    for (status, text) in [
        (200, "<html>Sign in</html>"),
        (200, r#"{"ok":false,"error":"daemon unreachable"}"#),
        (502, r#"{"ok":true,"state":"cancelling"}"#),
    ] {
        assert_eq!(read_cancel(status, text), None, "{status} {text}");
    }
}

// Pictures and ids.

#[test]
fn pictures_that_are_too_large_to_save_are_left_out_and_missed() {
    // Before the reload Ocean has stopped the message, or has not got it.
    for stopped in [true, false] {
        let mut world = World::new();
        world.send(WORDS, &[picture(SAVED_BYTES)]);
        world.answer("health");
        if stopped {
            world.reach("post");
        }
        world.stop();
        world.lose("post");
        world.answer("cancel");
        if stopped {
            // The new id does not hide it.
            world.try_again();
            assert_eq!(posted()["images"][0]["data"], "A".repeat(SAVED_BYTES));
        }
        let saved = TAB.with_borrow(|tab| tab.values().next().unwrap().clone());
        assert!(saved.len() < 1_000);
        world.reload();
        assert!(world.unsent().unwrap().pictures_lost);
        world.try_again();
        world.answer("health");
        assert_eq!(posted().get("images"), None);
        world.end();
    }

    // Ocean has got it with its pictures.
    let mut world = sent_before_a_reload(&[picture(SAVED_BYTES)]);
    world.try_again();
    world.answer("health");
    let conflict = json!({ "ok": false, "status": "failed", "error": CONFLICT });
    world.reach("post");
    world.answer_with("post", 409, turn_answer("x", conflict));
    world.answer("load");
    assert_eq!(world.status(), IS_THERE);

    let long = Unsent::new(
        new_id(),
        "s1".into(),
        "x".repeat(SAVED_BYTES),
        "x".into(),
        false,
    );
    assert!(long.to_save().is_none());
}

#[test]
fn a_reload_keeps_the_pictures_of_a_message() {
    let images = [picture(1_000)];
    let mut world = sent_before_a_reload(&images);
    assert_eq!(world.sends(), Some(false));
    assert_eq!(world.daemon.outbox.any_chat().as_deref(), Some("s1"));
    // Ocean may have it, so the first question is who answers now.
    world.daemon.outbox.starts_once.set(Some(true));
    world.try_again();
    assert_eq!(world.waits_for(), ["health"]);
    world.answer("health");
    assert_eq!(posted()["images"], json!(images));
    world.end();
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
