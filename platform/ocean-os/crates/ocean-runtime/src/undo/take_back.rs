//! Carries out a plan, or none of it.

use std::path::Path;
use std::sync::Arc;

use ocean_agent_sdk::undo::{LeftAlone, UndoPlan};
use uuid::Uuid;

use super::plan::{Plan, Refusal, Step};
use super::record::UNDO;
use super::{files, FileState, Recorder, UndoError, UndoStore};

/// The folder in the project where the files of an undo wait until all of them are
/// there. `turn` is the undo's own.
pub(super) fn waiting_folder(turn: Uuid) -> String {
    format!(".ocean-undo-{turn}")
}

impl UndoStore {
    /// Shows what taking back `turns` of a chat will do. Writes nothing into the
    /// project.
    pub async fn plan_undo(&self, session: Uuid, turns: &[Uuid]) -> Result<UndoPlan, Refusal> {
        Ok(self.plan(session, turns).await?.shown)
    }

    /// Takes back `turns` of a chat, which must not run anything meanwhile. Only
    /// the plan with this `digest` is carried out. The undo is recorded as a turn
    /// of the same chat, so it can be taken back too.
    pub async fn undo(
        self: &Arc<Self>,
        session: Uuid,
        turns: &[Uuid],
        digest: &str,
    ) -> Result<UndoPlan, Refusal> {
        let mut plan = self.plan(session, turns).await?;
        if plan.shown.digest != digest {
            return Err(Refusal::Changed);
        }
        if plan.steps.is_empty() {
            return Err(Refusal::Nothing);
        }
        let turn = Uuid::new_v4();
        let root = plan.folder.root.clone();
        let undoes = plan.shown.turns.clone();
        let recorder = Recorder::new(self.clone(), session, turn, &root, &plan.prompt, undoes);
        let call = recorder.open(UNDO, digest).await?;
        // No chat copies the folder while it is half done.
        let copies = plan.folder.shared.copies.clone().lock_owned().await;
        let written = plan.carry_out(turn).await;
        drop(copies);
        if let Err(why) = written {
            call.discard().await;
            return Err(why);
        }
        recorder.report(plan.shown.files.iter().map(|file| file.path.clone()));
        drop(call);
        plan.shown.undo_turn_id = Some(turn);
        Ok(plan.shown)
    }
}

impl Plan {
    /// Writes the files. An error means that nothing was written. A file that
    /// could not be written at the last moment moves to the list of those that
    /// are left alone.
    async fn carry_out(&mut self, turn: Uuid) -> Result<(), Refusal> {
        let repository = &self.folder.repository;
        let work = repository.scratch()?;
        let seen = work.path().join("seen");
        write_out(self, |step| step.now.as_ref(), &seen).await?;
        let unchanged = in_background(self, &seen, |root, steps, seen| {
            steps
                .iter()
                .enumerate()
                .all(|(n, step)| files::is_unchanged(root, step, &seen.join(n.to_string())))
        });
        if !unchanged.await? {
            return Err(Refusal::Changed);
        }
        let new = in_background(self, &seen, move |root, _, _| {
            tempfile::Builder::new()
                .prefix(&waiting_folder(turn))
                .rand_bytes(0)
                .tempdir_in(root)
        });
        let new = new.await??;
        let written = write_out(self, |step| step.then.as_ref(), new.path()).await;
        // The folder goes there as well, whatever happened: the disk may not answer any more.
        let failed = in_background(self, &seen, move |root, steps, seen| {
            written?;
            Ok::<_, UndoError>(files::replace(root, steps, seen, new.path())?)
        });
        let failed = failed.await??;
        if let (Some((_, why)), true) = (failed.first(), failed.len() == self.steps.len()) {
            return Err(Refusal::NotWritten(why.to_string()));
        }
        for (n, why) in failed {
            let path = &self.steps[n].path;
            self.shown.files.retain(|file| file.path != *path);
            self.shown.left_alone.push(LeftAlone {
                path: path.clone(),
                reason: format!("it could not be written: {why}"),
                chats: Vec::new(),
            });
        }
        Ok(())
    }
}

/// Writes one side of every step into the folder `dest`, under its number.
async fn write_out(
    plan: &Plan,
    side: impl Fn(&Step) -> Option<&FileState>,
    dest: &Path,
) -> Result<(), UndoError> {
    let files = plan.steps.iter().enumerate();
    let files = files.filter_map(|(n, step)| Some((n, side(step)?)));
    plan.folder.repository.write_out(files, dest).await
}

async fn in_background<T: Send + 'static>(
    plan: &Plan,
    seen: &Path,
    work: impl FnOnce(&Path, &[Step], &Path) -> T + Send + 'static,
) -> Result<T, UndoError> {
    let (root, steps) = (plan.folder.root.clone(), plan.steps.clone());
    let seen = seen.to_path_buf();
    let work = move || work(&root, &steps, &seen);
    Ok(tokio::task::spawn_blocking(work).await?)
}
