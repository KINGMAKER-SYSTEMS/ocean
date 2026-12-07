//! `artifact://` resource resolver (RS01).
//!
//! Adapts the existing session [`SharedArtifacts`] store to the typed
//! [`ResourceResolver`] contract so `read artifact://<id>` resolves through the
//! resource registry instead of a string-prefix check in the tool. The store's
//! behaviour is unchanged: ids are opaque, a reference from a discarded store
//! fails closed, and nothing here is a filesystem path.

use std::sync::Arc;

use crate::artifacts::SharedArtifacts;

use super::resource_uri::{
    ResolveError, ResolvedResource, ResourceAccess, ResourceKind, ResourceResolver, ResourceUri,
};
use crate::artifacts::DurableReadError;

/// Use the exact bytes for every resolution path. Valid UTF-8 can be moved
/// into the text field without copying; only binary bodies need `bytes`.
fn resolve_bytes(uri: &ResourceUri, bytes: Vec<u8>) -> ResolvedResource {
    match String::from_utf8(bytes) {
        Ok(text) => ResolvedResource::text(uri.clone(), text),
        Err(error) => ResolvedResource {
            uri: uri.clone(),
            content: String::new(),
            bytes: Some(error.into_bytes()),
        },
    }
}

/// Resolves `artifact://<id>` against the session artifact store. Read-only:
/// artifacts are spilled tool outputs, never a write target.
pub struct ArtifactResolver {
    store: SharedArtifacts,
}

impl ArtifactResolver {
    pub fn new(store: SharedArtifacts) -> Self {
        Self { store }
    }

    /// The store this resolver reads, for callers that also spill into it.
    pub fn store(&self) -> &SharedArtifacts {
        &self.store
    }
}

impl ResourceResolver for ArtifactResolver {
    fn kind(&self) -> ResourceKind {
        ResourceKind::Artifact
    }

    fn access(&self) -> ResourceAccess {
        ResourceAccess::READ_ONLY
    }

    fn resolve(&self, uri: &ResourceUri) -> Result<ResolvedResource, ResolveError> {
        debug_assert_eq!(uri.kind, ResourceKind::Artifact);
        // A sub-path on an artifact id never parsed (depth 0); refuse rather
        // than ignore it if a caller built the URI by hand.
        if !uri.path.is_empty() {
            return Err(ResolveError::NotFound);
        }
        let guard = self
            .store
            .lock()
            .map_err(|_| ResolveError::Unavailable("artifact store poisoned".into()))?;
        let artifact = guard.get(&uri.id).ok_or(ResolveError::NotFound)?;
        Ok(resolve_bytes(uri, artifact.bytes.clone()))
    }
}

/// Resolve an `artifact://<id>` against a session's durable artifact root
/// when no in-memory store holds it (a restarted runtime). Outcomes map to the
/// typed resolver errors so the tool reports them explicitly; a foreign,
/// legacy or unknown id is `NotFound`, exactly like a missing one, so nothing
/// about another session's artifacts is ever revealed.
#[derive(Clone)]
pub struct DurableArtifactResolver {
    root: std::path::PathBuf,
    session_id: String,
}

impl DurableArtifactResolver {
    pub fn new(root: impl Into<std::path::PathBuf>, session_id: impl Into<String>) -> Self {
        Self {
            root: root.into(),
            session_id: session_id.into(),
        }
    }
}

impl ResourceResolver for DurableArtifactResolver {
    fn kind(&self) -> ResourceKind {
        ResourceKind::Artifact
    }

    fn access(&self) -> ResourceAccess {
        ResourceAccess::READ_ONLY
    }

    fn resolve(&self, uri: &ResourceUri) -> Result<ResolvedResource, ResolveError> {
        debug_assert_eq!(uri.kind, ResourceKind::Artifact);
        if !uri.path.is_empty() {
            return Err(ResolveError::NotFound);
        }
        match crate::artifacts::read_durable_artifact(&self.root, &self.session_id, &uri.id) {
            Ok((_tool, bytes)) => Ok(resolve_bytes(uri, bytes)),
            Err(DurableReadError::NotFound) => Err(ResolveError::NotFound),
            Err(DurableReadError::Expired) => Err(ResolveError::Expired),
            Err(DurableReadError::Unavailable(reason)) => Err(ResolveError::Unavailable(reason)),
        }
    }
}

/// Build a resource registry holding the artifact resolver for `store`.
pub fn registry_for(store: SharedArtifacts) -> super::resource_uri::ResourceRegistry {
    super::resource_uri::ResourceRegistry::new().with(Arc::new(ArtifactResolver::new(store)))
}

/// Build a resource registry that resolves `artifact://` against the session
/// store first and falls back to the session's durable root, so a reference
/// survives a runtime restart and still fails closed for any other id.
pub fn registry_with_recovery(
    store: SharedArtifacts,
    artifact_state: &std::path::Path,
    session_id: &str,
) -> super::resource_uri::ResourceRegistry {
    super::resource_uri::ResourceRegistry::new().with(Arc::new(RecoveringArtifactResolver {
        store,
        durable: DurableArtifactResolver::new(artifact_state.to_path_buf(), session_id),
    }))
}

/// Session store first, durable root second. The store is authoritative for
/// this run (including pins); only a miss consults durable state, so an
/// evicted or expired artifact never resurfaces behind the store's back.
struct RecoveringArtifactResolver {
    store: SharedArtifacts,
    durable: DurableArtifactResolver,
}

impl ResourceResolver for RecoveringArtifactResolver {
    fn kind(&self) -> ResourceKind {
        ResourceKind::Artifact
    }

    fn access(&self) -> ResourceAccess {
        ResourceAccess::READ_ONLY
    }

    fn resolve(&self, uri: &ResourceUri) -> Result<ResolvedResource, ResolveError> {
        debug_assert_eq!(uri.kind, ResourceKind::Artifact);
        if !uri.path.is_empty() {
            return Err(ResolveError::NotFound);
        }
        let store = self
            .store
            .lock()
            .map_err(|_| ResolveError::Unavailable("artifact store poisoned".into()))?;
        match store.get(&uri.id) {
            Some(artifact) => Ok(resolve_bytes(uri, artifact.bytes.clone())),
            None => self.durable.resolve(uri),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::artifacts::new_shared;
    use crate::tools::resource_uri::{classify, Reference};

    fn uri(raw: &str) -> ResourceUri {
        match classify(raw) {
            Reference::Resource(uri) => uri,
            other => panic!("{raw} → {other:?}"),
        }
    }

    #[test]
    fn resolves_spilled_bytes_and_fails_closed_on_unknown_id() {
        let store = new_shared();
        let id = store
            .lock()
            .unwrap()
            .put("bash", "full output\n".repeat(10));
        let resolver = ArtifactResolver::new(store.clone());

        let resolved = resolver.resolve(&uri(&format!("artifact://{id}"))).unwrap();
        assert_eq!(resolved.content, "full output\n".repeat(10));
        assert_eq!(resolved.exact_bytes(), resolved.content.as_bytes());
        assert_eq!(resolved.uri.id, id);

        assert_eq!(
            resolver.resolve(&uri("artifact://a1")),
            Err(ResolveError::NotFound)
        );
    }

    #[test]
    fn durable_fallback_resolves_exact_text_and_binary() {
        let state = tempfile::tempdir().unwrap();
        let (text_id, binary_id) = {
            let mut store =
                crate::artifacts::ArtifactStore::default().with_durable(state.path(), "session");
            (
                store.put("text", "a\r\n"),
                store.put_bytes("binary", vec![0, 0xff, b'\n']),
            )
        };
        let durable = DurableArtifactResolver::new(state.path(), "session");
        let text = durable
            .resolve(&uri(&format!("artifact://{text_id}")))
            .unwrap();
        assert_eq!(text.content, "a\r\n");
        assert_eq!(text.exact_bytes(), b"a\r\n");
        let binary = durable
            .resolve(&uri(&format!("artifact://{binary_id}")))
            .unwrap();
        assert_eq!(binary.exact_bytes(), &[0, 0xff, b'\n']);
        assert!(binary.content.is_empty());
    }

    #[test]
    fn is_read_only() {
        let resolver = ArtifactResolver::new(new_shared());
        assert_eq!(resolver.access(), ResourceAccess::READ_ONLY);
        assert_eq!(resolver.kind(), ResourceKind::Artifact);
    }

    #[test]
    fn a_discarded_store_does_not_resolve_old_references() {
        let id = {
            let store = new_shared();
            let id = store.lock().unwrap().put("read", "old");
            id
        };
        let fresh = new_shared();
        let resolver = ArtifactResolver::new(fresh);
        assert_eq!(
            resolver.resolve(&uri(&format!("artifact://{id}"))),
            Err(ResolveError::NotFound),
            "a fresh store must not alias an old reference"
        );
    }
}
