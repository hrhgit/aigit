//! Read a complete, ordinary index from the bytes the caller already owns.
//! The snapshot has no state that a comparison of its tree would conceal.
use super::Repository;
use gix::bstr::ByteSlice;
use gix::index::entry::Mode;
use gix::index::{State, Version};

/// A sorted, single-stage index of regular files with no special flags.
#[derive(Debug)]
pub struct PlainIndex(pub(crate) State);

impl PlainIndex {
    /// Hand the verified entries to the caller for a checkout update.
    pub fn into_state(self) -> State {
        self.0
    }

    pub fn paths(&self) -> impl ExactSizeIterator<Item = &[u8]> {
        self.0.entries().iter().map(|e| e.path(&self.0).as_bytes())
    }

    /// Compare every path, mode and object id. Never trust a cached tree to
    /// tell us that the user's staged changes can safely be overwritten.
    pub fn matches_tree(&self, tree: &str) -> bool {
        Self::state_matches_tree(&self.0, tree)
    }

    pub fn state_matches_tree(state: &State, tree: &str) -> bool {
        Repository::subtree(None, state, state.entries(), 0, None)
            .is_some_and(|id| id.as_ref().to_hex() == tree)
    }
}

impl Repository {
    pub fn plain_index(&self, bytes: &[u8]) -> Option<PlainIndex> {
        let hash = self.repo.object_hash();
        let (state, checksum) = State::from_bytes(
            bytes,
            filetime::FileTime::zero(),
            hash,
            gix::index::decode::Options::default(),
        )
        .ok()?;
        if !matches!(state.version(), Version::V2 | Version::V3) || state.is_sparse() {
            return None;
        }
        let body = bytes.get(..bytes.len().checked_sub(hash.len_in_bytes())?)?;
        let mut digest = gix::hash::hasher(hash);
        digest.update(body);
        if digest.try_finalize().ok()? != checksum? {
            return None;
        }
        state.verify_entries().ok()?;
        // gix skips optional extensions it doesn't recognize. Git warns
        // about those, and the caller must see the warning before editing.
        // In v2/v3 a plain record has 40 stat bytes, the id, two flag bytes,
        // a terminated path and padding to a multiple of eight bytes.
        let mut rest = body.get(12..)?;
        for e in state.entries() {
            let path = e.path(&state);
            if !e.flags.is_empty()
                || !matches!(e.mode, Mode::FILE | Mode::FILE_EXECUTABLE)
                || e.id.is_null()
                || path.is_empty()
                || path.contains(&0)
            {
                return None;
            }
            let end = 40 + hash.len_in_bytes() + 2 + path.len();
            let len = (end + 1).next_multiple_of(8);
            if rest.get(end..len)?.iter().any(|&byte| byte != 0) {
                return None;
            }
            rest = rest.get(len..)?;
        }
        if !rest.is_empty() {
            let data = rest.strip_prefix(b"TREE")?;
            let size = u32::from_be_bytes(data.get(..4)?.try_into().ok()?);
            if data.len() - 4 != size as usize || state.tree().is_none() {
                return None;
            }
            state.verify_extensions(false, &self.repo).ok()?;
        }
        Some(PlainIndex(state))
    }
}
