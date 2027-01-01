//! File-level tree differences with both sides for worktree write journals.
use super::{ExistingEntry, Git, Ident, is_id, parse_actor};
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

type IdentityKey = (PathBuf, Option<String>, Option<String>);
type Identity = Arc<OnceLock<Option<Ident>>>;

/// Only values with equal inputs wait for one another. No ref, file
/// observation, timestamp or index survives its own worktree check.
#[derive(Clone, Debug, Default)]
pub struct CheckoutBatch {
    pairs: Arc<Mutex<HashMap<Pair, Comparison>>>,
    identities: Arc<Mutex<HashMap<IdentityKey, Identity>>>,
}

impl CheckoutBatch {
    fn slot(&self, key: Pair) -> Comparison {
        self.pairs.lock().unwrap().entry(key).or_default().clone()
    }
}

impl Git {
    pub fn share_checkout_batch(&mut self, batch: &CheckoutBatch) {
        self.checkout_batch = Some(batch.clone());
    }

    /// Git's default name and email may depend on the local account and
    /// hostname. Ask Git once in a batch, after excluding worktree-specific
    /// configuration. The date from this query is deliberately discarded.
    pub(crate) fn implicit_committer(
        &self,
        name: Option<String>,
        email: Option<String>,
    ) -> Option<Ident> {
        let batch = self.checkout_batch.as_ref()?;
        let key = (self.common.clone(), name, email);
        let slot = batch
            .identities
            .lock()
            .unwrap()
            .entry(key)
            .or_default()
            .clone();
        slot.get_or_init(|| {
            let out = self.exec(&["var", "GIT_COMMITTER_IDENT"], &[], None).ok()?;
            if out.code != 0 || !out.text {
                return None;
            }
            let (name, email, _) = parse_actor(&out.stdout)?;
            Some(Ident {
                name: name.into(),
                email: email.into(),
            })
        })
        .clone()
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
            let Some(cache) = &self.checkout_batch else {
                return compare();
            };
            let slot = cache.slot((self.common.clone(), from.to_owned(), to.to_owned()));
            slot.get_or_init(compare).clone()
        })
    }
}
