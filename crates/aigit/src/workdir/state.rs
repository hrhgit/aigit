//! What a work directory remembers between commands, and how it is linked to its change.
use super::WorkDir;
use aigit_core::error::Result;
use aigit_core::store::Store;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};

pub(super) const STATE: &str = "aigit-work.json";
/// In a work directory's git directory: an id of its own, made when it first
/// publishes. A directory made later under the same name has another one.
pub(super) const DIR_ID: &str = "aigit-dir-id";

/// What a work directory remembers between commands. Lives in its git directory.
#[derive(Serialize, Deserialize, Default, Clone)]
#[serde(default)]
pub struct State {
    /// The change being worked on here, once it has a first version.
    pub change: Option<String>,
    pub title: Option<String>,
    pub labels: BTreeMap<String, String>,
    pub last_version: Option<String>,
    pub last_tree: Option<String>,
    pub last_base: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_head: Option<String>,
    /// The private index is usable for a path-only publish only while it
    /// still contains this last recorded version on the same base and HEAD.
    #[serde(flatten, default)]
    pub index: IndexTrustSlot,
    /// The files already contain `main`, but HEAD does not say so yet.
    pub merging: Option<Merging>,
    /// A program from outside was asked to bring main in
    /// (`aigit.followCommand`), and nobody has looked yet whether it did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub following: Option<Following>,
    /// Files that were left with conflict markers.
    pub unresolved: Vec<String>,
    /// Events up to here have been shown.
    pub cursor: i64,
    /// Main was brought in here while no command was running here
    /// (`catch_up`), and no command run here has said so yet: what the
    /// files were based on before.
    pub caught_up_from: Option<String>,
    /// A change closed automatically by `catch_up` after its landing reached
    /// main, kept until the next `status` or `sync` shows it once.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_landed: Option<LastLanded>,
    /// Last error from automatic catch-up (`spread`), kept in this directory's
    /// own state rather than leaking into another command's stderr.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub catch_up_error: Option<String>,
}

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

/// Optional `IndexTrust` serialized as the flat top-level keys
/// `index_tree` / `index_head` / `index_base` in `aigit-work.json` so existing
/// files and tests see the exact same schema. Any missing or partial triple
/// loads as `None`.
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

#[derive(Serialize, Deserialize, Clone)]
pub struct Merging {
    pub main: String,
    pub head: String,
}

/// A program was asked to bring `main` in. Written before it is run, so a
/// command killed while it ran is found out by the next one.
#[derive(Serialize, Deserialize, Clone)]
pub struct Following {
    /// The main it was to bring in, and the one the files were based on.
    pub main: String,
    pub base: String,
    /// HEAD when it was asked.
    pub head: String,
    /// The files' tree then, and the tree they are to have.
    pub from: String,
    pub to: String,
}

#[derive(Serialize, Deserialize, Clone)]
pub struct LastLanded {
    pub change: String,
    #[serde(default)]
    pub title: String,
    pub main: String,
}

/// Whether git still has the work directory whose git directory is
/// `git_dir` (relative to the repository's), and it is the one with `id`.
/// Cannot tell: taken for yes.
pub(super) fn dir_there(store: &Store, git_dir: &str, id: Option<&str>) -> bool {
    let gitdir = store.git.common.join(git_dir);
    let there = match fs::metadata(&gitdir) {
        Ok(found) => found.is_dir(),
        Err(e) => e.kind() != std::io::ErrorKind::NotFound,
    };
    match (there, id) {
        (false, _) => false,
        (true, None) => true,
        (true, Some(id)) => match fs::read_to_string(gitdir.join(DIR_ID)) {
            Ok(found) => found.trim() == id,
            Err(e) => e.kind() != std::io::ErrorKind::NotFound,
        },
    }
}

/// The id of the work directory whose git directory is `gitdir`, if it has one.
fn dir_id(gitdir: &Path) -> Option<String> {
    let text = fs::read_to_string(gitdir.join(DIR_ID)).ok()?;
    Some(text.trim().to_string()).filter(|id| !id.is_empty())
}

/// The live worktree root path on disk for `git_dir` (relative to `common`).
/// Follows `<gitdir>/gitdir` so `git worktree move` does not leave `dir.gone`
/// falsely true while the moved worktree is still present.
fn live_worktree_path(store: &Store, git_dir: &str) -> Option<PathBuf> {
    if git_dir == "." {
        return (store.git.common.file_name() == Some(OsStr::new(".git")))
            .then(|| store.git.common.parent().map(Path::to_path_buf))
            .flatten();
    }
    let gitdir = store.git.common.join(git_dir);
    let pointer = fs::read_to_string(gitdir.join("gitdir")).ok()?;
    let raw = Path::new(pointer.trim());
    let dot_git = if raw.is_absolute() {
        raw.to_path_buf()
    } else {
        gitdir.join(raw)
    };
    dot_git.parent().map(Path::to_path_buf)
}

/// Whether the work directory a change was published from (`dir` of `show`,
/// as `own` said it) is gone: git no longer has it, the one there now is a
/// later one of the same name, or its files are not there. `None`: it is
/// on another machine, or nothing says where it was.
fn origin_gone(store: &Store, dir: &Value) -> Option<bool> {
    let ours = store.meta(aigit_core::names::MACHINE_META).ok().flatten()?;
    if dir["machine"].as_str() != Some(ours.as_str()) {
        return None;
    }
    let git_dir = dir["git_dir"].as_str()?;
    if !dir_there(store, git_dir, dir["id"].as_str()) {
        return Some(true);
    }
    let path =
        live_worktree_path(store, git_dir).or_else(|| dir["path"].as_str().map(PathBuf::from));
    match path {
        Some(path) => {
            Some(matches!(fs::metadata(path), Err(e) if e.kind() == std::io::ErrorKind::NotFound))
        }
        None => Some(false),
    }
}

/// `show`'s answer, with whether the directory of the change is gone
/// (`dir.gone`; `null` when this machine cannot tell). Only the machine the
/// directory is on can tell, so the command says it, not the kernel.
pub fn tell_gone(store: &Store, shown: &mut Value) {
    if shown["dir"].is_object() {
        let gone = origin_gone(store, &shown["dir"]);
        shown["dir"]["gone"] = json!(gone);
    }
}

/// The newest event, as a cursor kept outside the center: on the disk
/// first, as for any number told. 0 if that cannot be done.
fn cursor_now(store: &Store) -> i64 {
    let cursor = aigit_core::events::last_event(store).unwrap_or(0);
    store.durable_to(cursor).map_or(0, |_| cursor)
}

impl WorkDir {
    /// What a work directory of ours remembers, read without holding it: a
    /// command at work there may be about to change it. `None`: not ours.
    pub fn glance(store: &Store, start: &Path) -> Option<State> {
        let (_, gitdir) = WorkDir::find(store, start).ok()?;
        let text = fs::read_to_string(gitdir.join(STATE)).ok()?;
        serde_json::from_str(&text).ok()
    }

    /// Whether this work directory has an `aigit-work.json` state file
    /// (i.e. aigit has been put to work here).
    pub(crate) fn is_enlisted(&self) -> bool {
        self.gitdir.join(STATE).is_file()
    }

    /// From now on this is a work directory of ours (`is_ours`).
    pub fn enlist(&self) -> Result<()> {
        if self.gitdir.join(STATE).is_file() {
            return Ok(());
        }
        self.save()
    }

    pub(super) fn load(&mut self, store: &Store, quiet: bool) {
        let read = fs::read_to_string(self.gitdir.join(STATE));
        match read.map(|text| serde_json::from_str::<State>(&text)) {
            Ok(Ok(state)) => self.state = state,
            // None yet: a directory new to us, or one that lost it.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => self.state = State::default(),
            Err(e) => self.mend(store, &e.to_string(), quiet),
            Ok(Err(e)) => self.mend(store, &e.to_string(), quiet),
        }
        if self.state.change.is_none() {
            self.worked_here(store, quiet);
        }
    }

    /// What this directory remembers cannot be read (cut short by a power
    /// cut, say). The file is kept aside and the directory starts from
    /// nothing remembered: the change worked on here is found again by
    /// `worked_here`, and the rest is worked out again as for a directory that
    /// never noted its last version (`recall`, then `adopt`).
    fn mend(&mut self, store: &Store, why: &str, quiet: bool) {
        let path = self.gitdir.join(STATE);
        let kept = self.gitdir.join(format!("{STATE}.bad"));
        let _ = fs::rename(&path, &kept);
        self.state = State::default();
        self.state.cursor = cursor_now(store);
        if !quiet {
            let (path, kept) = (path.display(), kept.display());
            eprintln!("aigit: 读不了 {path}（{why}），原文件改名留在 {kept}");
        }
        let _ = self.save();
    }

    /// No change is noted here (what this directory remembers was lost, or
    /// put back to an older copy), while the center's `origins` notes this
    /// very directory (its id) as at work on a change (`attached`): that is
    /// the change worked on here.
    fn worked_here(&mut self, store: &Store, quiet: bool) {
        let Some(me) = dir_id(&self.gitdir) else {
            return; // nothing was ever published from here
        };
        let open = match super::origin::attached_to(store, &me) {
            Ok(open) => open,
            Err(e) => {
                if !quiet {
                    eprintln!("aigit: 没能查中心记着这个目录在做哪个改动：{}", e.message);
                }
                return;
            }
        };
        // Two of them cannot both be this directory's: left for a person.
        let [change] = open.as_slice() else {
            return;
        };
        if !quiet {
            eprintln!("aigit: 这个目录没记着在做哪个改动，中心记着这里在做改动 {change}：接着做");
        }
        self.state.change = Some(change.clone());
        if let Ok(st) = super::ask(store, json!({"op": "status", "change": change})) {
            if let Some(title) = st["change"]["title"]
                .as_str()
                .map(super::clean)
                .filter(|t| !t.is_empty())
            {
                self.state.title = Some(title);
            }
            if let Some(labels) = st["version"]["labels"].as_object() {
                for (k, v) in labels {
                    if let Some(val) = v.as_str() {
                        self.state.labels.insert(k.clone(), val.to_string());
                    }
                }
            }
            // What it noted last is lost with the rest: the change's newest
            // version is taken for it (`recall` would take the first, which
            // is right only for a change that never got further).
            let v = &st["version"];
            if let (Some(c), Some(t), Some(b)) =
                (v["commit"].as_str(), v["tree"].as_str(), v["base"].as_str())
            {
                self.state.last_version = Some(c.to_string());
                self.state.last_tree = Some(t.to_string());
                self.state.last_base = Some(b.to_string());
                self.state.last_head = v["head"].as_str().map(str::to_string);
            }
        }
        if self.state.cursor == 0 {
            self.state.cursor = cursor_now(store);
        }
        let _ = self.save();
    }

    pub fn save(&self) -> Result<()> {
        let tmp = self.gitdir.join(format!("{STATE}.tmp"));
        fs::write(&tmp, serde_json::to_string_pretty(&self.state)?)?;
        fs::rename(&tmp, self.gitdir.join(STATE))?;
        Ok(())
    }

    /// The change is done with here. The kernel keeps `origins` on its own
    /// (for `show` and for reopened changes after a revert).
    pub(super) fn forget(&mut self) {
        self.state.change = None;
        self.state.title = None;
        self.state.labels.clear();
        self.state.last_version = None;
        self.state.last_tree = None;
        self.state.last_base = None;
        self.state.last_head = None;
        self.state.index.clear();
    }

    /// Build the `dir` origin object told to the kernel along with `publish`:
    /// which machine, the directory, its git directory (relative to the
    /// repository's), and its id (which tells it from a later directory of the
    /// same name). The kernel stores it atomically in `origins` when the
    /// version commits (`close_gone` and `worked_here` read that single copy).
    pub(super) fn own(&self, store: &Store) -> Result<Value> {
        let id = match dir_id(&self.gitdir) {
            Some(id) => id,
            None => {
                let id = store.new_id()?;
                let tmp = self.gitdir.join(format!("{DIR_ID}.tmp"));
                fs::write(&tmp, &id)?;
                fs::rename(&tmp, self.gitdir.join(DIR_ID))?;
                id
            }
        };
        let dir = match self.gitdir.strip_prefix(&store.git.common) {
            Ok(rel) if rel.as_os_str().is_empty() => ".".to_string(),
            Ok(rel) => rel.to_string_lossy().into_owned(),
            Err(_) => self.gitdir.to_string_lossy().into_owned(),
        };
        Ok(json!({
            "machine": store.machine_id()?, "path": self.root.to_string_lossy(),
            "git_dir": dir, "id": id,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn index_trust_preserves_flat_json_keys_and_rejects_partial_state() {
        // Missing keys -> None.
        let empty: State = serde_json::from_str("{}").unwrap();
        assert_eq!(empty.index.get(), None);

        // Legacy all-null keys -> None.
        let nulls: State =
            serde_json::from_str(r#"{"index_tree": null, "index_head": null, "index_base": null}"#)
                .unwrap();
        assert_eq!(nulls.index.get(), None);

        // Partial keys (e.g. corrupted or half-cleared) -> None.
        let partial: State =
            serde_json::from_str(r#"{"index_tree": "t1", "index_head": null, "index_base": "b1"}"#)
                .unwrap();
        assert_eq!(partial.index.get(), None);

        // Complete triple -> Some and round-trips to exact flat keys.
        let mut full = State::default();
        assert!(full.index.set("t1", "h1", "b1"));
        assert!(!full.index.set("t1", "h1", "b1"));
        let v: Value = serde_json::to_value(&full).unwrap();
        assert_eq!(v["index_tree"], "t1");
        assert_eq!(v["index_head"], "h1");
        assert_eq!(v["index_base"], "b1");
        let back: State = serde_json::from_value(v).unwrap();
        assert_eq!(
            back.index.get(),
            Some(&IndexTrust {
                tree: "t1".into(),
                head: "h1".into(),
                base: "b1".into(),
            })
        );

        // Cleared serializes all three flat keys as null.
        let mut cleared = back;
        assert!(cleared.index.clear());
        assert!(!cleared.index.clear());
        let v: Value = serde_json::to_value(&cleared).unwrap();
        assert!(v["index_tree"].is_null());
        assert!(v["index_head"].is_null());
        assert!(v["index_base"].is_null());
    }
}
