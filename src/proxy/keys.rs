//! The labeled keys the daemon accepts (REQ-SEC-014), swappable while it runs: a reload
//! replaces the whole table, so a removed key is refused on the next request.
use crate::config::{KeyScope, ResolvedKey};
use std::sync::{Arc, RwLock};
use subtle::ConstantTimeEq;

/// The key a bearer matched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyHit {
    pub label: String,
    pub scope: KeyScope,
}

/// A shared, replaceable key table. The lock is held only to clone or swap an `Arc`.
#[derive(Default)]
pub struct KeyStore {
    keys: RwLock<Arc<Vec<ResolvedKey>>>,
}

impl KeyStore {
    pub fn new(keys: Vec<ResolvedKey>) -> Arc<Self> {
        Arc::new(Self {
            keys: RwLock::new(Arc::new(keys)),
        })
    }

    fn snapshot(&self) -> Arc<Vec<ResolvedKey>> {
        self.keys.read().unwrap_or_else(|p| p.into_inner()).clone()
    }

    /// Replace every key (a reload).
    pub fn replace(&self, keys: Vec<ResolvedKey>) {
        *self.keys.write().unwrap_or_else(|p| p.into_inner()) = Arc::new(keys);
    }

    pub fn is_empty(&self) -> bool {
        self.snapshot().is_empty()
    }

    /// The key whose secret equals `bearer`. Every key is compared, in constant time each.
    pub fn find(&self, bearer: &str) -> Option<KeyHit> {
        let mut hit = None;
        for k in self.snapshot().iter() {
            if bool::from(k.secret.as_bytes().ct_eq(bearer.as_bytes())) {
                hit = Some(KeyHit {
                    label: k.label.clone(),
                    scope: k.scope,
                });
            }
        }
        hit
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(label: &str, scope: KeyScope, secret: &str) -> ResolvedKey {
        ResolvedKey {
            label: label.into(),
            scope,
            secret: secret.into(),
        }
    }

    /// Verifies: REQ-SEC-014/AC2, REQ-SEC-014/AC3
    #[test]
    fn find_names_the_label_and_replace_drops_removed_keys() {
        let s = KeyStore::new(vec![
            key("a", KeyScope::Inference, "sa"),
            key("b", KeyScope::Admin, "sb"),
        ]);
        assert_eq!(s.find("sa").map(|h| h.label), Some("a".to_string()));
        assert_eq!(s.find("sb").map(|h| h.scope), Some(KeyScope::Admin));
        assert_eq!(s.find("nope"), None);
        s.replace(vec![key("b", KeyScope::Admin, "sb")]);
        assert_eq!(s.find("sa"), None);
        assert!(!s.is_empty());
    }
}
