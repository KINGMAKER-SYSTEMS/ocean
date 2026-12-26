//! The handover a session leaves for the next one (`/handoff`).
//!
//! It is made from the session record alone, without a model call: the user's
//! own words, the last answer, what is still open and what changed. What that
//! answer says about files is also kept as claims of the handoff engine, which
//! checks them again when the handover is opened.

use std::collections::HashSet;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use ocean_context::{
    extract_claims, is_repo_relative, reverify, store, ClaimStatus, ExtractCtx, Handoff, ScopeRing,
    TreeSitterResolver, Velocity, WORKTREE,
};
use ocean_core::{
    DiffFile, DurableSessionTurn, FileChange, HandoffFile, SessionDiff, SessionGoalStatus,
};
use ocean_protocol::call_tool::with_targets;
use ocean_protocol::{Content, Message};
use ocean_runtime::context_checkpoint::summary_of_deleted_rows;
use ocean_spawn::folder::ask_about_files;

use crate::session::{self, Session};

const TITLE: &str = "# Handover: ";
const MAX_REQUEST_BYTES: usize = 1_500;
const MAX_REQUESTS_BYTES: usize = 5_000;
const MAX_SUMMARY_BYTES: usize = 4_000;
const MAX_ANSWER_BYTES: usize = 4_000;
const MAX_LISTED: usize = 40;
const MAX_CLAIMS: usize = 8;

/// Why a handover was refused. Nothing is written in any of these cases.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HandoffError {
    /// A Room's words stay in the Room.
    RoomSession,
    NothingAsked,
    NoFolder,
}

impl std::fmt::Display for HandoffError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::RoomSession => "a room session cannot be handed over",
            Self::NothingAsked => "there is nothing to hand over yet",
            Self::NoFolder => "the session's folder no longer exists",
        })
    }
}

impl std::error::Error for HandoffError {}

/// Write the handover of `session` into its workspace.
pub(crate) fn write(
    session: &Session,
    note: Option<&str>,
    changes: &SessionDiff,
) -> anyhow::Result<HandoffFile> {
    if session.room_session {
        return Err(HandoffError::RoomSession.into());
    }
    let root = session
        .workspace_root
        .as_deref()
        .map(Path::new)
        .filter(|root| root.is_dir())
        .ok_or(HandoffError::NoFolder)?;
    let requests = requests(session);
    if requests.is_empty() {
        return Err(HandoffError::NothingAsked.into());
    }

    let active = session.active_messages();
    let (summary, recent) = split_summary(session, &active);
    let is_answer = |message: &&Message| {
        matches!(message, Message::Assistant(_)) && !text(message).trim().is_empty()
    };
    // Paths from the root are shorter, and only those can be checked again.
    let answer = recent
        .iter()
        .rfind(is_answer)
        .map(text)
        .unwrap_or_default()
        .replace(&format!("{}/", root.display()), "");
    let answer = clip(&answer, MAX_ANSWER_BYTES);

    let title = session::session_display_title(session);
    let (branch, commit) = session::probe_git(root);
    let now_ms = ocean_protocol::now_ms();
    let mut narrative = format!(
        "{TITLE}{title}\n\nWritten {} by session {} in {}{}{}.\n",
        chrono::DateTime::from_timestamp_millis(now_ms)
            .unwrap_or_default()
            .format("%Y-%m-%d %H:%M UTC"),
        session.id,
        root.display(),
        branch
            .as_ref()
            .map_or(String::new(), |branch| format!(" on {branch}")),
        commit
            .as_ref()
            .map_or(String::new(), |commit| format!(" at {commit}")),
    );
    if session
        .durable_turn
        .as_ref()
        .is_some_and(|turn| turn.finished_ms.is_none())
    {
        narrative.push_str("It was still working on the last request at that moment.\n");
    }
    let goal = session
        .goal
        .as_ref()
        .filter(|goal| goal.status == SessionGoalStatus::Active)
        .map_or("", |goal| goal.text.as_str());
    // A request can have told the model already, but that answer does not know it.
    let since = session
        .messages
        .iter()
        .rev()
        .take_while(|message| !is_answer(message));
    let mut undone: Vec<String> = since
        .filter_map(session::undone_files_in)
        .map(String::from)
        .chain([session.undone_files()])
        .filter(|files| !files.is_empty())
        .collect();
    if !undone.is_empty() {
        undone.push(
            "\nThe user took changes back with Ocean's undo, or put them back again. Do not \
             redo what was taken back unless they ask for it."
                .into(),
        );
    }
    for (title, body) in [
        ("Next", note.unwrap_or_default()),
        ("Goal", goal),
        ("Open tasks", &open_tasks(&session.messages)),
        ("Changed files", &changed_files(changes)),
        (
            "Changed by an undo since the last answer",
            &undone.join("\n"),
        ),
        ("What the user asked for", &requests),
        (
            "Summary of the earlier part",
            &clip(&summary, MAX_SUMMARY_BYTES),
        ),
        ("Last answer", &answer),
    ] {
        if !body.trim().is_empty() {
            let _ = write!(narrative, "\n## {title}\n\n{}\n", body.trim());
        }
    }

    let by_session = session.id.to_string();
    let now = now_ms / 1000;
    let mut handoff = Handoff {
        session_id: by_session.clone(),
        parent_session: None,
        repo: root
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default(),
        branch: branch.clone().unwrap_or_default(),
        commit_anchor: commit.clone().unwrap_or_default(),
        scope_ring: ScopeRing::Session,
        velocity_at_write: Velocity {
            v_code: 0.0,
            v_sem: 0.0,
        },
        written_at: now,
        narrative,
        claims: extract_claims(
            &answer,
            &ExtractCtx {
                commit_sha: WORKTREE,
                now,
                by_session: &by_session,
            },
        ),
    };
    keep_true_claims(&mut handoff, root, now);
    let path = store::write_handoff(&store::default_dir(root), &handoff)?;
    Ok(HandoffFile {
        path: path.display().to_string(),
        title,
        git_branch: branch,
        written_ms: now_ms,
        outdated: Vec::new(),
    })
}

/// Drop what the folder does not bear out now, so that a claim which fails
/// later says that the code has moved on.
fn keep_true_claims(handoff: &mut Handoff, root: &Path, now: i64) {
    keep_files(handoff, root, |is_there| is_there == Some(&true));
    handoff.claims.truncate(MAX_CLAIMS);
    let by_session = handoff.session_id.clone();
    reverify(handoff, &resolver(root), WORKTREE, now, &by_session);
    handoff
        .claims
        .retain(|claim| claim.status == ClaimStatus::Verified);
    for claim in &mut handoff.claims {
        claim
            .provenance
            .commit_sha
            .clone_from(&handoff.commit_anchor);
        claim.history.truncate(1);
    }
}

/// Keep what `keep` wants of the files that the claims name, and the claims that still name
/// one. It hears whether the file is there, or `None` when nobody can check it: its disk
/// does not answer, or it is outside the folder, where nobody looks.
fn keep_files(handoff: &mut Handoff, root: &Path, keep: impl Fn(Option<&bool>) -> bool) {
    let claims = handoff.claims.iter();
    let anchors = claims.flat_map(|claim| &claim.provenance.anchors);
    let files = anchors.filter_map(|anchor| anchor.file.as_ref());
    let inside = files.filter(|file| is_repo_relative(file));
    let inside: HashSet<_> = inside.map(|file| root.join(file)).collect();
    let is_there = ask_about_files(inside.into_iter().collect(), Path::is_file);
    let wants = |file: &String| keep(is_there.get(&root.join(file)));
    handoff.claims.retain_mut(|claim| {
        let anchors = &mut claim.provenance.anchors;
        anchors.retain(|anchor| anchor.file.as_ref().is_some_and(wants));
        !anchors.is_empty()
    });
}

/// The newest handover in the workspace at `root`, checked against its files as
/// they are now.
pub(crate) fn latest(root: &Path) -> anyhow::Result<Option<HandoffFile>> {
    let Some((path, mut handoff)) = store::read_newest(&store::default_dir(root))? else {
        return Ok(None);
    };
    let by_session = handoff.session_id.clone();
    let now = ocean_protocol::now_ms() / 1000;
    keep_files(&mut handoff, root, |is_there| is_there.is_some());
    reverify(&mut handoff, &resolver(root), WORKTREE, now, &by_session);
    let title = handoff.narrative.lines().next().unwrap_or_default();
    let title = title.trim_start_matches(TITLE).trim_start_matches('#');
    Ok(Some(HandoffFile {
        path: path.display().to_string(),
        title: session::truncate_title(title),
        git_branch: Some(handoff.branch).filter(|branch| !branch.is_empty()),
        written_ms: handoff.written_at * 1000,
        outdated: handoff
            .claims
            .into_iter()
            .filter(|claim| matches!(claim.status, ClaimStatus::Stale | ClaimStatus::Dead))
            .map(|claim| claim.text)
            .collect(),
    }))
}

fn resolver(root: &Path) -> TreeSitterResolver {
    TreeSitterResolver {
        repo_root: PathBuf::from(root),
    }
}

fn text(message: &Message) -> String {
    session::transcript_entry(message).text
}

/// The summary that stands for compacted messages, and the messages after it.
fn split_summary<'a>(session: &Session, active: &'a [Message]) -> (String, &'a [Message]) {
    let history = session.context_history.as_ref();
    let stored = history.and_then(|history| history.summary_text());
    match (stored, summary_of_deleted_rows(active), active) {
        (Some(summary), _, [_, recent @ ..]) | (_, Some(summary), [_, _, recent @ ..]) => {
            (summary.to_owned(), recent)
        }
        _ => (String::new(), active),
    }
}

/// The user's requests, word for word: the first, and as many of the newest as
/// fit.
fn requests(session: &Session) -> String {
    let mut rows: Vec<_> = session
        .messages
        .iter()
        .filter(|message| session::is_request(message))
        .map(session::transcript_entry)
        .collect();
    let turn = session.durable_turn.as_ref();
    // Once the turn is over, no model may read a request that is not a row.
    let is_waiting = |turn: &&DurableSessionTurn| {
        turn.accepted_user_boundary.is_none() && turn.finished_ms.is_none()
    };
    if let Some(turn) = turn.filter(is_waiting) {
        // Its request is not among the rows yet.
        let request = Message::User {
            content: vec![Content::text(&turn.prompt)],
            timestamp: turn.started_ms,
        };
        if session::is_request(&request) {
            let request = session::transcript_entry(&request);
            let place = rows.partition_point(|row| row.timestamp_ms < request.timestamp_ms);
            rows.insert(place, request);
        }
    }
    let asked: Vec<String> = rows
        .iter()
        .map(|row| {
            clip(
                session::strip_continuation_preamble(&row.text),
                MAX_REQUEST_BYTES,
            )
        })
        .filter(|text| !text.is_empty())
        .map(|text| format!("> {}", text.replace('\n', "\n> ")))
        .collect();
    let Some((first, later)) = asked.split_first() else {
        return String::new();
    };
    let mut size = first.len();
    let newest = later
        .iter()
        .rev()
        .take_while(|text| {
            size += text.len();
            size <= MAX_REQUESTS_BYTES
        })
        .count();
    let (left_out, newest) = later.split_at(later.len() - newest);
    let mut parts = Vec::new();
    if session.rows_dropped {
        let gap = "(Older messages are no longer stored, so earlier requests may be missing.)";
        parts.push(gap.to_string());
    }
    parts.push(first.clone());
    if !left_out.is_empty() {
        parts.push(format!("({} more, left out here)", left_out.len()));
    }
    parts.extend_from_slice(newest);
    parts.join("\n\n")
}

/// The unfinished items of the session's to-do list, as the tool last gave it.
pub(crate) fn open_tasks(messages: &[Message]) -> String {
    let list = with_targets(messages)
        .iter()
        .rev()
        .find_map(|message| match message {
            Message::ToolResult(result) if result.tool_name == "todo" && !result.is_error => {
                Some(text(message))
            }
            _ => None,
        });
    list.unwrap_or_default()
        .lines()
        .filter_map(|line| line.split_once(" [ ] "))
        .take(MAX_LISTED)
        .map(|(_, task)| format!("- {task}\n"))
        .collect()
}

fn changed_files(changes: &SessionDiff) -> String {
    let (own, others): (Vec<&DiffFile>, Vec<&DiffFile>) =
        changes.files.iter().partition(|file| file.by_session);
    let mut out = file_list(&own);
    if !others.is_empty() {
        let _ = write!(
            out,
            "\nChanged since it started, but not among its recorded edits:\n\n{}",
            file_list(&others)
        );
    }
    for note in &changes.notes {
        let _ = write!(out, "\n{note}\n");
    }
    out
}

fn file_list(files: &[&DiffFile]) -> String {
    let mut out = String::new();
    for file in files.iter().take(MAX_LISTED) {
        let change = match file.change {
            FileChange::Added => "new",
            FileChange::Modified => "changed",
            FileChange::Deleted => "deleted",
        };
        let _ = write!(out, "- {} ({change}", file.path);
        if let Some(lines) = file.lines {
            let _ = write!(out, ", +{} -{}", lines.added, lines.removed);
        }
        out.push_str(")\n");
    }
    if files.len() > MAX_LISTED {
        let _ = writeln!(out, "- and {} more", files.len() - MAX_LISTED);
    }
    out
}

/// `text`, trimmed and cut to `max` bytes.
fn clip(text: &str, max: usize) -> String {
    let text = text.trim();
    if text.len() <= max {
        return text.to_string();
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}\n[cut here]", text[..end].trim_end())
}
