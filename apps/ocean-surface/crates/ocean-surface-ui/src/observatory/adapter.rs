use futures_util::StreamExt;
use gloo_net::eventsource::futures::EventSource;
use gloo_net::http::Request;
use leptos::prelude::*;
use wasm_bindgen_futures::spawn_local;

mod snapshot_buffer;

use super::domain::{
    parse_cursor, EventEnvelope, IntegrityState, ObservatorySnapshot, ObservatoryState,
};
use super::reducer::{apply, from_snapshot_preserving_slots};
use super::replay::{
    apply_fetch_error, classify_http_error, finish_replay, fold_replay_page, replay_base,
    replay_path, replay_start, FetchError, ReplayPage, MAX_REPLAY_PAGES,
};
use snapshot_buffer::SnapshotBuffer;

/// How a snapshot fetch ended when it did not fail.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SnapshotOutcome {
    Fetched,
    /// Another fetch owns the live-event buffer and will land its own
    /// snapshot; nothing was requested or changed.
    Skipped,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ConnectionState {
    #[default]
    Connecting,
    Live,
    Resyncing,
    Offline,
    /// The daemon has no Observatory; no further requests are made.
    Unsupported,
    /// The live stream is paused while the rail shows a past cursor.
    Replay,
}

impl ConnectionState {
    pub fn label(self) -> &'static str {
        match self {
            Self::Connecting => "connecting",
            Self::Live => "live",
            Self::Resyncing => "resyncing",
            Self::Offline => "offline",
            Self::Unsupported => "unavailable",
            Self::Replay => "replay",
        }
    }
}

#[derive(Clone, Copy)]
pub struct ObservatoryClient {
    pub state: RwSignal<ObservatoryState>,
    pub connection: RwSignal<ConnectionState>,
    pub loading: RwSignal<bool>,
    generation: RwSignal<u64>,
    /// Generation of the connect loop currently running, if any.
    running: RwSignal<Option<u64>>,
    /// Live events received while a refresh snapshot is in flight. The daemon
    /// builds the snapshot at a watermark W while the stream keeps delivering
    /// W+1.., so the snapshot alone would move the cursor back to W and make
    /// the reducer see a false gap. `reconcile_snapshot` folds these on top.
    /// One fetch owns the buffer at a time.
    buffering: RwSignal<SnapshotBuffer>,
}

impl ObservatoryClient {
    pub fn new() -> Self {
        Self {
            state: RwSignal::new(ObservatoryState::default()),
            connection: RwSignal::new(ConnectionState::Connecting),
            loading: RwSignal::new(true),
            generation: RwSignal::new(0),
            running: RwSignal::new(None),
            buffering: RwSignal::new(SnapshotBuffer::default()),
        }
    }

    pub fn connect(self, base_url: RwSignal<String>) {
        let generation = self
            .generation
            .try_update(|generation| {
                *generation = generation.wrapping_add(1);
                *generation
            })
            .unwrap_or(0);
        self.running.set(Some(generation));
        spawn_local(async move {
            self.run_connect(base_url, generation).await;
            // A newer loop owns the marker; only clear our own.
            if self.running.get_untracked() == Some(generation) {
                self.running.set(None);
            }
        });
    }

    async fn run_connect(self, base_url: RwSignal<String>, generation: u64) {
        loop {
            if self.generation.get_untracked() != generation {
                break;
            }
            self.connection.set(ConnectionState::Connecting);
            let base = base_url.get_untracked();
            match self.fetch_snapshot(&base).await {
                Ok(SnapshotOutcome::Fetched) => {}
                Ok(SnapshotOutcome::Skipped) => {
                    // A Refresh is landing the snapshot; wait for it before
                    // opening the stream at its cursor.
                    gloo_timers::future::TimeoutFuture::new(500).await;
                    continue;
                }
                Err(error) => {
                    let unsupported = error.is_unsupported();
                    self.fail(error);
                    if unsupported {
                        // Retrying cannot add routes; a Refresh starts over.
                        break;
                    }
                    gloo_timers::future::TimeoutFuture::new(2_000).await;
                    continue;
                }
            }
            let cursor = self.state.get_untracked().cursor;
            let stream_url = endpoint(&base, &format!("/v1/observatory/events?after={cursor}"));
            let mut source = match EventSource::new(&stream_url) {
                Ok(source) => source,
                Err(error) => {
                    self.fail(FetchError::Network(format!(
                        "event stream unavailable: {error}"
                    )));
                    gloo_timers::future::TimeoutFuture::new(2_000).await;
                    continue;
                }
            };
            let message = match source.subscribe("message") {
                Ok(stream) => stream,
                Err(error) => {
                    self.fail(FetchError::Network(format!(
                        "event stream unavailable: {error}"
                    )));
                    gloo_timers::future::TimeoutFuture::new(2_000).await;
                    continue;
                }
            };
            let reset = match source.subscribe("reset") {
                Ok(stream) => stream,
                Err(error) => {
                    self.fail(FetchError::Network(format!(
                        "reset stream unavailable: {error}"
                    )));
                    gloo_timers::future::TimeoutFuture::new(2_000).await;
                    continue;
                }
            };
            self.connection.set(ConnectionState::Live);
            self.loading.set(false);
            let mut stream = futures_util::stream::select(message, reset);
            let mut needs_snapshot = false;
            while let Some(frame) = stream.next().await {
                if self.generation.get_untracked() != generation {
                    source.close();
                    return;
                }
                let Ok((event_name, message)) = frame else {
                    break;
                };
                if event_name == "reset" {
                    needs_snapshot = true;
                    break;
                }
                let Some(data) = message.data().as_string() else {
                    continue;
                };
                match serde_json::from_str::<EventEnvelope>(&data) {
                    Ok(event) => {
                        if self
                            .buffering
                            .try_update_untracked(|buffer| buffer.push(event.clone()))
                            .unwrap_or(false)
                        {
                            continue;
                        }
                        self.state.update(|state| {
                            *state = apply(state.clone(), event);
                        });
                        if matches!(
                            self.state.get_untracked().integrity,
                            IntegrityState::Gap | IntegrityState::Stale
                        ) {
                            needs_snapshot = true;
                            break;
                        }
                    }
                    Err(error) => {
                        log::warn!("unparseable Observatory frame: {error}");
                    }
                }
            }
            source.close();
            if needs_snapshot {
                self.connection.set(ConnectionState::Resyncing);
                let _ = self.fetch_snapshot(&base).await;
            } else {
                self.connection.set(ConnectionState::Offline);
                self.state.update(|state| {
                    state.integrity = IntegrityState::Disconnected;
                });
            }
            gloo_timers::future::TimeoutFuture::new(1_200).await;
        }
    }

    pub fn stop(self) {
        self.generation
            .update(|generation| *generation = generation.wrapping_add(1));
    }

    pub fn refresh(self, base_url: RwSignal<String>) {
        if !loop_is_running(
            self.running.get_untracked(),
            self.generation.get_untracked(),
        ) {
            // The loop ended (unsupported daemon, stop): start over with a
            // snapshot and the live stream, as `connect` does.
            self.connect(base_url);
            return;
        }
        let base = base_url.get_untracked();
        spawn_local(async move {
            if self.buffering.with_untracked(SnapshotBuffer::is_active) {
                // A snapshot is already in flight and will land on its own.
                return;
            }
            self.connection.set(ConnectionState::Resyncing);
            match self.fetch_snapshot(&base).await {
                Ok(SnapshotOutcome::Fetched) => self.connection.set(ConnectionState::Live),
                Ok(SnapshotOutcome::Skipped) => {}
                Err(error) => self.fail(error),
            }
        });
    }

    /// Show the floor as it was at `target`. The daemon snapshots only its
    /// current watermark (`409 snapshot_not_historical` otherwise), so the
    /// past is rebuilt by folding `/v1/observatory/replay` pages through
    /// `target` with the live reducer. Stops the live stream; a newer scrub,
    /// Live, or close cancels this one.
    pub fn replay_to(self, base_url: RwSignal<String>, target: u64) {
        let base = base_url.get_untracked();
        let generation = self
            .generation
            .try_update(|generation| {
                *generation = generation.wrapping_add(1);
                *generation
            })
            .unwrap_or(0);
        spawn_local(async move {
            self.loading.set(true);
            self.connection.set(ConnectionState::Replay);
            match self.fold_replay(&base, target, generation).await {
                Ok(Some(state)) => {
                    self.state.set(state);
                    self.loading.set(false);
                }
                Ok(None) => {}
                Err(error) => {
                    if self.generation.get_untracked() == generation {
                        self.fail(error);
                    }
                }
            }
        });
    }

    /// `Ok(None)` when superseded by a newer generation.
    async fn fold_replay(
        &self,
        base: &str,
        target: u64,
        generation: u64,
    ) -> Result<Option<ObservatoryState>, FetchError> {
        let previous = self.state.get_untracked();
        let mut state = replay_base(&previous);
        let mut after = replay_start(previous.earliest_cursor);
        let mut pages = 0;
        while after < target {
            if pages == MAX_REPLAY_PAGES {
                return Err(FetchError::ReplayUnavailable(format!(
                    "more than {MAX_REPLAY_PAGES} replay pages to reach cursor {target}"
                )));
            }
            pages += 1;
            let response = Request::get(&endpoint(base, &replay_path(after, target)))
                .send()
                .await
                .map_err(|error| FetchError::Network(format!("replay unavailable: {error}")))?;
            if !response.ok() {
                let status = response.status();
                let detail = response.text().await.unwrap_or_default();
                return Err(classify_http_error(status, &detail, true));
            }
            let page = response
                .json::<ReplayPage>()
                .await
                .map_err(|error| FetchError::Invalid(format!("replay page invalid: {error}")))?;
            if self.generation.get_untracked() != generation {
                return Ok(None);
            }
            state = fold_replay_page(state, &page, target);
            match page.next_after {
                Some(next) if page.has_more && !page.complete && next > after => after = next,
                _ => break,
            }
        }
        if self.generation.get_untracked() != generation {
            return Ok(None);
        }
        Ok(Some(finish_replay(state, target)))
    }

    async fn fetch_snapshot(&self, base: &str) -> Result<SnapshotOutcome, FetchError> {
        // The stream keeps running while the snapshot is built and fetched:
        // hold what it delivers until the snapshot lands. One fetch owns the
        // buffer; a second would discard or steal what the first holds.
        let Some(token) = self
            .buffering
            .try_update_untracked(|buffer| buffer.begin())
            .flatten()
        else {
            return Ok(SnapshotOutcome::Skipped);
        };
        self.loading.set(true);
        let snapshot = match request_snapshot(base).await {
            Ok(snapshot) => snapshot,
            Err(error) => {
                // Nothing will reconcile against a snapshot that never came:
                // let the held events through instead of dropping them.
                let held = self
                    .buffering
                    .try_update_untracked(|buffer| buffer.take(token))
                    .flatten()
                    .unwrap_or_default();
                for event in held {
                    self.state.update(|state| {
                        *state = apply(state.clone(), event);
                    });
                }
                return Err(error);
            }
        };
        let buffered = self
            .buffering
            .try_update_untracked(|buffer| buffer.take(token))
            .flatten()
            .unwrap_or_default();
        // Preserve the session-local slot registry across refreshes, resyncs,
        // and replay scrubbing so existing cubicles never move.
        let previous = self.state.get_untracked();
        self.state
            .set(reconcile_snapshot(snapshot, &previous, buffered));
        self.loading.set(false);
        Ok(SnapshotOutcome::Fetched)
    }

    /// Record a failed fetch. Only a genuine connection loss reads as
    /// offline; `409 snapshot_not_historical` and other replay-range answers
    /// mean history is unavailable while the daemon stays reachable.
    fn fail(&self, error: FetchError) {
        self.loading.set(false);
        // The buffer is not touched here: it belongs to the fetch that began
        // it, which releases it (and flushes it on failure) itself.
        let mut disconnected = true;
        self.state.update(|state| {
            disconnected = apply_fetch_error(state, &error);
        });
        self.connection.set(if error.is_unsupported() {
            ConnectionState::Unsupported
        } else if disconnected {
            ConnectionState::Offline
        } else {
            ConnectionState::Replay
        });
    }
}

async fn request_snapshot(base: &str) -> Result<ObservatorySnapshot, FetchError> {
    let response = Request::get(&endpoint(base, "/v1/observatory/snapshot"))
        .send()
        .await
        .map_err(|error| FetchError::Network(format!("snapshot unavailable: {error}")))?;
    if !response.ok() {
        let status = response.status();
        let detail = response.text().await.unwrap_or_default();
        return Err(classify_http_error(status, &detail, false));
    }
    response
        .json::<ObservatorySnapshot>()
        .await
        .map_err(|error| FetchError::Invalid(format!("snapshot invalid: {error}")))
}

/// Reset to `snapshot` and fold `buffered` on top in cursor order, so a
/// refresh never moves the floor back to the watermark nor drops the events
/// the stream delivered while the snapshot was in flight (reducer contract
/// §3.8). Events at or below the watermark are already in the snapshot and
/// are dropped.
pub fn reconcile_snapshot(
    snapshot: ObservatorySnapshot,
    previous: &ObservatoryState,
    buffered: impl IntoIterator<Item = EventEnvelope>,
) -> ObservatoryState {
    let mut state = from_snapshot_preserving_slots(snapshot, previous);
    let watermark = state.cursor;
    let mut buffered: Vec<_> = buffered.into_iter().collect();
    buffered.sort_by_key(|event| parse_cursor(&event.cursor));
    for event in buffered {
        if parse_cursor(&event.cursor) > watermark {
            state = apply(state, event);
        }
    }
    state
}

/// The connect loop of the current generation is still running.
fn loop_is_running(running: Option<u64>, generation: u64) -> bool {
    running == Some(generation)
}

fn endpoint(base: &str, path: &str) -> String {
    if base.trim().is_empty() {
        path.to_owned()
    } else {
        format!("{}{}", base.trim_end_matches('/'), path)
    }
}

#[cfg(test)]
mod tests {
    use super::snapshot_buffer::SnapshotBuffer;
    use super::{endpoint, loop_is_running, reconcile_snapshot};
    use crate::observatory::domain::{
        Correlation, EventEnvelope, EventKind, EventPayload, ExecutionPhase, IntegrityState,
        ObservatorySnapshot, ObservatoryState, Producer, Topology, TruthProvenance,
    };
    use crate::observatory::reducer::apply;

    #[test]
    fn refresh_restarts_only_a_stopped_connect_loop() {
        assert!(loop_is_running(Some(3), 3));
        // Loop exited after an unsupported answer.
        assert!(!loop_is_running(None, 3));
        // Stopped or superseded by a newer generation.
        assert!(!loop_is_running(Some(2), 3));
    }

    fn admitted(cursor: u64) -> EventEnvelope {
        EventEnvelope {
            schema_version: 1,
            cursor: cursor.to_string(),
            event_id: format!("event-{cursor}"),
            observatory_id: "obs".into(),
            daemon_instance_id: "boot".into(),
            occurred_at: cursor.to_string(),
            recorded_at: cursor.to_string(),
            kind: EventKind::ExecutionAdmitted,
            truth: TruthProvenance::HostObserved,
            producer: Producer::default(),
            topology: Topology {
                execution_id: format!("exec-{cursor}"),
                ..Default::default()
            },
            correlation: Correlation::default(),
            payload: EventPayload::ExecutionAdmitted {
                phase: ExecutionPhase::Admitted,
                labels: vec![format!("agent {cursor}")],
            },
        }
    }

    fn snapshot_at(watermark: u64) -> ObservatorySnapshot {
        ObservatorySnapshot {
            watermark_cursor: watermark.to_string(),
            earliest_available_cursor: "1".into(),
            observatory_id: "obs".into(),
            daemon_instance_id: "boot".into(),
            ..Default::default()
        }
    }

    #[test]
    fn refresh_folds_events_buffered_while_the_snapshot_was_in_flight() {
        // The floor was at 8 when Refresh started; the daemon snapshotted at
        // 10 and the stream delivered 9, 11 and 12 before the response landed.
        let mut state = apply(ObservatoryState::default(), admitted(7));
        state = apply(state, admitted(8));
        let reconciled = reconcile_snapshot(
            snapshot_at(10),
            &state,
            [admitted(9), admitted(11), admitted(12)],
        );
        assert_eq!(reconciled.cursor, 12);
        assert_eq!(reconciled.integrity, IntegrityState::Live);
        assert!(reconciled.nodes.contains_key("exec-11"));
        assert!(reconciled.nodes.contains_key("exec-12"));
        assert!(!reconciled.seen_event_ids.contains("event-9"));
    }

    #[test]
    fn overlapping_fetches_share_no_buffer_and_drop_no_event() {
        // Refresh clicked twice (or during a resync) while events stream.
        let mut buffer = SnapshotBuffer::default();
        let mut state = apply(ObservatoryState::default(), admitted(8));
        let first = buffer.begin().expect("fetch A owns the buffer");
        assert!(buffer.push(admitted(11)));
        // Fetch B finds A in flight: it is skipped and touches nothing.
        assert!(buffer.begin().is_none());
        assert!(buffer.push(admitted(12)));
        // A lands at watermark 10 and takes everything the stream delivered.
        let held = buffer.take(first).expect("A releases its own buffer");
        state = reconcile_snapshot(snapshot_at(10), &state, held);
        assert_eq!(state.cursor, 12);
        assert_eq!(state.integrity, IntegrityState::Live);
        assert!(state.nodes.contains_key("exec-11"));
        assert!(state.nodes.contains_key("exec-12"));
        // With no fetch in flight the next event applies live, no gap.
        assert!(!buffer.push(admitted(13)));
        state = apply(state, admitted(13));
        assert_eq!(state.cursor, 13);
        assert_eq!(state.integrity, IntegrityState::Live);
    }

    #[test]
    fn buffered_events_at_or_below_the_watermark_are_dropped() {
        let state = apply(ObservatoryState::default(), admitted(7));
        let reconciled = reconcile_snapshot(snapshot_at(10), &state, [admitted(9), admitted(10)]);
        assert_eq!(reconciled.cursor, 10);
        // Already part of the snapshot's nodes; folding them again would be a duplicate.
        assert!(!reconciled.seen_event_ids.contains("event-9"));
        assert!(!reconciled.seen_event_ids.contains("event-10"));
    }

    #[test]
    fn buffered_events_fold_in_cursor_order_whatever_the_arrival_order() {
        let state = ObservatoryState::default();
        let reconciled = reconcile_snapshot(
            snapshot_at(10),
            &state,
            [admitted(12), admitted(11), admitted(13)],
        );
        assert_eq!(reconciled.cursor, 13);
        assert_eq!(reconciled.integrity, IntegrityState::Live);
        assert!(reconciled.nodes.contains_key("exec-11"));
        assert!(reconciled.nodes.contains_key("exec-12"));
        assert!(reconciled.nodes.contains_key("exec-13"));
    }

    #[test]
    fn refresh_without_buffered_events_stays_at_the_watermark() {
        let mut state = apply(ObservatoryState::default(), admitted(7));
        state = apply(state, admitted(8));
        let reconciled = reconcile_snapshot(snapshot_at(10), &state, []);
        assert_eq!(reconciled.cursor, 10);
        assert_eq!(reconciled.integrity, IntegrityState::Live);
    }

    #[test]
    fn endpoint_preserves_same_origin_and_direct_daemon_paths() {
        assert_eq!(
            endpoint("", "/v1/observatory/snapshot"),
            "/v1/observatory/snapshot"
        );
        assert_eq!(
            endpoint("http://127.0.0.1:4780/", "/v1/observatory/snapshot"),
            "http://127.0.0.1:4780/v1/observatory/snapshot"
        );
    }
}
