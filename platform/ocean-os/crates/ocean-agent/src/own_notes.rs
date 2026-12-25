//! The saved notes as their owner uses them: looking through all of them, adding one
//! and forgetting one. All of it waits for the disk.

use std::{collections::HashMap, path::Path};

use anyhow::Context;
use ocean_core::{NoteAnswer, NoteResult, SavedNote};
use ocean_memory::{ListedNote, MemoryId, MemoryKind, NoteSource, Retained, SessionMemoryScope};
use uuid::Uuid;

use crate::{
    git_project::FolderError,
    memory_tools::MemoryToolsFactory,
    notes::{unix_secs, words, NoteChat},
    session::workspace_root,
    AgentRuntime,
};

/// A project that is gone, or that a repository was before it got another address.
const EARLIER: &str = "an earlier project";

impl AgentRuntime {
    /// The owner's own notes and those of all projects: the ones that fit `question`
    /// best, or the newest.
    pub fn list_memories(&self, question: &str, limit: usize) -> anyhow::Result<Vec<SavedNote>> {
        let notes = self.note_store()?;
        let notes = notes.lock().list_notes(&words(question), limit)?;
        self.with_projects(notes)
    }

    /// Save a note for the project of `folder`, or without one for all projects. The
    /// error of a refused text is a `MemoryError`, and that of a folder a [`FolderError`].
    pub fn save_memory(&self, text: &str, folder: Option<&Path>) -> anyhow::Result<NoteAnswer> {
        let project = match folder {
            Some(folder) => {
                // The note of a mistyped folder would count everywhere.
                anyhow::ensure!(folder.is_absolute(), FolderError::NotFound);
                let folder = folder.to_string_lossy();
                self.folder(&folder)?;
                self.project_of_notes(&folder)?
            }
            None => None,
        };
        let root = folder.filter(|_| project.is_some()).map(workspace_root);
        let chat = NoteChat {
            session_id: Uuid::nil(),
            client: None,
            root: root.map(|root| root.to_string_lossy().into_owned()),
            disk: self.git_projects.clone(),
        };
        let source = NoteSource {
            client: None,
            ..chat.source(text)
        };

        let mut store = self.note_store()?.lock();
        let reach = match project {
            Some(project) => project.reach(&mut store)?,
            None => SessionMemoryScope::Operator.into(),
        };
        let kind = MemoryKind::Fact;
        let retained = store.retain_note(&reach, false, text, kind, source, unix_secs())?;
        let (result, fact) = match retained {
            Retained::New(fact) => (NoteResult::Saved, fact),
            Retained::Known(fact) => (NoteResult::Known, fact),
            Retained::Similar(fact) => (NoteResult::Similar, fact),
        };
        let note = store.listed_note(&fact.id)?;
        drop(store);
        let memory = self.with_projects(note.into_iter().collect())?.pop();
        Ok(NoteAnswer {
            result,
            memory: memory.context("the note is gone again")?,
        })
    }

    /// Forget one of [`Self::list_memories`], unless its text has changed since. The
    /// error is a `MemoryError` then.
    pub fn forget_memory(&self, id: String, revision: u64) -> anyhow::Result<()> {
        let mut store = self.note_store()?.lock();
        Ok(store.forget_listed(&MemoryId(id), revision, unix_secs())?)
    }

    pub(crate) fn note_store(&self) -> anyhow::Result<&MemoryToolsFactory> {
        let store = self.memory_factory.as_ref();
        store.context("the store of saved notes did not open")
    }

    fn with_projects(&self, notes: Vec<ListedNote>) -> anyhow::Result<Vec<SavedNote>> {
        let mut names: HashMap<Uuid, String> = HashMap::new();
        if notes.iter().any(|note| note.project.is_some()) {
            let listed = self.list_projects_page(None, Some(usize::MAX))?.items;
            let all = self.git_projects.seen().into_iter().chain(listed);
            names.extend(all.map(|project| (project.id, project.name)));
        }
        let name = |id: Uuid| {
            names
                .get(&id)
                .cloned()
                .unwrap_or_else(|| EARLIER.to_owned())
        };
        Ok(notes
            .into_iter()
            .map(|note| SavedNote {
                id: note.id.0,
                revision: note.revision,
                kind: note.kind.as_str().to_owned(),
                text: note.text,
                updated_at: note.updated_at,
                project: note.project.map(name),
                local_only: note.local_only,
            })
            .collect())
    }
}
