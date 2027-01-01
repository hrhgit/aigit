//! Applying worktree files and installing a checked copy of Git's real index.
use super::super::WorkDir;
use super::super::private_index;
use super::super::scan::test_edit;
use super::super::snapshot::{INDEX, files_below};
use super::checkout_index::IndexEdit;
use super::index_undo::IndexPathRecord;
use super::recover_files::WriteStep;
use aigit_core::error::{Error, Result, err};
use aigit_core::platform::{
    FileIdentity, FileStamp, failpoint, file_identity, file_stamp, test_pause,
};
use serde_json::json;
use std::cell::Cell;
use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// Reason for moving a worktree's index together with its HEAD.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum IndexMove {
    /// Automatic: stop rather than overwrite staged-only content.
    Follow,
    /// The user's own sync: carry staged differences onto the new HEAD when
    /// that merges cleanly, refuse otherwise (`index_guard`).
    Sync,
    Abandon,
}

/// Ignored and/or non-UTF-8 files lying where an incoming tree adds a file.
pub(crate) struct IgnoredInWay {
    /// All blocking paths (ignored paths followed by lossy non-UTF-8 paths).
    pub(crate) paths: Vec<String>,
    /// Count of non-UTF-8 paths that cannot be queried with `git check-ignore`.
    non_utf8: usize,
}

impl IgnoredInWay {
    fn named(&self) -> Vec<&str> {
        self.paths.iter().take(20).map(String::as_str).collect()
    }

    /// Unified listing shared by `apply`, `abandon`, `followCommand`, and
    /// `mirror::branch`: at most 20 paths, `，还有 N 个` when truncated, and an
    /// explicit note when any filename is non-UTF-8.
    pub(crate) fn summary(&self) -> String {
        let named = self.named();
        let mut text = named.join("、");
        if self.paths.len() > named.len() {
            text.push_str(&format!("，还有 {} 个", self.paths.len() - named.len()));
        }
        if self.non_utf8 > 0 {
            text.push_str(&format!(
                "（其中 {} 个文件名不是 UTF-8，无法向 git 确认是否被忽略）",
                self.non_utf8
            ));
        }
        text
    }

    /// Build the structured `changed` error returned by `apply` / `abandon`.
    pub(in crate::workdir) fn into_error(self) -> Error {
        let named = self.named();
        let text = format!(
            "没有动文件：这些位置上有被 git 忽略的文件（或者名字不是 UTF-8、没法向 git 问清的文件），而要放进来的内容在同样的位置有文件，git 会不声不响地盖掉它们：{}。把它们挪走或者删掉之后再运行",
            self.summary()
        );
        let data = json!({"ignored": named, "ignored_count": self.paths.len()});
        Error::new("changed", text).with(data)
    }
}

impl WorkDir {
    /// Change the files from tree `from` (what `snapshot` just saw) to tree `to`.
    /// Git can fail while converting a later file after writing earlier ones.
    /// The caller must keep the journal until those writes are accounted for.
    pub(super) fn apply(&self, from: &str, to: &str) -> Result<()> {
        self.ensure_worktree()?;
        if from == to {
            return Ok(());
        }
        test_edit(&self.root);
        if let Some(lost) = self.ignored_in_the_way(from, to)? {
            return Err(lost.into_error());
        }
        if let Some(write) = self.checked_index.borrow_mut().as_mut()
            && write.try_checkout_files(self, from, to)?
        {
            return Ok(());
        }
        let index = self.gitdir.join(INDEX).to_string_lossy().into_owned();
        let env = [("GIT_INDEX_FILE", index.as_str())];
        let read = ["read-tree", "-m", "-u", from, to];
        let out = self.git.exec(&read, &env, None)?;
        if out.code != 0 {
            let text = "Git 没能写完工作目录，请检查文件是否被占用、是否有本地改动挡住写入，以及文件转换程序能否正常运行";
            let data = json!({"detail": out.stderr.trim()});
            return Err(Error::new("changed", text).with(data));
        }
        if let Some(write) = self.checked_index.borrow_mut().as_mut() {
            write.remember_checkout(self, from, to);
        }
        Ok(())
    }

    /// What git ignores here and does not track (using the real worktree index
    /// `<gitdir>/index` uniformly across all callers), lying where `to` puts a
    /// file that `from` has not.
    pub(crate) fn ignored_in_the_way(&self, from: &str, to: &str) -> Result<Option<IgnoredInWay>> {
        let mut there = BTreeSet::new();
        let mut odd = vec![];
        for path in self.git.added(from, to)? {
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
        let non_utf8 = odd.len();
        let paths: Vec<String> = if there.is_empty() {
            odd
        } else {
            let real_index = self.gitdir.join("index").to_string_lossy().into_owned();
            let asked: String = there.iter().map(|path| format!("{path}\0")).collect();
            let ask = ["check-ignore", "--stdin", "-z"];
            let env = [("GIT_INDEX_FILE", real_index.as_str())];
            let out = self.git.exec(&ask, &env, Some(&asked))?;
            let named = || out.stdout.split('\0').filter(|path| !path.is_empty());
            match out.code {
                0 => named().map(str::to_string).chain(odd).collect(),
                1 => odd,
                _ => {
                    return err(
                        "git",
                        format!("git check-ignore 失败：{}", out.stderr.trim()),
                    );
                }
            }
        };
        Ok((!paths.is_empty()).then_some(IgnoredInWay { paths, non_utf8 }))
    }

    /// Only the holder of aigit-work.lock may recover our private witness.
    /// An interrupted git command may have left an unrelated index.lock.
    pub(in crate::workdir) fn recover_index_lock(&self) -> Result<()> {
        let witness = self.gitdir.join(WITNESS);
        if let Some(id) = regular_id(&witness) {
            IndexLock {
                path: witness.with_file_name("index.lock"),
                witness,
                id,
            }
            .release()?;
        }
        Ok(())
    }

    /// The prepared file disappears in the very rename that installs the
    /// journaled index. If it is still here, not even a matching entry can
    /// have come from that operation. Keep this proof across rollback retries.
    pub(super) fn index_install_pending(&self) -> Result<bool> {
        is_regular_file(&self.gitdir.join(INSTALL))
    }

    /// Remove our prepared index copy when it is a regular file. Never deletes
    /// a foreign directory or symlink that happens to share the name.
    pub(super) fn clear_index_install(&self) -> Result<()> {
        let prepared = self.gitdir.join(INSTALL);
        if !is_regular_file(&prepared)? {
            return Ok(());
        }
        remove_if_exists(&prepared)
    }

    /// Best-effort stat-only refresh of `<gitdir>/index` through the same
    /// copy-and-verify path when worktree files were written without an index
    /// entry move (file-only rollback, adopt, or conflict-marker merge). Never
    /// waits on or touches another process's `index.lock`, and never overwrites
    /// a concurrent index edit.
    pub(super) fn try_refresh_index_stat(&self) {
        let Ok(copy) = IndexCopy::new(self) else {
            return;
        };
        let Ok(true) = copy.refresh_copy(self, false, None) else {
            return;
        };
        let Ok(Some(lock)) = IndexLock::try_take(&self.gitdir) else {
            return;
        };
        let _ = copy.install(self, lock, None, &[], true);
    }
}

// Git uses existence (exclusive creation) of index.lock, not an advisory lock.
// A hard link provides the same exclusion plus proof of ownership across a
// crash. The workdir lock serializes all users of the witness in this gitdir.
const WITNESS: &str = "aigit-index.owner";
const INSTALL: &str = "aigit-index.install";
const SHARED_PATH: &[&str] = &["rev-parse", "--shared-index-path"];
const INDEX_LOCK_BACKOFF_MS: &[u64] = &[5, 10, 20, 40, 80, 100];

struct IndexLock {
    witness: PathBuf,
    path: PathBuf,
    id: FileIdentity,
}

fn is_regular_file(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(meta) => Ok(meta.is_file()),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

fn ensure_replaceable_regular(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() => Ok(()),
        Ok(_) => err(
            "git",
            format!("{} 不是普通文件，无法安全替换", path.display()),
        ),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

fn remove_if_exists(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        result => Ok(result?),
    }
}

fn regular_id(path: &Path) -> Option<FileIdentity> {
    if path.symlink_metadata().ok()?.is_file() {
        file_identity(path)
    } else {
        None
    }
}

pub(in crate::workdir) fn witnessed_index_lock(path: &Path) -> bool {
    regular_id(path).is_some_and(|id| regular_id(&path.with_file_name(WITNESS)) == Some(id))
}

fn index_changed() -> Error {
    Error::new("busy", "核对后暂存区又被改了，本步没有更新索引，请重试")
}

impl IndexLock {
    fn identify(witness: &Path) -> Result<Self> {
        let id = regular_id(witness).ok_or_else(index_changed)?;
        Ok(Self {
            witness: witness.into(),
            path: witness.with_file_name("index.lock"),
            id,
        })
    }

    fn acquire(gitdir: &Path, backoff_ms: &[u64]) -> Result<Option<Self>> {
        let witness = gitdir.join(WITNESS);
        File::create_new(&witness)?;
        let lock = Self::identify(&witness)?;
        let mut delays = backoff_ms.iter();
        loop {
            match fs::hard_link(&lock.witness, &lock.path) {
                Ok(()) => return Ok(Some(lock)),
                Err(e) if e.kind() == ErrorKind::AlreadyExists => {
                    let Some(&ms) = delays.next() else {
                        return Ok(None);
                    };
                    std::thread::sleep(Duration::from_millis(ms));
                }
                Err(e) => return err("git", format!("无法创建 index.lock 硬链接：{e}")),
            }
        }
    }

    fn take(gitdir: &Path) -> Result<Self> {
        Self::acquire(gitdir, INDEX_LOCK_BACKOFF_MS)?
            .ok_or_else(|| Error::new("busy", "index.lock 被占用"))
    }

    fn try_take(gitdir: &Path) -> Result<Option<Self>> {
        Self::acquire(gitdir, &[])
    }

    fn release(&self) -> Result<()> {
        if regular_id(&self.witness) != Some(self.id) {
            return Ok(());
        }
        if regular_id(&self.path) == Some(self.id) {
            remove_if_exists(&self.path)?;
        }
        remove_if_exists(&self.witness)
    }
}

impl Drop for IndexLock {
    fn drop(&mut self) {
        let _ = self.release();
    }
}

/// Every git command for the move (including write-tree and refresh) sees
/// this same private index. Keep the original bytes for the locked comparison,
/// including extension data and indexes written with index.skipHash.
pub(super) struct IndexCopy {
    real: PathBuf,
    path: PathBuf,
    pub(super) original: Option<Vec<u8>>,
    pub(super) plain_tree: Option<String>,
    // A whole-index replacement needs the original bytes for comparison
    // but never asks Git to edit the scratch file. Seed it on first use.
    pending_seed: Cell<Option<SystemTime>>,
    stamp: Option<FileStamp>,
    permissions: Option<fs::Permissions>,
    split: bool,
}

impl Drop for IndexCopy {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

impl IndexCopy {
    pub(super) fn new(wd: &WorkDir) -> Result<Self> {
        Self::capture(wd, None)
    }

    /// A plan keeps the original bytes until installation, possibly across
    /// an external callback. Retain only the comparison, not a second index.
    pub(super) fn capture(wd: &WorkDir, expected: Option<&str>) -> Result<Self> {
        let real = wd.gitdir.join("index");
        let path = private_index::path(&wd.gitdir, "edit")?;
        let mut file = File::create_new(&path)?;
        let mut copy = Self {
            real,
            path,
            original: None,
            plain_tree: None,
            pending_seed: Cell::new(None),
            stamp: None,
            permissions: None,
            split: false,
        };
        let stamp = file_stamp(&copy.real);
        match copy.real.symlink_metadata() {
            Ok(meta) if meta.is_file() => {
                copy.stamp = Some(stamp.ok_or_else(index_changed)?);
                copy.permissions = Some(meta.permissions());
                let bytes = fs::read(&copy.real)?;
                if copy.stamp != file_stamp(&copy.real) {
                    return Err(index_changed());
                }
                let plain = wd.git.plain_index(&bytes);
                copy.plain_tree = expected
                    .filter(|tree| plain.as_ref().is_some_and(|index| index.matches_tree(tree)))
                    .map(str::to_owned);
                if copy.plain_tree.is_some() {
                    copy.pending_seed.set(Some(meta.modified()?));
                } else {
                    file.write_all(&bytes)?;
                    file.set_modified(meta.modified()?)?;
                }
                drop(file);
                if plain.is_none() {
                    // Git warns and silently drops unknown optional extensions.
                    // Read the copy before any git command can rewrite it.
                    let shared = wd.git.exec(SHARED_PATH, &copy.env()?, None)?;
                    if shared.code != 0 || !shared.stderr.trim().is_empty() {
                        return err("git", format!("无法确认索引扩展：{}", shared.stderr.trim()));
                    }
                    copy.split = !shared.stdout.trim().is_empty();
                }
                copy.original = Some(bytes);
            }
            Ok(_) => return err("git", "真实索引不是普通文件，无法安全替换"),
            Err(e) if e.kind() == ErrorKind::NotFound => {
                if stamp.is_some() {
                    return Err(index_changed());
                }
                drop(file);
                fs::remove_file(&copy.path)?;
            }
            Err(e) => return Err(e.into()),
        }
        Ok(copy)
    }

    pub(super) fn env(&self) -> Result<[(&'static str, &str); 1]> {
        if let Some(modified) = self.pending_seed.get() {
            let mut file = File::options()
                .write(true)
                .truncate(true)
                .open(&self.path)?;
            file.write_all(self.original.as_deref().ok_or_else(index_changed)?)?;
            // Preserve Git's racy-clean check for edits in the same tick.
            file.set_modified(modified)?;
            self.pending_seed.set(None);
        }
        let path = self
            .path
            .to_str()
            .ok_or_else(|| Error::new("path", "索引路径不是 UTF-8"))?;
        Ok([("GIT_INDEX_FILE", path)])
    }

    fn check_original(&self) -> Result<()> {
        let same = match (self.real.symlink_metadata(), &self.original) {
            (Ok(meta), Some(bytes)) => {
                meta.is_file()
                    && Some(meta.permissions()) == self.permissions
                    && file_stamp(&self.real) == self.stamp
                    && fs::read(&self.real)? == *bytes
            }
            (Err(e), None) => e.kind() == ErrorKind::NotFound,
            _ => false,
        };
        if !same {
            return Err(index_changed());
        }
        Ok(())
    }

    /// The worktree checkout is the only operation that must take the lock
    /// before running git: `-u` changes files too. The caller has already saved
    /// the file intent, with no index records until we can install the result.
    pub(super) fn checkout(
        &self,
        wd: &WorkDir,
        from: &str,
        to: &str,
        journal: &Path,
        records: &[IndexPathRecord],
        head_matches: impl FnOnce() -> Result<bool>,
    ) -> Result<()> {
        let lock = IndexLock::take(&wd.gitdir)?;
        self.check_original()?;
        wd.ensure_worktree()?;
        if !head_matches()? {
            return err("moved", "当前分支或 HEAD 已移动");
        }
        // read-tree discards resolve-undo entries even on unrelated paths.
        // Use its checkout safeguards for files, then make the same exact
        // index edit as ordinary sync on the original copy.
        let output = self.path.with_added_extension("checkout");
        File::create_new(&output)?;
        let out = wd.git.exec(
            &[
                "read-tree",
                "-m",
                "-u",
                &format!("--index-output={}", output.display()),
                from,
                to,
            ],
            &self.env()?,
            None,
        );
        let _ = fs::remove_file(output);
        let out = out?;
        if out.code != 0 {
            return err("changed", out.stderr.trim());
        }
        let changed = self.update(wd, records, to.len())?;
        self.install(wd, lock, Some(journal), records, changed)
    }

    /// Refresh stat cache on this copy and keep split-index layout when active.
    /// Returns whether `self.path` has changes to install onto `<gitdir>/index`.
    fn refresh_copy(
        &self,
        wd: &WorkDir,
        entries_written: bool,
        replacement: Option<&str>,
    ) -> Result<bool> {
        if !entries_written && self.original.is_none() {
            return Ok(false);
        }
        let env = self.env()?;
        // Fill stat data as in git checkout. Dirty files may fail to refresh.
        let mut args = match replacement {
            // Git on macOS can compose argv paths. Match the original index
            // bytes just as --index-info does when reading from stdin.
            Some(entry) => vec![
                "-c",
                "core.precomposeUnicode=false",
                "update-index",
                "--cacheinfo",
                entry,
            ],
            None => vec!["update-index"],
        };
        args.extend(["-q", "--unmerged", "--ignore-submodules", "--refresh"]);
        let refresh = wd.git.exec(&args, &env, None)?;
        if !matches!(refresh.code, 0 | 1) {
            return err(
                "git",
                format!("无法刷新暂存区副本：{}", refresh.stderr.trim()),
            );
        }
        if !entries_written
            && let Some(orig) = &self.original
            && fs::read(&self.path)? == *orig
        {
            return Ok(false);
        }
        // Refreshing a split index can make git write a full index instead.
        if self.split && wd.git.run_env(SHARED_PATH, &env, None)?.is_empty() {
            wd.git
                .run_env(&["update-index", "--split-index"], &env, None)?;
            if wd.git.run_env(SHARED_PATH, &env, None)?.is_empty() {
                return err("git", "无法保留 Git 分离索引，已停止更新暂存区");
            }
        }
        Ok(true)
    }

    /// Both directions use a single NUL-delimited update, with deletions
    /// first so file/directory swaps never depend on the order of the diff.
    /// Even when no entry OIDs changed (`records` is empty), still refresh stat
    /// data so rewritten clean files never false-positive in `git diff-files`.
    fn update(&self, wd: &WorkDir, records: &[IndexPathRecord], hash_len: usize) -> Result<bool> {
        if !records.is_empty() {
            let zero = "0".repeat(hash_len.max(40));
            let mut payload = Vec::new();
            for r in records.iter().filter(|r| r.after.is_none()) {
                write!(payload, "0 {zero}\t{}\0", r.path)?;
            }
            for r in records {
                if let Some(entry) = &r.after {
                    write!(payload, "{} {}\t{}\0", entry.mode, entry.oid, r.path)?;
                }
            }
            let env = self.env()?;
            let out = wd.git.exec_input(
                &["update-index", "-z", "--index-info"],
                &env,
                Some(&payload),
            )?;
            if out.code != 0 {
                return err("git", format!("无法更新暂存区副本：{}", out.stderr.trim()));
            }
        }
        self.refresh_copy(wd, !records.is_empty(), None)
    }

    pub(super) fn edit(
        &self,
        wd: &WorkDir,
        records: &[IndexPathRecord],
        hash_len: usize,
        journal: Option<&Path>,
        edit: &IndexEdit,
    ) -> Result<()> {
        if journal.is_none() {
            // A previous aborted step has been settled; this forward move
            // has no journal and must not inherit its unused preparation.
            wd.clear_index_install()?;
        }
        // --index-info must be last. For one existing regular file, --cacheinfo
        // takes the exact mode and object before --refresh reads the worktree.
        // No --add or --replace: the checked copy must already have this path.
        let changed = if edit.prepare(&self.path)? {
            self.pending_seed.set(None);
            true
        } else if matches!(edit, IndexEdit::Replace(_))
            && let [record] = records
            && record.before.is_some()
            && let Some(after) = &record.after
            && matches!(after.mode.as_str(), "100644" | "100755")
        {
            let entry = format!("{},{},{}", after.mode, after.oid, record.path);
            self.refresh_copy(wd, true, Some(&entry))?
        } else {
            self.update(wd, records, hash_len)?
        };
        test_pause("before_index_write");
        self.install(wd, IndexLock::take(&wd.gitdir)?, journal, records, changed)
    }

    pub(super) fn rollback(
        &self,
        wd: &WorkDir,
        undo: &[IndexPathRecord],
        hash_len: usize,
    ) -> Result<()> {
        let changed = self.update(wd, undo, hash_len)?;
        test_pause("before_index_rollback");
        self.install(wd, IndexLock::take(&wd.gitdir)?, None, undo, changed)
    }

    fn install(
        &self,
        wd: &WorkDir,
        lock: IndexLock,
        journal: Option<&Path>,
        records: &[IndexPathRecord],
        changed: bool,
    ) -> Result<()> {
        wd.ensure_worktree()?;
        self.check_original()?;
        if !changed {
            return lock.release();
        }
        if !self.path.symlink_metadata()?.is_file() || regular_id(&lock.path) != Some(lock.id) {
            return Err(index_changed());
        }
        if let Some(mode) = &self.permissions {
            fs::set_permissions(&self.path, mode.clone())?;
        }
        if let Some(path) = journal
            && !records.is_empty()
        {
            // Under aigit-work.lock the previous step has been settled before
            // a new forward write. Replace its unused preparation, if any.
            let prepared = wd.gitdir.join(INSTALL);
            ensure_replaceable_regular(&prepared)?;
            fs::rename(&self.path, &prepared)?;
            WriteStep::record_index(path, records.to_vec())?;
            failpoint("index_before_install");
            fs::rename(prepared, &self.real)?;
        } else {
            fs::rename(&self.path, &self.real)?;
        }
        lock.release()
    }
}
