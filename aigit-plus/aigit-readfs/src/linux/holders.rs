//! 卸载遇到 `EBUSY` 时扫描 `/proc` 找出占用挂载点的进程（S14）。

use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

const MAX_HOLDERS: usize = 16;
const MAX_PATHS_PER_HOLDER: usize = 4;

/// 占用挂载点的一个进程及其占用方式（`cwd`、`fd`、`mmap`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MountHolder {
    pub pid: u32,
    pub comm: String,
    pub kinds: Vec<String>,
    pub paths: Vec<String>,
}

/// 扫描 `/proc/<pid>` 找出当前用户下占用 `mountpoint` 的进程（跳过自身）。
pub fn find_mount_holders(mountpoint: &Path) -> Vec<MountHolder> {
    let mp = mountpoint.to_string_lossy();
    let mp_str = mp.trim_end_matches('/');
    if mp_str.is_empty() {
        return Vec::new();
    }
    let self_pid = std::process::id();
    // SAFETY: geteuid 不会失败。
    let my_uid = unsafe { libc::geteuid() };
    let Ok(proc_entries) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    let mut holders = Vec::new();
    for entry in proc_entries.flatten() {
        let name = entry.file_name();
        let Some(pid) = name.to_str().and_then(|s| s.parse::<u32>().ok()) else {
            continue;
        };
        if pid == self_pid {
            continue;
        }
        let proc_dir = entry.path();
        if std::fs::metadata(&proc_dir).map(|m| m.uid()).ok() != Some(my_uid) {
            continue;
        }
        if let Some(h) = inspect_process(&proc_dir, pid, mp_str) {
            holders.push(h);
        }
    }
    holders.sort_by_key(|h| h.pid);
    holders.truncate(MAX_HOLDERS);
    holders
}

fn inspect_process(proc_dir: &Path, pid: u32, mp: &str) -> Option<MountHolder> {
    let mut kinds: BTreeSet<&'static str> = BTreeSet::new();
    let mut paths: BTreeSet<String> = BTreeSet::new();

    if let Ok(cwd) = std::fs::read_link(proc_dir.join("cwd"))
        && let Some(rel) = match_mount_path(&cwd.to_string_lossy(), mp)
    {
        kinds.insert("cwd");
        if paths.len() < MAX_PATHS_PER_HOLDER && !rel.is_empty() {
            paths.insert(rel.to_string());
        }
    }

    if let Ok(fds) = std::fs::read_dir(proc_dir.join("fd")) {
        for fd in fds.flatten() {
            if let Ok(target) = std::fs::read_link(fd.path())
                && let Some(rel) = match_mount_path(&target.to_string_lossy(), mp)
            {
                kinds.insert("fd");
                if paths.len() < MAX_PATHS_PER_HOLDER && !rel.is_empty() {
                    paths.insert(rel.to_string());
                }
            }
        }
    }

    if let Ok(maps) = std::fs::read_to_string(proc_dir.join("maps")) {
        for line in maps.lines() {
            // `/proc/<pid>/maps` 格式：addr perms offset dev inode [pathname...]
            let Some(path_part) = maps_pathname(line) else {
                continue;
            };
            if let Some(rel) = match_mount_path(path_part, mp) {
                kinds.insert("mmap");
                if paths.len() < MAX_PATHS_PER_HOLDER && !rel.is_empty() {
                    paths.insert(rel.to_string());
                }
            }
        }
    }

    if kinds.is_empty() {
        return None;
    }
    let comm = std::fs::read_to_string(proc_dir.join("comm"))
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|_| "?".into());
    Some(MountHolder {
        pid,
        comm,
        kinds: kinds.into_iter().map(str::to_string).collect(),
        paths: paths.into_iter().collect(),
    })
}

fn maps_pathname(line: &str) -> Option<&str> {
    let mut parts = line.splitn(6, ' ');
    let _ = (
        parts.next()?,
        parts.next()?,
        parts.next()?,
        parts.next()?,
        parts.next()?,
    );
    let rest = parts.next()?.trim_start();
    rest.starts_with('/').then_some(rest)
}

/// 判断 `path` 是否落在 `mp` 内（支持 Linux ` (deleted)` 后缀，不误把 `/tmp/w10` 当成 `/tmp/w1`）。
pub(crate) fn match_mount_path<'a>(path: &'a str, mp: &str) -> Option<&'a str> {
    let clean = path.strip_suffix(" (deleted)").unwrap_or(path);
    if clean == mp {
        return Some(".");
    }
    let rest = clean.strip_prefix(mp)?;
    rest.strip_prefix('/')
}

/// 把占用者列表格式化成简短的一行中文说明。
pub fn format_holders(holders: &[MountHolder]) -> String {
    if holders.is_empty() {
        return String::new();
    }
    let items: Vec<String> = holders
        .iter()
        .take(5)
        .map(|h| {
            let mut desc = format!("PID {} {} [{}]", h.pid, h.comm, h.kinds.join(","));
            if !h.paths.is_empty() {
                desc.push_str(&format!(": {}", h.paths.join(", ")));
            }
            desc
        })
        .collect();
    if holders.len() > 5 {
        format!("{} 等 {} 个进程", items.join("；"), holders.len())
    } else {
        items.join("；")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn match_mount_path_respects_boundaries_and_deleted_suffix() {
        assert_eq!(match_mount_path("/tmp/w1", "/tmp/w1"), Some("."));
        assert_eq!(
            match_mount_path("/tmp/w1/a/b.txt", "/tmp/w1"),
            Some("a/b.txt")
        );
        assert_eq!(
            match_mount_path("/tmp/w1/f.txt (deleted)", "/tmp/w1"),
            Some("f.txt")
        );
        assert_eq!(match_mount_path("/tmp/w10/a.txt", "/tmp/w1"), None);
        assert_eq!(match_mount_path("/other/w1/a.txt", "/tmp/w1"), None);
    }
}
