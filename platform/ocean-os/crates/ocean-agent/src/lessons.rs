//! What a job learned, and what becomes of its work. Both wait for the owner: only the
//! owner's word that the work was merged lets other chats have the lessons.

use std::path::Path;

use ocean_core::SessionId;
use ocean_memory::{lessons_in, NoteReach, NoteSource};
use ocean_protocol::{Content, Message, RUNTIME_NOTE_PREFIX};
use ocean_spawn::folder::ask_one;
use serde::{Deserialize, Serialize};

use crate::{
    notes::{unix_secs, Files},
    session::{self, Session},
    undo::is_factory,
    AgentRuntime, SessionOperationLease,
};

/// What every note of [`WorkOutcome::news`] begins with.
const NEWS: &str = "The work of this chat was ";
const MAX_URL: usize = 500;

/// What became of the work of a job.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkOutcome {
    pub session_id: SessionId,
    pub result: WorkResult,
    /// Where to read about it.
    pub url: Option<String>,
    /// The commit that the work became, or that took it back.
    pub commit: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkResult {
    Merged,
    Dropped,
    /// Merged first, and then taken back.
    Reverted,
}

/// What a [`WorkOutcome`] changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Settled {
    /// So many lessons of the job can other chats use now.
    pub lessons: usize,
    /// Whether the job's chat is still there and knows of it.
    pub chat: bool,
}

impl WorkOutcome {
    /// Whether the address is one and the commit is one. A model reads both.
    pub fn is_valid(&self) -> bool {
        let is_address = |url: &String| {
            ["https://", "http://"]
                .iter()
                .any(|scheme| url.starts_with(scheme))
                && url.len() <= MAX_URL
                && url.chars().all(|char| char.is_ascii_graphic())
        };
        let is_commit = |commit: &String| {
            (7..=64).contains(&commit.len()) && commit.chars().all(|char| char.is_ascii_hexdigit())
        };
        self.url.as_ref().is_none_or(is_address) && self.commit.as_ref().is_none_or(is_commit)
    }

    fn news(&self) -> Message {
        let mut news = NEWS.to_owned();
        news += match self.result {
            WorkResult::Merged => "merged",
            WorkResult::Dropped => "not merged, and nobody goes on with it",
            WorkResult::Reverted => "merged and later taken back",
        };
        let commit = self.commit.iter().map(|commit| format!("commit {commit}"));
        let named: Vec<_> = commit.chain(self.url.clone()).collect();
        if !named.is_empty() {
            news += &format!(" ({})", named.join(", "));
        }
        Message::runtime_note(&(news + ". This is news and not a task."))
    }
}

impl AgentRuntime {
    /// Keep the lessons that a job's last message names, until somebody says what
    /// became of its work.
    pub(crate) async fn keep_lessons(
        &self,
        session: &Session,
        cwd: &str,
        reach: Option<NoteReach>,
    ) {
        let Some(store) = self.memory_factory.as_ref() else {
            return;
        };
        let (Some(root), true) = (session.workspace_root.clone(), is_factory(session, cwd)) else {
            return;
        };
        let said = crate::last_assistant_text(&session.messages).unwrap_or_default();
        let lessons: Vec<_> = lessons_in(&said).map(str::to_owned).collect();
        if lessons.is_empty() {
            return;
        }
        let Some(reach) = reach else {
            tracing::warn!(session_id = %session.id, "the lessons of a job are lost, because it had no saved notes");
            return;
        };
        let source = NoteSource {
            client: session.client_type.clone(),
            ..session.id.into()
        };
        // The disk of the job may not answer, so ask it before the store is taken.
        let texts = lessons.clone();
        let look = move |root: &Path| -> Vec<_> {
            let files = Files::of(root);
            texts.iter().map(|text| files.named_in(text)).collect()
        };
        let files = tokio::task::spawn_blocking(move || ask_one(Path::new(&root), look)).await;
        let files = files.ok().and_then(Result::ok);
        let files = files.unwrap_or_else(|| vec![Vec::new(); lessons.len()]);
        let lessons = lessons.into_iter().zip(files).collect();
        let kept = store
            .with_store(move |store| store.keep_lessons(&reach, lessons, &source, unix_secs()));
        if let Err(error) = kept.await {
            tracing::warn!(session_id = %session.id, %error, "the lessons of a job are lost");
        }
    }

    /// Offer the lessons of a job to other chats, or take them away, and tell its own
    /// chat why. The same outcome again changes nothing. Waits for the disk.
    pub fn settle_work(
        &self,
        lease: &SessionOperationLease,
        outcome: &WorkOutcome,
    ) -> anyhow::Result<Settled> {
        let lessons = self.note_store()?.lock().settle_lessons(
            lease.id,
            outcome.result == WorkResult::Merged,
            outcome.url.as_deref(),
            outcome.commit.as_deref(),
            unix_secs(),
        )?;
        let session = session::load_resumable(&self.config_dir, lease.id)?;
        // One without a message has done no work.
        let session = session.filter(|session| !session.messages.is_empty());
        let chat = session.is_some();
        if let Some(mut session) = session {
            let news = outcome.news();
            let last = session.messages.iter().rev().find(|row| is_news(row));
            if last.map(text_of) != Some(text_of(&news)) {
                session.messages.push(news);
                session::save(&self.config_dir, &session)?;
            }
        }
        Ok(Settled { lessons, chat })
    }
}

fn is_news(message: &Message) -> bool {
    let news = text_of(message).strip_prefix(RUNTIME_NOTE_PREFIX);
    message.is_runtime_note() && news.is_some_and(|news| news.starts_with(NEWS))
}

fn text_of(message: &Message) -> &str {
    let Message::User { content, .. } = message else {
        return "";
    };
    let text = content.first().and_then(Content::as_text);
    text.unwrap_or_default()
}
