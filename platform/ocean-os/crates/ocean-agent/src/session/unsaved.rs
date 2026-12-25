//! What a turn has said and shown that its session does not hold yet: the message that
//! starts it, until a request is built from it, and the reply under way, until its
//! round is complete. A turn that ends before that, however it ends, leaves both in the
//! chat.
//!
//! The message becomes a row, like any other, only if nothing keeps it from a model: its
//! hooks have let it through, and the chat stays on its owner's computers if it must.
//! Otherwise people see it in the chat and no request ever holds it.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use ocean_core::PromptImage;
use ocean_protocol::{
    now_ms, AssistantMessage, Content, Message, Model, NativeRun, NativeRunLog, StopReason, Usage,
};

use super::{strip_surface_flag, strip_surface_switch_notice, Session};
use crate::{
    build_user_message, keep_hook_lines, step_hooks::StepHooks, user_content, AgentRuntime,
    PromptControl, PromptRequest, SessionOperationLease,
};

/// How much of the end of a reply is kept. Later requests hold it.
const KEPT_CHARS: usize = 16_000;
const CUT_OFF: &str = "[This reply was cut off before it finished.]";

#[derive(Debug, Default)]
pub(crate) struct Unsaved {
    /// The turn goes on with the request of an earlier one.
    is_request_saved: bool,
    images: Option<Vec<PromptImage>>,
    title: Option<String>,
    hooks: Option<Arc<StepHooks>>,
    /// Set once a model may get the message: whether the chat then stays on its owner's
    /// computers.
    for_models: Option<bool>,
    reply: Reply,
    /// Of the native CLI that writes the reply. It is filled beside the events of the turn, so
    /// it can be ahead of them.
    native_run: NativeRunLog,
}

#[derive(Debug, Default)]
struct Reply {
    /// Who writes it. Set by every round.
    model: Option<Model>,
    text: String,
    /// What the round showed before it was asked again.
    before: String,
    /// What a native CLI reported so far.
    usage: Usage,
}

/// The [`Unsaved`] of the turn under a lease, also after its future is gone.
#[derive(Clone, Debug, Default)]
pub(crate) struct UnsavedTurn(Arc<Mutex<Unsaved>>);

impl UnsavedTurn {
    fn lock(&self) -> MutexGuard<'_, Unsaved> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn begin(&self, request: &PromptRequest, control: &PromptControl) {
        *self.lock() = Unsaved {
            is_request_saved: control.goes_on_after.is_some(),
            images: request.images.clone(),
            title: control.display_title.clone(),
            ..Unsaved::default()
        };
    }

    pub(crate) fn has_hooks(&self, hooks: Option<Arc<StepHooks>>) {
        self.lock().hooks = hooks;
    }

    /// Nothing keeps the message from a model any more.
    pub(crate) fn may_go_to_models(&self, local_only: bool) {
        self.lock().for_models = Some(local_only);
    }

    pub(crate) fn round_starts(&self, model: &Model) {
        self.lock().reply = Reply {
            model: Some(model.clone()),
            ..Reply::default()
        };
    }

    pub(crate) fn shows(&self, text: &str) {
        self.lock().reply.text.push_str(text);
    }

    /// The round is asked again and starts over.
    pub(crate) fn round_is_repeated(&self) {
        let reply = &mut self.lock().reply;
        let text = std::mem::take(&mut reply.text);
        if !text.trim().is_empty() {
            reply.before = text;
        }
    }

    pub(crate) fn used(&self, usage: &Usage) {
        self.lock().reply.usage = usage.clone();
    }

    /// Where an attempt at the turn writes down what its native CLI does.
    pub(crate) fn native_run(&self) -> NativeRunLog {
        let log = NativeRunLog::default();
        self.lock().native_run = log.clone();
        log
    }

    /// The session has all rows so far, `rows` as the newest.
    pub(crate) fn is_saved(&self, rows: &[Message]) {
        self.forget_reply();
        self.lock().native_run.forget_saved(rows);
    }

    /// The text must not be kept.
    pub(crate) fn forget_reply(&self) {
        let reply = &mut self.lock().reply;
        reply.text.clear();
        reply.before.clear();
    }

    pub(crate) fn take(&self) -> Unsaved {
        std::mem::take(&mut self.lock())
    }
}

impl Reply {
    /// The end of the text as an answer of its own, with what a native CLI did for it. It
    /// has no thinking, because its signature is missing, and no tool call, because
    /// nothing answered it.
    fn into_row(self, native_run: Option<Box<NativeRun>>) -> Option<Message> {
        let native_run = native_run.filter(|run| !run.steps.is_empty());
        let text = [&self.text, &self.before]
            .map(|text| text.trim())
            .into_iter()
            .find(|text| !text.is_empty());
        let text = match text {
            Some(text) => {
                let start = text.char_indices().rev().nth(KEPT_CHARS - 1);
                let end = &text[start.map_or(0, |(start, _)| start)..];
                format!("{end}\n\n{CUT_OFF}")
            }
            None if native_run.is_some() => CUT_OFF.into(),
            None => return None,
        };
        let model = self.model?;
        Some(Message::Assistant(AssistantMessage {
            content: vec![Content::text(text)],
            api: model.api,
            provider: model.provider,
            model: model.id,
            usage: self.usage,
            stop_reason: StopReason::Error,
            error_message: None,
            native_run,
            timestamp: now_ms(),
        }))
    }
}

impl Session {
    /// Keep what the latest turn, which has ended, did not save itself.
    pub(crate) fn keep_unsaved(&mut self, unsaved: Unsaved) {
        let turn = self.durable_turn.as_ref();
        let request = turn
            .filter(|turn| turn.accepted_user_boundary.is_none() && !unsaved.is_request_saved)
            // Nobody wrote it, and the next wake says why it comes.
            .filter(|turn| !turn.is_wake())
            .map(|turn| turn.prompt.clone())
            .filter(|prompt| !prompt.trim().is_empty());
        if let Some(prompt) = request {
            let images = unsaved.images.as_deref();
            if let Some(local_only) = unsaved.for_models {
                let hooks = unsaved.hooks.as_ref();
                let told = hooks.map(|hooks| hooks.take_context()).unwrap_or_default();
                let message = build_user_message(told + &prompt, images);
                self.messages.push(message);
                self.local_only = Some(local_only);
                self.mark_request_accepted();
                if let Some(title) = &unsaved.title {
                    self.ensure_title(title);
                }
            } else {
                self.add_unsent(user_content(prompt, images));
            }
        }
        let native_run = unsaved.native_run.read();
        self.messages.extend(unsaved.reply.into_row(native_run));
        keep_hook_lines(self, unsaved.hooks.as_deref());
    }

    /// Whether no request was ever built from the rows of this chat. A request puts the
    /// flag of the client in front of its message.
    pub(crate) fn is_unasked(&self) -> bool {
        self.messages.iter().all(|message| {
            let Message::User { content, .. } = message else {
                return false;
            };
            let text = content.first().and_then(Content::as_text);
            let text = text.unwrap_or_default();
            strip_surface_flag(strip_surface_switch_notice(text)) == text
        })
    }
}

impl AgentRuntime {
    /// A turn that asked for `asked` cannot start. Without a hook that would have to look
    /// at its message, a later turn of the chat may send it.
    pub(crate) fn keep_for_models(
        &self,
        lease: &SessionOperationLease,
        control: &PromptControl,
        asked: &ocean_providers::ModelSelection,
    ) {
        let hooks = control.hooks.as_ref();
        if hooks.is_some_and(|hooks| hooks.look_at_messages()) {
            return;
        }
        // One that cannot be read gets no message either.
        if let Ok(session) = super::load_resumable(&self.config_dir, lease.id) {
            let local_only = control.stays_local(session.as_ref(), asked);
            lease.unsaved.may_go_to_models(local_only);
        }
    }
}
