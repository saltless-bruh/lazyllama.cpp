//! The profiles the control API serves, shared so a config reload can replace them
//! (REQ-CFG-011): `serve` and the model path take effect without a restart.
use super::ProfileMeta;
use std::collections::HashMap;
use std::sync::{Arc, RwLock};

#[derive(Debug, Clone, Default)]
pub struct Catalog(Arc<RwLock<HashMap<String, ProfileMeta>>>);

impl Catalog {
    pub fn new(profiles: HashMap<String, ProfileMeta>) -> Self {
        Self(Arc::new(RwLock::new(profiles)))
    }

    /// Swap in the profiles of a reloaded config.
    pub fn replace(&self, profiles: HashMap<String, ProfileMeta>) {
        *self.0.write().unwrap_or_else(|p| p.into_inner()) = profiles;
    }

    pub fn get(&self, id: &str) -> Option<ProfileMeta> {
        self.0
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .get(id)
            .cloned()
    }

    pub fn snapshot(&self) -> HashMap<String, ProfileMeta> {
        self.0.read().unwrap_or_else(|p| p.into_inner()).clone()
    }
}
