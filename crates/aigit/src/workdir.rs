//! The work-directory side: turns files into versions and brings main into
//! the files. Nothing here is kernel: it calls the kernel's requests and git.
//!
//! Two facts are never stored, because git already knows them:
//! - what the files are based on: the merge base of HEAD and main;
//! - what the files contain: a snapshot taken through a private index.
use aigit_core::error::{Error, Result, err};
use aigit_core::git::{Git, Ident, trailers};
use aigit_core::store::{MAIN, Store, failpoint, now, test_pause, usable_dir};
use aigit_core::{platform, queue, request};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::cell::{OnceCell, RefCell};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs::{self, File, TryLockError};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

const STATE: &str = "aigit-work.json";
/// Before a change id, in the center's notes: which work directory of this
/// machine published the change (`own`).
const OWNED: &str = "dir:";
/// In a work directory's git directory: an id of its own, made when it first
/// publishes. A directory made later under the same name has another one.
const DIR_ID: &str = "aigit-dir-id";
const LOCK: &str = "aigit-work.lock";
/// Held, shared, by a command that waits in the directory for its landing.
const WAIT: &str = "aigit-wait.lock";
const INDEX: &str = "aigit-index";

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

/// What one run did, for the report.
#[derive(Default)]
pub struct Outcome {
    pub merged: bool,
    pub published: Option<String>,
    /// Paths that conflict; nothing was changed because of them.
    pub pending: Vec<String>,
    pub closed: Option<(String, String)>,
}

pub struct WorkDir {
    pub root: PathBuf,
    pub gitdir: PathBuf,
    pub git: Git,
    pub state: State,
    lock: Option<File>,
    waiting: Option<File>,
    /// HEAD and the branch it is on. Asked once: while a command holds the
    /// directory's lock, it is the only program of ours that moves them.
    /// (From outside the directory only the queue runner moves them, when
    /// it carries main to the directories, and it holds this lock as well:
    /// `mirror.rs`.)
    at: RefCell<Option<(String, Option<String>)>>,
    ident: OnceCell<Ident>,
}

pub fn ask(store: &Store, req: Value) -> Result<Value> {
    request::handle(store, &req)
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

fn text(v: &Value) -> String {
    v.as_str().unwrap_or("").to_string()
}

/// The id of the work directory whose git directory is `gitdir`, if it has one.
fn dir_id(gitdir: &Path) -> Option<String> {
    let text = fs::read_to_string(gitdir.join(DIR_ID)).ok()?;
    Some(text.trim().to_string()).filter(|id| !id.is_empty())
}

/// What a note of `OWNED` says: the git directory (relative to the
/// repository's, so that it holds when the repository is moved) and the id
/// of the directory there.
fn owner(note: &str) -> (String, Option<String>) {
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

fn normalized(path: &Path) -> PathBuf {
    let mut clean = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                clean.pop();
            }
            other => clean.push(other.as_os_str()),
        }
    }
    clean
}

/// Where a path really is: links in the directories on the way to it are
/// followed. The last name is kept as it is written (a link is recorded as
/// a link), and so is what is not there (a file that was removed).
fn real(path: &Path) -> PathBuf {
    let Some(name) = path.file_name() else {
        return fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    };
    let mut rest = vec![kept(path).unwrap_or_else(|| name.to_os_string())];
    let mut at = path.parent();
    while let Some(dir) = at {
        if let Ok(found) = fs::canonicalize(dir) {
            return rest.iter().rev().fold(found, |path, part| path.join(part));
        }
        match dir.file_name() {
            Some(part) => rest.push(part.to_os_string()),
            None => break,
        }
        at = dir.parent();
    }
    path.to_path_buf()
}

/// The last name of a path as the file system keeps it, where that may
/// not be the way it is written (`platform::NAMES_FOLD`). A link is left
/// as it is written: to ask would be to follow it. So is what is not
/// there.
fn kept(path: &Path) -> Option<std::ffi::OsString> {
    if !platform::NAMES_FOLD {
        return None;
    }
    let found = fs::symlink_metadata(path).ok()?;
    if found.file_type().is_symlink() {
        return None;
    }
    Some(fs::canonicalize(path).ok()?.file_name()?.to_os_string())
}

/// A path the caller named, counted from the top of the work directory.
/// The top is spelled the way git spells it; the caller may name the same
/// place another way (through a link, with other capitals where those do
/// not matter): then it is found by where it really is.
fn inside(root: &Path, path: &Path) -> Option<PathBuf> {
    // Where capitals do not matter, the path is always found by where it
    // really is: git goes by names as they are kept, and for a name written
    // another way it does nothing and says nothing.
    if !platform::NAMES_FOLD
        && let Ok(found) = path.strip_prefix(root)
    {
        return Some(found.to_path_buf());
    }
    let top = fs::canonicalize(root).ok()?;
    if fs::canonicalize(path).is_ok_and(|whole| whole == top) {
        return Some(PathBuf::new());
    }
    let found = real(path);
    found.strip_prefix(&top).ok().map(Path::to_path_buf)
}

/// A title is one line. Nothing else is done to what the author wrote.
pub fn clean(text: &str) -> String {
    text.lines().next().unwrap_or("").trim().to_string()
}

fn has_markers(path: &Path) -> bool {
    let Ok(data) = fs::read(path) else {
        return false;
    };
    let mut open = false;
    for line in data.split(|b| *b == b'\n') {
        if line.starts_with(b"<<<<<<< ") {
            open = true;
        } else if open && line.starts_with(b">>>>>>> ") {
            return true;
        }
    }
    false
}

/// Test hook: imitate an editor saving a file at the worst moment.
fn test_edit(root: &Path) {
    if let Ok(spec) = std::env::var("AIGIT_TEST_EDIT")
        && let Some((path, content)) = spec.split_once('=')
    {
        let _ = fs::write(root.join(path), content);
    }
}

/// Start our own index as a copy of git's, to inherit what it knows about
/// unchanged files so they are not all read again. From then on our index is
/// kept and only git writes it.
///
/// The copy must carry the time of the original. Git compares file times by
/// the second; a file changed within the second its index was written, without
/// changing size, is told apart only because the index is no newer than the
/// file. A copy with a fresh time would hide exactly those edits.
fn seed_index(real: &Path, index: &Path) {
    let copy = || -> std::io::Result<()> {
        let modified = fs::metadata(real)?.modified()?;
        let tmp = index.with_extension("tmp");
        fs::copy(real, &tmp)?;
        File::options()
            .write(true)
            .open(&tmp)?
            .set_modified(modified)?;
        fs::rename(&tmp, index)
    };
    if copy().is_err() {
        let _ = fs::remove_file(index); // without it git reads every file once: slower, never wrong
    }
}

/// Every file below a directory, as paths from `root`. A directory that is
/// a repository of its own (it has a `.git`) is not gone into: git does not
/// go into it either.
///
/// `odd`: what has a name that text cannot carry (bytes that are not
/// UTF-8). Git cannot be asked about those by name here, and a name made
/// to fit would be the name of something else: they are told apart, with
/// all that is below them.
fn files_below(root: &Path, dir: &str, found: &mut BTreeSet<String>, odd: &mut Vec<String>) {
    let here = root.join(dir);
    if fs::symlink_metadata(here.join(".git")).is_ok() {
        return;
    }
    let Ok(entries) = fs::read_dir(here) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            odd.push(format!("{dir}/{}", name.to_string_lossy()));
            continue;
        };
        let path = format!("{dir}/{name}");
        match entry.file_type() {
            Ok(kind) if kind.is_dir() => files_below(root, &path, found, odd),
            Ok(_) => {
                found.insert(path);
            }
            Err(_) => {}
        }
    }
}

fn lock_file(path: &Path) -> Result<File> {
    let file = File::options()
        .create(true)
        .write(true)
        .truncate(false)
        .open(path)?;
    file.lock()?;
    Ok(file)
}

impl WorkDir {
    /// Open the work directory that contains `start`. One command at a time per directory.
    pub fn open(store: &Store, start: &Path) -> Result<WorkDir> {
        let (root, gitdir) = WorkDir::find(store, start)?;
        let lock = lock_file(&gitdir.join(LOCK))?;
        Ok(WorkDir::held(store, root, gitdir, lock))
    }

    /// The same, unless a command is at work in that directory: one is
    /// running there, or one waits there for its landing (`pause`). Then `None`.
    pub fn open_if_free(store: &Store, start: &Path) -> Result<Option<WorkDir>> {
        let (root, gitdir) = WorkDir::find(store, start)?;
        let taken = |lock: &File| match lock.try_lock() {
            Ok(()) => Ok(false),
            Err(TryLockError::WouldBlock) => Ok(true),
            Err(TryLockError::Error(e)) => Err(Error::from(e)),
        };
        let lock = File::options()
            .create(true)
            .write(true)
            .truncate(false)
            .open(gitdir.join(LOCK))?;
        if taken(&lock)? {
            return Ok(None);
        }
        // With the directory held nobody can begin to wait in it: whoever
        // does holds it until it waits. No such file: nobody ever waited here.
        if let Ok(waiting) = File::open(gitdir.join(WAIT))
            && taken(&waiting)?
        {
            return Ok(None);
        }
        Ok(Some(WorkDir::held(store, root, gitdir, lock)))
    }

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

    /// The top of the work tree around `start`, and its git directory.
    fn find(store: &Store, start: &Path) -> Result<(PathBuf, PathBuf)> {
        let git = store.git.at(start);
        let found = git.locate().and_then(|at| Some((at.top?, at.gitdir)));
        match found {
            Some((root, gitdir)) => Ok((usable_dir(&root)?, usable_dir(&gitdir)?)),
            None => WorkDir::ask_git_where(&git, start),
        }
    }

    fn held(store: &Store, root: PathBuf, gitdir: PathBuf, lock: File) -> WorkDir {
        let mut wd = WorkDir {
            git: store.git.at(&root),
            root,
            gitdir,
            state: State::default(),
            lock: Some(lock),
            waiting: None,
            at: RefCell::new(None),
            ident: OnceCell::new(),
        };
        wd.load(store);
        wd
    }

    /// The top of the work tree around `start` and its git directory, from git.
    fn ask_git_where(git: &Git, start: &Path) -> Result<(PathBuf, PathBuf)> {
        let out = git.exec(
            &["rev-parse", "--show-toplevel", "--absolute-git-dir"],
            &[],
            None,
        )?;
        if out.code != 0 {
            return err(
                "not_a_workdir",
                format!(
                    "{} 不是工作目录（要在仓库的某个检出里运行）",
                    start.display()
                ),
            );
        }
        // Two paths, one per line. More lines: a path has a line break in it.
        let printed = out.stdout.trim_end_matches(['\n', '\r']);
        Ok(match printed.split_once('\n') {
            Some((root, gitdir)) => (usable_dir(root)?, usable_dir(gitdir)?),
            None => (usable_dir(printed)?, PathBuf::new()),
        })
    }

    fn load(&mut self, store: &Store) {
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

    /// Let other commands use this directory while we wait for something
    /// slow. Whoever comes from outside to move the files finds it taken all
    /// the same (`open_if_free`): a command is at work here.
    fn pause(&mut self) -> Result<()> {
        let waiting = File::options()
            .create(true)
            .write(true)
            .truncate(false)
            .open(self.gitdir.join(WAIT))?;
        waiting.lock_shared()?; // shared: a second command may come to wait here too
        self.waiting = Some(waiting);
        self.lock = None;
        Ok(())
    }

    fn resume(&mut self, store: &Store) -> Result<()> {
        self.lock = Some(lock_file(&self.gitdir.join(LOCK))?);
        self.waiting = None;
        self.load(store);
        self.at.replace(None); // anything may have happened here meanwhile
        Ok(())
    }

    /// The commit HEAD is at and the branch it is on, from one git.
    fn position(&self) -> Result<(String, Option<String>)> {
        if let Some(known) = self.at.borrow().as_ref() {
            return Ok(known.clone());
        }
        let at = match self.git.head_in(&self.gitdir) {
            Some(at) => at,
            None => {
                let ask = ["rev-parse", "HEAD^{commit}", "--symbolic-full-name", "HEAD"];
                let out = self.git.exec(&ask, &[], None)?;
                let mut lines = out.stdout.lines();
                // The commit, then the full name of the branch, or `HEAD` when detached.
                let (0, Some(head), Some(name)) = (out.code, lines.next(), lines.next()) else {
                    return err("no_head", "这个目录还没有任何提交");
                };
                (head.to_string(), (name != "HEAD").then(|| name.to_string()))
            }
        };
        // Put there by hand (`git symbolic-ref`): what moves HEAD here would
        // move main or a version, and a landing would move HEAD under the files.
        if let Some(on) = at.1.as_deref().filter(|on| on.starts_with("refs/aigit/")) {
            let text = format!(
                "这个目录的 HEAD 挂在 aigit 自己的引用 {on} 上，它不是分支。用 git checkout <分支> 换到一个分支上再运行"
            );
            return err("odd_head", text);
        }
        self.at.replace(Some(at.clone()));
        Ok(at)
    }

    fn head(&self) -> Result<String> {
        Ok(self.position()?.0)
    }

    /// The branch HEAD is on, as a full ref name; `None` when detached.
    fn branch(&self) -> Result<Option<String>> {
        Ok(self.position()?.1)
    }

    /// The name versions made here are recorded under.
    fn ident(&self) -> Ident {
        self.ident.get_or_init(|| self.git.ident()).clone()
    }

    fn title(&self, store: &Store) -> String {
        if let Some(t) = self
            .state
            .title
            .as_deref()
            .map(clean)
            .filter(|t| !t.is_empty())
        {
            return t;
        }
        if let Ok(Some(branch)) = self.branch() {
            let short = branch.strip_prefix("refs/heads/").unwrap_or(&branch);
            let short = short.strip_prefix("aigit/").unwrap_or(short);
            if short != store.main_branch {
                return clean(short);
            }
        }
        let dir = self
            .root
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        if dir.is_empty() {
            "改动".to_string()
        } else {
            clean(&dir)
        }
    }

    /// The change is done with here. The center's note that it is published
    /// from here goes with it, when the note is of this directory.
    fn forget(&mut self, store: &Store) {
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

    fn clear_index_snapshot(&mut self) -> Result<()> {
        if self.state.index_tree.is_none()
            && self.state.index_head.is_none()
            && self.state.index_base.is_none()
        {
            return Ok(());
        }
        self.state.index_tree = None;
        self.state.index_head = None;
        self.state.index_base = None;
        if self.gitdir.join(STATE).is_file() {
            self.save()?;
        }
        Ok(())
    }

    fn private_index(&self) -> Result<String> {
        let index = self.gitdir.join(INDEX);
        let _ = fs::remove_file(self.gitdir.join(format!("{INDEX}.lock")));
        if !index.is_file() {
            seed_index(&self.gitdir.join("index"), &index);
        }
        Ok(index.to_string_lossy().into_owned())
    }

    fn pathspecs(&self, paths: &[PathBuf], current_dir: &Path) -> Result<Vec<(PathBuf, Vec<u8>)>> {
        let root = normalized(&self.root);
        let current_dir = normalized(current_dir);
        let mut found = BTreeMap::new();
        for path in paths {
            let absolute = if path.is_absolute() {
                normalized(path)
            } else {
                normalized(&current_dir.join(path))
            };
            let relative = inside(&root, &absolute)
                .ok_or_else(|| Error::new("path", format!("路径不在这个工作目录里：{path:?}")))?;
            let mut relative_path = PathBuf::new();
            let mut bytes = Vec::new();
            for part in relative.components() {
                let Component::Normal(name) = part else {
                    continue;
                };
                if !bytes.is_empty() {
                    bytes.push(b'/');
                }
                let encoded = aigit_core::platform::path_bytes(name).map_err(|_| {
                    Error::new("path", format!("路径不能转换成 git 路径：{path:?}"))
                })?;
                if encoded.contains(&0) {
                    return err("path", format!("路径里不能有 NUL：{path:?}"));
                }
                bytes.extend(encoded);
                relative_path.push(name);
            }
            if bytes.is_empty() {
                bytes.push(b'.');
                relative_path.push(".");
            }
            found.entry(bytes).or_insert(relative_path);
        }
        Ok(found
            .into_iter()
            .map(|(bytes, path)| (path, bytes))
            .collect())
    }

    fn write_pathspecs(paths: impl IntoIterator<Item = Vec<u8>>) -> Vec<u8> {
        let mut input = Vec::new();
        for path in paths {
            input.extend(path);
            input.push(0);
        }
        input
    }

    /// Use named paths only when the private index still describes the last
    /// version this directory recorded on the same base and HEAD.
    fn snapshot_paths(
        &mut self,
        paths: &[PathBuf],
        current_dir: &Path,
        base: &str,
        head: &str,
    ) -> Result<Option<String>> {
        let paths = self.pathspecs(paths, current_dir)?;
        if paths.iter().any(|(path, _)| {
            path.components().any(|part| {
                part.as_os_str().eq_ignore_ascii_case(".gitignore")
                    || part.as_os_str().eq_ignore_ascii_case(".gitattributes")
            })
        }) {
            return Ok(None);
        }
        let Some(tree) = self.state.index_tree.as_deref() else {
            return Ok(None);
        };
        if self.state.change.is_none()
            || self.state.last_version.is_none()
            || self.state.last_tree.as_deref() != Some(tree)
            || self.state.last_base.as_deref() != Some(base)
            || self.state.index_head.as_deref() != Some(head)
            || self.state.index_base.as_deref() != Some(base)
        {
            return Ok(None);
        }

        if !self.gitdir.join(INDEX).is_file() {
            return Ok(None);
        }
        let index = self.private_index()?;
        self.clear_index_snapshot()?;
        let input = Self::write_pathspecs(paths.into_iter().map(|(_, encoded)| encoded));
        let out = self.git.exec_input(
            &[
                "--literal-pathspecs",
                "add",
                "-A",
                "--pathspec-from-file=-",
                "--pathspec-file-nul",
            ],
            &[("GIT_INDEX_FILE", &index)],
            Some(&input),
        )?;
        if out.code != 0 {
            return Ok(None);
        }
        failpoint("publish_paths_index");
        let tree = self
            .git
            .run_env(&["write-tree"], &[("GIT_INDEX_FILE", &index)], None)?;
        Ok(Some(tree))
    }

    fn remember_index_snapshot(&mut self, tree: &str, head: &str, base: &str) -> Result<()> {
        if self.state.change.is_some()
            && self.state.last_version.is_some()
            && self.state.last_tree.as_deref() == Some(tree)
        {
            self.state.index_tree = Some(tree.to_string());
            self.state.index_head = Some(head.to_string());
            self.state.index_base = Some(base.to_string());
            return self.save();
        }
        Ok(())
    }

    /// Everything in the directory as a tree: committed or not, staged or not,
    /// ignoring what `.gitignore` says to ignore. The user's index is not touched.
    fn snapshot(&mut self) -> Result<String> {
        self.clear_index_snapshot()?;
        let index = self.private_index()?;
        let env = [("GIT_INDEX_FILE", index.as_str())];
        self.git.run_env(&["add", "-A"], &env, None)?;
        failpoint("publish_full_index");
        self.git.run_env(&["write-tree"], &env, None)
    }

    /// The commit on main that the files are based on.
    fn base(&mut self, store: &Store) -> Result<String> {
        let head = self.head()?;
        if let Some(m) = &self.state.merging {
            if store.git.is_ancestor(&m.head, &head)? {
                return Ok(m.main.clone());
            }
            self.state.merging = None; // HEAD was moved elsewhere: that merge is gone
            self.save()?;
        }
        let main = store
            .git
            .ref_commit(MAIN)?
            .ok_or_else(|| Error::new("no_main", "主干不存在"))?;
        store
            .git
            .merge_base(&head, &main)?
            .ok_or_else(|| Error::new("unrelated", "这个目录的历史和主干没有共同的提交"))
    }

    /// Change the files from tree `from` (what `snapshot` just saw) to tree `to`.
    /// If any file to be changed was touched in between, nothing is changed.
    fn apply(&self, from: &str, to: &str) -> Result<()> {
        if from == to {
            return Ok(());
        }
        test_edit(&self.root);
        let index = self.gitdir.join(INDEX).to_string_lossy().into_owned();
        let lost = self.ignored_in_the_way(from, to, &index)?;
        if !lost.is_empty() {
            // A directory that is in the way may hold very many.
            let named: Vec<&str> = lost.iter().take(20).map(String::as_str).collect();
            let more = match lost.len() - named.len() {
                0 => String::new(),
                more => format!("，还有 {more} 个"),
            };
            let text = format!(
                "没有动文件：这些位置上有被 git 忽略的文件（或者名字不是 UTF-8、没法向 git 问清的文件），而要放进来的内容在同样的位置有文件，git 会不声不响地盖掉它们：{}{more}。把它们挪走或者删掉之后再运行",
                named.join("、")
            );
            let data = json!({"ignored": named, "ignored_count": lost.len()});
            return Err(Error::new("changed", text).with(data));
        }
        let out = self.git.exec(
            &["read-tree", "-m", "-u", from, to],
            &[("GIT_INDEX_FILE", index.as_str())],
            None,
        )?;
        if out.code != 0 {
            let e = Error::new(
                "changed",
                "没能把新内容并进文件：要改的文件在这期间被动过，或者有 git 不管的文件挡着。这次并入整体放弃，一个文件都没改",
            );
            return Err(e.with(json!({"detail": out.stderr.trim()})));
        }
        // Stopped here, nothing says yet that the files have taken main in.
        // The next run reads them as they are, and merging main in again
        // changes nothing.
        failpoint("merge_files");
        Ok(())
    }

    /// What git ignores here and does not track, lying where `to` puts a
    /// file that `from` has not. Git writes over such files without a word
    /// (what is ignored may be thrown away, to git), and no snapshot has
    /// them: they would be gone for good. Git is asked only if something is
    /// there at all, which is seldom.
    fn ignored_in_the_way(&self, from: &str, to: &str, index: &str) -> Result<Vec<String>> {
        let mut there = BTreeSet::new();
        // What cannot be asked about by name counts as in the way: it is
        // not known to be safe to write over, and it is somebody's file.
        let mut odd = vec![];
        for path in self.git.added(from, to)? {
            // The first thing on the way to the path that is not a
            // directory; or, where the path itself is a directory here, all
            // that is in it.
            let mut at = String::new();
            for part in path.split('/') {
                if !at.is_empty() {
                    at.push('/');
                }
                at.push_str(part);
                match fs::symlink_metadata(self.root.join(&at)) {
                    Ok(found) if !found.is_dir() => {
                        there.insert(at);
                        break;
                    }
                    Ok(_) if at.len() == path.len() => {
                        files_below(&self.root, &at, &mut there, &mut odd)
                    }
                    Ok(_) => {}
                    Err(_) => break,
                }
            }
        }
        if there.is_empty() {
            return Ok(odd);
        }
        // Of those, the ones git does not track and ignores: it tells.
        let asked: String = there.iter().map(|path| format!("{path}\0")).collect();
        let ask = ["check-ignore", "--stdin", "-z"];
        let out = self
            .git
            .exec(&ask, &[("GIT_INDEX_FILE", index)], Some(&asked))?;
        let named = || out.stdout.split('\0').filter(|path| !path.is_empty());
        match out.code {
            0 => Ok(named().map(str::to_string).chain(odd).collect()),
            1 => Ok(odd),
            _ => err(
                "git",
                format!("git check-ignore 失败：{}", out.stderr.trim()),
            ),
        }
    }

    /// Git moves it: it reads where the branch is while it holds the lock
    /// (see `Git::update_ref`), and writes the line kept of the move.
    fn move_head(&self, branch: Option<&str>, to: &str, from: &str) -> Result<()> {
        if to == from {
            return Ok(());
        }
        let note = "aigit sync";
        match branch {
            Some(b) => self.git.run(&["update-ref", "-m", note, b, to, from])?,
            None => self
                .git
                .run(&["update-ref", "--no-deref", "-m", note, "HEAD", to, from])?,
        };
        self.at
            .replace(Some((to.to_string(), branch.map(str::to_string))));
        Ok(())
    }

    /// The files are based on `merging.main` now; make history say the same.
    /// `tree` is what the files contain.
    fn finalize(&mut self, store: &Store, tree: &str) -> Result<()> {
        let Some(m) = self.state.merging.clone() else {
            return Ok(());
        };
        if !self.state.unresolved.is_empty() {
            return Ok(());
        }
        // HEAD and git's index are about to be moved. Ask where HEAD is now,
        // not where it was when this command first looked: someone may have
        // switched branches here since.
        self.at.replace(None);
        let head = self.head()?;
        if !store.git.is_ancestor(&m.head, &head)? {
            self.state.merging = None;
            return self.save();
        }
        let main = m.main;
        let branch = self.branch()?;
        // Where the two histories meet says which of them contains the other.
        let fork = store.git.merge_base(&head, &main)?;
        if fork.as_deref() == Some(main.as_str()) {
            // HEAD already contains that commit: an earlier run moved HEAD
            // and died before it could clear the record.
            self.state.merging = None;
            return self.save();
        }
        let new_head = if fork.as_deref() == Some(head.as_str()) {
            main.clone()
        } else {
            // The directory has commits of its own: join them with main. What
            // was committed stays committed, what was not stays uncommitted.
            let fork =
                fork.ok_or_else(|| Error::new("unrelated", "这个目录的历史和主干没有共同的提交"))?;
            let (fork, ours, theirs) = (
                store.git.tree_of(&fork)?,
                store.git.tree_of(&head)?,
                store.git.tree_of(&main)?,
            );
            let committed = store.merge3(&fork, &ours, &theirs)?;
            let joined = if committed.clean() {
                committed.tree
            } else {
                tree.to_string()
            };
            let message = format!("aigit: 并入主干 {}\n", &main[..main.len().min(12)]);
            store
                .git
                .commit_tree(&joined, &[&head, &main], &message, &self.ident(), now())?
        };
        // git's index first, HEAD second. Stopped in between, the record is
        // still there and the next run does both again. The other order could
        // leave an index that describes the old HEAD under the new one.
        let new_tree = store.git.tree_of(&new_head)?;
        if store.git.tree_of(&head)? != new_tree {
            self.git.run(&["read-tree", "--reset", &new_tree])?; // keeps the stat cache of unchanged files
        }
        failpoint("merge_index");
        self.move_head(branch.as_deref(), &new_head, &head)?;
        failpoint("merge_head");
        self.state.merging = None;
        self.save()
    }

    /// What git itself is in the middle of in this directory, if anything.
    fn git_busy(&self) -> Option<&'static str> {
        [
            ("rebase-merge", "rebase"),
            ("rebase-apply", "rebase"),
            ("MERGE_HEAD", "merge"),
            ("CHERRY_PICK_HEAD", "cherry-pick"),
            ("REVERT_HEAD", "revert"),
            ("BISECT_LOG", "bisect"),
        ]
        .into_iter()
        .find(|(file, _)| self.gitdir.join(file).exists())
        .map(|(_, what)| what)
    }

    /// Before anything is recorded or moved. While git is half way through an
    /// operation of its own, the files are not something the author made, and
    /// HEAD and the index belong to that operation.
    fn check_idle(&self) -> Result<()> {
        let Some(what) = self.git_busy() else {
            return Ok(());
        };
        let e = Error::new(
            "git_busy",
            format!("这个目录里 git 的 {what} 还没做完。做完或者放弃它之后再运行"),
        );
        Err(e.with(json!({"operation": what})))
    }

    /// What this directory is half way through, if anything: then its files
    /// and its HEAD are for a command run here to move, and for no one else.
    pub fn midway(&self) -> Option<String> {
        if let Some(what) = self.git_busy() {
            return Some(format!(" git 的 {what} 还没做完"));
        }
        if self.state.merging.is_some() || !self.state.unresolved.is_empty() {
            return Some("并入主干做到一半，在那里运行 aigit sync 把它做完".to_string());
        }
        None
    }

    /// Conflict markers must be gone before anything new is recorded.
    fn check_resolved(&mut self) -> Result<()> {
        if self.state.unresolved.is_empty() {
            return Ok(());
        }
        let left: Vec<String> = self
            .state
            .unresolved
            .iter()
            .filter(|p| has_markers(&self.root.join(p)))
            .cloned()
            .collect();
        if left.is_empty() {
            self.state.unresolved.clear();
            return self.save();
        }
        let e = Error::new(
            "unresolved",
            format!("还有 {} 个文件里的冲突标记没解，解完再运行", left.len()),
        );
        Err(e.with(json!({"paths": left})))
    }

    /// Note that this directory is where `change` is published from: its git
    /// directory, and its id, which tells it from a later directory of the
    /// same name. The change is closed once the directory is gone
    /// (`close_gone`), and found again here if what the directory remembers
    /// is lost (`worked_here`).
    fn own(&self, store: &Store, change: &str) -> Result<()> {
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
        let note = json!({"dir": dir, "id": id}).to_string();
        if store.meta(&key)?.as_deref() == Some(note.as_str()) {
            return Ok(());
        }
        store.write(|db| aigit_core::store::meta_set(db, &key, &note))
    }

    /// Record the files as the next version of this directory's change.
    fn publish(
        &mut self,
        store: &Store,
        tree: &str,
        base: &str,
        force: bool,
    ) -> Result<Option<String>> {
        self.recall(store)?;
        if !force
            && self.state.last_tree.as_deref() == Some(tree)
            && self.state.last_base.as_deref() == Some(base)
            && !self.lost_newest(store)?
        {
            return Ok(None);
        }
        if self.state.change.is_none() {
            if store.git.tree_of(base)? == tree {
                return Ok(None); // nothing differs from main: there is no change to speak of
            }
            self.state.change = Some(store.new_id()?);
            self.save()?; // before publishing, so that a retry uses the same id
        }
        let change = self.state.change.clone().unwrap_or_default();
        self.own(store, &change)?;
        let title = self.title(store);
        let mut message = format!("{title}\n\nAigit-Change: {change}\n");
        // The version this one follows here: if the center loses some, the
        // newest of them it still has is found by going back (`newest_kept`).
        if let Some(previous) = &self.state.last_version {
            message.push_str(&format!("Aigit-Previous: {previous}\n"));
        }
        for (k, v) in &self.state.labels {
            message.push_str(&format!("Aigit-Label: {k}={v}\n"));
        }
        let commit = store
            .git
            .commit_tree(tree, &[base], &message, &self.ident(), now())?;
        let previous = self.state.last_version.clone().unwrap_or_default();
        let req = json!({"op": "publish", "change": change, "commit": commit, "previous": previous, "title": title});
        if let Err(e) = ask(store, req) {
            // The newest version says exactly what we were about to record:
            // a later publish of ours that was recorded and never noted here.
            if e.code == "stale"
                && let Some(latest) = e.data["latest"].as_str().filter(|l| !l.is_empty())
                && let Ok(info) = store.git.commit_info(latest)
                && info.tree == tree
                && info.parents.first().map(String::as_str) == Some(base)
            {
                self.state.last_version = Some(latest.to_string());
                self.state.last_tree = Some(tree.to_string());
                self.state.last_base = Some(base.to_string());
                self.save()?;
                return Ok(None);
            }
            if e.code == "stale"
                && let Some(all) = self.center_lost(store, &change)?
            {
                // Only when the newest the center has is ours (or it has
                // none): someone else's on top of it is taken in by `adopt`.
                let latest = e.data["latest"].as_str().filter(|l| !l.is_empty());
                let kept = self.newest_kept(store, &all);
                if kept.as_ref().and_then(|v| v["commit"].as_str()) == latest {
                    self.go_on_from(latest)?;
                    return self.publish(store, tree, base, force);
                }
            }
            if e.code == "closed" {
                self.forget(store); // closed from elsewhere: what is here now is a new change
                self.save()?;
            }
            if e.code == "submodule" {
                // Our index holds that pointer now, and git would keep it there even
                // after the inner repository is gone. Start the index afresh next time.
                let _ = fs::remove_file(self.gitdir.join(INDEX));
            }
            return Err(e);
        }
        self.state.last_version = Some(commit.clone());
        self.state.last_tree = Some(tree.to_string());
        self.state.last_base = Some(base.to_string());
        self.save()?;
        Ok(Some(commit))
    }

    /// A change of ours with no version of ours noted: a publish that was
    /// recorded, but we did not live to note it. Note it now. Until that
    /// publish nobody else knew the change's id, so the first version
    /// recorded for the change is the one. (Not the newest: a helper may have
    /// published on top of ours since, and that one is taken in by `adopt`,
    /// not passed off as ours.)
    fn recall(&mut self, store: &Store) -> Result<()> {
        let (None, Some(change)) = (&self.state.last_version, self.state.change.clone()) else {
            return Ok(());
        };
        let shown = match ask(store, json!({"op": "show", "id": change})) {
            Ok(shown) => shown,
            Err(e) if e.code == "not_found" => return Ok(()), // it never got as far as the center
            Err(e) => return Err(e),
        };
        let first = &shown["all_versions"][0];
        if let (Some(commit), true) = (first["commit"].as_str(), shown["change"]["state"] == "open")
        {
            self.state.last_version = Some(commit.to_string());
            self.state.last_tree = Some(text(&first["tree"]));
            self.state.last_base = Some(text(&first["base"]));
            self.save()?;
        }
        Ok(())
    }

    /// When the center has lost the version noted here last, or the whole
    /// change, the versions of it that it has (`None`: it has not lost it). A
    /// power cut can take the center's newest writes with it while this
    /// directory's note stays.
    fn center_lost(&self, store: &Store, change: &str) -> Result<Option<Vec<Value>>> {
        let Some(mine) = self.state.last_version.as_deref() else {
            return Ok(None);
        };
        let all = match ask(store, json!({"op": "show", "id": change})) {
            Ok(shown) => shown["all_versions"]
                .as_array()
                .cloned()
                .unwrap_or_default(),
            Err(e) if e.code == "not_found" => vec![],
            Err(e) => return Err(e),
        };
        if all.iter().any(|v| v["commit"] == mine) {
            return Ok(None);
        }
        Ok(Some(all))
    }

    /// Of the versions published from here, the newest one that is among
    /// `all`, found by going back from the last one along the versions each
    /// followed (`Aigit-Previous`). `None`: none of them, or how they
    /// follow is not known.
    fn newest_kept(&self, store: &Store, all: &[Value]) -> Option<Value> {
        let mut at = self.state.last_version.clone();
        for _ in 0..64 {
            let commit = at?;
            if let Some(kept) = all.iter().find(|v| v["commit"] == commit.as_str()) {
                return Some(kept.clone());
            }
            let info = store.git.commit_info(&commit).ok()?;
            at = trailers(&info.message, "Aigit-Previous").pop();
        }
        None
    }

    /// Whether the center no longer has the newest version noted here: then
    /// the files are recorded again, though they are as they were then.
    fn lost_newest(&self, store: &Store) -> Result<bool> {
        let (Some(change), Some(mine)) = (&self.state.change, &self.state.last_version) else {
            return Ok(false);
        };
        let st = match ask(store, json!({"op": "status", "change": change})) {
            Ok(st) => st,
            Err(e) if e.code == "not_found" => return Ok(true),
            Err(e) => return Err(e),
        };
        if st["version"]["commit"].as_str() == Some(mine.as_str()) {
            return Ok(false);
        }
        Ok(self.center_lost(store, change)?.is_some())
    }

    /// The change goes on from what the center has (`latest`; `None`: it has
    /// nothing of it): the files here are recorded again on top of that.
    fn go_on_from(&mut self, latest: Option<&str>) -> Result<()> {
        self.state.last_version = latest.map(str::to_string);
        self.state.last_tree = None;
        self.state.last_base = None;
        self.save()
    }

    /// Someone else published a newer version of this directory's change (a
    /// helper that resolved a conflict for the author). Take it into the files.
    fn adopt(&mut self, store: &Store, tree: &str, base: &str, markers: bool) -> Result<Adopt> {
        self.recall(store)?;
        let Some(change) = self.state.change.clone() else {
            return Ok(Adopt::No);
        };
        let st = match ask(store, json!({"op": "status", "change": change})) {
            Ok(st) if !st["change"].is_null() => st,
            // It never got to the center, or the center lost it: recorded
            // afresh by the publish that follows.
            Ok(_) => {
                if self.state.last_version.is_some() {
                    self.go_on_from(None)?;
                }
                return Ok(Adopt::No);
            }
            Err(e) => return Err(e),
        };
        if st["change"]["state"] != "open" {
            self.forget(store); // closed from elsewhere: what is here now is a new change
            self.save()?;
            return Ok(Adopt::No);
        }
        let latest = &st["version"];
        let Some(commit) = latest["commit"].as_str() else {
            return Ok(Adopt::No);
        };
        if self.state.last_version.as_deref() == Some(commit) {
            return Ok(Adopt::No);
        }
        // The center lost ours. Its newest, taken for someone else's newer
        // one, would take the files back to what it has.
        if let Some(all) = self.center_lost(store, &change)? {
            match self.newest_kept(store, &all) {
                // The newest it has is ours: the files go on from there.
                Some(kept) if kept["commit"] == commit => {
                    self.go_on_from(Some(commit))?;
                    return Ok(Adopt::No);
                }
                // Someone else's is on top of what it kept of ours: taken
                // in like any other, from what it kept.
                Some(kept) => {
                    self.state.last_version = Some(text(&kept["commit"]));
                    self.state.last_tree = Some(text(&kept["tree"]));
                    self.state.last_base = Some(text(&kept["base"]));
                    self.save()?;
                }
                None => {
                    let e = Error::new(
                        "stale",
                        "中心丢了这个目录记下的版本，它现在最新的一版又接不上这里还在中心的版本；可以用 aigit new 从现在的文件另起一个改动",
                    );
                    return Err(e.with(json!({"latest": commit})));
                }
            }
        }
        let (their_tree, their_base) = (text(&latest["tree"]), text(&latest["base"]));
        let Some(mine) = self.state.last_version.clone() else {
            return Ok(Adopt::No); // recorded this very moment; the publish that follows is told
        };
        let my_base = self
            .state
            .last_base
            .clone()
            .unwrap_or_else(|| base.to_string());
        if !store.git.is_ancestor(&my_base, &their_base)? {
            let e = Error::new(
                "stale",
                "这个改动有别人发的新版本，但它基于更旧的主干，接不上；可以用 aigit new 从现在的文件另起一个改动",
            );
            return Err(e.with(json!({"latest": commit})));
        }
        let merged = store.merge3(&store.git.tree_of(&mine)?, tree, &their_tree)?;
        if !merged.clean() && !markers {
            return Ok(Adopt::Conflict(merged.conflicts));
        }
        self.apply(tree, &merged.tree)?;
        if !store.git.is_ancestor(&their_base, base)? {
            self.state.merging = Some(Merging {
                main: their_base.clone(),
                head: self.head()?,
            });
        }
        self.state.unresolved = merged.conflicts;
        self.state.last_version = Some(commit.to_string());
        self.state.last_tree = Some(their_tree);
        self.state.last_base = Some(their_base);
        self.save()?;
        Ok(Adopt::Done(merged.tree))
    }
}

enum Adopt {
    No,
    /// Taken in; the files now contain this tree.
    Done(String),
    Conflict(Vec<String>),
}

/// `aigit sync`: record the current version, bring main into the files,
/// report. With `markers`, conflicts are written into the files to be resolved
/// (`aigit merge`); without, a conflict changes nothing.
pub fn sync(store: &Store, wd: &mut WorkDir, markers: bool, force: bool) -> Result<Value> {
    wd.check_idle()?;
    wd.check_resolved()?;
    wd.enlist()?;
    let mut out = Outcome::default();
    let mut force = force;
    let mut main = store.reconcile()?;
    // The files are read once. After that, what they contain changes only
    // by what this command itself puts into them, and that it knows.
    let mut tree = wd.snapshot()?;
    let mut round = 0;
    let base = loop {
        round += 1;
        if round > 8 {
            return err("busy", "这个改动一直有别人在发新版本，稍后再试");
        }
        wd.finalize(store, &tree)?;
        let base = wd.base(store)?;
        match wd.adopt(store, &tree, &base, markers)? {
            Adopt::No => {}
            Adopt::Conflict(paths) => {
                out.pending = paths;
                break base;
            }
            Adopt::Done(taken) => {
                tree = taken;
                out.merged = true;
                if !wd.state.unresolved.is_empty() {
                    break base;
                }
                continue;
            }
        }
        // Files that equal their base say nothing new; the change ends below.
        if store.git.tree_of(&base)? != tree {
            match wd.publish(store, &tree, &base, force) {
                Ok(Some(version)) => {
                    out.published = Some(version);
                    force = false;
                }
                Ok(None) => {}
                Err(e) if e.code == "stale" || e.code == "closed" => continue,
                Err(e) => return Err(e),
            }
        }
        if base == main {
            break base;
        }
        test_pause("merge");
        let m = ask(
            store,
            json!({"op": "merge", "change": wd.state.change, "tree": tree, "base": base}),
        )?;
        // Main may have moved since we looked. The main this merge was made
        // with is the one we take in, and there we stop: a main that keeps
        // moving could be chased for ever, and the queue forms its candidate
        // on the newest main whatever this directory is based on.
        main = text(&m["main"]);
        if base == main {
            break base;
        }
        let conflicts = strings(&m["conflicts"]);
        if !conflicts.is_empty() && !markers {
            out.pending = conflicts;
            break base;
        }
        let merged = text(&m["tree"]);
        wd.apply(&tree, &merged)?;
        out.merged |= merged != tree;
        tree = merged;
        wd.state.merging = Some(Merging {
            main: main.clone(),
            head: wd.head()?,
        });
        wd.state.unresolved = conflicts;
        wd.save()?;
        if !wd.state.unresolved.is_empty() {
            break base;
        }
        // Next round: move HEAD, and publish the version on its new base.
    };
    // Everything this directory had is in main: the change is done.
    let settled = base == main
        && out.pending.is_empty()
        && wd.state.unresolved.is_empty()
        && wd.state.merging.is_none();
    if let (true, Some(change)) = (settled, wd.state.change.clone())
        && tree == store.git.tree_of(&main)?
    {
        let st = ask(store, json!({"op": "status", "change": change}))?;
        let in_effect = |a: &Vec<Value>| a.iter().any(|l| l["reverted"].is_null());
        let reason = if st["landed"].as_array().is_some_and(in_effect) {
            "landed"
        } else {
            "empty"
        };
        ask(
            store,
            json!({"op": "close", "change": change, "reason": reason}),
        )?;
        out.closed = Some((change, reason.to_string()));
        wd.forget(store);
        wd.save()?;
    }
    report(store, wd, out, true)
}

/// `aigit publish`: record the current version and nothing else. No file is touched.
pub fn publish_only(
    store: &Store,
    wd: &mut WorkDir,
    force: bool,
    paths: &[PathBuf],
    current_dir: &Path,
) -> Result<Value> {
    wd.check_idle()?;
    wd.check_resolved()?;
    store.reconcile()?;
    let base = wd.base(store)?;
    let head = wd.head()?;
    let (tree, scan) = if paths.is_empty() {
        (wd.snapshot()?, "full")
    } else if let Some(tree) = wd.snapshot_paths(paths, current_dir, &base, &head)? {
        (tree, "paths")
    } else {
        (wd.snapshot()?, "full")
    };
    let published = match wd.publish(store, &tree, &base, force) {
        Err(e) if e.code == "closed" => wd.publish(store, &tree, &base, force)?,
        other => other?,
    };
    wd.remember_index_snapshot(&tree, &head, &base)?;
    let mut result = report(
        store,
        wd,
        Outcome {
            published,
            ..Outcome::default()
        },
        false,
    )?;
    result["snapshot"] = json!(scan);
    Ok(result)
}

/// Main has moved and no command is running here: bring it into the files,
/// as `sync` run here would, but only into files this directory has not
/// changed itself. If a file changed here would have to be written, or main
/// and this directory conflict, nothing here is changed at all: that is left
/// to whoever works here. Returns whether main was brought in.
///
/// Nothing is recorded for the directory's change and it is not closed: what
/// a directory tells the center is told by commands run in it.
pub fn catch_up(store: &Store, wd: &mut WorkDir) -> Result<bool> {
    // Half way through something: for a command run here to finish.
    if wd.midway().is_some() {
        return Ok(false);
    }
    // No telling what the files are based on (no commit yet, a history of
    // its own, HEAD on a ref of ours): nothing to bring main into.
    let Ok(base) = wd.base(store) else {
        return Ok(false);
    };
    if store.git.ref_commit(MAIN)?.as_deref() == Some(base.as_str()) {
        return Ok(false);
    }
    // Its landing is waiting in the queue. The command that asked for it
    // takes main in when that is done, or the next one run here does.
    if let Some(change) = &wd.state.change {
        let st = ask(store, json!({"op": "status", "change": change}))?;
        let waiting = ["queued", "asking", "landing"];
        if waiting.iter().any(|state| st["queue"]["state"] == *state) {
            return Ok(false);
        }
    }
    let tree = wd.snapshot()?;
    let m = ask(
        store,
        json!({"op": "merge", "change": wd.state.change, "tree": tree, "base": base}),
    )?;
    let (main, merged) = (text(&m["main"]), text(&m["tree"]));
    if main == base || !strings(&m["conflicts"]).is_empty() {
        return Ok(false);
    }
    // The files that would be written, and the files changed here.
    let written = store.git.changed_paths(&tree, &merged)?;
    let own = store.git.changed_paths(&text(&m["base_tree"]), &tree)?;
    let own: HashSet<String> = own.into_iter().collect();
    if written.iter().any(|path| own.contains(path)) {
        return Ok(false);
    }
    match wd.apply(&tree, &merged) {
        // A file was touched just now, or one git does not track is in the way.
        Err(e) if e.code == "changed" => return Ok(false),
        other => other?,
    }
    wd.state.merging = Some(Merging {
        main,
        head: wd.head()?,
    });
    wd.state.caught_up_from.get_or_insert(base);
    wd.save()?;
    wd.finalize(store, &merged)?;
    Ok(true)
}

/// What the directory and its change look like now.
pub fn report(store: &Store, wd: &mut WorkDir, out: Outcome, read: bool) -> Result<Value> {
    test_pause("report");
    let main = store.reconcile()?;
    let base = wd.base(store)?;
    let change = wd
        .state
        .change
        .clone()
        .or(out.closed.as_ref().map(|c| c.0.clone()));
    let mut status = Value::Null;
    let mut events = vec![];
    // Said by every report until one that reads (`sync`, `land`) has said it.
    let caught_up_from = wd.state.caught_up_from.clone();
    let mut noted = read && caught_up_from.is_some();
    if noted {
        wd.state.caught_up_from = None;
    }
    if let Some(change) = &change {
        status = ask(store, json!({"op": "status", "change": change}))?;
        let ev = ask(
            store,
            json!({"op": "events", "since": wd.state.cursor, "change": change, "limit": 200}),
        )?;
        events = ev["events"].as_array().cloned().unwrap_or_default();
        events.retain(|e| e["kind"] != "main_advanced");
        if read {
            wd.state.cursor = ev["next"].as_i64().unwrap_or(wd.state.cursor);
            noted = true;
        }
    }
    if noted {
        wd.save()?;
    }
    Ok(json!({
        "workdir": wd.root.to_string_lossy(),
        "branch": wd.branch()?,
        "main": main,
        "base": base,
        "behind": base != main,
        "merged": out.merged,
        "caught_up_from": caught_up_from,
        "published": out.published,
        "pending": out.pending,
        "unresolved": wd.state.unresolved,
        "closed": out.closed.map(|c| c.1),
        "status": status,
        "events": events,
        // From when the center took a directory off the branch main. It no
        // longer does; kept for programs that read it. Can go when the
        // output is next given a new version.
        "parked": false,
    }))
}

/// Close the changes of this machine's work directories that are gone: git no
/// longer has the directory (`git worktree remove`, or `git worktree prune`
/// after it was deleted), or the one there now is a later one of the same
/// name (it has another id, or none). What a directory remembers is not
/// asked: that may be lost, or put back to an older copy, while the
/// directory is the same one (`worked_here`). The side that published a
/// change ends it; a change that came from another machine (`aigit
/// request`) is not noted here and is ended there. A change with a landing
/// asked for is left to what comes of it, in the same write that would end
/// it. Nothing is asked of git: one look in the database and, for each noted
/// change, one at a file.
pub fn close_gone(store: &Store) -> Result<Vec<String>> {
    let mut closed = vec![];
    for (key, note) in store.metas(OWNED)? {
        let change = &key[OWNED.len()..];
        let (dir, id) = owner(&note);
        let gitdir = store.git.common.join(&dir);
        let there = match fs::metadata(&gitdir) {
            Ok(found) => found.is_dir(),
            Err(e) => e.kind() != std::io::ErrorKind::NotFound, // cannot tell: leave it
        };
        let gone = match (there, id) {
            (false, _) => true,
            (true, None) => false,
            (true, Some(id)) => match fs::read_to_string(gitdir.join(DIR_ID)) {
                Ok(found) => found.trim() != id,
                Err(e) => e.kind() == std::io::ErrorKind::NotFound,
            },
        };
        if !gone {
            continue;
        }
        let close =
            json!({"op": "close", "change": change, "reason": "gone", "unless_queued": true});
        let ended = match ask(store, close) {
            Ok(ended) => ended,
            Err(e) if e.code == "not_found" => Value::Null,
            Err(e) => return Err(e),
        };
        if ended["change"]["state"] == "open" {
            continue; // a landing of it is asked for
        }
        if ended["change"]["close_reason"] == "gone" {
            closed.push(change.to_string());
        }
        store.write(|db| {
            db.execute("DELETE FROM meta WHERE key=?1", [&key])?;
            Ok(())
        })?;
    }
    Ok(closed)
}

/// Held, shared, by every runner while it lives: one that dies lets go of
/// it with everything else it held.
const RUNNER_LOCK: &str = "runner.lock";

/// Said by a runner when it starts, for as long as it keeps the file.
pub fn runner_lives(data_dir: &Path) -> Result<File> {
    let lock = File::options()
        .create(true)
        .write(true)
        .truncate(false)
        .open(data_dir.join(RUNNER_LOCK))?;
    lock.lock_shared()?;
    Ok(lock)
}

/// Whether some runner lives. Cannot tell: taken for yes, and nothing is
/// started on that account.
fn runner_alive(data_dir: &Path) -> bool {
    let lock = File::options()
        .create(true)
        .write(true)
        .truncate(false)
        .open(data_dir.join(RUNNER_LOCK));
    lock.map_or(true, |lock| lock.try_lock().is_err())
}

/// Start the program that works through the queue, unless one is running.
pub fn spawn_runner(common: &Path, data_dir: &Path) {
    if std::env::var_os("AIGIT_NO_RUNNER").is_some() {
        return; // tests drive the queue themselves
    }
    let ready = || -> Result<bool> {
        let lock = File::options()
            .create(true)
            .write(true)
            .truncate(false)
            .open(data_dir.join("queue.lock"))?;
        match lock.try_lock() {
            Ok(()) => Ok(true),
            Err(TryLockError::WouldBlock) => Ok(false),
            Err(TryLockError::Error(error)) => Err(error.into()),
        }
    };
    match ready() {
        Ok(true) => {}
        Ok(false) => return,
        Err(error) => {
            eprintln!("aigit: 没能检查队列处理程序的锁：{error}");
            return;
        }
    }
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let common_text = common.to_string_lossy().into_owned();
    let log = data_dir.join("queue.log");
    if let Err(e) =
        platform::spawn_detached(&exe, &["-C", &common_text, "queue", "run"], common, &log)
    {
        eprintln!("aigit: 没能启动队列处理程序：{e}");
    }
}

/// At command exit, resume work left queued or interrupted by a dead runner,
/// or main not yet taken to the work directories. Reuse the command's
/// connection when it opened the center.
pub fn kick_runner(common: &Path, store: Option<&Store>, spread: bool) {
    if std::env::var_os("AIGIT_NO_RUNNER").is_some() {
        return;
    }
    let data_dir = common.join("aigit");
    let has_work = || match store {
        Some(store) => queue::has_work(&store.db),
        None => queue::runner_needed(&data_dir),
    };
    // A runner that died after it moved main owes the work directories main.
    let owed = || store.is_some_and(crate::mirror::spread_owed) && !runner_alive(&data_dir);
    if !spread && !has_work().unwrap_or(false) && !owed() {
        return;
    }
    spawn_runner(common, &data_dir);
}

fn wait_for(store: &Store, id: i64) -> Result<Value> {
    let start = Instant::now();
    let mut kicked = Instant::now();
    loop {
        let entry = ask(store, json!({"op": "entry", "entry": id}))?;
        if !matches!(
            entry["state"].as_str(),
            Some("queued") | Some("asking") | Some("landing")
        ) {
            return Ok(entry);
        }
        if kicked.elapsed() > Duration::from_secs(2) {
            spawn_runner(&store.git.common, &store.dir);
            kicked = Instant::now();
        }
        let pause = if start.elapsed() < Duration::from_secs(2) {
            10
        } else {
            100
        };
        std::thread::sleep(Duration::from_millis(pause));
    }
}

pub fn rejection(entry: &Value) -> String {
    let detail = &entry["detail"];
    match entry["reason"].as_str().unwrap_or("") {
        "conflict" => "落地请求被退回：和主干冲突。运行 aigit merge 解决后再落地".to_string(),
        "hook" => format!("落地请求被退回：hook 不放行。{}", text(&detail["message"])),
        "main_moved" => "落地请求被退回：主干一直在变，试了多次都没赶上".to_string(),
        "error" => format!(
            "落地请求被退回：处理时出错（{}）。可以再试一次",
            text(&detail["message"])
        ),
        other => format!("落地请求被退回：{other}"),
    }
}

/// `aigit land`: sync, then ask for the current version to be landed.
/// Returns the report and the exit code (2: the hook said to wait).
pub fn land(
    store: &Store,
    wd: &mut WorkDir,
    message: &str,
    wait: bool,
    force: bool,
) -> Result<(Value, i32)> {
    let before = sync(store, wd, false, force)?;
    let pending = strings(&before["pending"]);
    if !pending.is_empty() {
        let e = Error::new(
            "conflict",
            "和主干有冲突，没法落地。运行 aigit merge 把冲突写进文件，解完再落地",
        );
        return Err(e.with(json!({"paths": pending})));
    }
    let (Some(change), Some(version)) = (wd.state.change.clone(), wd.state.last_version.clone())
    else {
        return err("nothing", "没有要落地的内容：这个目录和主干一样");
    };
    let entry = ask(
        store,
        json!({"op": "enqueue", "change": change, "version": version, "message": message}),
    )?;
    if !wait {
        return Ok((json!({"entry": entry}), 0));
    }
    spawn_runner(&store.git.common, &store.dir);
    wd.pause()?;
    store.git.rest(); // the wait may be long, and asks git nothing
    let waited = wait_for(store, entry["entry"].as_i64().unwrap_or(0));
    test_pause("landed");
    wd.resume(store)?;
    let entry = waited?;
    match entry["state"].as_str().unwrap_or("") {
        "landed" | "noop" => match sync(store, wd, false, false) {
            Ok(work) => Ok((json!({"entry": entry, "work": work}), 0)),
            // It did land. Only this directory could not catch up: say both.
            Err(e) => {
                let report =
                    json!({"entry": entry, "work": Value::Null, "work_error": e.to_json()});
                Ok((report, 0))
            }
        },
        "waiting" => Ok((json!({"entry": entry}), 2)),
        "canceled" => {
            Err(Error::new("canceled", "这次落地请求被取消了").with(json!({"entry": entry})))
        }
        _ => {
            let paths = entry["detail"]["paths"].clone();
            Err(Error::new("rejected", rejection(&entry))
                .with(json!({"entry": entry, "paths": paths})))
        }
    }
}

/// `aigit new`: what is done here from now on is another change.
pub fn new_change(store: &Store, wd: &mut WorkDir, title: Option<&str>) -> Result<Value> {
    let old = wd.state.change.clone();
    if let Some(change) = &old {
        ask(
            store,
            json!({"op": "close", "change": change, "reason": "replaced"}),
        )?;
    }
    wd.forget(store);
    wd.state.title = title.map(clean).filter(|t| !t.is_empty());
    wd.save()?;
    Ok(json!({"closed": old, "title": wd.state.title}))
}

/// `aigit close`: close this directory's change, or any change by id. Files stay as they are.
pub fn close(store: &Store, wd: Option<&mut WorkDir>, id: Option<&str>) -> Result<Value> {
    let change = match id {
        Some(id) => text(&ask(store, json!({"op": "show", "id": id}))?["change"]["id"]),
        None => match wd.as_ref().and_then(|w| w.state.change.clone()) {
            Some(change) => change,
            None => {
                return err(
                    "nothing",
                    "这个目录没有进行中的改动；要关别的改动请给出改动号",
                );
            }
        },
    };
    let status = ask(
        store,
        json!({"op": "close", "change": change, "reason": "closed"}),
    )?;
    if let Some(wd) = wd
        && wd.state.change.as_deref() == Some(change.as_str())
    {
        wd.forget(store);
        wd.save()?;
    }
    Ok(status)
}

/// `aigit abandon`: drop what this directory has that main does not, and be
/// at main as it is now. The content is kept under a ref first, so it can be
/// taken back.
pub fn abandon(store: &Store, wd: &mut WorkDir) -> Result<Value> {
    wd.check_idle()?;
    let main = store.reconcile()?;
    let tree = wd.snapshot()?;
    let main_tree = store.git.tree_of(&main)?;
    let head = wd.head()?;
    let branch = wd.branch()?;
    let backup =
        store
            .git
            .commit_tree(&tree, &[&head], "aigit: 放弃前的备份\n", &wd.ident(), now())?;
    store
        .git
        .update_ref(&format!("refs/aigit/abandoned/{backup}"), &backup, None)?;
    wd.apply(&tree, &main_tree)?;
    // git's index first, HEAD second, as when main is merged in: stopped in
    // between, running this again finishes it.
    wd.git.run(&["read-tree", "--reset", &main_tree])?;
    wd.move_head(branch.as_deref(), &main, &head)?;
    let change = wd.state.change.clone();
    if let Some(change) = &change {
        ask(
            store,
            json!({"op": "close", "change": change, "reason": "abandoned"}),
        )?;
    }
    wd.forget(store);
    wd.state.merging = None;
    wd.state.unresolved.clear();
    wd.save()?;
    Ok(json!({"abandoned": change, "backup": backup, "main": main}))
}
