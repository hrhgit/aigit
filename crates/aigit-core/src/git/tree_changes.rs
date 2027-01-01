//! File-level tree differences with both sides for worktree write journals.
use super::{ExistingEntry, Git, is_id};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};

#[derive(Debug, PartialEq, Eq)]
pub struct TreeChange {
    pub path: Vec<u8>,
    pub before: Option<ExistingEntry>,
    pub after: Option<ExistingEntry>,
}

type Pair = (PathBuf, String, String);
type Comparison = Arc<OnceLock<Option<Arc<[TreeChange]>>>>;

/// One batch owns this map. Only equal pairs wait for one another during
/// the tree walk. A miss leaves every caller to ask Git in its own worktree.
#[derive(Clone, Debug, Default)]
pub struct TreeComparisons(Arc<Mutex<HashMap<Pair, Comparison>>>);

impl TreeComparisons {
    fn slot(&self, key: Pair) -> Comparison {
        self.0.lock().unwrap().entry(key).or_default().clone()
    }
}

impl Git {
    pub fn share_tree_comparisons(&mut self, comparisons: &TreeComparisons) {
        self.comparisons = Some(comparisons.clone());
    }

    /// Like diff-tree -r --raw -z --no-renames --ignore-submodules=none.
    /// Full object IDs are immutable because both readers disable git replace.
    /// Respect worktree-specific configuration and custom ordering via Git.
    pub fn tree_changes(&self, from: &str, to: &str) -> Option<Arc<[TreeChange]>> {
        if !is_id(from) || !is_id(to) {
            return None;
        }
        self.inside(|lib| {
            if !lib.config("diff.orderfile")?.is_empty() {
                return None;
            }
            let compare = || lib.tree_changes(from, to).map(Arc::from);
            let Some(cache) = &self.comparisons else {
                return compare();
            };
            let slot = cache.slot((self.common.clone(), from.to_owned(), to.to_owned()));
            slot.get_or_init(compare).clone()
        })
    }
}
