//! 按提交建下层：持 `.tmp-*.lock` 排他锁构建、流式读取 `git cat-file --batch`、
//! 识别硬链接退化、发布前持目标提交共享锁消除构建到挂载之间的无锁空窗。

use super::{
    LOCKS_DIR, entry_lock_path, git_ok, hold_lower, is_commit_hex, path_in, resolve,
    write_store_repo,
};
use crate::slots::io_error;
use crate::{Error, Result};
use aigit_plugin_kit::fsutil::{self, FileLock};
use aigit_plugin_kit::git;
use std::collections::HashSet;
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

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
    /// 硬链接因文件系统限制退化为全量写时的提示。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub link_warning: Option<String>,
}

/// 建好且仍持共享锁的下层，供 `connect`/`init`/`follow` 一路护到挂载或换下层完成。
#[doc(hidden)]
pub struct HeldBuild {
    pub built: Built,
    pub _lock: FileLock,
    /// 若用了 `from`，顺带返回 `diff-tree(from, commit)` 的原始路径，避免调用方重复算。
    pub diff_from: Option<Vec<PathBuf>>,
}

struct Entry {
    mode: String,
    oid: String,
    path: PathBuf,
}

/// 两个提交之间变更的原始字节路径列表（保留非 UTF-8 路径，不探测重命名）。
#[doc(hidden)]
pub fn diff_paths_raw(repo: &Path, from: &str, to: &str) -> Result<Vec<PathBuf>> {
    let args = [
        "diff-tree",
        "-r",
        "-z",
        "--no-renames",
        "--name-only",
        from,
        to,
    ];
    let out = git_ok(repo, &args)?;
    Ok(out
        .stdout
        .split(|&b| b == 0)
        .filter(|r| !r.is_empty())
        .map(crate::imp::path_from_bytes)
        .collect())
}

fn entries(repo: &Path, commit: &str) -> Result<Vec<Entry>> {
    let out = git_ok(repo, &["ls-tree", "-r", "-z", "--full-tree", commit])?;
    let mut found = Vec::new();
    for record in out.stdout.split(|&b| b == 0).filter(|r| !r.is_empty()) {
        let Some(tab) = record.iter().position(|&b| b == b'\t') else {
            continue;
        };
        let meta = std::str::from_utf8(&record[..tab]).unwrap_or_default();
        let mut parts = meta.split(' ');
        let (Some(mode), Some(_kind), Some(oid)) = (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        found.push(Entry {
            mode: mode.to_string(),
            oid: oid.to_string(),
            path: crate::imp::path_from_bytes(&record[tab + 1..]),
        });
    }
    Ok(found)
}

/// 在库 `store` 里建提交 `commit` 的下层；`from` 是上一份的提交（库里有它才用）。
pub fn build(repo: &Path, store: &Path, commit: &str, from: Option<&str>) -> Result<Built> {
    Ok(build_held(repo, store, commit, from)?.built)
}

/// 同 [`build`]，但把目标提交的共享锁一并交给调用方，直至挂载或 `swap` 接手，
/// 期间并发 `cow prune --expire 0` 绝不会删掉刚建好的下层。
#[doc(hidden)]
pub fn build_held(
    repo: &Path,
    store: &Path,
    commit: &str,
    from: Option<&str>,
) -> Result<HeldBuild> {
    crate::imp::check_platform()?;
    let commit = resolve(repo, commit)?;
    let from_resolved = match from {
        Some(f) if is_commit_hex(f) => Some(f.to_string()),
        Some(f) => resolve(repo, f).ok(),
        None => None,
    };
    build_held_inner(repo, store, &commit, from_resolved.as_deref())
}

/// 调用方已握有完整提交号（来自本条命令的 `git`/`aigit`）时跳过重复 `git rev-parse`（C6）。
#[doc(hidden)]
pub fn build_held_resolved(
    repo: &Path,
    store: &Path,
    commit_hex: &str,
    from_hex: Option<&str>,
) -> Result<HeldBuild> {
    crate::imp::check_platform()?;
    if !is_commit_hex(commit_hex) {
        return build_held(repo, store, commit_hex, from_hex);
    }
    let from_resolved = match from_hex {
        Some(f) if is_commit_hex(f) => Some(f.to_string()),
        Some(f) => resolve(repo, f).ok(),
        None => None,
    };
    build_held_inner(repo, store, commit_hex, from_resolved.as_deref())
}

fn build_held_inner(
    repo: &Path,
    store: &Path,
    commit: &str,
    from_hex: Option<&str>,
) -> Result<HeldBuild> {
    std::fs::create_dir_all(store).map_err(|e| io_error(store, e))?;
    let store = std::fs::canonicalize(store).map_err(|e| io_error(store, e))?;
    write_store_repo(&store, repo);
    let locks_dir = store.join(LOCKS_DIR);
    std::fs::create_dir_all(&locks_dir).map_err(|e| io_error(&locks_dir, e))?;
    let target = path_in(&store, commit);
    let target_lock_path = entry_lock_path(&store, commit);

    if let Some(reused) = try_reuse_existing(&target, &target_lock_path, commit)? {
        return Ok(reused);
    }

    let (from_commit, from_lock) = hold_from_lower(&store, commit, from_hex);
    let diff_from = match &from_commit {
        Some(from) => Some(diff_paths_raw(repo, from, commit)?),
        None => None,
    };
    let changed: Option<HashSet<PathBuf>> = diff_from.as_ref().map(|v| v.iter().cloned().collect());

    let seq = NEXT_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_name = format!(".tmp-{commit}-{}-{seq}", std::process::id());
    let tmp = store.join(&tmp_name);
    let tmp_lock_path = entry_lock_path(&store, &tmp_name);
    let tmp_lock =
        fsutil::lock_exclusive_checked(&tmp_lock_path).map_err(|e| io_error(&tmp_lock_path, e))?;
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).map_err(|e| io_error(&tmp, e))?;

    let fill_res = fill(
        repo,
        &tmp,
        commit,
        from_commit.as_deref().map(|f| path_in(&store, f)),
        changed.as_ref(),
    );
    drop(from_lock);
    let (linked, written, link_warning) = match fill_res {
        Ok(ok) => ok,
        Err(e) => {
            cleanup_tmp(&tmp, &tmp_lock_path, tmp_lock);
            return Err(e);
        }
    };

    crate::testhook::pause("lower_build_before_rename");
    publish_tmp_dir(
        &tmp,
        &tmp_lock_path,
        tmp_lock,
        &target,
        &target_lock_path,
        commit,
        (linked, written, link_warning),
        diff_from,
    )
}

fn try_reuse_existing(
    target: &Path,
    target_lock_path: &Path,
    commit: &str,
) -> Result<Option<HeldBuild>> {
    if !target.is_dir() {
        return Ok(None);
    }
    let lock =
        fsutil::lock_shared_checked(target_lock_path).map_err(|e| io_error(target_lock_path, e))?;
    if !target.is_dir() {
        return Ok(None);
    }
    let _ = lock.touch();
    Ok(Some(HeldBuild {
        built: Built {
            lower: target.to_path_buf(),
            commit: commit.to_string(),
            reused: true,
            linked: 0,
            written: 0,
            link_warning: None,
        },
        _lock: lock,
        diff_from: None,
    }))
}

fn hold_from_lower(
    store: &Path,
    commit: &str,
    from_hex: Option<&str>,
) -> (Option<String>, Option<FileLock>) {
    let Some(f) = from_hex.filter(|&f| f != commit) else {
        return (None, None);
    };
    let p = path_in(store, f);
    match hold_lower(&p) {
        Ok(lock) if p.is_dir() => {
            if let Some(l) = &lock {
                let _ = l.touch();
            }
            (Some(f.to_string()), lock)
        }
        _ => (None, None),
    }
}

fn cleanup_tmp(tmp: &Path, tmp_lock_path: &Path, tmp_lock: FileLock) {
    let _ = std::fs::remove_dir_all(tmp);
    let _ = std::fs::remove_file(tmp_lock_path);
    drop(tmp_lock);
}

#[allow(clippy::too_many_arguments)]
fn publish_tmp_dir(
    tmp: &Path,
    tmp_lock_path: &Path,
    tmp_lock: FileLock,
    target: &Path,
    target_lock_path: &Path,
    commit: &str,
    stats: (usize, usize, Option<String>),
    diff_from: Option<Vec<PathBuf>>,
) -> Result<HeldBuild> {
    // 发布前先持目标提交的共享锁，使 `rename` 完成的瞬间即受共享锁保护（零无锁空窗）。
    let target_lock = match fsutil::lock_shared_checked(target_lock_path) {
        Ok(lock) => lock,
        Err(e) => {
            cleanup_tmp(tmp, tmp_lock_path, tmp_lock);
            return Err(io_error(target_lock_path, e));
        }
    };
    let (linked, written, link_warning) = stats;
    match std::fs::rename(tmp, target) {
        Ok(()) => {
            let _ = target_lock.touch();
            let _ = std::fs::remove_file(tmp_lock_path);
            drop(tmp_lock);
            Ok(HeldBuild {
                built: Built {
                    lower: target.to_path_buf(),
                    commit: commit.to_string(),
                    reused: false,
                    linked,
                    written,
                    link_warning,
                },
                _lock: target_lock,
                diff_from,
            })
        }
        Err(e) => {
            cleanup_tmp(tmp, tmp_lock_path, tmp_lock);
            if target.is_dir() {
                let _ = target_lock.touch();
                return Ok(HeldBuild {
                    built: Built {
                        lower: target.to_path_buf(),
                        commit: commit.to_string(),
                        reused: true,
                        linked: 0,
                        written: 0,
                        link_warning: None,
                    },
                    _lock: target_lock,
                    diff_from,
                });
            }
            Err(io_error(target, e))
        }
    }
}

/// 把提交写进 `tmp`：没变的从 `from` 硬链接，别的经流式 `git cat-file --batch` 写出。
fn fill(
    repo: &Path,
    tmp: &Path,
    commit: &str,
    from: Option<PathBuf>,
    changed: Option<&HashSet<PathBuf>>,
) -> Result<(usize, usize, Option<String>)> {
    std::fs::create_dir_all(tmp).map_err(|e| io_error(tmp, e))?;
    let mut to_write = Vec::new();
    let mut linked = 0usize;
    let mut link_disabled = false;
    let mut link_warning: Option<String> = None;

    for entry in entries(repo, commit)? {
        let dest = tmp.join(&entry.path);
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent).map_err(|e| io_error(parent, e))?;
        }
        if entry.mode == "160000" {
            std::fs::create_dir_all(&dest).map_err(|e| io_error(&dest, e))?;
            continue;
        }
        let same = changed.is_some_and(|c| !c.contains(&entry.path));
        if same
            && !link_disabled
            && let Some(from) = &from
        {
            match std::fs::hard_link(from.join(&entry.path), &dest) {
                Ok(()) => {
                    linked += 1;
                    continue;
                }
                Err(e) if crate::imp::is_hardlink_benign_fallback(&e) => {}
                Err(e) if crate::imp::is_hardlink_degraded(&e) => {
                    let msg = format!("下层库不支持硬链接（{e}），已退化为全量复制");
                    aigit_plugin_kit::warn!("aigit-readfs：{msg}");
                    link_warning = Some(msg);
                    link_disabled = true;
                }
                Err(e) => return Err(io_error(&dest, e)),
            }
        }
        to_write.push(entry);
    }
    if !to_write.is_empty() {
        stream_blobs(repo, tmp, &to_write)?;
    }
    Ok((linked, to_write.len(), link_warning))
}

/// 流式跑 `git cat-file --batch`，按头部长度分块写出目标文件，避免大仓冷建峰值内存翻倍（L5）。
fn stream_blobs(repo: &Path, tmp: &Path, to_write: &[Entry]) -> Result<()> {
    let mut child = git::command(repo)
        .args(["cat-file", "--batch"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| Error::new("git", format!("无法启动 git cat-file：{e}")))?;

    let input: Vec<u8> = to_write
        .iter()
        .flat_map(|e| format!("{}\n", e.oid).into_bytes())
        .collect();
    let mut stdin = child.stdin.take().expect("piped stdin");
    let writer = std::thread::spawn(move || {
        let _ = stdin.write_all(&input);
    });

    let mut stderr = child.stderr.take().expect("piped stderr");
    let err_reader = std::thread::spawn(move || {
        let mut buf = String::new();
        let _ = stderr.read_to_string(&mut buf);
        buf
    });

    let stdout = child.stdout.take().expect("piped stdout");
    let mut reader = BufReader::new(stdout);
    let write_res = read_all_blobs(&mut reader, tmp, to_write);
    drop(reader);

    let _ = writer.join();
    let err_text = err_reader.join().unwrap_or_default();
    let status = child
        .wait()
        .map_err(|e| Error::new("git", format!("等待 git cat-file 失败：{e}")))?;
    write_res?;
    if !status.success() {
        return Err(Error::new(
            "git",
            format!("git cat-file --batch 失败：{}", err_text.trim()),
        ));
    }
    Ok(())
}

fn read_all_blobs(reader: &mut BufReader<impl Read>, tmp: &Path, to_write: &[Entry]) -> Result<()> {
    let mut header = String::new();
    for entry in to_write {
        header.clear();
        let n = reader
            .read_line(&mut header)
            .map_err(|e| Error::new("io", format!("读 git cat-file 失败：{e}")))?;
        let bad = || Error::new("io", format!("git cat-file 给的 {} 不对", entry.oid));
        if n == 0 {
            return Err(bad());
        }
        let line = header.trim_end_matches(['\r', '\n']);
        let mut parts = line.split(' ');
        if parts.next() != Some(entry.oid.as_str()) || parts.next() != Some("blob") {
            return Err(bad());
        }
        let size: u64 = parts.next().and_then(|s| s.parse().ok()).ok_or_else(bad)?;

        let dest = tmp.join(&entry.path);
        if entry.mode == "120000" {
            let mut content = vec![0u8; size as usize];
            reader
                .read_exact(&mut content)
                .map_err(|e| Error::new("io", format!("读符号链接 {} 失败：{e}", entry.oid)))?;
            let target = crate::imp::path_from_bytes(&content);
            crate::imp::symlink(&target, &dest).map_err(|e| io_error(&dest, e))?;
        } else {
            let mut file = File::create(&dest).map_err(|e| io_error(&dest, e))?;
            let copied = std::io::copy(&mut reader.by_ref().take(size), &mut file)
                .map_err(|e| io_error(&dest, e))?;
            if copied != size {
                return Err(bad());
            }
            drop(file);
            if entry.mode == "100755" {
                crate::imp::set_executable(&dest).map_err(|e| io_error(&dest, e))?;
            }
        }
        let mut nl = [0u8; 1];
        reader.read_exact(&mut nl).map_err(|_| bad())?;
        if nl[0] != b'\n' {
            return Err(bad());
        }
    }
    Ok(())
}
