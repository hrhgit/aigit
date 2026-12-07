//! What a work directory remembers between commands, and how it is linked to its change.
use super::{WorkDir, ask, text};
use aigit_core::error::Result;
use aigit_core::store::Store;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

pub(super) const STATE: &str = "aigit-work.json";
/// Before a change id, in the center's notes: which work directory of this
/// machine published the change (`own`).
pub(super) const OWNED: &str = "dir:";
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
    /// The private index is usable for a path-only publish only while it
    /// still contains this last recorded version on the same base and HEAD.
    pub index_tree: Option<String>,
    pub index_head: Option<String>,
    pub index_base: Option<String>,
    /// The files already contain `main`, but HEAD does not say so yet.
    pub merging: Option<Merging>,
    /// Files that were left with conflict markers.
    pub unresolved: Vec<String>,
    /// Events up to here have been shown.
    pub cursor: i64,
    /// Main was brought in here while no command was running here
    /// (`catch_up`), and no command run here has said so yet: what the
    /// files were based on before.
    pub caught_up_from: Option<String>,
}

#[derive(Serialize, Deserialize, Clone)]
pub struct Merging {
    pub main: String,
    pub head: String,
}

/// The id of the work directory whose git directory is `gitdir`, if it has one.
fn dir_id(gitdir: &Path) -> Option<String> {
    let text = fs::read_to_string(gitdir.join(DIR_ID)).ok()?;
    Some(text.trim().to_string()).filter(|id| !id.is_empty())
}

/// In the center's notes: the id of this machine, made the first time a
/// directory here publishes. Says which machine a change's directory is on
/// (`publish`'s `dir`), so that only that machine tells whether it is gone.
const MACHINE: &str = "machine";

/// This machine's id (`MACHINE`), made if there is none yet.
pub(super) fn machine(store: &Store) -> Result<String> {
    if let Some(id) = store.meta(MACHINE)? {
        return Ok(id);
    }
    let id = store.new_id()?;
    store.write(|db| aigit_core::store::meta_new(db, MACHINE, &id).map(|_| ()))?;
    Ok(store.meta(MACHINE)?.unwrap_or(id))
}

/// Whether the work directory a change was published from (`dir` of `show`,
/// as `own` said it) is gone: git no longer has it, the one there now is a
/// later one of the same name, or its files are not there. `None`: it is
/// on another machine, or nothing says where it was.
fn origin_gone(store: &Store, dir: &Value) -> Option<bool> {
    let ours = store.meta(MACHINE).ok().flatten()?;
    if dir["machine"].as_str() != Some(ours.as_str()) {
        return None;
    }
    let git_dir = dir["git_dir"].as_str()?;
    if !super::runner::dir_there(store, git_dir, dir["id"].as_str()) {
        return Some(true);
    }
    let path = dir["path"].as_str()?;
    Some(matches!(fs::metadata(path), Err(e) if e.kind() == std::io::ErrorKind::NotFound))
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

/// What a note of `OWNED` says: the git directory (relative to the
/// repository's, so that it holds when the repository is moved) and the id
/// of the directory there.
pub(super) fn owner(note: &str) -> (String, Option<String>) {
    match serde_json::from_str::<Value>(note) {
        Ok(v) if v["dir"].is_string() => (text(&v["dir"]), v["id"].as_str().map(str::to_string)),
        // An absolute path alone, written by aigit-next up to a7409bf.
        // Goes once no center of those is left.
        _ => (note.to_string(), None),
    }
}

/// The newest event, as a cursor kept outside the center: on the disk
/// first, as for any number told. 0 if that cannot be done.
fn cursor_now(store: &Store) -> i64 {
    let cursor = aigit_core::publish::last_event(store).unwrap_or(0);
    if store.durable_to(cursor).is_ok() {
        cursor
    } else {
        0
    }
}

impl WorkDir {
    /// Whether aigit has been put to work in the work directory around
    /// `start`: `connect` made it, `sync` or `land` was run there, or a
    /// version was recorded from there. Main is brought into such a directory as it moves
    /// (`catch_up`); any other work tree of the repository is git's alone.
    pub fn is_ours(store: &Store, start: &Path) -> bool {
        WorkDir::find(store, start).is_ok_and(|(_, gitdir)| gitdir.join(STATE).is_file())
    }

    /// What a work directory of ours remembers, read without holding it: a
    /// command at work there may be about to change it. `None`: not ours.
    pub fn glance(store: &Store, start: &Path) -> Option<State> {
        let (_, gitdir) = WorkDir::find(store, start).ok()?;
        let text = fs::read_to_string(gitdir.join(STATE)).ok()?;
        serde_json::from_str(&text).ok()
    }

    /// From now on this is a work directory of ours (`is_ours`).
    pub fn enlist(&self) -> Result<()> {
        if self.gitdir.join(STATE).is_file() {
            return Ok(());
        }
        self.save()
    }

    pub(super) fn load(&mut self, store: &Store) {
        let read = fs::read_to_string(self.gitdir.join(STATE));
        match read.map(|text| serde_json::from_str::<State>(&text)) {
            Ok(Ok(state)) => self.state = state,
            // None yet: a directory new to us, or one that lost it.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => self.state = State::default(),
            Err(e) => self.mend(store, &e.to_string()),
            Ok(Err(e)) => self.mend(store, &e.to_string()),
        }
        if self.state.change.is_none() {
            self.worked_here(store);
        }
    }

    /// What this directory remembers cannot be read (cut short by a power
    /// cut, say). The file is kept aside and the directory starts from
    /// nothing remembered: the change worked on here is found again by
    /// `worked_here`, and the rest is worked out again as for a directory that
    /// never noted its last version (`recall`, then `adopt`).
    fn mend(&mut self, store: &Store, why: &str) {
        let path = self.gitdir.join(STATE);
        let kept = self.gitdir.join(format!("{STATE}.bad"));
        let _ = fs::rename(&path, &kept);
        self.state = State {
            cursor: cursor_now(store),
            ..State::default()
        };
        eprintln!(
            "aigit: 读不了 {}（{why}），原文件改名留在 {}",
            path.display(),
            kept.display()
        );
        let _ = self.save();
    }

    /// No change is noted here (what this directory remembers was lost, or
    /// put back to an older copy), while the center notes this very
    /// directory (its id) as where a change still open is published from:
    /// that is the change worked on here. Its notes of changes ended since
    /// have done their work, and go.
    fn worked_here(&mut self, store: &Store) {
        let Some(me) = dir_id(&self.gitdir) else {
            return; // nothing was ever published from here
        };
        let mut open = vec![];
        for (key, note) in store.metas(OWNED).unwrap_or_default() {
            if owner(&note).1.as_deref() != Some(me.as_str()) {
                continue;
            }
            let change = key[OWNED.len()..].to_string();
            let state = match ask(store, json!({"op": "status", "change": change})) {
                Ok(st) => text(&st["change"]["state"]),
                Err(e) if e.code == "not_found" => String::new(),
                Err(_) => continue,
            };
            if state == "open" {
                open.push(change);
                continue;
            }
            let _ = store.write(|db| {
                db.execute("DELETE FROM meta WHERE key=?1", [&key])?;
                Ok(())
            });
        }
        // Two of them cannot both be this directory's: left for a person.
        let [change] = open.as_slice() else {
            return;
        };
        eprintln!("aigit: 这个目录没记着在做哪个改动，中心记着这里在做改动 {change}：接着做");
        self.state.change = Some(change.clone());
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

    /// The change is done with here. The center's note that it is published
    /// from here goes with it, when the note is of this directory.
    pub(super) fn forget(&mut self, store: &Store) {
        if let Some(change) = &self.state.change {
            let key = format!("{OWNED}{change}");
            let mine = dir_id(&self.gitdir);
            let noted = store.meta(&key).ok().flatten();
            if mine.is_some() && noted.is_some_and(|note| owner(&note).1 == mine) {
                let _ = store.write(|db| {
                    db.execute("DELETE FROM meta WHERE key=?1", [&key])?;
                    Ok(())
                });
            }
        }
        self.state.change = None;
        self.state.title = None;
        self.state.last_version = None;
        self.state.last_tree = None;
        self.state.last_base = None;
        self.state.index_tree = None;
        self.state.index_head = None;
        self.state.index_base = None;
    }

    /// Note that this directory is where `change` is published from: its git
    /// directory, and its id, which tells it from a later directory of the
    /// same name. The change is closed once the directory is gone
    /// (`close_gone`), and found again here if what the directory remembers
    /// is lost (`worked_here`).
    ///
    /// Returns what the center is told along with the version (`publish`'s
    /// `dir`): which machine, the directory, its git directory and its id.
    pub(super) fn own(&self, store: &Store, change: &str) -> Result<Value> {
        let key = format!("{OWNED}{change}");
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
        let from = json!({
            "machine": machine(store)?, "path": self.root.to_string_lossy(),
            "git_dir": dir, "id": id,
        });
        let note = json!({"dir": dir, "id": id}).to_string();
        if store.meta(&key)?.as_deref() != Some(note.as_str()) {
            store.write(|db| aigit_core::store::meta_set(db, &key, &note))?;
        }
        Ok(from)
    }
}
