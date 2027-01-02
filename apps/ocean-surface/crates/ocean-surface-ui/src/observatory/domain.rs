use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

pub type Cursor = u64;

pub fn parse_cursor(raw: &str) -> Cursor {
    raw.parse().unwrap_or(0)
}

fn deserialize_cursor<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum WireCursor {
        String(String),
        Number(u64),
    }
    Ok(match WireCursor::deserialize(deserializer)? {
        WireCursor::String(value) => value,
        WireCursor::Number(value) => value.to_string(),
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionPhase {
    Admitted,
    #[default]
    Running,
    Finished,
    Error,
    Canceled,
    TimedOut,
}

impl ExecutionPhase {
    pub fn label(self) -> &'static str {
        match self {
            Self::Admitted => "admitted",
            Self::Running => "running",
            Self::Finished => "complete",
            Self::Error => "error",
            Self::Canceled => "interrupted",
            Self::TimedOut => "timed out",
        }
    }

    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Finished | Self::Error | Self::Canceled | Self::TimedOut
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TruthProvenance {
    #[default]
    HostObserved,
    ExtensionAttested,
    Derived,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Producer {
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SnapshotNode {
    pub execution_id: String,
    pub root_execution_id: String,
    pub parent_execution_id: Option<String>,
    #[serde(default)]
    pub session_id: String,
    #[serde(default)]
    pub turn_id: String,
    #[serde(default)]
    pub request_id: String,
    pub phase: ExecutionPhase,
    #[serde(default)]
    pub producer: Producer,
    #[serde(default)]
    pub truth: TruthProvenance,
    #[serde(default)]
    pub started_at: String,
    #[serde(default)]
    pub last_activity_at: String,
    #[serde(default)]
    pub labels: Vec<String>,
    pub duration_millis: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SnapshotEdge {
    pub edge_id: String,
    pub parent_execution_id: String,
    pub child_execution_id: String,
    #[serde(default)]
    pub root_execution_id: String,
    #[serde(default)]
    pub created_at: String,
    #[serde(default)]
    pub truth: TruthProvenance,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttentionPriority {
    Critical,
    High,
    Medium,
    Low,
    Info,
}

impl AttentionPriority {
    pub fn label(self) -> &'static str {
        match self {
            Self::Critical => "critical",
            Self::High => "high",
            Self::Medium => "medium",
            Self::Low => "low",
            Self::Info => "info",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AttentionItem {
    pub execution_id: String,
    pub priority: AttentionPriority,
    pub reason: String,
    #[serde(default)]
    pub occurred_at: String,
    #[serde(default)]
    pub dismissed: bool,
    #[serde(default)]
    pub interrupted: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ObservatorySnapshot {
    #[serde(deserialize_with = "deserialize_cursor")]
    pub watermark_cursor: String,
    #[serde(deserialize_with = "deserialize_cursor")]
    pub earliest_available_cursor: String,
    pub observatory_id: String,
    pub daemon_instance_id: String,
    #[serde(default)]
    pub nodes: Vec<SnapshotNode>,
    #[serde(default)]
    pub edges: Vec<SnapshotEdge>,
    #[serde(default)]
    pub attention: Vec<AttentionItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Topology {
    #[serde(default)]
    pub execution_id: String,
    #[serde(default)]
    pub root_execution_id: String,
    pub parent_execution_id: Option<String>,
    pub edge_id: Option<String>,
    #[serde(default)]
    pub session_id: String,
    #[serde(default)]
    pub turn_id: String,
    #[serde(default)]
    pub request_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Correlation {
    pub tool_call_id: Option<String>,
    pub permission_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EventEnvelope {
    pub schema_version: u32,
    #[serde(deserialize_with = "deserialize_cursor")]
    pub cursor: String,
    pub event_id: String,
    pub observatory_id: String,
    pub daemon_instance_id: String,
    #[serde(default)]
    pub occurred_at: String,
    #[serde(default)]
    pub recorded_at: String,
    pub kind: EventKind,
    #[serde(default)]
    pub truth: TruthProvenance,
    #[serde(default)]
    pub producer: Producer,
    #[serde(default)]
    pub topology: Topology,
    #[serde(default)]
    pub correlation: Correlation,
    pub payload: EventPayload,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventKind {
    DaemonStarted,
    DaemonStopping,
    ExecutionAdmitted,
    ExecutionPhaseChanged,
    ExecutionHeartbeat,
    ExecutionFinished,
    ToolStarted,
    ToolFinished,
    PermissionWaiting,
    PermissionResolved,
    ModelRerouted,
    TopologyAttestationRejected,
    StreamReset,
    StreamGap,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", content = "data")]
pub enum EventPayload {
    DaemonStarted {
        version: String,
    },
    DaemonStopping {
        reason: Option<String>,
    },
    ExecutionAdmitted {
        phase: ExecutionPhase,
        #[serde(default)]
        labels: Vec<String>,
    },
    ExecutionPhaseChanged {
        from_phase: ExecutionPhase,
        to_phase: ExecutionPhase,
    },
    ExecutionHeartbeat {},
    ExecutionFinished {
        phase: ExecutionPhase,
        duration_millis: u64,
        error_classification: Option<String>,
    },
    ToolStarted {
        tool_name: String,
        #[serde(default)]
        model_alias: String,
    },
    ToolFinished {
        tool_name: String,
        duration_millis: u64,
        outcome: ToolOutcome,
        byte_count: u64,
    },
    PermissionWaiting {
        reason_code: String,
    },
    PermissionResolved {
        reason_code: String,
        outcome: PermissionOutcome,
        duration_millis: u64,
    },
    ModelRerouted {
        from_model: String,
        to_model: String,
        reason: String,
    },
    TopologyAttestationRejected {
        reason: String,
    },
    StreamReset {
        reason: String,
    },
    StreamGap {
        #[serde(deserialize_with = "deserialize_cursor")]
        from_cursor: String,
        #[serde(deserialize_with = "deserialize_cursor")]
        to_cursor: String,
        reason: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolOutcome {
    Success,
    Error,
    Skipped,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionOutcome {
    Approved,
    Denied,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActivityState {
    pub tool_name: String,
    pub started_cursor: Cursor,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecutionState {
    pub execution_id: String,
    pub root_execution_id: String,
    pub parent_execution_id: Option<String>,
    pub session_id: String,
    pub turn_id: String,
    pub phase: ExecutionPhase,
    pub truth: TruthProvenance,
    pub labels: Vec<String>,
    pub tools: BTreeMap<String, ActivityState>,
    pub permission_waiting: bool,
    pub permission_reason: Option<String>,
    pub model_alias: Option<String>,
    /// Target of the latest `ModelRerouted` event; shown as a reroute pill
    /// while the execution runs (reducer contract §5.3).
    pub model_rerouted_to: Option<String>,
    /// Stable client projection order. Initial snapshot rows receive response
    /// order; subsequent admissions receive the next slot and never repack it.
    pub floor_slot: usize,
    pub started_at: String,
    pub last_cursor: Cursor,
    pub duration_millis: Option<u64>,
}

impl ExecutionState {
    pub fn label(&self) -> String {
        self.labels
            .first()
            .filter(|label| !label.trim().is_empty())
            .cloned()
            .unwrap_or_else(|| short_id(&self.execution_id))
    }

    pub fn is_active(&self) -> bool {
        !self.phase.is_terminal()
    }
}

pub fn short_id(value: &str) -> String {
    value.chars().take(10).collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum IntegrityState {
    #[default]
    Live,
    Gap,
    Stale,
    Disconnected,
    /// A past cursor rebuilt from recorded replay events; not live.
    Historical,
    /// The daemon is reachable but cannot serve the requested history.
    ReplayUnavailable,
    /// The daemon has no Observatory routes or the feature is off.
    Unsupported,
}

impl IntegrityState {
    pub fn label(self) -> &'static str {
        match self {
            Self::Live => "live",
            Self::Gap => "incomplete",
            Self::Stale => "resyncing",
            Self::Disconnected => "offline",
            Self::Historical => "replay",
            Self::ReplayUnavailable => "replay unavailable",
            Self::Unsupported => "not available",
        }
    }

    /// Whether the floor should be veiled as uncertain. A cleanly rebuilt
    /// historical view is exact, so it is not.
    pub fn veils_floor(self) -> bool {
        !matches!(self, Self::Live | Self::Historical)
    }
}

#[derive(Debug, Clone, Default)]
pub struct ObservatoryState {
    pub observatory_id: String,
    pub daemon_instance_id: String,
    pub cursor: Cursor,
    pub earliest_cursor: Cursor,
    pub nodes: BTreeMap<String, ExecutionState>,
    /// Session-local slot registry survives snapshot refreshes, replay, and
    /// reducer eviction so retained execution modules never move.
    pub floor_slots: BTreeMap<String, usize>,
    pub next_floor_slot: usize,
    pub edges: BTreeMap<String, SnapshotEdge>,
    pub attention: Vec<AttentionItem>,
    pub seen_event_ids: BTreeSet<String>,
    pub integrity: IntegrityState,
    pub last_error: Option<String>,
    /// From/to cursors of the last explicit `StreamGap`, kept for auditing.
    pub gap_range: Option<(Cursor, Cursor)>,
}

impl ObservatoryState {
    pub fn active_count(&self) -> usize {
        self.nodes.values().filter(|node| node.is_active()).count()
    }

    pub fn running_count(&self) -> usize {
        self.nodes
            .values()
            .filter(|node| node.phase == ExecutionPhase::Running)
            .count()
    }

    pub fn needs_animation(&self) -> bool {
        self.integrity == IntegrityState::Live
            && self.nodes.values().any(|node| {
                node.phase == ExecutionPhase::Running
                    || node.permission_waiting
                    || !node.tools.is_empty()
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_cursor_accepts_valid_digits() {
        assert_eq!(parse_cursor("0"), 0);
        assert_eq!(parse_cursor("42"), 42);
        assert_eq!(parse_cursor("18446744073709551615"), u64::MAX);
    }

    #[test]
    fn parse_cursor_falls_back_to_zero_on_empty_and_malformed() {
        assert_eq!(parse_cursor(""), 0);
        assert_eq!(parse_cursor("abc"), 0);
        assert_eq!(parse_cursor("-7"), 0);
        assert_eq!(parse_cursor(" 12"), 0);
        assert_eq!(parse_cursor("18446744073709551616"), 0);
    }

    #[test]
    fn short_id_truncates_to_ten_chars() {
        assert_eq!(short_id(""), "");
        assert_eq!(short_id("abc"), "abc");
        assert_eq!(short_id("abcdefghij"), "abcdefghij");
        assert_eq!(short_id("0123456789xyz"), "0123456789");
        // Chars, not bytes: the multi-byte rune counts as one.
        assert_eq!(short_id("ééééééééééxx"), "éééééééééé");
    }

    #[test]
    fn execution_phase_labels_and_terminals_cover_every_variant() {
        assert_eq!(ExecutionPhase::Admitted.label(), "admitted");
        assert!(!ExecutionPhase::Admitted.is_terminal());
        assert_eq!(ExecutionPhase::Running.label(), "running");
        assert!(!ExecutionPhase::Running.is_terminal());
        assert_eq!(ExecutionPhase::Finished.label(), "complete");
        assert!(ExecutionPhase::Finished.is_terminal());
        assert_eq!(ExecutionPhase::Error.label(), "error");
        assert!(ExecutionPhase::Error.is_terminal());
        assert_eq!(ExecutionPhase::Canceled.label(), "interrupted");
        assert!(ExecutionPhase::Canceled.is_terminal());
        assert_eq!(ExecutionPhase::TimedOut.label(), "timed out");
        assert!(ExecutionPhase::TimedOut.is_terminal());
    }

    #[test]
    fn attention_priority_labels_cover_every_variant() {
        assert_eq!(AttentionPriority::Critical.label(), "critical");
        assert_eq!(AttentionPriority::High.label(), "high");
        assert_eq!(AttentionPriority::Medium.label(), "medium");
        assert_eq!(AttentionPriority::Low.label(), "low");
        assert_eq!(AttentionPriority::Info.label(), "info");
    }

    #[test]
    fn integrity_state_labels_and_veils_cover_every_variant() {
        assert_eq!(IntegrityState::Live.label(), "live");
        assert!(!IntegrityState::Live.veils_floor());
        assert_eq!(IntegrityState::Gap.label(), "incomplete");
        assert!(IntegrityState::Gap.veils_floor());
        assert_eq!(IntegrityState::Stale.label(), "resyncing");
        assert!(IntegrityState::Stale.veils_floor());
        assert_eq!(IntegrityState::Disconnected.label(), "offline");
        assert!(IntegrityState::Disconnected.veils_floor());
        assert_eq!(IntegrityState::Historical.label(), "replay");
        assert!(!IntegrityState::Historical.veils_floor());
        assert_eq!(
            IntegrityState::ReplayUnavailable.label(),
            "replay unavailable"
        );
        assert!(IntegrityState::ReplayUnavailable.veils_floor());
        assert_eq!(IntegrityState::Unsupported.label(), "not available");
        assert!(IntegrityState::Unsupported.veils_floor());
    }

    fn execution(id: &str, phase: ExecutionPhase) -> ExecutionState {
        ExecutionState {
            execution_id: id.to_string(),
            root_execution_id: id.to_string(),
            parent_execution_id: None,
            session_id: String::new(),
            turn_id: String::new(),
            phase,
            truth: TruthProvenance::HostObserved,
            labels: Vec::new(),
            tools: BTreeMap::new(),
            permission_waiting: false,
            permission_reason: None,
            model_alias: None,
            model_rerouted_to: None,
            floor_slot: 0,
            started_at: String::new(),
            last_cursor: 0,
            duration_millis: None,
        }
    }

    fn empty_state() -> ObservatoryState {
        ObservatoryState::default()
    }

    fn all_terminal_state() -> ObservatoryState {
        let mut state = ObservatoryState {
            integrity: IntegrityState::Live,
            ..ObservatoryState::default()
        };
        for (id, phase) in [
            ("finished", ExecutionPhase::Finished),
            ("error", ExecutionPhase::Error),
            ("canceled", ExecutionPhase::Canceled),
            ("timed-out", ExecutionPhase::TimedOut),
        ] {
            state.nodes.insert(id.to_string(), execution(id, phase));
        }
        state
    }

    fn mixed_state() -> ObservatoryState {
        let mut state = ObservatoryState {
            integrity: IntegrityState::Live,
            ..ObservatoryState::default()
        };
        state.nodes.insert(
            "running".to_string(),
            execution("running", ExecutionPhase::Running),
        );
        state.nodes.insert(
            "finished".to_string(),
            execution("finished", ExecutionPhase::Finished),
        );
        let mut waiting = execution("waiting", ExecutionPhase::Admitted);
        waiting.permission_waiting = true;
        state.nodes.insert("waiting".to_string(), waiting);
        let mut tooling = execution("tooling", ExecutionPhase::Admitted);
        tooling.tools.insert(
            "tool".to_string(),
            ActivityState {
                tool_name: "read".to_string(),
                started_cursor: 1,
            },
        );
        state.nodes.insert("tooling".to_string(), tooling);
        state
    }

    #[test]
    fn counts_on_empty_state() {
        let state = empty_state();
        assert_eq!(state.active_count(), 0);
        assert_eq!(state.running_count(), 0);
        assert!(!state.needs_animation());
    }

    #[test]
    fn counts_on_all_terminal_state() {
        let state = all_terminal_state();
        assert_eq!(state.active_count(), 0);
        assert_eq!(state.running_count(), 0);
        assert!(!state.needs_animation());
    }

    #[test]
    fn counts_on_mixed_state() {
        let state = mixed_state();
        // Only the Running node counts as active; Admitted waiting/tooling
        // nodes are active too (non-terminal), but not "running".
        assert_eq!(state.running_count(), 1);
        assert_eq!(state.active_count(), 3);
        assert!(state.needs_animation());
    }

    #[test]
    fn needs_animation_requires_live_integrity() {
        let mut state = mixed_state();
        state.integrity = IntegrityState::Gap;
        assert!(!state.needs_animation());
        state.integrity = IntegrityState::Historical;
        assert!(!state.needs_animation());
    }

    #[test]
    fn execution_label_prefers_first_label_and_falls_back_to_short_id() {
        let mut labeled = execution("exec-0123456789-abcd", ExecutionPhase::Running);
        labeled.labels = vec!["first".to_string(), "second".to_string()];
        assert_eq!(labeled.label(), "first");

        let unlabeled = execution("exec-0123456789-abcd", ExecutionPhase::Running);
        assert_eq!(unlabeled.label(), "exec-01234");

        labeled.labels = vec!["   ".to_string()];
        assert_eq!(labeled.label(), "exec-01234");

        labeled.labels = vec![String::new(), "second".to_string()];
        assert_eq!(labeled.label(), "exec-01234");
    }

    #[test]
    fn execution_is_active_true_only_for_non_terminal_phases() {
        assert!(execution("admitted", ExecutionPhase::Admitted).is_active());
        assert!(execution("running", ExecutionPhase::Running).is_active());
        assert!(!execution("finished", ExecutionPhase::Finished).is_active());
        assert!(!execution("error", ExecutionPhase::Error).is_active());
        assert!(!execution("canceled", ExecutionPhase::Canceled).is_active());
        assert!(!execution("timed-out", ExecutionPhase::TimedOut).is_active());
    }
}
