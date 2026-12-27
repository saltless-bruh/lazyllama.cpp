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

/// What a request is judged by: the keys and `require_auth` of one configuration.
#[derive(Default)]
pub struct KeyTable {
    keys: Vec<ResolvedKey>,
    /// `security.require_auth` (REQ-SEC-002/AC1): when set, a protected route needs a valid
    /// credential even if no key or token is configured.
    require_auth: bool,
}

impl KeyTable {
    pub fn require_auth(&self) -> bool {
        self.require_auth
    }

    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }

    /// The key whose secret equals `bearer`. Every key is compared, in constant time each.
    pub fn find(&self, bearer: &str) -> Option<KeyHit> {
        let mut hit = None;
        for k in &self.keys {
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

/// The shared, replaceable [`KeyTable`], live across a reload. It is published and read as one
/// value: two reads could pair the keys of one configuration with the flag of another. The lock
/// is held only to clone or swap the `Arc`.
#[derive(Default)]
pub struct KeyStore {
    table: RwLock<Arc<KeyTable>>,
}

impl KeyStore {
    pub fn new(keys: Vec<ResolvedKey>) -> Arc<Self> {
        let table = KeyTable {
            keys,
            require_auth: false,
        };
        Arc::new(Self {
            table: RwLock::new(Arc::new(table)),
        })
    }

    pub fn snapshot(&self) -> Arc<KeyTable> {
        self.table.read().unwrap_or_else(|p| p.into_inner()).clone()
    }

    /// Replace the whole table (a reload).
    pub fn replace(&self, keys: Vec<ResolvedKey>, require_auth: bool) {
        let table = KeyTable { keys, require_auth };
        *self.table.write().unwrap_or_else(|p| p.into_inner()) = Arc::new(table);
    }

    /// Set the flag of the table that is there (the daemon start).
    pub fn set_require_auth(&self, require_auth: bool) {
        let mut table = self.table.write().unwrap_or_else(|p| p.into_inner());
        let keys = table.keys.clone();
        *table = Arc::new(KeyTable { keys, require_auth });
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

    /// A reload from "keys, auth optional" to "no key, auth required": each configuration needs a
    /// credential, so no request may see the empty table of one with the flag of the other.
    ///
    /// Verifies: REQ-SEC-002/AC1
    #[test]
    fn a_snapshot_holds_the_keys_and_require_auth_of_one_configuration() {
        let s = KeyStore::new(vec![key("a", KeyScope::Inference, "sa")]);
        let old = s.snapshot();
        s.replace(Vec::new(), true);
        let new = s.snapshot();
        assert_eq!((old.is_empty(), old.require_auth()), (false, false));
        assert_eq!((new.is_empty(), new.require_auth()), (true, true));
    }

    /// Verifies: REQ-SEC-014/AC2, REQ-SEC-014/AC3
    #[test]
    fn find_names_the_label_and_replace_drops_removed_keys() {
        let s = KeyStore::new(vec![
            key("a", KeyScope::Inference, "sa"),
            key("b", KeyScope::Admin, "sb"),
        ]);
        assert_eq!(
            s.snapshot().find("sa").map(|h| h.label),
            Some("a".to_string())
        );
        assert_eq!(
            s.snapshot().find("sb").map(|h| h.scope),
            Some(KeyScope::Admin)
        );
        assert_eq!(s.snapshot().find("nope"), None);
        s.replace(vec![key("b", KeyScope::Admin, "sb")], false);
        assert_eq!(s.snapshot().find("sa"), None);
        assert!(!s.snapshot().is_empty());
    }
}
