//! 按提交建下层（`docs/plus/cow/follow.md`）。和系统无关（可执行位、符号链接交给 `imp`）。
//!
//! 下层放在一个下层库目录里，一个提交一份：`<库>/<提交号>`，建好以后只读着用、几个层共用。
//! 建一份是把提交里的文件写出来；给了上一份（`from`）时，两个提交之间没变的文件从上一份
//! 硬链接过来，只写变了的：开销随变了的文件数增长，没变的文件修改时间也不变，构建工具
//! 不会白白重编。先建在库里的临时目录，建完一次改名进去，中途断了不会留下半份。

mod prune;

pub use prune::{
    AUTO_PRUNE_THRESHOLD_DEFAULT, DEFAULT_EXPIRE_SECS, KeptCounts, PruneOptions, PruneReport,
    auto_prune_if_needed, parse_duration, prune,
};

use crate::slots::{SharedLock, io_error};
use crate::{Error, Result};
use aigit_plugin_kit::git;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

/// 下层库里放各提交共享锁的隐藏目录：挂载、换下层、硬链接读取时持共享锁，清理时抢排他锁。
pub(crate) const LOCKS_DIR: &str = ".locks";

/// 建好的一份下层。
#[derive(Debug, Clone, serde::Serialize)]
pub struct Built {
    pub lower: PathBuf,
    pub commit: String,
    /// 已经有了，没有重建。
    pub reused: bool,
    /// 从上一份硬链接过来的文件数，和写出来的文件数。
    pub linked: usize,
    pub written: usize,
}

struct Entry {
    mode: String,
    oid: String,
    path: String,
}

fn git_ok(repo: &Path, args: &[&str]) -> Result<git::Out> {
    let out = git::output(git::command(repo).args(args), None)?;
    Ok(out.checked(|| format!("git {}", args.join(" ")))?)
}

/// 提交的完整编号。
pub fn resolve(repo: &Path, commit: &str) -> Result<String> {
    let rev = format!("{commit}^{{commit}}");
    Ok(git_ok(repo, &["rev-parse", "--verify", "--quiet", &rev])?.text())
}

/// 提交号（40 位 SHA-1 或 64 位 SHA-256 小写十六进制）。
pub fn is_commit_hex(name: &str) -> bool {
    matches!(name.len(), 40 | 64) && name.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// 在下层库 `store` 里挑一份现成的提交给 `--from` 硬链接用：优先 `commit` 的父提交，
/// 否则挑库里最近修改过、且在这个仓库里找得到的一份。
pub fn pick_from(repo: &Path, store: &Path, commit: &str) -> Option<String> {
    let parent = format!("{commit}^");
    if let Ok(p) = resolve(repo, &parent)
        && p != commit
        && path_in(store, &p).is_dir()
    {
        return Some(p);
    }
    let entries = std::fs::read_dir(store).ok()?;
    let mut best: Option<(std::time::SystemTime, String)> = None;
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else { continue };
        if !ft.is_dir() {
            continue;
        }
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if !is_commit_hex(name) || name == commit {
            continue;
        }
        let mtime = entry
            .metadata()
            .and_then(|m| m.modified())
            .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
        if best.as_ref().is_none_or(|(t, _)| mtime > *t) {
            best = Some((mtime, name.to_string()));
        }
    }
    let (_, candidate) = best?;
    resolve(repo, &candidate).ok()
}

/// 若 `lower` 位于下层库（目录名是提交号或上级已有 `.locks`），返回它的锁文件路径。
pub(crate) fn lock_path_for(lower: &Path) -> Option<PathBuf> {
    let parent = lower.parent()?;
    let name = lower.file_name()?.to_str()?;
    if is_commit_hex(name) || parent.join(LOCKS_DIR).is_dir() {
        Some(parent.join(LOCKS_DIR).join(format!("{name}.lock")))
    } else {
        None
    }
}

/// 持住下层 `lower` 的共享锁并复核它仍是目录：只要这把锁还在，任何并发 `cow prune` 都不可能删掉它。
/// 不在下层库里的普通目录返回 `Ok(None)`。
pub(crate) fn hold_lower(lower: &Path) -> Result<Option<SharedLock>> {
    let Some(lock_path) = lock_path_for(lower) else {
        return Ok(None);
    };
    if let Some(locks_dir) = lock_path.parent()
        && let Err(e) = std::fs::create_dir_all(locks_dir)
    {
        if e.kind() == std::io::ErrorKind::PermissionDenied {
            return Ok(None);
        }
        return Err(io_error(locks_dir, e));
    }
    let guard = crate::slots::lock_shared_checked(&lock_path)?;
    if !lower.is_dir() {
        return Err(Error::new(
            "io",
            format!("下层 {} 不存在或已被清理", lower.display()),
        ));
    }
    Ok(Some(guard))
}

/// 刷新 `lower` 对应锁文件的修改时间，让宽限期从最近一次使用算起。
pub(crate) fn touch_lock(store: &Path, commit: &str) {
    let locks = store.join(LOCKS_DIR);
    if std::fs::create_dir_all(&locks).is_ok()
        && let Ok(f) = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(locks.join(format!("{commit}.lock")))
    {
        let times = std::fs::FileTimes::new().set_modified(std::time::SystemTime::now());
        let _ = f.set_times(times);
    }
}

/// 库 `store` 里提交 `commit` 的那一份在哪（不管建没建）。
pub fn path_in(store: &Path, commit: &str) -> PathBuf {
    store.join(commit)
}

fn entries(repo: &Path, commit: &str) -> Result<Vec<Entry>> {
    let out = git_ok(repo, &["ls-tree", "-r", "-z", "--full-tree", commit])?;
    let mut found = vec![];
    for record in out.records() {
        let Some((meta, path)) = record.split_once('\t') else {
            continue;
        };
        let mut parts = meta.split(' ');
        let (Some(mode), Some(_kind), Some(oid)) = (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        found.push(Entry {
            mode: mode.to_string(),
            oid: oid.to_string(),
            path: path.to_string(),
        });
    }
    Ok(found)
}

/// 在库 `store` 里建提交 `commit` 的下层；`from` 是上一份的提交（库里有它才用）。
pub fn build(repo: &Path, store: &Path, commit: &str, from: Option<&str>) -> Result<Built> {
    let commit = resolve(repo, commit)?;
    std::fs::create_dir_all(store).map_err(|e| io_error(store, e))?;
    let store = std::fs::canonicalize(store).map_err(|e| io_error(store, e))?;
    let target = path_in(&store, &commit);
    let built = |reused, linked, written| Built {
        lower: target.clone(),
        commit: commit.clone(),
        reused,
        linked,
        written,
    };
    if target.is_dir()
        && let Ok(Some(guard)) = hold_lower(&target)
    {
        guard.touch();
        return Ok(built(true, 0, 0));
    }
    std::fs::create_dir_all(store.join(LOCKS_DIR)).map_err(|e| io_error(&store, e))?;
    // 读 `from` 硬链接期间持共享锁，避免并发 `cow prune` 删掉正在读的源下层。
    let (from, _from_lock) = match from {
        Some(from) => match resolve(repo, from) {
            Ok(f) => {
                let p = path_in(&store, &f);
                match hold_lower(&p) {
                    Ok(lock) if p.is_dir() => (Some(f), lock),
                    _ => (None, None),
                }
            }
            Err(_) => (None, None),
        },
        None => (None, None),
    };
    let changed: Option<HashSet<String>> = match &from {
        Some(from) => {
            let args = [
                "diff-tree",
                "-r",
                "-z",
                "--no-renames",
                "--name-only",
                from,
                &commit,
            ];
            Some(git_ok(repo, &args)?.records().into_iter().collect())
        }
        None => None,
    };
    let tmp = store.join(format!(".tmp-{commit}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).map_err(|e| io_error(&tmp, e))?;
    // 锁住 `.tmp-*` 目录本身：并发 `cow prune` 抢不到锁就跳过，不会删正在构建中的临时目录。
    let _tmp_lock = crate::slots::try_lock_dir(&tmp)?;
    let result = fill(
        repo,
        &tmp,
        &commit,
        from.as_deref().map(|f| path_in(&store, f)),
        changed,
    );
    let (linked, written) = match result {
        Ok(counts) => counts,
        Err(e) => {
            drop(_tmp_lock);
            let _ = std::fs::remove_dir_all(&tmp);
            return Err(e);
        }
    };
    drop(_tmp_lock);
    if let Err(e) = std::fs::rename(&tmp, &target) {
        let _ = std::fs::remove_dir_all(&tmp);
        // 别人同时建好了同一份。
        if target.is_dir() {
            touch_lock(&store, &commit);
            return Ok(built(true, 0, 0));
        }
        return Err(io_error(&target, e));
    }
    touch_lock(&store, &commit);
    Ok(built(false, linked, written))
}

/// 把提交写进 `tmp`：没变的从 `from` 硬链接，别的从 git 取。返回（链接的，写出的）个数。
fn fill(
    repo: &Path,
    tmp: &Path,
    commit: &str,
    from: Option<PathBuf>,
    changed: Option<HashSet<String>>,
) -> Result<(usize, usize)> {
    std::fs::create_dir_all(tmp).map_err(|e| io_error(tmp, e))?;
    let mut to_write = vec![];
    let mut linked = 0;
    for entry in entries(repo, commit)? {
        let dest = tmp.join(&entry.path);
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent).map_err(|e| io_error(parent, e))?;
        }
        if entry.mode == "160000" {
            // 子模块：下层里是个空目录，和不初始化子模块的检出一样。
            std::fs::create_dir_all(&dest).map_err(|e| io_error(&dest, e))?;
            continue;
        }
        let same = changed.as_ref().is_some_and(|c| !c.contains(&entry.path));
        if let (true, Some(from)) = (same, &from)
            && std::fs::hard_link(from.join(&entry.path), &dest).is_ok()
        {
            linked += 1;
            continue;
        }
        to_write.push(entry);
    }
    if to_write.is_empty() {
        return Ok((linked, 0));
    }
    let input: String = to_write.iter().map(|e| format!("{}\n", e.oid)).collect();
    let out = git::output(
        git::command(repo).args(["cat-file", "--batch"]),
        Some(input.as_bytes()),
    )?
    .checked(|| "git cat-file --batch".to_string())?;
    let mut rest = out.stdout.as_slice();
    for entry in &to_write {
        let (content, after) = next_blob(rest, &entry.oid)?;
        rest = after;
        let dest = tmp.join(&entry.path);
        if entry.mode == "120000" {
            let target = crate::imp::path_from_bytes(content);
            crate::imp::symlink(&target, &dest).map_err(|e| io_error(&dest, e))?;
        } else {
            std::fs::write(&dest, content).map_err(|e| io_error(&dest, e))?;
            if entry.mode == "100755" {
                crate::imp::set_executable(&dest).map_err(|e| io_error(&dest, e))?;
            }
        }
    }
    Ok((linked, to_write.len()))
}

/// `cat-file --batch` 输出的下一个：`<编号> blob <大小>\n<内容>\n`。
fn next_blob<'a>(out: &'a [u8], oid: &str) -> Result<(&'a [u8], &'a [u8])> {
    let bad = || Error::new("io", format!("git cat-file 给的 {oid} 不对"));
    let nl = out.iter().position(|&b| b == b'\n').ok_or_else(bad)?;
    let header = String::from_utf8_lossy(&out[..nl]);
    let mut parts = header.split(' ');
    if parts.next() != Some(oid) || parts.next() != Some("blob") {
        return Err(bad());
    }
    let size: usize = parts.next().and_then(|s| s.parse().ok()).ok_or_else(bad)?;
    let body = out.get(nl + 1..nl + 1 + size).ok_or_else(bad)?;
    let after = out.get(nl + 2 + size..).ok_or_else(bad)?;
    Ok((body, after))
}
