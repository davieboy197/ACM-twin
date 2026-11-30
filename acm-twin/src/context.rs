use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::time::{SystemTime, UNIX_EPOCH};

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// One durable piece of Twin memory: a preference, a fact, a project.
/// Versioned so two devices can tell who is newer, and whether they conflict.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextEntry {
    pub value: String,
    pub version: u64,
    pub updated_at: u64,
}

/// The Twin's portable context. Keys are namespaced by convention,
/// e.g. `pref.tone`, `fact.home_city`, `project.acm.phase`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TwinContext {
    pub entries: BTreeMap<String, ContextEntry>,
}

impl TwinContext {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.entries.get(key).map(|e| e.value.as_str())
    }

    /// Set a value, bumping its version. A new key starts at version 1.
    pub fn set(&mut self, key: &str, value: &str) {
        let version = self.entries.get(key).map(|e| e.version + 1).unwrap_or(1);
        self.entries.insert(
            key.to_string(),
            ContextEntry {
                value: value.to_string(),
                version,
                updated_at: now_secs(),
            },
        );
    }

    /// Merge another context into this one.
    ///
    /// - Missing key: take it.
    /// - Higher version: take it.
    /// - Lower version: ignore it.
    /// - Same version, different value: a conflict. Keep the local value
    ///   and report the key, so a human can resolve it. Never silently
    ///   overwrite.
    ///
    /// Returns the list of conflicting keys.
    pub fn merge(&mut self, other: &TwinContext) -> Vec<String> {
        let mut conflicts = Vec::new();
        for (key, entry) in &other.entries {
            match self.entries.get(key) {
                None => {
                    self.entries.insert(key.clone(), entry.clone());
                }
                Some(local) if entry.version > local.version => {
                    self.entries.insert(key.clone(), entry.clone());
                }
                Some(local) if entry.version == local.version && entry.value != local.value => {
                    conflicts.push(key.clone());
                }
                _ => {}
            }
        }
        conflicts
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn set_starts_at_version_one_and_bumps() {
        let mut ctx = TwinContext::new();
        ctx.set("pref.tone", "warm");
        assert_eq!(ctx.entries["pref.tone"].version, 1);
        ctx.set("pref.tone", "direct");
        assert_eq!(ctx.entries["pref.tone"].version, 2);
        assert_eq!(ctx.get("pref.tone"), Some("direct"));
    }

    #[test]
    fn merge_takes_newer_version() {
        let mut a = TwinContext::new();
        a.set("fact.city", "Hometown");
        let mut b = TwinContext::new();
        b.set("fact.city", "Hometown");
        b.set("fact.city", "London");
        let conflicts = a.merge(&b);
        assert!(conflicts.is_empty());
        assert_eq!(a.get("fact.city"), Some("London"));
    }

    #[test]
    fn merge_reports_same_version_conflict_and_keeps_local() {
        let mut a = TwinContext::new();
        a.set("pref.tone", "warm");
        let mut b = TwinContext::new();
        b.set("pref.tone", "direct");
        let conflicts = a.merge(&b);
        assert_eq!(conflicts, vec!["pref.tone".to_string()]);
        assert_eq!(a.get("pref.tone"), Some("warm"));
    }
}

/// Property tests for context merge: idempotence, empty-merge identity,
/// and version monotonicity under random keys and values.
#[cfg(test)]
mod property_tests {
    use super::*;
    use proptest::prelude::*;

    fn arb_context() -> impl Strategy<Value = TwinContext> {
        prop::collection::hash_map("[a-z]{1,8}\\.[a-z]{1,8}", "[a-z]{1,12}", 0..6).prop_map(|map| {
            let mut ctx = TwinContext::new();
            for (k, v) in map {
                ctx.set(&k, &v);
            }
            ctx
        })
    }

    proptest! {
        #[test]
        fn merge_is_idempotent(ctx in arb_context(), other in arb_context()) {
            let mut once = ctx.clone();
            once.merge(&other);
            let mut twice = once.clone();
            twice.merge(&other);
            assert_eq!(once, twice);
        }

        #[test]
        fn merge_with_empty_changes_nothing(ctx in arb_context()) {
            let mut copy = ctx.clone();
            copy.merge(&TwinContext::new());
            assert_eq!(copy, ctx);
        }

        #[test]
        fn set_always_increases_version(ctx in arb_context(), key in "[a-z]{1,8}") {
            let mut copy = ctx.clone();
            let before = copy.entries.get(&key).map(|e| e.version).unwrap_or(0);
            copy.set(&key, "new-value");
            assert_eq!(copy.entries[&key].version, before + 1);
        }
    }
}
