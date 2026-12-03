use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

/// An authenticated peer's current capacity; not an identity credential.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct NodeAdvertisement {
    pub node_id: String,
    pub free_gb: u64,
    pub slots: HashMap<String, u32>,
    pub healthy: HashSet<String>,
}

/// Stable choice across identical advertisements, excluding unhealthy/full peers.
pub fn select_node<'a>(
    nodes: &'a [NodeAdvertisement],
    harness: &str,
    min_free_gb: u64,
) -> Option<&'a NodeAdvertisement> {
    nodes
        .iter()
        .filter(|n| {
            !n.node_id.is_empty()
                && n.free_gb >= min_free_gb
                && n.slots.get(harness).copied().unwrap_or(0) > 0
                && n.healthy.contains(harness)
        })
        .min_by(|a, b| a.node_id.cmp(&b.node_id))
}
