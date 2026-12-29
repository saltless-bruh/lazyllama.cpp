//! The probed capabilities of each runtime, published by the start path and read by the
//! control API, so availability can include what validation says about a profile (REQ-RT-008,
//! REQ-PRX-014/AC2). A runtime that was not probed has no entry: nothing is guessed (INV-18).
use super::capability::CapabilitySet;
use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};

#[derive(Debug, Clone, Default)]
pub struct CapabilityBoard(Arc<RwLock<BTreeMap<String, CapabilitySet>>>);

impl CapabilityBoard {
    /// Record the capabilities that `runtime` was last started with.
    pub fn publish(&self, runtime: &str, caps: CapabilitySet) {
        self.0
            .write()
            .unwrap_or_else(|p| p.into_inner())
            .insert(runtime.to_string(), caps);
    }

    /// What `runtime` can do, when it has been probed.
    pub fn get(&self, runtime: &str) -> Option<CapabilitySet> {
        self.0
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .get(runtime)
            .cloned()
    }
}
