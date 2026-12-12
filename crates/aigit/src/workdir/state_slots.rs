//! Flat-JSON serialization slots embedded in `aigit-work.json` (`State`):
//! `IndexTrustSlot` (`index_tree`/`index_head`/`index_base`) and
//! `CatchUpErrorSlot` (`catch_up_error`/`catch_up_error_main`).
use serde::{Deserialize, Serialize};

/// Atomic triple recording when `aigit-index` can be trusted for `publish --path`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndexTrust {
    pub tree: String,
    pub head: String,
    pub base: String,
}

#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
struct RawIndexTrust {
    index_tree: Option<String>,
    index_head: Option<String>,
    index_base: Option<String>,
}

/// Optional `IndexTrust` serialized as flat top-level keys `index_tree` /
/// `index_head` / `index_base`. Any missing or partial triple loads as `None`.
#[derive(Serialize, Deserialize, Default, Clone, Debug, PartialEq, Eq)]
#[serde(from = "RawIndexTrust", into = "RawIndexTrust")]
pub struct IndexTrustSlot(Option<IndexTrust>);

impl From<RawIndexTrust> for IndexTrustSlot {
    fn from(raw: RawIndexTrust) -> Self {
        match (raw.index_tree, raw.index_head, raw.index_base) {
            (Some(tree), Some(head), Some(base)) => Self(Some(IndexTrust { tree, head, base })),
            _ => Self(None),
        }
    }
}

impl From<IndexTrustSlot> for RawIndexTrust {
    fn from(slot: IndexTrustSlot) -> Self {
        match slot.0 {
            Some(IndexTrust { tree, head, base }) => Self {
                index_tree: Some(tree),
                index_head: Some(head),
                index_base: Some(base),
            },
            None => Self::default(),
        }
    }
}

impl IndexTrustSlot {
    pub fn get(&self) -> Option<&IndexTrust> {
        self.0.as_ref()
    }

    pub fn is_some(&self) -> bool {
        self.0.is_some()
    }

    /// Update the trust triple. Returns `true` when it changed.
    pub fn set(&mut self, tree: &str, head: &str, base: &str) -> bool {
        if let Some(cur) = &self.0
            && cur.tree == tree
            && cur.head == head
            && cur.base == base
        {
            return false;
        }
        self.0 = Some(IndexTrust {
            tree: tree.to_string(),
            head: head.to_string(),
            base: base.to_string(),
        });
        true
    }

    /// Clear the trust triple. Returns `true` if one was set.
    pub fn clear(&mut self) -> bool {
        self.0.take().is_some()
    }
}

/// Automatic catch-up error recorded alongside the `main` commit it failed at.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CatchUpError {
    pub message: String,
    pub main: Option<String>,
}

#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
struct RawCatchUpError {
    #[serde(skip_serializing_if = "Option::is_none")]
    catch_up_error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    catch_up_error_main: Option<String>,
}

/// Optional `CatchUpError` serialized as flat keys `catch_up_error` and
/// `catch_up_error_main`.
#[derive(Serialize, Deserialize, Default, Clone, Debug, PartialEq, Eq)]
#[serde(from = "RawCatchUpError", into = "RawCatchUpError")]
pub struct CatchUpErrorSlot(Option<CatchUpError>);

impl From<RawCatchUpError> for CatchUpErrorSlot {
    fn from(raw: RawCatchUpError) -> Self {
        match raw.catch_up_error {
            Some(message) if !message.is_empty() => Self(Some(CatchUpError {
                message,
                main: raw.catch_up_error_main.filter(|m| !m.is_empty()),
            })),
            _ => Self(None),
        }
    }
}

impl From<CatchUpErrorSlot> for RawCatchUpError {
    fn from(slot: CatchUpErrorSlot) -> Self {
        match slot.0 {
            Some(CatchUpError { message, main }) => Self {
                catch_up_error: Some(message),
                catch_up_error_main: main,
            },
            None => Self::default(),
        }
    }
}

impl CatchUpErrorSlot {
    pub fn set(&mut self, message: impl Into<String>, main: impl Into<String>) {
        self.0 = Some(CatchUpError {
            message: message.into(),
            main: Some(main.into()),
        });
    }

    pub fn clear(&mut self) -> bool {
        self.0.take().is_some()
    }

    pub fn message(&self) -> Option<&str> {
        self.0.as_ref().map(|e| e.message.as_str())
    }

    pub fn matches_main(&self, main: &str) -> bool {
        self.0
            .as_ref()
            .is_some_and(|e| e.main.as_deref() == Some(main))
    }

    /// Computed display value: visible when `main` is still the commit where
    /// catch-up failed and the directory has not yet reached `main`.
    pub fn visible(&self, main: &str, at_main: bool, merging: bool) -> Option<&str> {
        let err = self.0.as_ref()?;
        if err.main.as_deref() != Some(main) {
            return None;
        }
        if at_main && !merging {
            return None;
        }
        Some(err.message.as_str())
    }
}

/// Files whose local modifications prevented automatic catch-up (`spread` /
/// `mirror::align`), paired with the `main` commit observed when blocked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CatchUpBlocked {
    pub files: Vec<String>,
    pub main: String,
    pub conflict: bool,
    pub uncommitted: bool,
}

fn is_false(v: &bool) -> bool {
    !*v
}

#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
struct RawCatchUpBlocked {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    catch_up_blocked_files: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    catch_up_blocked_main: Option<String>,
    #[serde(skip_serializing_if = "is_false")]
    catch_up_blocked_conflict: bool,
    #[serde(skip_serializing_if = "is_false")]
    catch_up_blocked_uncommitted: bool,
}

/// Optional `CatchUpBlocked` serialized as flat keys in `aigit-work.json`.
#[derive(Serialize, Deserialize, Default, Clone, Debug, PartialEq, Eq)]
#[serde(from = "RawCatchUpBlocked", into = "RawCatchUpBlocked")]
pub struct CatchUpBlockedSlot(Option<CatchUpBlocked>);

impl From<RawCatchUpBlocked> for CatchUpBlockedSlot {
    fn from(raw: RawCatchUpBlocked) -> Self {
        match raw.catch_up_blocked_main {
            Some(main) if !main.is_empty() && !raw.catch_up_blocked_files.is_empty() => {
                Self(Some(CatchUpBlocked {
                    files: raw.catch_up_blocked_files,
                    main,
                    conflict: raw.catch_up_blocked_conflict,
                    uncommitted: raw.catch_up_blocked_uncommitted,
                }))
            }
            _ => Self(None),
        }
    }
}

impl From<CatchUpBlockedSlot> for RawCatchUpBlocked {
    fn from(slot: CatchUpBlockedSlot) -> Self {
        match slot.0 {
            Some(b) => Self {
                catch_up_blocked_files: b.files,
                catch_up_blocked_main: Some(b.main),
                catch_up_blocked_conflict: b.conflict,
                catch_up_blocked_uncommitted: b.uncommitted,
            },
            None => Self::default(),
        }
    }
}

impl CatchUpBlockedSlot {
    /// Update the blocked record. Returns `true` when it changed.
    pub fn set(
        &mut self,
        files: Vec<String>,
        main: String,
        conflict: bool,
        uncommitted: bool,
    ) -> bool {
        let next = (!files.is_empty() && !main.is_empty()).then_some(CatchUpBlocked {
            files,
            main,
            conflict,
            uncommitted,
        });
        if self.0 == next {
            return false;
        }
        self.0 = next;
        true
    }

    pub fn clear(&mut self) -> bool {
        self.0.take().is_some()
    }

    /// Visible while behind `main` and `main` is still at or past the commit
    /// where auto-follow recorded the blocking files.
    pub fn visible(
        &self,
        center: &crate::center::Center,
        main: &str,
        at_main: bool,
    ) -> Option<&CatchUpBlocked> {
        if at_main || main.is_empty() {
            return None;
        }
        let blocked = self.0.as_ref()?;
        if blocked.main == main || center.git.is_ancestor(&blocked.main, main).unwrap_or(false) {
            Some(blocked)
        } else {
            None
        }
    }
}
