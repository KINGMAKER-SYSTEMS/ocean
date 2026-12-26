//! One conversation that a native CLI goes on with, instead of the whole chat again.
//!
//! Ocean's chat stays the authority. Ocean keeps the program's name for the conversation
//! and a hash of all that the program knows from it: route, folder, instructions, and
//! every message as it was sent. Only if the chat still begins with exactly that does the
//! next run get the new messages alone. So a program never goes on with a text that is
//! gone from the chat, or with instructions that have changed.
//!
//! There is one [`NativeConversation`] for a chat, and a run takes it before it starts.
//! Only a run that says that it is done leaves one again: what a program remembers of a
//! run that failed or was stopped is unknown. It is kept in memory alone. A copy of the
//! chat that is put back later would otherwise bring back an old name and an old hash, and
//! the program has gone on since.

use std::{
    path::Path,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use ocean_providers::NativeAbilities;
use serde_json::json;
use sha2::{Digest, Sha256};

use super::native_prompt::lean;
use crate::{
    native_run::{tell_model, NativeRunEnd},
    AssistantMessage, Context, Message, Model,
};

/// Stands where the instructions of a new conversation are.
const GOES_ON: &str = "This conversation goes on, and the instructions from its start still \
                       hold. The messages here are new.";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeConversation {
    /// What the program calls it.
    pub(super) id: String,
    /// How many messages of the chat it has, its own last answer included.
    messages: usize,
    /// The hash of them, and of what they were sent with.
    seen: String,
    /// How many of them it got only in part, and how many not at all.
    shortened_messages: usize,
    removed_messages: usize,
}

/// Where the runs of a turn find the conversation of their chat and leave it.
#[derive(Debug, Clone, Default)]
pub struct NativeConversationSlot(Arc<Mutex<Option<NativeConversation>>>);

impl NativeConversationSlot {
    pub fn new(conversation: Option<NativeConversation>) -> Self {
        Self(Arc::new(Mutex::new(conversation)))
    }

    pub fn take(&self) -> Option<NativeConversation> {
        self.lock().take()
    }

    fn lock(&self) -> MutexGuard<'_, Option<NativeConversation>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// What one run does with the conversation of its chat.
#[derive(Clone)]
pub(super) struct Conversation {
    slot: NativeConversationSlot,
    /// What the program knows once it has read all that this run sends.
    seen: Seen,
    /// The conversation that the run goes on with, and the option for it.
    held: Option<(&'static str, NativeConversation)>,
}

impl Conversation {
    /// `None` for a program that Ocean always starts afresh.
    pub(super) fn open(
        slot: &NativeConversationSlot,
        model: &Model,
        cwd: &Path,
        context: &Context,
        abilities: Option<&NativeAbilities>,
    ) -> Option<Self> {
        let held = slot.take();
        let option = match &*model.provider {
            "grok" => "--resume",
            "antigravity" => "--conversation",
            _ => return None,
        };
        let mut seen = Seen::of(model, cwd, context.system_prompt.as_deref());
        let mut is_unchanged = false;
        for message in &context.messages {
            is_unchanged |= held.as_ref().is_some_and(|held| seen.matches(held));
            seen.add(message);
        }
        let can_go_on = is_unchanged && abilities.is_some_and(|installed| installed.names(option));
        Some(Self {
            slot: slot.clone(),
            seen,
            held: held.filter(|_| can_go_on).map(|held| (option, held)),
        })
    }

    pub(super) fn goes_on(&self) -> bool {
        self.held.is_some()
    }

    /// The same run in a new conversation.
    pub(super) fn begins_anew(self) -> Self {
        Self { held: None, ..self }
    }

    pub(super) fn arguments(&self) -> Option<[&str; 2]> {
        let (option, held) = self.held.as_ref()?;
        Some([option, &held.id])
    }

    /// What the program does not know yet, if it knows the rest.
    pub(super) fn news(&self, context: &Context) -> Option<Context> {
        let (_, held) = self.held.as_ref()?;
        Some(Context {
            system_prompt: Some(GOES_ON.into()),
            messages: context.messages[held.messages..].to_vec(),
            ..Context::default()
        })
    }

    /// How many older messages the program has only in part, and how many not at all.
    pub(super) fn missing(&self) -> (usize, usize) {
        self.held.as_ref().map_or((0, 0), |(_, held)| {
            (held.shortened_messages, held.removed_messages)
        })
    }

    /// Whether the program named another conversation than the one it was asked for.
    pub(super) fn is_another(&self, id: &str) -> bool {
        self.held.as_ref().is_some_and(|(_, held)| held.id != id)
    }

    /// Leaves the conversation for the next run, unless its program might not know all
    /// that the chat has.
    pub(super) fn ends(mut self, id: Option<&str>, answer: &AssistantMessage) {
        let Some(id) = id.filter(|id| is_name(id) && !self.is_another(id)) else {
            return;
        };
        let run = answer.native_run.as_deref();
        let Some(run) = run.filter(|run| run.end == NativeRunEnd::Finished && !run.too_long) else {
            return;
        };
        let mut answer = answer.clone();
        tell_model(&mut answer);
        self.seen.add(&Message::Assistant(answer));
        *self.slot.lock() = Some(NativeConversation {
            id: id.to_owned(),
            messages: self.seen.messages,
            seen: self.seen.hash(),
            shortened_messages: run.shortened_messages,
            removed_messages: run.removed_messages,
        });
    }
}

/// It becomes an argument of the program, so it must not look like an option.
fn is_name(id: &str) -> bool {
    id.len() <= 128
        && id.starts_with(|c: char| c.is_ascii_alphanumeric())
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_".contains(c))
}

/// Hashes what a program is told. Each part is one line of JSON, so no two texts can
/// stand for each other.
#[derive(Clone)]
struct Seen {
    hash: Sha256,
    messages: usize,
}

impl Seen {
    fn of(model: &Model, cwd: &Path, system: Option<&str>) -> Self {
        let mut hash = Sha256::new();
        hash.update(json!([model.provider, model.id, cwd, system]).to_string());
        Self { hash, messages: 0 }
    }

    fn add(&mut self, message: &Message) {
        self.hash.update(format!("\n{}", lean(message)));
        self.messages += 1;
    }

    fn matches(&self, held: &NativeConversation) -> bool {
        self.messages == held.messages && self.hash() == held.seen
    }

    fn hash(&self) -> String {
        format!("{:x}", self.hash.clone().finalize())
    }
}
