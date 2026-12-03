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
        Ok(ResolvedResource {
            uri: uri.clone(),
            content: artifact.text.clone(),
        })
    }
}

/// Build a resource registry holding the artifact resolver for `store`.
pub fn registry_for(store: SharedArtifacts) -> super::resource_uri::ResourceRegistry {
    super::resource_uri::ResourceRegistry::new().with(Arc::new(ArtifactResolver::new(store)))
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
        assert_eq!(resolved.uri.id, id);

        assert_eq!(
            resolver.resolve(&uri("artifact://a1")),
            Err(ResolveError::NotFound)
        );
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
