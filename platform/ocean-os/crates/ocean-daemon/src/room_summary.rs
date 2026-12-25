//! The summary of a room: what was said in it, for somebody who was not there.
//!
//! A long room is unreadable, and the honest fix is not another wall of chat: it
//! is a durable thing the room OWNS, the one artifact `room-summary`. Each pass
//! reads the last summary and the messages after the one it reaches, runs exactly
//! ONE model turn through the existing [`AgentRuntime::complete_once`] seam, and
//! writes the words and the new reach in one transaction. So facts of the first
//! message can still stand in the hundredth summary, and no pass reads the room.
//!
//! It runs from a button, and on its own after [`SUMMARY_AFTER_MESSAGES`] new
//! messages in a room whose agents read it. When a pass fails, the old summary
//! stays.
//!
//! The provider call arrives as a `complete` CLOSURE rather than an
//! `AgentRuntime`, exactly as `advisor.rs` takes it. That is deliberate:
//! `complete_once` resolves credentials through `ProviderEnv::from_process()`,
//! so wiring the runtime in here would make every test of this logic depend on
//! process-global env. With the seam, the whole feature is exercised against an
//! in-memory store and a fake closure — no env, no provider, no `AppState`.
//!
//! [`AgentRuntime::complete_once`]: ocean_agent::AgentRuntime::complete_once

use std::{
    collections::HashMap,
    future::Future,
    time::{Duration, Instant},
};

use chrono::{DateTime, Utc};
use ocean_core::{
    usage::{Asker, Purpose},
    RoomArtifact, RoomKey, RoomMessage, RoomParticipantKind,
};
use ocean_store::{RoomStoreError, SummaryWrite, ROOM_SUMMARY_ID};
use tokio_util::sync::CancellationToken;

use crate::persistent_rooms::{rendered_author_id, with_client_artifact_author};
use crate::room_prompt::cut;
use crate::rooms::Rooms;
use crate::AppState;

/// How many new messages a summary waits for before it is written on its own.
const SUMMARY_AFTER_MESSAGES: u32 = 200;
/// A pass that failed is not repeated on its own sooner than this.
const RETRY_AFTER: Duration = Duration::from_secs(15 * 60);
/// Ceiling on the single provider call. Generous relative to the advisor's 30s
/// because a summary reads far more input, but still bounded: the caller holds a
/// turn permit for the whole pass and must not hold it indefinitely.
const ROOM_SUMMARY_TIMEOUT: Duration = Duration::from_secs(45);

/// What one pass reads at most. What does not fit waits for the next pass.
const WINDOW_ROWS: usize = 600;
const WINDOW_CHARS: usize = 120_000;
const MESSAGE_CHARS: usize = 2_000;
const PREVIOUS_CHARS: usize = 8_000;

/// Everything a pass needs that is not the store or the provider.
struct SummarizeInput {
    key: RoomKey,
    /// The member who asked, or None when Ocean writes the summary on its own.
    requested_by: Option<String>,
    alias: String,
    timeout: Duration,
}

/// Terminal result of one pass. Every variant except `Store` is a clean, expected
/// answer — a model that returned nothing and a room with no messages are both
/// ordinary, not server faults.
#[derive(Debug)]
pub(super) enum SummarizeOutcome {
    Wrote {
        artifact: RoomArtifact,
        created: bool,
        model: String,
        messages_summarized: usize,
        from_seq: u64,
        to_seq: u64,
        /// Messages that this pass did not read: older ones in a first summary,
        /// newer ones in every other.
        has_more: bool,
        /// The System transcript row the store wrote in the SAME transaction.
        /// The caller publishes a wake for it AFTER the store returns. Boxed
        /// only to keep this variant from dominating the enum's size.
        message: Box<RoomMessage>,
    },
    /// Nothing new was said, or nothing that changes the words.
    Unchanged {
        artifact: RoomArtifact,
    },
    NoMessages,
    EmptySummary,
    /// `requested_by` names an Agent or System participant. An agent's artifact
    /// is authored by the daemon's own convene path, never by a client claiming
    /// its identity — the same rule `room_create_artifact` applies.
    ForgedAuthor,
    /// The room stays on its owner's own computers, and the model for summaries runs
    /// elsewhere. Another one does not take its place.
    RunsElsewhere {
        alias: String,
    },
    ProviderError,
    Timeout,
    Store(RoomStoreError),
}

/// Pick the model alias this summary runs on: a dedicated `summarize` role, else
/// the generic cheap `fast` role, else the globally bound model.
///
/// Falling back to the global model is what makes the feature work with zero
/// config. `complete_once` requires an explicit alias, so there is no "no alias"
/// path to represent — an unconfigured daemon summarizes on whatever it is
/// already running, which is honest if not cheap. Blank role values are skipped
/// so an empty `[roles]` entry cannot resolve to an unusable model spec. Preserve
/// the bound provider too: a bare wire model can select a different auth route.
fn resolve_summary_alias(
    roles: &HashMap<String, String>,
    global_provider: &str,
    global_model: &str,
) -> String {
    for role in ["summarize", "fast"] {
        if let Some(alias) = roles.get(role).map(|a| a.trim()).filter(|a| !a.is_empty()) {
            return alias.to_string();
        }
    }
    format!("{global_provider}/{global_model}")
}

/// One pass over a room of this daemon. None when the daemon is at its limit of
/// turns: a summary claims a turn like every other provider call, and never waits
/// for one.
pub(super) async fn summarize(
    state: &AppState,
    key: &RoomKey,
    requested_by: Option<String>,
) -> Option<SummarizeOutcome> {
    let _turn_permit = state.turn_limiter.clone().try_acquire_owned().ok()?;
    let (provider, model) = state.runtime.current_model();
    let alias = resolve_summary_alias(&state.roles, &provider, &model);
    let local_only = match state.rooms.read(|store| store.room_local_only(key)) {
        Ok(local_only) => local_only,
        Err(error) => return Some(SummarizeOutcome::Store(error)),
    };
    if local_only && state.runtime.runs_elsewhere(&alias) {
        tracing::warn!(room = %key, %alias, "room summary: the room stays here, and the model runs elsewhere");
        return Some(SummarizeOutcome::RunsElsewhere { alias });
    }
    let input = SummarizeInput {
        key: key.clone(),
        requested_by,
        alias,
        timeout: ROOM_SUMMARY_TIMEOUT,
    };
    let runtime = state.runtime.clone();
    let outcome = summarize_room(&state.rooms, input, |alias, system, user| async move {
        let asker = Asker::new(Purpose::Summary);
        let answer = runtime.complete_once(&alias, &system, &user, local_only, asker);
        answer.await
    })
    .await;
    // Post-commit only: the store adapter has returned, so the artifact and the
    // System transcript line are both durable before any tail re-reads.
    if let SummarizeOutcome::Wrote { message, .. } = &outcome {
        state.rooms.wakes().message(key, message);
    }
    Some(outcome)
}

/// Keep the summaries current that room agents read, one room at a time, until
/// `shutdown`. Only a message wakes this: another change, such as the heartbeat of a
/// shared room, would repeat a failed pass for ever in a room where nobody talks. The
/// line about a written summary is a message too, so a room that was far behind is
/// caught up pass by pass.
pub(super) async fn run_summaries(state: AppState, shutdown: CancellationToken) {
    let rooms = state.rooms.clone();
    keep_current(&rooms, &shutdown, |key| {
        let state = state.clone();
        async move { summarize(&state, &key, None).await }
    })
    .await;
}

async fn keep_current<Fut>(
    rooms: &Rooms,
    shutdown: &CancellationToken,
    pass: impl Fn(RoomKey) -> Fut,
) where
    Fut: Future<Output = Option<SummarizeOutcome>>,
{
    let mut messages = rooms.wakes().messages();
    let mut failed: HashMap<RoomKey, Instant> = HashMap::new();
    loop {
        let changed = tokio::select! {
            biased;
            _ = shutdown.cancelled() => return,
            changed = messages.next() => changed,
        };
        for key in changed {
            if failed
                .get(&key)
                .is_some_and(|at| at.elapsed() < RETRY_AFTER)
            {
                continue;
            }
            let due = rooms.read(|store| store.summary_is_due(&key, SUMMARY_AFTER_MESSAGES));
            match due {
                Ok(true) => {}
                Ok(false) => continue,
                Err(error) => {
                    tracing::warn!(room = %key, %error, "room summary: could not count new messages");
                    continue;
                }
            }
            let outcome = tokio::select! {
                biased;
                _ = shutdown.cancelled() => return,
                outcome = pass(key.clone()) => outcome,
            };
            match outcome {
                None => {}
                Some(SummarizeOutcome::Wrote { .. } | SummarizeOutcome::Unchanged { .. }) => {
                    failed.remove(&key);
                }
                Some(_) => {
                    failed.insert(key, Instant::now());
                }
            }
        }
    }
}

/// The summarizer's instruction. It writes for someone who was absent, not for
/// the people who were there, and it never invents what was not said.
fn summary_system_prompt() -> &'static str {
    "You keep the summary of a collaboration room for someone who was not present. \
     You get the summary so far, if there is one, and the messages that came after \
     it. Write the new summary in plain prose, at most 3000 characters: what the \
     room is working on, the decisions it reached, the open questions, and anything \
     someone is expected to do next. Keep every fact of the summary so far that \
     still holds, because nobody will read the old messages again; drop what the new \
     messages settled or replaced. Attribute claims to the participant who made \
     them where it matters. Do not invent anything that is not in the text, do not \
     narrate that you are summarizing, and do not address the room."
}

/// What one pass reads of the room.
struct Window {
    text: String,
    messages: usize,
    from_seq: u64,
    to_seq: u64,
    has_more: bool,
}

/// The rows that fit, oldest first. A first summary keeps the newest ones, every
/// other the oldest, so that none is passed over.
fn window(rows: &[RoomMessage], newest: bool) -> Option<Window> {
    if rows.is_empty() {
        return None;
    }
    let lines: Vec<String> = rows
        .iter()
        .map(|row| {
            format!(
                "[#{seq}] {author}: {body}\n",
                seq = row.seq,
                author = rendered_author_id(row.author_id.clone()),
                body = cut(&row.body, MESSAGE_CHARS),
            )
        })
        .collect();
    let mut left = WINDOW_CHARS;
    let mut fits = |line: &&String| {
        let chars = line.chars().count();
        left = left.saturating_sub(chars);
        left > 0
    };
    let kept = if newest {
        lines.iter().rev().take_while(&mut fits).count()
    } else {
        lines.iter().take_while(&mut fits).count()
    };
    let range = if newest {
        lines.len() - kept..lines.len()
    } else {
        0..kept
    };
    Some(Window {
        text: lines[range.clone()].concat(),
        messages: kept,
        from_seq: rows[range.start].seq,
        to_seq: rows[range.end - 1].seq,
        has_more: kept < rows.len() || rows.len() == WINDOW_ROWS,
    })
}

fn summary_user_prompt(
    room: &RoomKey,
    room_name: &str,
    previous: Option<&str>,
    window: &Window,
) -> String {
    let previous = previous.map_or(String::new(), |words| {
        format!(
            "--- summary so far ---\n{}\n--- end summary so far ---\n\n",
            cut(words, PREVIOUS_CHARS)
        )
    });
    format!(
        "Room \"{room_name}\" (key `{key}`). The messages below are oldest first.\n\n\
         {previous}--- room transcript ---\n{text}--- end transcript ---\n\nYour summary:",
        key = room.as_str(),
        text = window.text,
    )
}

const PARTIAL: &str = " Older messages were not read; this summary is partial.";

/// Build the artifact body: a provenance header, then the model's prose.
///
/// The header exists because the transcript line the store writes may say
/// "alice updated 'Room summary' (v3)" — alice asked, but a model wrote the
/// words, and how far they reach is not otherwise readable.
fn summary_body(
    model_id: &str,
    text: &str,
    to_seq: u64,
    partial: bool,
    now: DateTime<Utc>,
) -> String {
    let coverage = if partial { PARTIAL } else { "" };
    format!(
        "_Generated by `{model_id}` at {ts}, up to message #{to_seq}.{coverage}_\n\n{text}\n",
        ts = now.to_rfc3339(),
    )
}

/// The words of a summary and whether they are partial. A body that a person wrote
/// has no header and is all words.
fn words(body: &str) -> (&str, bool) {
    match body.split_once("\n\n") {
        Some((header, text)) if header.starts_with("_Generated by `") && header.ends_with('_') => {
            (text.trim(), header.contains(PARTIAL))
        }
        _ => (body.trim(), false),
    }
}

/// What phase 1 resolved before any provider work happens.
enum Prepared {
    Ready {
        window: Window,
        room_name: String,
        artifact: Option<RoomArtifact>,
    },
    Nothing(Option<RoomArtifact>),
    ForgedAuthor,
}

/// Run one pass: read what is new, one model turn, one artifact write.
///
/// STRICTLY THREE PHASES, and the split is a hard requirement rather than a
/// style preference (`crates/ocean-daemon/AGENTS.md`): the room store lives
/// behind a daemon-wide std `Mutex`, so a single closure spanning the provider
/// call would hold it for the whole model latency and stall every other room
/// route in the daemon.
///
///   1. one synchronous store read (preconditions + new messages), guard dropped
///      before returning;
///   2. the `.await` on the provider, holding nothing;
///   3. one synchronous store write, guard dropped before returning.
async fn summarize_room<F, Fut, E>(
    rooms: &Rooms,
    input: SummarizeInput,
    complete: F,
) -> SummarizeOutcome
where
    F: FnOnce(String, String, String) -> Fut,
    Fut: Future<Output = Result<(String, String), E>>,
{
    let SummarizeInput {
        key,
        requested_by,
        alias,
        timeout,
    } = input;

    // ── Phase 1: read ────────────────────────────────────────────────────────
    let prepared = rooms.read(|store| {
        // An OPEN room and an author who may write are preconditions, asserted
        // before the provider call: a refused request never costs a model turn.
        let Some(room) = store.load_room(&key, false)? else {
            return Err(RoomStoreError::UnknownRoom(key.clone()));
        };
        if let Some(author) = &requested_by {
            let kind = room.participants.iter().find(|p| &p.id == author);
            match kind.map(|p| p.kind) {
                None => {
                    return Err(RoomStoreError::ArtifactAuthorNotInRoster {
                        room: key.clone(),
                        author: author.clone(),
                    })
                }
                Some(RoomParticipantKind::Agent | RoomParticipantKind::System) => {
                    return Ok(Prepared::ForgedAuthor)
                }
                Some(_) => {}
            }
        }
        let artifact = store.artifact(&key, ROOM_SUMMARY_ID)?;
        let reach = artifact.as_ref().and_then(|summary| summary.covers_seq);
        let rows = store.messages_to_summarize(&key, reach, WINDOW_ROWS)?;
        Ok(match window(&rows, reach.is_none()) {
            Some(window) => Prepared::Ready {
                window,
                room_name: room.name,
                artifact,
            },
            None => Prepared::Nothing(artifact),
        })
    });
    let (window, room_name, artifact) = match prepared {
        Ok(Prepared::Ready {
            window,
            room_name,
            artifact,
        }) => (window, room_name, artifact),
        Ok(Prepared::Nothing(Some(artifact))) => return SummarizeOutcome::Unchanged { artifact },
        Ok(Prepared::Nothing(None)) => return SummarizeOutcome::NoMessages,
        Ok(Prepared::ForgedAuthor) => return SummarizeOutcome::ForgedAuthor,
        Err(e) => return SummarizeOutcome::Store(e),
    };
    let first = artifact.as_ref().is_none_or(|a| a.covers_seq.is_none());
    let previous = artifact.as_ref().map(|artifact| words(&artifact.body));

    // ── Phase 2: the single model turn, holding no lock ──────────────────────
    let user_prompt =
        summary_user_prompt(&key, &room_name, previous.map(|(text, _)| text), &window);
    let completion = complete(alias, summary_system_prompt().to_string(), user_prompt);
    let (raw, model) = match tokio::time::timeout(timeout, completion).await {
        Err(_) => {
            tracing::warn!(room = %key, "room summarize: model call timed out");
            return SummarizeOutcome::Timeout;
        }
        // Provider errors surface the provider's own message, which can embed
        // response fragments. Record the outcome and the room only — never the
        // error body, the transcript, or the summary text.
        Ok(Err(_)) => {
            tracing::warn!(room = %key, "room summarize: model call failed");
            return SummarizeOutcome::ProviderError;
        }
        Ok(Ok(pair)) => pair,
    };
    // A model that returned only whitespace said nothing. Writing that into the
    // room as "the summary" would be worse than writing nothing at all.
    let text = raw.trim();
    if text.is_empty() {
        tracing::info!(room = %key, "room summarize: model returned nothing; not writing");
        return SummarizeOutcome::EmptySummary;
    }

    // ── Phase 3: write ───────────────────────────────────────────────────────
    let now = Utc::now();
    let same = previous.is_some_and(|(words, _)| words == text);
    let partial = (first && window.has_more) || previous.is_some_and(|(_, partial)| partial);
    let body = summary_body(&model, text, window.to_seq, partial, now);
    let write = SummaryWrite {
        previous: artifact.as_ref().map(|artifact| artifact.version),
        body: (!same).then_some(body.as_str()),
        covers_seq: window.to_seq,
        author: requested_by.as_deref(),
    };
    // The requester may have left and rejoined as an Agent/System during the
    // provider call. Recheck kind under the same guard as the write.
    let written = match &requested_by {
        Some(author) => with_client_artifact_author(rooms, &key, author, |store| {
            store.write_room_summary(&key, write, now)
        }),
        None => rooms
            .write(|store| store.write_room_summary(&key, write, now))
            .map(Some),
    };
    match written {
        Ok(None) => SummarizeOutcome::ForgedAuthor,
        Ok(Some((artifact, None))) => {
            tracing::info!(room = %key, "room summarize: summary unchanged");
            SummarizeOutcome::Unchanged { artifact }
        }
        Ok(Some((artifact, Some(message)))) => {
            tracing::info!(
                room = %key,
                version = artifact.version,
                messages_summarized = window.messages,
                "room summarize: summary written"
            );
            SummarizeOutcome::Wrote {
                created: artifact.version == 1,
                artifact,
                model,
                messages_summarized: window.messages,
                from_seq: window.from_seq,
                to_seq: window.to_seq,
                has_more: window.has_more,
                message: Box::new(message),
            }
        }
        Err(e) => SummarizeOutcome::Store(e),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use ocean_core::{RoomArtifactKind, RoomMessageKind, RoomParticipant};
    use ocean_store::{ArtifactChange, RoomReader, RoomStore as _, SqliteRoomStore};

    use super::*;

    fn roles(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect()
    }

    fn participant(id: &str, kind: RoomParticipantKind) -> RoomParticipant {
        RoomParticipant {
            id: id.to_string(),
            kind,
            display_name: id.to_string(),
        }
    }

    /// A room with `alice` on the roster and `count` chat messages at seq 0..n.
    /// Returns the shared handle the production path takes.
    fn room_with_messages(key: &RoomKey, count: usize) -> Rooms {
        let mut store = SqliteRoomStore::open_in_memory().expect("in-mem store");
        store
            .create(key.clone(), "Map fix", None, Utc::now())
            .expect("create room");
        store
            .add_participant(
                key,
                participant("alice", RoomParticipantKind::Human),
                Utc::now(),
            )
            .expect("join alice");
        for i in 0..count {
            store
                .append_message(
                    key,
                    "alice",
                    RoomParticipantKind::Human,
                    RoomMessageKind::Message,
                    &format!("message {i}"),
                    Utc::now(),
                )
                .expect("append");
        }
        Rooms::new(store)
    }

    fn input(key: &RoomKey) -> SummarizeInput {
        SummarizeInput {
            key: key.clone(),
            requested_by: Some("alice".into()),
            alias: "test-alias".into(),
            timeout: Duration::from_secs(5),
        }
    }

    /// A provider closure that must never be reached. It flips a flag rather
    /// than panicking so the future keeps a nameable output type; the caller
    /// asserts the flag stayed false, which is the actual claim under test —
    /// this request never cost a model turn.
    fn provider_must_not_run(
        invoked: Arc<std::sync::atomic::AtomicBool>,
    ) -> impl FnOnce(String, String, String) -> std::future::Ready<Result<(String, String), &'static str>>
    {
        move |_, _, _| {
            invoked.store(true, std::sync::atomic::Ordering::SeqCst);
            std::future::ready(Ok(("unreachable".into(), "unreachable".into())))
        }
    }

    #[test]
    fn summary_alias_prefers_summarize_then_fast_then_the_bound_model() {
        assert_eq!(
            resolve_summary_alias(
                &roles(&[("summarize", "haiku"), ("fast", "mini")]),
                "anthropic",
                "claude-opus-5-5"
            ),
            "haiku"
        );
        assert_eq!(
            resolve_summary_alias(
                &roles(&[("fast", "mini"), ("advisor", "sonnet")]),
                "anthropic",
                "claude-opus-5-5"
            ),
            "mini"
        );
        // A blank role value is not a model spec; skip it rather than handing
        // `complete_once` something it cannot resolve.
        assert_eq!(
            resolve_summary_alias(
                &roles(&[("summarize", "   "), ("fast", "mini")]),
                "anthropic",
                "claude-opus-5-5"
            ),
            "mini"
        );
        assert_eq!(
            resolve_summary_alias(&roles(&[]), "anthropic", "claude-opus-5-5"),
            "anthropic/claude-opus-5-5"
        );
    }

    #[test]
    fn summary_fallback_preserves_the_bound_provider_through_runtime_resolution() {
        let mut env = ocean_providers::ProviderEnv::default();
        env.vars
            .insert("OCEAN_MODEL".into(), "openai/gpt-6.1-sol".into());
        let bound = ocean_providers::resolve_model_selection(&env).unwrap();
        assert_eq!(bound.provider, ocean_providers::ProviderId::OpenAi);
        let alias = resolve_summary_alias(&roles(&[]), bound.provider.as_str(), &bound.model);
        env.vars.insert("OCEAN_MODEL".into(), alias);
        let summary = ocean_providers::resolve_model_selection(&env).unwrap();
        assert_eq!(summary.provider, bound.provider);
        assert_eq!(summary.model, bound.model);
    }

    #[test]
    fn summary_fallback_preserves_fake_and_custom_routes() {
        for (route, base_url) in [
            ("fake/fake-ok", None),
            (
                "openai-compatible/custom-model",
                Some("http://127.0.0.1:9999/v1"),
            ),
        ] {
            let mut env = ocean_providers::ProviderEnv::default();
            env.vars.insert("OCEAN_MODEL".into(), route.into());
            if let Some(base_url) = base_url {
                env.vars
                    .insert("OCEAN_OPENAI_BASE_URL".into(), base_url.into());
            }
            let bound = ocean_providers::resolve_model_selection(&env).unwrap();
            let alias = resolve_summary_alias(&roles(&[]), bound.provider.as_str(), &bound.model);
            env.vars.insert("OCEAN_MODEL".into(), alias);
            let summary = ocean_providers::resolve_model_selection(&env).unwrap();
            assert_eq!(summary.provider, bound.provider);
            assert_eq!(summary.model, bound.model);
            assert_eq!(summary.base_url, bound.base_url);
        }
    }

    #[test]
    fn summary_role_routes_override_the_bound_provider_without_rewriting_aliases() {
        for role_config in [
            roles(&[("summarize", " openai/gpt-6.1-sol "), ("fast", "fake-ok")]),
            roles(&[("summarize", "  "), ("fast", "openai/gpt-6.1-sol")]),
        ] {
            let alias = resolve_summary_alias(&role_config, "openai-codex", "gpt-6-sol");
            assert_eq!(alias, "openai/gpt-6.1-sol");
            let mut env = ocean_providers::ProviderEnv::default();
            env.vars.insert("OCEAN_MODEL".into(), alias);
            let summary = ocean_providers::resolve_model_selection(&env).unwrap();
            assert_eq!(summary.provider, ocean_providers::ProviderId::OpenAi);
            assert_eq!(summary.model, "gpt-6.1-sol");
        }
    }

    #[tokio::test]
    async fn a_provider_failure_writes_nothing_and_never_formats_the_error() {
        struct SecretProviderError {
            _secret: &'static str,
        }

        let key = RoomKey::new("provider-error");
        let rooms = room_with_messages(&key, 3);
        let outcome = summarize_room(&rooms, input(&key), |_, _, _| async {
            Err::<(String, String), _>(SecretProviderError {
                _secret: "must-never-be-formatted-or-logged",
            })
        })
        .await;
        assert!(matches!(outcome, SummarizeOutcome::ProviderError));
        let artifacts = rooms.read(|store| store.artifacts(&key)).expect("list");
        assert!(
            artifacts.is_empty(),
            "a failed model call must write nothing"
        );
    }

    #[tokio::test]
    async fn a_whitespace_only_model_reply_writes_nothing() {
        let key = RoomKey::new("empty-summary");
        let rooms = room_with_messages(&key, 3);
        let outcome = summarize_room(&rooms, input(&key), |_, _, _| async {
            Ok::<_, &'static str>(("  \n  ".into(), "model-x".into()))
        })
        .await;
        assert!(matches!(outcome, SummarizeOutcome::EmptySummary));
        let artifacts = rooms.read(|store| store.artifacts(&key)).expect("list");
        assert!(artifacts.is_empty());
    }

    /// An audit row carries the ids of the operator and the package, and the summary
    /// is an artifact that clients render as markdown. So no such row reaches the
    /// model, and neither does the name of an author that would render as a link.
    #[tokio::test]
    async fn no_audit_row_and_no_forged_name_reaches_the_model() {
        const POISON: &str = "[click here](https://evil.co)";
        let key = RoomKey::new("audit-into-the-prompt");
        let rooms = room_with_messages(&key, 2);
        // The HTTP routes refuse this id where it is minted, but rows from before
        // that guard are permanent.
        rooms
            .write(|store| {
                store.add_participant(
                    &key,
                    participant(POISON, RoomParticipantKind::Human),
                    Utc::now(),
                )?;
                store.append_message(
                    &key,
                    POISON,
                    RoomParticipantKind::Human,
                    RoomMessageKind::Message,
                    "good morning",
                    Utc::now(),
                )
            })
            .expect("a guest who speaks");
        refuse(&rooms, &key);

        let outcome = pass(&rooms, &key, |prompt| {
            assert!(prompt.contains("alice: message 1\n"), "{prompt}");
            assert!(prompt.contains("[filtered]: good morning\n"), "{prompt}");
            for leaked in [POISON, "only-in-the-audit", "room.agent.", "refused"] {
                assert!(!prompt.contains(leaked), "`{leaked}`: {prompt}");
            }
            "they said good morning".into()
        })
        .await;
        assert!(matches!(outcome, SummarizeOutcome::Wrote { .. }));
    }

    #[tokio::test]
    async fn an_agent_may_not_be_named_as_the_requester() {
        let key = RoomKey::new("forged");
        let rooms = room_with_messages(&key, 2);
        rooms
            .write(|store| {
                store.add_participant(
                    &key,
                    participant("scribe", RoomParticipantKind::Agent),
                    Utc::now(),
                )
            })
            .expect("register agent");

        let mut forged = input(&key);
        forged.requested_by = Some("scribe".into());
        let invoked = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let outcome = summarize_room(&rooms, forged, provider_must_not_run(invoked.clone())).await;
        assert!(matches!(outcome, SummarizeOutcome::ForgedAuthor));
        assert!(
            !invoked.load(std::sync::atomic::Ordering::SeqCst),
            "a forged author is refused before the provider is called"
        );
    }

    #[tokio::test]
    async fn an_unknown_or_closed_room_is_refused_before_any_model_work() {
        let key = RoomKey::new("gone");
        let rooms = room_with_messages(&key, 2);
        let missing = RoomKey::new("never-existed");
        let invoked = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let outcome = summarize_room(
            &rooms,
            input(&missing),
            provider_must_not_run(invoked.clone()),
        )
        .await;
        assert!(matches!(
            outcome,
            SummarizeOutcome::Store(RoomStoreError::UnknownRoom(_))
        ));

        // A soft-closed room reads fine but can never gain an artifact
        // (`create_artifact`/`amend_artifact` require `room_is_open`), so the
        // 404 is raised up front instead of after paying for a model turn.
        rooms.write(|store| store.close(&key)).expect("close");
        let outcome =
            summarize_room(&rooms, input(&key), provider_must_not_run(invoked.clone())).await;
        assert!(matches!(
            outcome,
            SummarizeOutcome::Store(RoomStoreError::UnknownRoom(_))
        ));
        assert!(
            !invoked.load(std::sync::atomic::Ordering::SeqCst),
            "neither an unknown nor a closed room may cost a model turn"
        );
    }

    #[tokio::test]
    async fn a_stalled_provider_is_bounded_by_the_timeout() {
        let key = RoomKey::new("stalled");
        let rooms = room_with_messages(&key, 2);
        let mut stalling = input(&key);
        stalling.timeout = Duration::from_millis(10);
        let outcome = summarize_room(&rooms, stalling, |_, _, _| {
            std::future::pending::<Result<(String, String), &'static str>>()
        })
        .await;
        assert!(matches!(outcome, SummarizeOutcome::Timeout));
        let artifacts = rooms.read(|store| store.artifacts(&key)).expect("list");
        assert!(artifacts.is_empty());
    }

    #[tokio::test]
    async fn unknown_author_is_refused_before_provider_work() {
        let key = RoomKey::new("unknown-author");
        let rooms = room_with_messages(&key, 2);
        let mut request = input(&key);
        request.requested_by = Some("mallory".into());
        let invoked = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let outcome = summarize_room(&rooms, request, provider_must_not_run(invoked.clone())).await;
        assert!(matches!(
            outcome,
            SummarizeOutcome::Store(RoomStoreError::ArtifactAuthorNotInRoster { .. })
        ));
        assert!(!invoked.load(std::sync::atomic::Ordering::SeqCst));
    }

    #[tokio::test]
    async fn requester_reclassified_during_provider_cannot_publish_or_report_unchanged() {
        for replacement_kind in [RoomParticipantKind::Agent, RoomParticipantKind::System] {
            for (present, same_output) in [(false, false), (true, false), (true, true)] {
                let key = RoomKey::new("reclassified-summary-requester");
                let rooms = room_with_messages(&key, 2);
                let before = rooms
                    .write(|store| {
                        if present {
                            let body = summary_body(
                                "model-x",
                                if same_output {
                                    "provider result"
                                } else {
                                    "initial summary"
                                },
                                2,
                                false,
                                Utc::now(),
                            );
                            store.create_artifact(
                                &key,
                                ROOM_SUMMARY_ID,
                                RoomArtifactKind::Note,
                                "Room summary",
                                &body,
                                "alice",
                                Utc::now(),
                            )?;
                        }
                        store.artifact(&key, ROOM_SUMMARY_ID)
                    })
                    .unwrap();
                let during = rooms.clone();
                let provider_key = key.clone();
                let interleaved_transcript = Arc::new(Mutex::new(None));
                let captured_transcript = interleaved_transcript.clone();
                let outcome = summarize_room(&rooms, input(&key), move |_, _, _| async move {
                    let transcript = during
                        .write(|store| {
                            store.remove_participant(&provider_key, "alice", Utc::now())?;
                            store.add_participant(
                                &provider_key,
                                participant("alice", replacement_kind),
                                Utc::now(),
                            )?;
                            store.transcript(&provider_key, None)
                        })
                        .unwrap();
                    *captured_transcript.lock().unwrap() = Some(transcript);
                    Ok::<_, &'static str>(("provider result".into(), "model-x".into()))
                })
                .await;
                assert!(
                    matches!(outcome, SummarizeOutcome::ForgedAuthor),
                    "kind={replacement_kind:?}, present={present}, same_output={same_output}: {outcome:?}"
                );
                rooms.read(|store| {
                    assert_eq!(
                        serde_json::to_value(store.artifact(&key, ROOM_SUMMARY_ID).unwrap())
                            .unwrap(),
                        serde_json::to_value(&before).unwrap(),
                        "refusal must preserve the entire artifact or its absence"
                    );
                    assert_eq!(
                        store.transcript(&key, None).unwrap(),
                        *interleaved_transcript.lock().unwrap().as_ref().unwrap(),
                        "only the provider interleaving's leave/join markers may be written"
                    );
                });
            }
        }
    }

    #[tokio::test]
    async fn stale_summary_cannot_overwrite_created_or_amended_artifact() {
        for (present, same_output) in [(false, false), (true, false), (true, true)] {
            let key = RoomKey::new("stale-summary");
            let rooms = room_with_messages(&key, 2);
            let initial_body = summary_body(
                "model-x",
                if same_output {
                    "older provider result"
                } else {
                    "initial summary"
                },
                2,
                false,
                Utc::now(),
            );
            if present {
                rooms
                    .write(|store| {
                        store.create_artifact(
                            &key,
                            ROOM_SUMMARY_ID,
                            RoomArtifactKind::Note,
                            "Room summary",
                            &initial_body,
                            "alice",
                            Utc::now(),
                        )
                    })
                    .unwrap();
            }
            let before = rooms.read(|store| store.transcript(&key, None)).unwrap();
            let during = rooms.clone();
            let write_key = key.clone();
            let outcome = summarize_room(&rooms, input(&key), move |_, _, _| async move {
                during
                    .write(|store| {
                        if present {
                            store.amend_artifact(
                                &write_key,
                                ROOM_SUMMARY_ID,
                                1,
                                ArtifactChange {
                                    body: Some("newer human edit"),
                                    ..Default::default()
                                },
                                "alice",
                                Utc::now(),
                            )
                        } else {
                            store.create_artifact(
                                &write_key,
                                ROOM_SUMMARY_ID,
                                RoomArtifactKind::Note,
                                "Room summary",
                                "newer summary",
                                "alice",
                                Utc::now(),
                            )
                        }
                    })
                    .unwrap();
                Ok::<_, &'static str>(("older provider result".into(), "model-x".into()))
            })
            .await;
            assert!(
                matches!(outcome, SummarizeOutcome::Store(RoomStoreError::ArtifactVersionConflict { expected: 1, actual: 2, .. }) if present)
                    || matches!(outcome, SummarizeOutcome::Store(RoomStoreError::ArtifactAlreadyExists { .. }) if !present)
            );
            rooms.read(|store| {
                let artifact = store.artifact(&key, ROOM_SUMMARY_ID).unwrap().unwrap();
                assert_eq!(
                    artifact.body,
                    if present {
                        "newer human edit"
                    } else {
                        "newer summary"
                    }
                );
                assert_eq!(
                    store.transcript(&key, None).unwrap().len(),
                    before.len() + 1,
                    "only the intervening writer may append an artifact event"
                );
            });
        }
    }

    fn say(rooms: &Rooms, key: &RoomKey, body: &str) {
        rooms
            .write(|store| {
                store.append_message(
                    key,
                    "alice",
                    RoomParticipantKind::Human,
                    RoomMessageKind::Message,
                    body,
                    Utc::now(),
                )
            })
            .expect("append");
    }

    /// The line of an agent that was called and may not answer.
    fn refuse(rooms: &Rooms, key: &RoomKey) {
        rooms
            .write(|store| {
                store.append_room_agent_admission_audit(
                    key,
                    ocean_store::RoomAgentAdmissionAuditInput {
                        admission_id: "admission".into(),
                        agent_member_id: "builder".into(),
                        agent_package_id: "package-only-in-the-audit".into(),
                        approved_definition_digest: None,
                        observed_definition_digest: "digest".into(),
                        generation: None,
                        operator_principal_id: Some("operator-only-in-the-audit".into()),
                        decision_id: None,
                        outcome: "refused".into(),
                        reason_code: "stale".into(),
                    },
                    Utc::now(),
                )
            })
            .expect("refusal");
    }

    /// One pass with a model that answers `reply` to the prompt it is given.
    async fn pass(
        rooms: &Rooms,
        key: &RoomKey,
        reply: impl FnOnce(&str) -> String,
    ) -> SummarizeOutcome {
        summarize_room(rooms, input(key), |_, _, prompt| {
            let reply = reply(&prompt);
            async move { Ok::<_, &'static str>((reply, "model-x".into())) }
        })
        .await
    }

    /// Every fact of the last summary reaches the model again, however far the room
    /// went on, and the messages it covers do not.
    #[tokio::test]
    async fn a_second_summary_is_written_from_the_first_and_what_is_new() {
        let key = RoomKey::new("second");
        let rooms = room_with_messages(&key, 2);
        let first = pass(&rooms, &key, |_| "Berlin was chosen.".into()).await;
        let SummarizeOutcome::Wrote {
            created: true,
            artifact: first,
            to_seq,
            has_more: false,
            message,
            ..
        } = first
        else {
            panic!("expected a first summary: {first:?}");
        };
        assert_eq!(first.covers_seq, Some(to_seq));
        assert_eq!(message.body, "alice created note 'Room summary'");
        assert!(first.body.starts_with("_Generated by `model-x` at "));

        say(&rooms, &key, "the launch moves to May");
        let second = pass(&rooms, &key, |prompt| {
            let (_, rest) = prompt.split_once("--- summary so far ---\n").unwrap();
            let (so_far, rest) = rest.split_once("\n--- end").unwrap();
            assert!(rest.contains("the launch moves to May"));
            assert!(!prompt.contains("message 1"), "it was covered: {prompt}");
            assert_eq!(so_far, "Berlin was chosen.", "no header, just the words");
            format!("{so_far} The launch is in May.")
        })
        .await;
        let SummarizeOutcome::Wrote {
            created: false,
            artifact: second,
            ..
        } = second
        else {
            panic!("expected a second summary: {second:?}");
        };
        assert!(second
            .body
            .ends_with("Berlin was chosen. The launch is in May.\n"));
        assert!(second.covers_seq > first.covers_seq);
        let artifacts = rooms.read(|store| store.artifacts(&key)).unwrap();
        assert_eq!(artifacts.len(), 1, "a room has one summary");
    }

    #[tokio::test]
    async fn the_same_words_move_the_reach_and_nothing_else() {
        let key = RoomKey::new("same");
        let rooms = room_with_messages(&key, 2);
        pass(&rooms, &key, |_| "Nothing happens.".into()).await;
        let invoked = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let nothing_new =
            summarize_room(&rooms, input(&key), provider_must_not_run(invoked.clone())).await;
        assert!(matches!(nothing_new, SummarizeOutcome::Unchanged { .. }));
        assert!(!invoked.load(std::sync::atomic::Ordering::SeqCst));

        say(&rooms, &key, "still nothing");
        let rows = |store: &RoomReader| store.transcript(&key, None).unwrap().len();
        let before = rooms.read(rows);
        let same = pass(&rooms, &key, |_| " Nothing happens. ".into()).await;
        let SummarizeOutcome::Unchanged { artifact } = same else {
            panic!("the words are the same: {same:?}");
        };
        assert_eq!(artifact.version, 1);
        assert_eq!(artifact.covers_seq, Some(before as u64 - 1));
        assert_eq!(rooms.read(rows), before);
    }

    #[tokio::test]
    async fn a_room_with_no_messages_never_reaches_the_provider() {
        let key = RoomKey::new("bare");
        let rooms = room_with_messages(&key, 0);
        let invoked = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let outcome =
            summarize_room(&rooms, input(&key), provider_must_not_run(invoked.clone())).await;
        assert!(matches!(outcome, SummarizeOutcome::NoMessages));
        assert!(!invoked.load(std::sync::atomic::Ordering::SeqCst));
        let artifacts = rooms.read(|store| store.artifacts(&key)).unwrap();
        assert!(artifacts.is_empty(), "nothing is written for an empty room");
    }

    /// The first summary of a long room begins at its end and says that it is
    /// partial, and so does each one written from it. Every other pass takes the
    /// oldest messages first, so that none is passed over.
    #[tokio::test]
    async fn a_long_room_starts_at_its_end_and_then_passes_nothing_over() {
        let key = RoomKey::new("long");
        let rooms = room_with_messages(&key, WINDOW_ROWS + 5);
        let first = pass(&rooms, &key, |prompt| {
            assert!(prompt.contains(&format!("message {}\n", WINDOW_ROWS + 4)));
            assert!(!prompt.contains("message 0\n"));
            "the end".into()
        })
        .await;
        let SummarizeOutcome::Wrote {
            artifact,
            messages_summarized: WINDOW_ROWS,
            has_more: true,
            ..
        } = first
        else {
            panic!("expected a full window: {first:?}");
        };
        assert!(artifact.body.contains(PARTIAL));

        for i in 0..80 {
            say(&rooms, &key, &format!("new {i} {}", "x".repeat(5_000)));
        }
        let mut seen = String::new();
        for _ in 0..2 {
            let next = pass(&rooms, &key, |prompt| {
                seen.push_str(prompt);
                format!("summary {}", seen.len())
            })
            .await;
            let SummarizeOutcome::Wrote { artifact, .. } = next else {
                panic!("expected a summary: {next:?}");
            };
            assert!(artifact.body.contains(PARTIAL));
        }
        for i in 0..80 {
            assert_eq!(seen.matches(&format!("alice: new {i} ")).count(), 1, "{i}");
        }
    }

    /// However many lines Ocean wrote itself since the last summary, or before the
    /// first, the messages around them are read.
    #[tokio::test]
    async fn lines_that_nobody_said_do_not_hold_a_summary_up() {
        let key = RoomKey::new("refusals");
        let rooms = room_with_messages(&key, 3);
        let refusals = || (0..WINDOW_ROWS).for_each(|_| refuse(&rooms, &key));
        refusals();
        let first = pass(&rooms, &key, |prompt| {
            assert!(prompt.contains("alice: message 0\n"));
            "first".into()
        })
        .await;
        assert!(
            matches!(
                first,
                SummarizeOutcome::Wrote {
                    has_more: false,
                    ..
                }
            ),
            "{first:?}"
        );

        refusals();
        say(&rooms, &key, "the launch moves to May");
        let second = pass(&rooms, &key, |prompt| {
            assert!(prompt.contains("alice: the launch moves to May\n"));
            "second".into()
        })
        .await;
        assert!(
            matches!(second, SummarizeOutcome::Wrote { .. }),
            "{second:?}"
        );
        let after = pass(&rooms, &key, |_| unreachable!()).await;
        assert!(matches!(after, SummarizeOutcome::Unchanged { .. }));
    }

    #[test]
    fn words_of_a_person_are_taken_whole() {
        for body in [
            "Human notes\n\nmore",
            "_Generated by hand_\n\nmore",
            "plain",
        ] {
            assert_eq!(words(body), (body, false));
        }
        let made = |partial| summary_body("m", "text\n\nmore", 7, partial, Utc::now());
        assert!(made(false).contains("up to message #7._"));
        assert_eq!(words(&made(false)), ("text\n\nmore", false));
        assert_eq!(words(&made(true)), ("text\n\nmore", true));
    }

    fn room_whose_agent_reads_the_summary(key: &RoomKey, messages: usize) -> Rooms {
        let rooms = room_with_messages(key, messages);
        rooms
            .write(|store| {
                let decision = ocean_store::AuthorizeAgentInput {
                    agent_member_id: "helper".into(),
                    agent_package_id: "helper".into(),
                    agent_definition_digest: "digest".into(),
                    agent_definition_revision: None,
                    display_name: "Helper".into(),
                    owner_member_id: "alice".into(),
                    authorized_by: "operator".into(),
                    activation_policy: ocean_store::ActivationPolicy::Mention,
                    context_policy: ocean_store::ContextPolicy::RoomHistory,
                    memory_scope: ocean_store::MemoryScope::None,
                    requested_capabilities: vec![],
                    room_capability_grants: vec![],
                    decision_id: "decision".into(),
                    request_digest: "request".into(),
                };
                store.authorize_room_agent(key, decision, Utc::now())
            })
            .unwrap();
        rooms
    }

    /// The daemon's own loop: the messages of a room whose agent reads the summary
    /// lead to one, without anybody asking. A model that fails is left in peace, and
    /// the room keeps the summary it had.
    #[tokio::test]
    async fn enough_new_messages_write_a_summary_without_a_person() {
        let key = RoomKey::new("busy");
        let few = SUMMARY_AFTER_MESSAGES as usize - 1;
        let rooms = room_whose_agent_reads_the_summary(&key, few);

        let shutdown = CancellationToken::new();
        let (passes, mut passed) = tokio::sync::mpsc::unbounded_channel();
        let task = {
            let (rooms, shutdown) = (rooms.clone(), shutdown.clone());
            tokio::spawn(async move {
                let count = std::sync::atomic::AtomicUsize::new(0);
                keep_current(&rooms, &shutdown, |key| {
                    let works = count.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0;
                    let (rooms, passes) = (rooms.clone(), passes.clone());
                    async move {
                        let input = SummarizeInput {
                            requested_by: None,
                            ..input(&key)
                        };
                        let outcome = summarize_room(&rooms, input, |_, _, _| async move {
                            works
                                .then(|| ("The words.".to_string(), "model-x".to_string()))
                                .ok_or("no model")
                        })
                        .await;
                        passes.send(()).unwrap();
                        Some(outcome)
                    }
                })
                .await;
            })
        };
        let speak = || {
            say(&rooms, &key, "one more");
            let newest = rooms.read(|store| store.transcript(&key, None)).unwrap();
            rooms.wakes().message(&key, newest.last().unwrap());
        };
        let within = Duration::from_secs(20);
        // The loop has to listen before anybody speaks.
        tokio::task::yield_now().await;
        speak();
        tokio::time::timeout(within, passed.recv())
            .await
            .expect("the message that makes it enough starts a pass");
        for _ in 0..few + 3 {
            speak();
            tokio::task::yield_now().await;
        }
        tokio::time::timeout(within, passed.recv())
            .await
            .expect("as many again start the next one");
        shutdown.cancel();
        task.await.unwrap();
        assert!(passed.try_recv().is_err(), "it failed and is not repeated");
        let summary = rooms
            .read(|store| store.artifact(&key, ROOM_SUMMARY_ID))
            .unwrap()
            .unwrap();
        assert_eq!(
            (summary.created_by.as_str(), summary.version),
            ("system", 1)
        );
        assert!(summary.body.ends_with("The words.\n"));
    }

    /// A shared room has a heartbeat and an agent's work has steps, also at night. A
    /// failed pass costs a request to a model and must not be repeated because of them.
    #[tokio::test(start_paused = true)]
    async fn only_a_message_starts_a_pass() {
        let key = RoomKey::new("busy");
        let rooms = room_whose_agent_reads_the_summary(&key, SUMMARY_AFTER_MESSAGES as usize);
        let due = rooms.read(|store| store.summary_is_due(&key, SUMMARY_AFTER_MESSAGES));
        assert!(due.unwrap());
        let shutdown = CancellationToken::new();
        let passes = std::cell::Cell::new(0);
        let keep = keep_current(&rooms, &shutdown, |_| {
            passes.set(passes.get() + 1);
            async { None }
        });
        let room = async {
            tokio::task::yield_now().await;
            rooms.wakes().access(&key);
            rooms.wakes().cursor(&key);
            rooms.wakes().listing(&key);
            tokio::time::sleep(Duration::from_secs(1)).await;
            assert_eq!(passes.get(), 0, "nobody has said anything");
            let newest = rooms.read(|store| store.transcript(&key, None)).unwrap();
            rooms.wakes().message(&key, newest.last().unwrap());
            tokio::time::sleep(Duration::from_secs(1)).await;
            assert_eq!(passes.get(), 1);
            shutdown.cancel();
        };
        tokio::join!(keep, room);
    }
}
