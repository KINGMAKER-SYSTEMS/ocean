use crate::{BindingRegistry, BindingToken, ObservatoryStore, Snapshot, StoreError};
use std::collections::{HashMap, HashSet};
use thiserror::Error;
use uuid::Uuid;

pub const DEFAULT_MAX_EXECUTION_DEPTH: usize = 32;
pub const MAX_SAFE_LABELS: usize = 32;
pub const MAX_SAFE_LABEL_BYTES: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdmissionRequest {
    pub parent_execution_id: String,
    pub root_execution_id: String,
    pub labels: Vec<String>,
    pub producer_id: String,
    pub lease_duration_seconds: u32,
    pub idempotency_key: String,
}

#[derive(Clone, PartialEq, Eq)]
pub struct AdmissionResult {
    pub execution_id: String,
    pub root_execution_id: String,
    pub edge_id: String,
    pub binding_token: BindingToken,
    pub token_ttl_seconds: u32,
}

impl std::fmt::Debug for AdmissionResult {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AdmissionResult")
            .field("execution_id", &self.execution_id)
            .field("root_execution_id", &self.root_execution_id)
            .field("edge_id", &self.edge_id)
            .field("binding_token", &"[REDACTED]")
            .field("token_ttl_seconds", &self.token_ttl_seconds)
            .finish()
    }
}

#[derive(Debug, Clone)]
struct AdmissionIdentity {
    execution_id: String,
    root_execution_id: String,
    edge_id: String,
    parent_execution_id: String,
    producer_id: String,
}

/// Volatile admission identities. Binding credentials live separately in `BindingRegistry`.
#[derive(Debug, Default)]
pub struct AdmissionRegistry {
    by_idempotency_key: HashMap<String, AdmissionIdentity>,
}

#[derive(Debug, Clone, Copy)]
pub struct AdmissionConfig {
    pub max_execution_depth: usize,
}

impl Default for AdmissionConfig {
    fn default() -> Self {
        Self {
            max_execution_depth: DEFAULT_MAX_EXECUTION_DEPTH,
        }
    }
}

#[derive(Debug, Error)]
pub enum AdmissionError {
    #[error("parent execution was not found")]
    InvalidParent,
    #[error("parent execution is not admitted or running")]
    InvalidParentPhase,
    #[error("admission would create a topology cycle")]
    CycleDetected,
    #[error("execution tree depth limit exceeded")]
    DepthExceeded,
    #[error("parent belongs to another root authority")]
    CrossAuthority,
    #[error("idempotency key was reused with different admission parameters")]
    IdempotencyConflict,
    #[error("producer id, idempotency key, or labels are not safe metadata")]
    UnsafeMetadata,
    #[error(transparent)]
    Store(#[from] StoreError),
}

/// Validates and records topology intent only. It never starts work or grants capability.
///
/// A replay of the same idempotency key is answered before parent-phase checks.
/// Matching parent, root, and producer return the recorded execution and edge.
/// A mismatch is `IdempotencyConflict`. Parent phase, depth, and authority apply
/// only when the key is new.
pub fn validate_admission(
    request: &AdmissionRequest,
    store: &ObservatoryStore,
    admissions: &mut AdmissionRegistry,
    bindings: &mut BindingRegistry,
    config: AdmissionConfig,
) -> Result<AdmissionResult, AdmissionError> {
    validate_safe_metadata(request)?;
    if let Some(previous) = admissions.by_idempotency_key.get(&request.idempotency_key) {
        if previous.parent_execution_id != request.parent_execution_id
            || previous.root_execution_id != request.root_execution_id
            || previous.producer_id != request.producer_id
        {
            return Err(AdmissionError::IdempotencyConflict);
        }
        return Ok(result_with_fresh_binding(previous, bindings));
    }

    let snapshot = store.snapshot_at(None)?;
    validate_against_snapshot(request, &snapshot, config.max_execution_depth)?;

    let identity = AdmissionIdentity {
        execution_id: Uuid::new_v4().to_string(),
        root_execution_id: request.root_execution_id.clone(),
        edge_id: Uuid::new_v4().to_string(),
        parent_execution_id: request.parent_execution_id.clone(),
        producer_id: request.producer_id.clone(),
    };
    let result = result_with_fresh_binding(&identity, bindings);
    admissions
        .by_idempotency_key
        .insert(request.idempotency_key.clone(), identity);
    Ok(result)
}

fn result_with_fresh_binding(
    identity: &AdmissionIdentity,
    bindings: &mut BindingRegistry,
) -> AdmissionResult {
    AdmissionResult {
        execution_id: identity.execution_id.clone(),
        root_execution_id: identity.root_execution_id.clone(),
        edge_id: identity.edge_id.clone(),
        binding_token: bindings.issue(identity.execution_id.clone()),
        token_ttl_seconds: 30,
    }
}

fn validate_safe_metadata(request: &AdmissionRequest) -> Result<(), AdmissionError> {
    let identifier_is_safe = |value: &str| {
        !value.is_empty()
            && value.len() <= 128
            && value.bytes().all(|byte| {
                byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b':')
            })
    };
    let labels_are_safe = request.labels.len() <= MAX_SAFE_LABELS
        && request.labels.iter().all(|label| {
            !label.is_empty()
                && label.len() <= MAX_SAFE_LABEL_BYTES
                && label.bytes().all(|byte| {
                    byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b':' | b'/')
                })
        });
    if identifier_is_safe(&request.producer_id)
        && identifier_is_safe(&request.idempotency_key)
        && labels_are_safe
    {
        Ok(())
    } else {
        Err(AdmissionError::UnsafeMetadata)
    }
}

fn validate_against_snapshot(
    request: &AdmissionRequest,
    snapshot: &Snapshot,
    max_depth: usize,
) -> Result<(), AdmissionError> {
    let parent = snapshot
        .nodes
        .iter()
        .find(|node| node.execution_id == request.parent_execution_id)
        .ok_or(AdmissionError::InvalidParent)?;
    if !matches!(parent.phase.as_str(), "admitted" | "running") {
        return Err(AdmissionError::InvalidParentPhase);
    }
    if parent.root_execution_id != request.root_execution_id {
        return Err(AdmissionError::CrossAuthority);
    }
    let depth = topology_depth(snapshot, &parent.execution_id)?;
    if depth >= max_depth {
        return Err(AdmissionError::DepthExceeded);
    }
    Ok(())
}

/// Validates an asserted edge independently so extension-attested A→B→A cycles are rejected.
pub fn validate_topology_edge(
    snapshot: &Snapshot,
    child_execution_id: &str,
    parent_execution_id: &str,
    max_depth: usize,
) -> Result<(), AdmissionError> {
    if child_execution_id == parent_execution_id {
        return Err(AdmissionError::CycleDetected);
    }
    let mut current = Some(parent_execution_id);
    let mut visited = HashSet::new();
    let mut depth = 0_usize;
    while let Some(execution_id) = current {
        if execution_id == child_execution_id || !visited.insert(execution_id) {
            return Err(AdmissionError::CycleDetected);
        }
        depth = depth.saturating_add(1);
        // `depth` counts the proposed child's ancestors; admitting the child at
        // this point would make the tree one level deeper.
        if depth >= max_depth {
            return Err(AdmissionError::DepthExceeded);
        }
        current = snapshot
            .nodes
            .iter()
            .find(|node| node.execution_id == execution_id)
            .and_then(|node| node.parent_execution_id.as_deref());
    }
    Ok(())
}

fn topology_depth(snapshot: &Snapshot, execution_id: &str) -> Result<usize, AdmissionError> {
    let mut current = Some(execution_id);
    let mut visited = HashSet::new();
    let mut depth = 0_usize;
    while let Some(id) = current {
        if !visited.insert(id) {
            return Err(AdmissionError::CycleDetected);
        }
        depth = depth.saturating_add(1);
        current = snapshot
            .nodes
            .iter()
            .find(|node| node.execution_id == id)
            .and_then(|node| node.parent_execution_id.as_deref());
    }
    Ok(depth)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Cursor, ExecutionNode, TruthProvenance};

    fn node(id: &str, root: &str, parent: Option<&str>) -> ExecutionNode {
        ExecutionNode {
            execution_id: id.into(),
            root_execution_id: root.into(),
            parent_execution_id: parent.map(str::to_owned),
            session_id: String::new(),
            turn_id: id.into(),
            request_id: String::new(),
            phase: "running".into(),
            created_at: String::new(),
            truth: TruthProvenance::HostObserved,
        }
    }

    fn snapshot(nodes: Vec<ExecutionNode>) -> Snapshot {
        Snapshot {
            watermark_cursor: Cursor::new(0),
            earliest_available_cursor: Cursor::new(0),
            nodes,
            edges: Vec::new(),
        }
    }

    #[test]
    fn rejects_a_to_b_to_a_cycle() {
        let state = snapshot(vec![node("a", "a", None), node("b", "a", Some("a"))]);
        assert!(matches!(
            validate_topology_edge(&state, "a", "b", 32),
            Err(AdmissionError::CycleDetected)
        ));
    }

    #[test]
    fn rejects_depth_at_limit() {
        let nodes = (0..32)
            .map(|index| {
                let id = format!("n{index}");
                let parent = (index > 0).then(|| format!("n{}", index - 1));
                node(&id, "n0", parent.as_deref())
            })
            .collect();
        assert!(matches!(
            validate_topology_edge(&snapshot(nodes), "new", "n31", 32),
            Err(AdmissionError::DepthExceeded)
        ));
    }

    #[test]
    fn topology_depth_counts_root_as_one() {
        let state = snapshot(vec![node("root", "root", None)]);
        assert_eq!(topology_depth(&state, "root").unwrap(), 1);
    }

    #[test]
    fn topology_depth_counts_three_level_chain() {
        let state = snapshot(vec![
            node("root", "root", None),
            node("child", "root", Some("root")),
            node("grandchild", "root", Some("child")),
        ]);
        assert_eq!(topology_depth(&state, "grandchild").unwrap(), 3);
    }

    #[test]
    fn topology_depth_of_unknown_id_is_one() {
        let state = snapshot(vec![node("root", "root", None)]);
        assert_eq!(topology_depth(&state, "missing").unwrap(), 1);
    }

    #[test]
    fn topology_depth_counts_missing_parent_as_level() {
        let state = snapshot(vec![node("child", "root", Some("ghost"))]);
        assert_eq!(topology_depth(&state, "child").unwrap(), 2);
    }

    #[test]
    fn topology_depth_rejects_two_node_cycle() {
        let state = snapshot(vec![
            node("a", "root", Some("b")),
            node("b", "root", Some("a")),
        ]);
        assert!(matches!(
            topology_depth(&state, "a"),
            Err(AdmissionError::CycleDetected)
        ));
    }

    #[test]
    fn topology_depth_rejects_self_parent() {
        let state = snapshot(vec![node("a", "root", Some("a"))]);
        assert!(matches!(
            topology_depth(&state, "a"),
            Err(AdmissionError::CycleDetected)
        ));
    }

    #[test]
    fn rejects_cross_authority_parent() {
        let request = AdmissionRequest {
            parent_execution_id: "parent".into(),
            root_execution_id: "other-root".into(),
            labels: vec!["safe".into()],
            producer_id: "extension:test".into(),
            lease_duration_seconds: 30,
            idempotency_key: "request-1".into(),
        };
        let state = snapshot(vec![node("parent", "actual-root", None)]);
        assert!(matches!(
            validate_against_snapshot(&request, &state, 32),
            Err(AdmissionError::CrossAuthority)
        ));
    }

    #[test]
    fn duplicate_idempotency_returns_same_ids_and_fresh_token() {
        let mut admissions = AdmissionRegistry::default();
        let mut bindings = BindingRegistry::new();
        let identity = AdmissionIdentity {
            execution_id: "execution".into(),
            root_execution_id: "root".into(),
            edge_id: "edge".into(),
            parent_execution_id: "parent".into(),
            producer_id: "producer".into(),
        };
        admissions
            .by_idempotency_key
            .insert("key".into(), identity.clone());
        let first = result_with_fresh_binding(&identity, &mut bindings);
        let second = result_with_fresh_binding(&identity, &mut bindings);
        assert_eq!(first.execution_id, second.execution_id);
        assert_eq!(first.edge_id, second.edge_id);
        assert_ne!(first.binding_token, second.binding_token);
        assert_eq!(bindings.len(), 1);
        assert_eq!(
            bindings.consume_binding(&first.binding_token, &first.execution_id),
            Err(crate::BindingError::InvalidOrConsumed)
        );
    }

    fn safe_request() -> AdmissionRequest {
        AdmissionRequest {
            parent_execution_id: "parent".into(),
            root_execution_id: "root".into(),
            labels: vec!["team:ocean".into()],
            producer_id: "extension:test".into(),
            lease_duration_seconds: 30,
            idempotency_key: "request-1".into(),
        }
    }

    fn admitted_event(execution_id: &str) -> crate::EventEnvelope {
        use crate::*;
        EventEnvelope {
            schema_version: SCHEMA_VERSION,
            cursor: Cursor::new(0),
            event_id: format!("event-{execution_id}"),
            observatory_id: "obs".into(),
            daemon_instance_id: "daemon".into(),
            occurred_at: "2026-07-17T00:00:00.000Z".into(),
            recorded_at: "2026-07-17T00:00:00.000Z".into(),
            kind: EventKind::ExecutionAdmitted,
            truth: TruthProvenance::HostObserved,
            producer: Producer {
                kind: ProducerKind::Daemon,
                id: "ocean-daemon".into(),
            },
            topology: Topology {
                execution_id: execution_id.into(),
                root_execution_id: "root".into(),
                parent_execution_id: None,
                edge_id: None,
                session_id: "session".into(),
                turn_id: "turn".into(),
                request_id: "request".into(),
            },
            correlation: Correlation {
                tool_call_id: None,
                permission_id: None,
            },
            visibility: Visibility::Metadata,
            payload: EventPayload::ExecutionAdmitted {
                phase: ExecutionPhase::Admitted,
                labels: vec!["safe".into()],
            },
        }
    }

    /// A temp store holding two admitted executions ("parent", "other-parent") under "root".
    fn store_with_parents() -> (tempfile::TempDir, ObservatoryStore) {
        let dir = tempfile::tempdir().unwrap();
        let store = ObservatoryStore::open(
            &dir.path().join("obs.db"),
            crate::RetentionPolicy::default(),
        )
        .unwrap();
        store.append_event(admitted_event("root")).unwrap();
        store.append_event(admitted_event("parent")).unwrap();
        store.append_event(admitted_event("other-parent")).unwrap();
        (dir, store)
    }

    fn finish_execution(store: &ObservatoryStore, execution_id: &str) {
        let mut event = admitted_event(execution_id);
        event.event_id = format!("finished-{execution_id}");
        event.kind = crate::EventKind::ExecutionFinished;
        event.payload = crate::EventPayload::ExecutionFinished {
            phase: crate::ExecutionPhase::Finished,
            duration_millis: 1,
            error_classification: None,
        };
        store.append_event(event).unwrap();
    }

    #[test]
    fn idempotent_retry_after_parent_finishes_returns_recorded_identity() {
        let (_dir, store) = store_with_parents();
        let mut admissions = AdmissionRegistry::default();
        let mut bindings = BindingRegistry::new();
        let config = AdmissionConfig::default();
        let request = safe_request();

        let first =
            validate_admission(&request, &store, &mut admissions, &mut bindings, config).unwrap();
        finish_execution(&store, "parent");

        let mut fresh_key = safe_request();
        fresh_key.idempotency_key = "request-2".into();
        assert!(matches!(
            validate_admission(&fresh_key, &store, &mut admissions, &mut bindings, config),
            Err(AdmissionError::InvalidParentPhase)
        ));

        let retry =
            validate_admission(&request, &store, &mut admissions, &mut bindings, config).unwrap();
        assert_eq!(retry.execution_id, first.execution_id);
        assert_eq!(retry.edge_id, first.edge_id);
        assert_eq!(retry.root_execution_id, first.root_execution_id);
        assert_ne!(retry.binding_token, first.binding_token);
        assert_eq!(bindings.len(), 1);
        assert_eq!(
            bindings.consume_binding(&first.binding_token, &first.execution_id),
            Err(crate::BindingError::InvalidOrConsumed)
        );
        assert_eq!(
            bindings.consume_binding(&retry.binding_token, &retry.execution_id),
            Ok(())
        );

        let mut conflict = safe_request();
        conflict.producer_id = "extension:other".into();
        assert!(matches!(
            validate_admission(&conflict, &store, &mut admissions, &mut bindings, config),
            Err(AdmissionError::IdempotencyConflict)
        ));
    }

    #[test]
    fn validate_admission_fresh_then_idempotent_replay() {
        let (_dir, store) = store_with_parents();
        let mut admissions = AdmissionRegistry::default();
        let mut bindings = BindingRegistry::new();
        let config = AdmissionConfig::default();
        let request = safe_request();

        let first =
            validate_admission(&request, &store, &mut admissions, &mut bindings, config).unwrap();
        assert_eq!(bindings.len(), 1);
        assert_eq!(admissions.by_idempotency_key.len(), 1);
        assert_eq!(first.root_execution_id, "root");

        let second =
            validate_admission(&request, &store, &mut admissions, &mut bindings, config).unwrap();
        assert_eq!(first.execution_id, second.execution_id);
        assert_eq!(first.edge_id, second.edge_id);
        assert_ne!(first.binding_token, second.binding_token);
        assert_eq!(bindings.len(), 1);
        assert_eq!(admissions.by_idempotency_key.len(), 1);
        assert_eq!(
            bindings.consume_binding(&first.binding_token, &first.execution_id),
            Err(crate::BindingError::InvalidOrConsumed)
        );
        assert_eq!(
            bindings.consume_binding(&second.binding_token, &second.execution_id),
            Ok(())
        );
    }

    #[test]
    fn validate_admission_reused_key_with_different_parameters_conflicts() {
        let (_dir, store) = store_with_parents();
        let mut admissions = AdmissionRegistry::default();
        let mut bindings = BindingRegistry::new();
        let config = AdmissionConfig::default();
        let request = safe_request();
        validate_admission(&request, &store, &mut admissions, &mut bindings, config).unwrap();

        let mut other_producer = safe_request();
        other_producer.producer_id = "extension:other".into();
        let mut other_parent = safe_request();
        other_parent.parent_execution_id = "other-parent".into();
        for changed in [other_producer, other_parent] {
            assert!(matches!(
                validate_admission(&changed, &store, &mut admissions, &mut bindings, config),
                Err(AdmissionError::IdempotencyConflict)
            ));
        }
        assert_eq!(bindings.len(), 1);
        assert_eq!(admissions.by_idempotency_key.len(), 1);
    }

    #[test]
    fn validate_admission_unsafe_producer_records_nothing() {
        let (_dir, store) = store_with_parents();
        let mut admissions = AdmissionRegistry::default();
        let mut bindings = BindingRegistry::new();
        let mut request = safe_request();
        request.producer_id = "has space/and\nnewline".into();

        assert!(matches!(
            validate_admission(
                &request,
                &store,
                &mut admissions,
                &mut bindings,
                AdmissionConfig::default()
            ),
            Err(AdmissionError::UnsafeMetadata)
        ));
        assert!(admissions.by_idempotency_key.is_empty());
        assert!(bindings.is_empty());
    }

    fn repeated(count: usize) -> String {
        "a".repeat(count)
    }

    #[test]
    fn validate_safe_metadata_accepts_valid_request() {
        assert!(validate_safe_metadata(&safe_request()).is_ok());
    }

    #[test]
    fn validate_safe_metadata_rejects_unsafe_producer_id() {
        for producer_id in [
            String::new(),
            repeated(129),
            "producer id".into(),
            "pröducer".into(),
        ] {
            let mut request = safe_request();
            request.producer_id = producer_id;
            assert!(matches!(
                validate_safe_metadata(&request),
                Err(AdmissionError::UnsafeMetadata)
            ));
        }
    }

    #[test]
    fn validate_safe_metadata_rejects_unsafe_idempotency_key() {
        for idempotency_key in [
            String::new(),
            repeated(129),
            "request 1".into(),
            "reqüest".into(),
        ] {
            let mut request = safe_request();
            request.idempotency_key = idempotency_key;
            assert!(matches!(
                validate_safe_metadata(&request),
                Err(AdmissionError::UnsafeMetadata)
            ));
        }
    }

    #[test]
    fn validate_safe_metadata_accepts_128_byte_identifiers() {
        let mut request = safe_request();
        request.producer_id = repeated(128);
        request.idempotency_key = repeated(128);
        assert!(validate_safe_metadata(&request).is_ok());
    }

    #[test]
    fn validate_safe_metadata_enforces_max_safe_labels() {
        let mut request = safe_request();
        request.labels = (0..MAX_SAFE_LABELS)
            .map(|index| format!("label-{index}"))
            .collect();
        assert!(validate_safe_metadata(&request).is_ok());
        request.labels.push("extra".into());
        assert!(matches!(
            validate_safe_metadata(&request),
            Err(AdmissionError::UnsafeMetadata)
        ));
    }

    #[test]
    fn validate_safe_metadata_enforces_max_safe_label_bytes() {
        let mut request = safe_request();
        request.labels = vec![repeated(MAX_SAFE_LABEL_BYTES)];
        assert!(validate_safe_metadata(&request).is_ok());
        request.labels = vec![repeated(MAX_SAFE_LABEL_BYTES + 1)];
        assert!(matches!(
            validate_safe_metadata(&request),
            Err(AdmissionError::UnsafeMetadata)
        ));
    }

    #[test]
    fn validate_safe_metadata_rejects_empty_label() {
        let mut request = safe_request();
        request.labels = vec![String::new()];
        assert!(matches!(
            validate_safe_metadata(&request),
            Err(AdmissionError::UnsafeMetadata)
        ));
    }

    #[test]
    fn validate_safe_metadata_rejects_label_with_space() {
        let mut request = safe_request();
        request.labels = vec!["team ocean".into()];
        assert!(matches!(
            validate_safe_metadata(&request),
            Err(AdmissionError::UnsafeMetadata)
        ));
    }

    #[test]
    fn validate_safe_metadata_allows_slash_in_labels_not_identifiers() {
        let mut request = safe_request();
        request.labels = vec!["team/ocean".into()];
        assert!(validate_safe_metadata(&request).is_ok());
        request.producer_id = "extension/ocean".into();
        assert!(matches!(
            validate_safe_metadata(&request),
            Err(AdmissionError::UnsafeMetadata)
        ));
    }
}
