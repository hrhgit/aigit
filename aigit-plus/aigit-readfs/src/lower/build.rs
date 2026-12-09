//! 按提交建下层：持 `.tmp-*.lock` 排他锁构建、流式读取 `git cat-file --batch`、
//! 识别硬链接退化、发布前持目标提交共享锁消除构建到挂载之间的无锁空窗。

use super::{LOCKS_DIR, entry_lock_path, git_ok, hold_lower, path_in, resolve};
use crate::slots::io_error;
use crate::{Error, Result};
use aigit_plugin_kit::fsutil::{self, FileLock};
use aigit_plugin_kit::git;
use std::collections::HashSet;
use std::fs::File;
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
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
    let commit = resolve(repo, commit)?;
    std::fs::create_dir_all(store).map_err(|e| io_error(store, e))?;
    let store = std::fs::canonicalize(store).map_err(|e| io_error(store, e))?;
    let locks_dir = store.join(LOCKS_DIR);
    std::fs::create_dir_all(&locks_dir).map_err(|e| io_error(&locks_dir, e))?;
    let target = path_in(&store, &commit);
    let target_lock_path = entry_lock_path(&store, &commit);

    let make_built = |reused, linked, written, link_warning| Built {
        lower: target.clone(),
        commit: commit.clone(),
        reused,
        linked,
        written,
        link_warning,
    };

    if target.is_dir() {
        let lock = fsutil::lock_shared_checked(&target_lock_path)
            .map_err(|e| io_error(&target_lock_path, e))?;
        if target.is_dir() {
            let _ = lock.touch();
            return Ok(HeldBuild {
                built: make_built(true, 0, 0, None),
                _lock: lock,
                diff_from: None,
            });
        }
    }

    // 读 `from` 硬链接期间持共享锁，避免并发 `cow prune` 删掉正在读的源下层。
    let (from_commit, from_lock) = match from {
        Some(from) => match resolve(repo, from) {
            Ok(f) if f != commit => {
                let p = path_in(&store, &f);
                match hold_lower(&p) {
                    Ok(lock) if p.is_dir() => (Some(f), lock),
                    _ => (None, None),
                }
            }
            _ => (None, None),
        },
        None => (None, None),
    };
    let diff_from = match &from_commit {
        Some(from) => Some(diff_paths_raw(repo, from, &commit)?),
        None => None,
    };
    let changed: Option<HashSet<PathBuf>> = diff_from.as_ref().map(|v| v.iter().cloned().collect());

    let seq = NEXT_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_name = format!(".tmp-{commit}-{}-{seq}", std::process::id());
    let tmp = store.join(&tmp_name);
    let tmp_lock_path = entry_lock_path(&store, &tmp_name);
    // 先持 `.tmp-*.lock` 排他锁，再建临时目录；直到 `rename` 之后才删锁放锁（防 S1）。
    let tmp_lock = fsutil::try_lock_exclusive_checked(&tmp_lock_path)
        .map_err(|e| io_error(&tmp_lock_path, e))?
        .ok_or_else(|| {
            Error::new(
                "io",
                format!("临时构建锁已被占用：{}", tmp_lock_path.display()),
            )
        })?;
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).map_err(|e| io_error(&tmp, e))?;

    let fill_res = fill(
        repo,
        &tmp,
        &commit,
        from_commit.as_deref().map(|f| path_in(&store, f)),
        changed.as_ref(),
    );
    drop(from_lock);
    let (linked, written, link_warning) = match fill_res {
        Ok(ok) => ok,
        Err(e) => {
            let _ = std::fs::remove_dir_all(&tmp);
            let _ = std::fs::remove_file(&tmp_lock_path);
            drop(tmp_lock);
            return Err(e);
        }
    };

    crate::pause::test_pause("lower_build_before_rename");

    // 发布前先持目标提交的共享锁，使 `rename` 完成的瞬间即受共享锁保护（零无锁空窗）。
    let target_lock = match fsutil::lock_shared_checked(&target_lock_path) {
        Ok(lock) => lock,
        Err(e) => {
            let _ = std::fs::remove_dir_all(&tmp);
            let _ = std::fs::remove_file(&tmp_lock_path);
            drop(tmp_lock);
            return Err(io_error(&target_lock_path, e));
        }
    };
    match std::fs::rename(&tmp, &target) {
        Ok(()) => {
            let _ = target_lock.touch();
            let _ = std::fs::remove_file(&tmp_lock_path);
            drop(tmp_lock);
            Ok(HeldBuild {
                built: make_built(false, linked, written, link_warning),
                _lock: target_lock,
                diff_from,
            })
        }
        Err(e) => {
            // 仍在 `tmp_lock` 保护下清掉自己的临时目录。
            let _ = std::fs::remove_dir_all(&tmp);
            let _ = std::fs::remove_file(&tmp_lock_path);
            drop(tmp_lock);
            if target.is_dir() {
                let _ = target_lock.touch();
                return Ok(HeldBuild {
                    built: make_built(true, 0, 0, None),
                    _lock: target_lock,
                    diff_from,
                });
            }
            Err(io_error(&target, e))
        }
    }
}

/// 这些硬链接错误说明底层文件系统或挂载边界不支持硬链接，退化为全量写入并只告警一次。
fn is_hardlink_degraded(e: &std::io::Error) -> bool {
    if matches!(
        e.kind(),
        ErrorKind::Unsupported | ErrorKind::PermissionDenied
    ) {
        return true;
    }
    #[cfg(unix)]
    if matches!(
        e.raw_os_error(),
        Some(libc::EXDEV | libc::EOPNOTSUPP | libc::ENOSYS | libc::EPERM)
    ) {
        return true;
    }
    false
}

/// 正常的逐文件回退（源文件缺失或链接数达上限 `EMLINK`），静默回退写入即可。
fn is_hardlink_benign_fallback(e: &std::io::Error) -> bool {
    if e.kind() == ErrorKind::NotFound {
        return true;
    }
    #[cfg(unix)]
    if e.raw_os_error() == Some(libc::EMLINK) {
        return true;
    }
    false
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
                Err(e) if is_hardlink_benign_fallback(&e) => {}
                Err(e) if is_hardlink_degraded(&e) => {
                    let msg = format!("下层库不支持硬链接（{e}），已退化为全量复制");
                    eprintln!("aigit-readfs：{msg}");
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_hardlink_errors_accurately() {
        assert!(is_hardlink_benign_fallback(&std::io::Error::from(
            ErrorKind::NotFound
        )));
        assert!(is_hardlink_degraded(&std::io::Error::from(
            ErrorKind::Unsupported
        )));
        assert!(is_hardlink_degraded(&std::io::Error::from(
            ErrorKind::PermissionDenied
        )));
        #[cfg(unix)]
        {
            assert!(is_hardlink_benign_fallback(
                &std::io::Error::from_raw_os_error(libc::EMLINK)
            ));
            assert!(is_hardlink_degraded(&std::io::Error::from_raw_os_error(
                libc::EXDEV
            )));
            assert!(is_hardlink_degraded(&std::io::Error::from_raw_os_error(
                libc::EOPNOTSUPP
            )));
            assert!(!is_hardlink_degraded(&std::io::Error::from_raw_os_error(
                libc::ENOSPC
            )));
            assert!(!is_hardlink_benign_fallback(
                &std::io::Error::from_raw_os_error(libc::ENOSPC)
            ));
        }
    }
}
