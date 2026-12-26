//! Scheduled wakes for bound room agents (issue #501).
//!
//! A room agent used to wake only when a person @-mentioned it. An owner can
//! now attach a `RoomAgentSchedule` to an agent's per-room settings, and this
//! module is the daemon's scheduler: it wakes each scheduled binding on its
//! cadence, keeps each agent inside its daily cap and quiet hours, never
//! interrupts an agent that is mid-turn, and resumes from durable state after
//! a restart.
//!
//! Division of labor, kept exact on purpose:
//!
//! - **`ocean-core`** owns the `RoomAgentSchedule` shape and nothing else.
//! - **`ocean-store`** owns durability: the schedule lives in
//!   `room_agent_settings`, and `room_agent_schedule_state` holds when each
//!   agent is next due and how many wakes it has had today.
//! - **This module** decides *when* and *whether*, and hands a due binding to
//!   [`persistent_rooms::spawn_room_agent_turn`] exactly as a mention would.
//!   The turn is admitted by the ordinary binding gate, so a schedule can
//!   never widen what an agent may do; it only adds one more way for its
//!   owner to ask it to speak.
//!
//! Nothing here constructs a `RoomTriggerEvent::Schedule` for the room's
//! trigger policy: that policy belongs to the room and convenes whoever it
//! names, whereas a schedule is one owner's instruction about one agent.

use std::time::Duration;

use chrono::{DateTime, Timelike, Utc};
use ocean_core::RoomKey;
use ocean_store::ScheduledRoomAgent;

use super::persistent_rooms;
use super::room_agent_authority::{self, AdmissionTrigger};
use super::room_resources::FOLDER_DOES_NOT_ANSWER;
use super::AppState;

/// How often the scheduler looks for a due wake. Shorter than the shortest
/// cadence, so a one-minute schedule wakes within one poll of being due.
pub(super) const SCHEDULER_POLL_INTERVAL: Duration = Duration::from_secs(15);

/// Why a scheduled binding did not wake on a pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TickSkip {
    /// Not due yet at the pass's clock.
    NotDue,
    /// The agent already has a live turn in this room, the daemon has as many turns
    /// as it may, or the room is still connecting.
    AgentBusy,
    /// The agent is not in the room any more, or its folder does not load.
    Missing,
    /// The agent may not or cannot answer. The room says why.
    Refused,
    /// The agent has used every wake allowed for the current UTC day.
    DailyCapReached,
    /// The pass's clock is inside the schedule's quiet hours.
    QuietHours,
}

/// What one scheduler pass decided about one scheduled binding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TickOutcome {
    /// The binding should wake: its turn is queued by [`fire`].
    Woken,
    /// Not woken. Once initialized, its stored position is unchanged, so a
    /// deferred wake is never silently dropped. Only one that needs a person first
    /// (`Missing`, `Refused`) moves on, and the room says why.
    Skipped(TickSkip),
}

/// Where a binding's schedule stands: when it is next due, and how many wakes
/// it has had on one UTC calendar day.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct SchedulePosition {
    pub(super) next_due_at: DateTime<Utc>,
    /// UTC calendar day `fired_today` counts wakes for, `YYYY-MM-DD`.
    pub(super) day: String,
    pub(super) fired_today: u64,
}

/// The cadence as a `chrono` duration. The daemon refuses a schedule outside
/// `1..=10080` minutes on write, so this never overflows.
fn cadence(schedule: &ocean_core::RoomAgentSchedule) -> chrono::Duration {
    chrono::Duration::minutes(i64::from(schedule.every_minutes))
}

/// The UTC calendar day of `at`, `YYYY-MM-DD`.
fn utc_day(at: DateTime<Utc>) -> String {
    at.format("%Y-%m-%d").to_string()
}

/// Load a binding's position, durably placing a new schedule one full cadence
/// after `now` before the first NotDue skip. Later passes (including after a
/// restart) must reuse that deadline, not move it forward with the clock.
/// Refused authority or a failed write must not evaluate an unpersisted position.
fn position_at(
    store: &mut ocean_store::RoomWriter,
    agent: &ScheduledRoomAgent,
    now: DateTime<Utc>,
) -> Result<Option<SchedulePosition>, ocean_store::RoomStoreError> {
    let stored = match agent.state.as_ref() {
        Some(stored) => stored.clone(),
        None => {
            let Some(stored) = store.put_room_agent_schedule_state(
                agent,
                now + cadence(&agent.schedule),
                &utc_day(now),
                0,
            )?
            else {
                return Ok(None);
            };
            stored
        }
    };
    Ok(Some(SchedulePosition {
        next_due_at: stored.next_due_at,
        day: stored.day,
        fired_today: stored.fired_today,
    }))
}

/// Whether a scheduled binding should wake at `now`. Pure: no I/O. `busy` is
/// supplied by the caller, which alone can see the live request registry.
///
/// A new UTC day restores the daily cap before it is consulted, so
/// yesterday's wakes never count against today's.
pub(super) fn evaluate_tick(
    schedule: &ocean_core::RoomAgentSchedule,
    position: &SchedulePosition,
    now: DateTime<Utc>,
    busy: bool,
) -> TickOutcome {
    let skip = |reason| TickOutcome::Skipped(reason);
    if now < position.next_due_at {
        return skip(TickSkip::NotDue);
    }
    if busy {
        return skip(TickSkip::AgentBusy);
    }
    let fired_today = if position.day == utc_day(now) {
        position.fired_today
    } else {
        0
    };
    if fired_today >= u64::from(schedule.daily_cap) {
        return skip(TickSkip::DailyCapReached);
    }
    if schedule
        .quiet_hours
        .is_some_and(|quiet| quiet.contains(now.hour()))
    {
        return skip(TickSkip::QuietHours);
    }
    TickOutcome::Woken
}

/// The position after a wake fired at `now`: due again one cadence later,
/// today's count including this wake.
pub(super) fn position_after_wake(
    schedule: &ocean_core::RoomAgentSchedule,
    now: DateTime<Utc>,
    previous: &SchedulePosition,
) -> SchedulePosition {
    let same_day = previous.day == utc_day(now);
    SchedulePosition {
        next_due_at: now + cadence(schedule),
        day: utc_day(now),
        fired_today: if same_day { previous.fired_today } else { 0 } + 1,
    }
}

/// Whether `agent_member_id` has a live (non-terminal) turn registered in
/// `room`. A scheduled wake never interrupts one that is already running.
pub(super) async fn agent_is_busy(state: &AppState, room: &RoomKey, agent_member_id: &str) -> bool {
    state.requests.read().await.values().any(|control| {
        control
            .room_agent_authority
            .as_ref()
            .is_some_and(|authority| {
                &authority.room == room
                    && authority.agent_member_id == agent_member_id
                    && !control.status.state.is_terminal()
            })
    })
}

/// One scheduler pass: read every scheduled binding, decide each one, queue a
/// turn for each due wake and persist its next position.
///
/// New positions are persisted before evaluation; existing positions advance
/// once the turn was handed off, and the daily cap counts wakes that ran. A wake
/// on a full daemon is retried on the next pass. One that needs a person first is
/// next tried one cadence later: each try adds a line to the room.
pub(super) async fn run_pass(
    state: &AppState,
    now: DateTime<Utc>,
) -> Vec<(RoomKey, String, TickOutcome)> {
    let scheduled = match state.rooms.read(|store| store.scheduled_room_agents()) {
        Ok(scheduled) => scheduled,
        Err(error) => {
            tracing::warn!(error = %error, "room agent scheduler could not read schedules");
            return Vec::new();
        }
    };
    let mut outcomes = Vec::with_capacity(scheduled.len());
    for agent in scheduled {
        let position = match state.rooms.write(|store| position_at(store, &agent, now)) {
            Ok(Some(position)) => position,
            Ok(None) => continue,
            Err(error) => {
                tracing::warn!(room = %agent.room_id, agent = %agent.agent_member_id,
                    error = %error, "room agent scheduler could not initialize position");
                continue;
            }
        };
        let busy = agent_is_busy(state, &agent.room_id, &agent.agent_member_id).await;
        let outcome = evaluate_tick(&agent.schedule, &position, now, busy);
        let decided = match outcome {
            TickOutcome::Woken => wake(state, &agent, &position, now).await,
            skipped => skipped,
        };
        outcomes.push((agent.room_id, agent.agent_member_id, decided));
    }
    outcomes
}

/// Queue one scheduled turn and, once it is handed off, persist the schedule's
/// next position. Every refusal is reported as the skip the caller can act on.
async fn wake(
    state: &AppState,
    agent: &ScheduledRoomAgent,
    position: &SchedulePosition,
    now: DateTime<Utc>,
) -> TickOutcome {
    let Some((package_id, roster_agent)) =
        resolve_wake_agent(state, &agent.room_id, &agent.agent_member_id)
    else {
        return TickOutcome::Skipped(TickSkip::Missing);
    };
    let (admission, turn_permit) = match room_agent_authority::admit_room_agent(
        state,
        &agent.room_id,
        &agent.agent_member_id,
        &package_id,
        AdmissionTrigger::Schedule,
    )
    .await
    {
        Ok(admitted) => admitted,
        Err(error) => {
            tracing::info!(room = %agent.room_id, agent = %agent.agent_member_id,
                reason = error.code(), "scheduled room-agent admission refused");
            if error.passes_by_itself() {
                return TickOutcome::Skipped(TickSkip::AgentBusy);
            }
            let missing = room_agent_authority::resolve_package(&package_id).is_err();
            return needs_a_person(
                state,
                agent,
                position,
                now,
                if missing {
                    TickSkip::Missing
                } else {
                    TickSkip::Refused
                },
            );
        }
    };
    if admission.settings_snapshot.schedule.as_ref() != Some(&agent.schedule) {
        return TickOutcome::Skipped(TickSkip::NotDue);
    }
    if let Err(code) = persistent_rooms::spawn_scheduled_room_agent_turn(
        state,
        &agent.room_id,
        &agent.agent_member_id,
        agent.schedule.every_minutes,
        admission,
        turn_permit,
        roster_agent,
    )
    .await
    {
        tracing::info!(room = %agent.room_id, agent = %agent.agent_member_id, reason = code,
            "scheduled room-agent turn refused before runtime dispatch");
        // Everything else means that the approval changed under the wake.
        return match code {
            "workspace_unavailable" | FOLDER_DOES_NOT_ANSWER => {
                needs_a_person(state, agent, position, now, TickSkip::Refused)
            }
            _ => TickOutcome::Skipped(TickSkip::AgentBusy),
        };
    }
    let after = position_after_wake(&agent.schedule, now, position);
    store_position(state, agent, &after);
    TickOutcome::Woken
}

/// A wake that the next passes cannot do either: it is tried again one cadence on.
fn needs_a_person(
    state: &AppState,
    agent: &ScheduledRoomAgent,
    position: &SchedulePosition,
    now: DateTime<Utc>,
    skip: TickSkip,
) -> TickOutcome {
    let after = SchedulePosition {
        next_due_at: now + cadence(&agent.schedule),
        ..position.clone()
    };
    store_position(state, agent, &after);
    TickOutcome::Skipped(skip)
}

/// Persist where the schedule stands after a wake. A schedule or binding that
/// changed since `agent` was read owns its new deadline: the store keeps it.
fn store_position(state: &AppState, agent: &ScheduledRoomAgent, after: &SchedulePosition) {
    let stored = state.rooms.write(|store| {
        store.put_room_agent_schedule_state(agent, after.next_due_at, &after.day, after.fired_today)
    });
    if let Err(error) = stored {
        tracing::warn!(room = %agent.room_id, agent = %agent.agent_member_id, error = %error,
            "room agent scheduler could not persist the next wake");
    }
}

/// The room roster's `Agent` participant for a bound agent, which is the shape
/// `spawn_room_agent_turn` names in the room. `None` when the room is gone or
/// the agent is no longer on its roster.
/// The package id and the room's `Agent` participant for a due wake. A local
/// roster agent is its own package id. A federated room's bound agent is named
/// by its local binding, and only when the credential-owning human owns it.
/// `None` otherwise, so the wake is skipped.
pub(super) fn resolve_wake_agent(
    state: &AppState,
    room: &RoomKey,
    agent_member_id: &str,
) -> Option<(String, ocean_core::RoomParticipant)> {
    state
        .rooms
        .read(|store| -> Result<_, ocean_store::RoomStoreError> {
            let roster = store.room_participants(room)?;
            if let Some(participant) = roster.into_iter().find(|participant| {
                participant.id == agent_member_id
                    && matches!(participant.kind, ocean_core::RoomParticipantKind::Agent)
            }) {
                return Ok(Some((participant.id.clone(), participant)));
            }
            if !room_agent_authority::federated_owned_agent_member(store, room, agent_member_id)? {
                return Ok(None);
            }
            let Some(name) = store.resolve_room_agent(room, agent_member_id)? else {
                return Ok(None);
            };
            let participant = ocean_core::RoomParticipant {
                id: agent_member_id.to_string(),
                display_name: name.clone(),
                kind: ocean_core::RoomParticipantKind::Agent,
            };
            Ok(Some((name, participant)))
        })
        .ok()
        .flatten()
}

/// The scheduler loop until `shutdown`: one pass on each poll, each pass in
/// its own task so a panic ends that pass and never the loop.
pub(super) async fn run_scheduler(state: AppState, shutdown: tokio_util::sync::CancellationToken) {
    let mut ticker = tokio::time::interval(SCHEDULER_POLL_INTERVAL);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    // The first tick completes immediately; a restart resumes from durable
    // positions, so an overdue binding wakes at once rather than a poll later.
    loop {
        ticker.tick().await;
        let pass_state = state.clone();
        let pass = tokio::spawn(async move { run_pass(&pass_state, Utc::now()).await });
        let outcome = tokio::select! {
            biased;
            _ = shutdown.cancelled() => break,
            outcome = pass => outcome,
        };
        if outcome.is_err() {
            tracing::warn!("room agent scheduler pass panicked; next pass continues");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ocean_core::{RoomAgentSchedule, RoomAgentSettings, RoomParticipant, RoomParticipantKind};
    use ocean_store::{
        ActivationPolicy, AuthorizeAgentInput, ContextPolicy, MemoryScope, RoomStore, RoomWriter,
    };

    fn seed_schedule(store: &mut RoomWriter, now: DateTime<Utc>) -> ScheduledRoomAgent {
        let room = RoomKey::new("scheduled");
        store.create(room.clone(), "Scheduled", None, now).unwrap();
        store
            .add_participant(
                &room,
                RoomParticipant {
                    id: "owner".into(),
                    kind: RoomParticipantKind::Human,
                    display_name: "Owner".into(),
                },
                now,
            )
            .unwrap();
        store
            .bootstrap_local_room_agent(
                &room,
                "owner",
                RoomParticipant {
                    id: "helper".into(),
                    kind: RoomParticipantKind::Agent,
                    display_name: "Helper".into(),
                },
                "helper",
                "operator",
                now,
            )
            .unwrap();
        store
            .authorize_room_agent(
                &room,
                AuthorizeAgentInput {
                    agent_member_id: "helper".into(),
                    agent_package_id: "helper".into(),
                    agent_definition_digest: "sha256:fixture".into(),
                    agent_definition_revision: None,
                    display_name: "Helper".into(),
                    owner_member_id: "owner".into(),
                    authorized_by: "operator".into(),
                    activation_policy: ActivationPolicy::Mention,
                    context_policy: ContextPolicy::InvocationOnly,
                    memory_scope: MemoryScope::None,
                    requested_capabilities: Vec::new(),
                    room_capability_grants: Vec::new(),
                    request_digest: "fixture".into(),
                    decision_id: uuid::Uuid::new_v4().to_string(),
                },
                now,
            )
            .unwrap();
        store
            .put_room_agent_settings(
                &room,
                "helper",
                &RoomAgentSettings {
                    schedule: Some(RoomAgentSchedule {
                        every_minutes: 60,
                        daily_cap: 24,
                        quiet_hours: None,
                    }),
                    ..Default::default()
                },
            )
            .unwrap();
        store.scheduled_room_agents().unwrap().remove(0)
    }

    #[test]
    fn initial_position_survives_polls_and_restart_until_due() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("rooms.db");
        let now = "2026-12-03T12:00:00Z".parse::<DateTime<Utc>>().unwrap();
        let mut store = RoomWriter::open(&path).unwrap();
        let agent = seed_schedule(&mut store, now);
        assert!(agent.state.is_none());
        let initial = position_at(&mut store, &agent, now).unwrap().unwrap();
        assert_eq!(initial.next_due_at, now + chrono::Duration::hours(1));
        assert_eq!(initial.fired_today, 0);
        assert_eq!(initial.day, utc_day(now));
        assert_eq!(
            evaluate_tick(&agent.schedule, &initial, now, false),
            TickOutcome::Skipped(TickSkip::NotDue)
        );
        for seconds in [15, 30, 3599] {
            let agent = store.scheduled_room_agents().unwrap().remove(0);
            let at = now + chrono::Duration::seconds(seconds);
            let position = position_at(&mut store, &agent, at).unwrap().unwrap();
            assert_eq!(position, initial);
            assert_eq!(
                evaluate_tick(&agent.schedule, &position, at, false),
                TickOutcome::Skipped(TickSkip::NotDue)
            );
        }
        drop(store);
        let mut store = RoomWriter::open(&path).unwrap();
        let agent = store.scheduled_room_agents().unwrap().remove(0);
        let position = position_at(&mut store, &agent, initial.next_due_at)
            .unwrap()
            .unwrap();
        assert_eq!(position, initial);
        assert_eq!(
            evaluate_tick(&agent.schedule, &position, initial.next_due_at, false),
            TickOutcome::Woken
        );
    }

    #[test]
    fn initial_position_refuses_stale_generation() {
        let mut store = RoomWriter::open_in_memory().unwrap();
        let now = "2026-12-03T12:00:00Z".parse::<DateTime<Utc>>().unwrap();
        let mut agent = seed_schedule(&mut store, now);
        agent.generation += 1;
        assert!(position_at(&mut store, &agent, now).unwrap().is_none());
        assert!(store.scheduled_room_agents().unwrap()[0].state.is_none());
    }

    /// An hourly agent whose `agent.toml` has an unknown key.
    #[tokio::test]
    async fn a_folder_that_does_not_load_is_refused_once_per_planned_wake() {
        use crate::tests::{
            isolated_room_fixture_state, process_env_guard_async, write_agent_fixture,
            TestEnvRestore,
        };
        let _guard = process_env_guard_async().await;
        let _env = TestEnvRestore::capture(&[
            "OCEAN_AGENTS_DIR",
            "OCEAN_AUTH_FILE",
            "OCEAN_CODEX_AUTH_FILE",
            "OCEAN_CONFIG_DIR",
            "OCEAN_MODEL",
            "OCEAN_YOLO",
        ]);
        let tmp = tempfile::tempdir().unwrap();
        let state = isolated_room_fixture_state(&tmp);
        let agents = tmp.path().join("agents");
        std::env::set_var("OCEAN_AGENTS_DIR", &agents);
        write_agent_fixture(&agents, "helper", "permissions = 'ask'", None);

        let start = "2026-12-03T12:00:00Z".parse::<DateTime<Utc>>().unwrap();
        let hour = chrono::Duration::hours(1);
        let room = state
            .rooms
            .write(|store| seed_schedule(store, start))
            .room_id;
        // The refusal rows in the room and the schedule's position after a pass.
        let pass = |at: DateTime<Utc>| {
            let (state, room) = (&state, &room);
            async move {
                run_pass(state, at).await;
                state.rooms.read(|store| {
                    let refusals = store.transcript(room, None).unwrap().into_iter();
                    let refusals = refusals.filter(|row| row.body.contains("\"refused\""));
                    let position = store
                        .scheduled_room_agents()
                        .unwrap()
                        .remove(0)
                        .state
                        .unwrap();
                    (refusals.count(), position.next_due_at, position.fired_today)
                })
            }
        };
        assert_eq!(pass(start).await, (0, start + hour, 0));
        for seconds in [0, 15, 30] {
            let at = start + hour + chrono::Duration::seconds(seconds);
            assert_eq!(pass(at).await, (1, start + hour * 2, 0), "{seconds}");
        }
        assert_eq!(pass(start + hour * 2).await, (2, start + hour * 3, 0));

        std::fs::remove_dir_all(agents.join("helper")).unwrap();
        let missed = run_pass(&state, start + hour * 3).await.remove(0).2;
        assert_eq!(missed, TickOutcome::Skipped(TickSkip::Missing));
        assert_eq!(pass(start + hour * 3).await, (3, start + hour * 4, 0));

        // A full daemon has room again soon, so this wake stays due.
        write_agent_fixture(&agents, "helper", "", None);
        let turns = state.turn_limiter.clone();
        let every = turns.available_permits() as u32;
        let _full = turns.acquire_many_owned(every).await.unwrap();
        assert_eq!(pass(start + hour * 4).await, (4, start + hour * 4, 0));
    }

    /// A room that is still connecting keeps the wake due and hears nothing of it.
    /// After that no pass can wake the agent, for nobody chose a folder for the room.
    #[tokio::test]
    async fn a_wake_that_is_refused_says_so_once_per_planned_wake() {
        use crate::tests::{
            authorize_room_agent_fixture, isolated_room_fixture_state, process_env_guard_async,
            write_agent_fixture, TestEnvRestore,
        };
        let _guard = process_env_guard_async().await;
        let _env = TestEnvRestore::capture(&[
            "OCEAN_AGENTS_DIR",
            "OCEAN_AUTH_FILE",
            "OCEAN_CODEX_AUTH_FILE",
            "OCEAN_CONFIG_DIR",
            "OCEAN_MODEL",
            "OCEAN_YOLO",
        ]);
        let tmp = tempfile::tempdir().unwrap();
        let state = isolated_room_fixture_state(&tmp);
        let agents = tmp.path().join("agents");
        std::env::set_var("OCEAN_AGENTS_DIR", &agents);
        write_agent_fixture(&agents, "helper", "", None);
        let start = "2026-12-03T12:00:00Z".parse::<DateTime<Utc>>().unwrap();
        let hour = chrono::Duration::hours(1);
        let room = state
            .rooms
            .write(|store| seed_schedule(store, start))
            .room_id;
        authorize_room_agent_fixture(
            &state,
            &room,
            "helper",
            ActivationPolicy::Mention,
            ContextPolicy::InvocationOnly,
        );

        run_pass(&state, start).await;
        let outcome = |passed: Vec<(RoomKey, String, TickOutcome)>| passed[0].2;
        let access = |access| {
            state
                .rooms
                .write(|store| {
                    store.update_room_access_safe(&room, Some(access), None, None)?;
                    store.transcript(&room, None)
                })
                .unwrap()
                .len()
        };
        let before = access(ocean_core::RoomAccessState::Connecting);
        let connecting = outcome(run_pass(&state, start + hour).await);
        assert_eq!(connecting, TickOutcome::Skipped(TickSkip::AgentBusy));
        assert_eq!(access(ocean_core::RoomAccessState::Local), before);

        let refused = outcome(run_pass(&state, start + hour).await);
        assert_eq!(refused, TickOutcome::Skipped(TickSkip::Refused));
        let next = outcome(run_pass(&state, start + hour).await);
        assert_eq!(next, TickOutcome::Skipped(TickSkip::NotDue));
        let reasons = state.rooms.read(|store| {
            let rows = store.transcript(&room, None).unwrap().into_iter();
            rows.filter(|row| row.body.contains("workspace_unavailable"))
                .count()
        });
        assert_eq!(reasons, 1);
    }

    #[test]
    fn cadence_matches_every_minutes() {
        let schedule = RoomAgentSchedule {
            every_minutes: 15,
            daily_cap: 24,
            quiet_hours: None,
        };
        assert_eq!(cadence(&schedule), chrono::Duration::minutes(15));
    }

    #[test]
    fn utc_day_formats_the_utc_calendar_day() {
        let at = "2026-03-01T23:59:59Z".parse::<DateTime<Utc>>().unwrap();
        assert_eq!(utc_day(at), "2026-03-01");
    }

    #[test]
    fn position_after_wake_advances_a_same_day_position() {
        let schedule = RoomAgentSchedule {
            every_minutes: 15,
            daily_cap: 24,
            quiet_hours: None,
        };
        let now = "2026-03-02T00:00:05Z".parse::<DateTime<Utc>>().unwrap();
        let previous = SchedulePosition {
            next_due_at: now - chrono::Duration::minutes(1),
            day: "2026-03-02".into(),
            fired_today: 2,
        };
        let after = position_after_wake(&schedule, now, &previous);
        assert_eq!(after.fired_today, 3);
        assert_eq!(after.day, "2026-03-02");
        assert_eq!(after.next_due_at, now + cadence(&schedule));
    }

    #[test]
    fn position_after_wake_rolls_over_to_a_new_utc_day() {
        let schedule = RoomAgentSchedule {
            every_minutes: 15,
            daily_cap: 24,
            quiet_hours: None,
        };
        let now = "2026-03-02T00:00:05Z".parse::<DateTime<Utc>>().unwrap();
        let previous = SchedulePosition {
            next_due_at: now - chrono::Duration::hours(1),
            day: "2026-03-01".into(),
            fired_today: 9,
        };
        let after = position_after_wake(&schedule, now, &previous);
        assert_eq!(after.fired_today, 1);
        assert_eq!(after.day, "2026-03-02");
        assert_eq!(after.next_due_at, now + cadence(&schedule));
    }
}
