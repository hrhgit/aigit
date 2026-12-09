//! 卸载遇到 `EBUSY` 时按挂载设备号 `st_dev` 扫描 `/proc` 找出占用挂载点的进程（S14 / C9）。
//!
//! - 通过 `st_dev` 精确匹配（跨 bind mount、不同命名空间路径前缀与含特殊字符文件名均准确）；
//! - `/proc/<pid>/maps` 路径按内核八进制转义反解；
//! - 读不到的进程（别的用户或权限受限）不静默当成“没有占用”，在空列表时明确提示。

use super::mountinfo::{MountTable, unescape_proc_octal};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::io::ErrorKind;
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

/// 扫描 `/proc` 得到的结果：可见占用者列表与是否跳过读不到的进程。
#[derive(Debug, Clone, Default)]
pub struct HolderScan {
    pub holders: Vec<MountHolder>,
    pub skipped_unreadable: bool,
}

/// 扫描 `/proc/<pid>` 找出占用 `mountpoint` 所在设备 `st_dev` 的进程（跳过自身）。
pub fn scan_mount_holders(mountpoint: &Path) -> HolderScan {
    let Some(target_dev) = resolve_mount_dev(mountpoint) else {
        return HolderScan::default();
    };
    let mp = mountpoint.to_string_lossy();
    let mp_str = mp.trim_end_matches('/');
    let self_pid = std::process::id();
    let my_uid = super::security::current_uid();
    let Ok(proc_entries) = std::fs::read_dir("/proc") else {
        return HolderScan {
            holders: Vec::new(),
            skipped_unreadable: true,
        };
    };

    let mut holders = Vec::new();
    let mut skipped_unreadable = false;
    for entry in proc_entries.flatten() {
        let name = entry.file_name();
        let Some(pid) = name.to_str().and_then(|s| s.parse::<u32>().ok()) else {
            continue;
        };
        if pid == self_pid {
            continue;
        }
        let proc_dir = entry.path();
        match std::fs::metadata(&proc_dir) {
            Ok(meta) if meta.uid() != my_uid => {
                skipped_unreadable = true;
                continue;
            }
            Err(e) if e.kind() == ErrorKind::PermissionDenied => {
                skipped_unreadable = true;
                continue;
            }
            Err(_) => continue,
            Ok(_) => {}
        }
        let (found, unreadable) = inspect_process(&proc_dir, pid, target_dev, mp_str);
        if unreadable {
            skipped_unreadable = true;
        }
        if let Some(h) = found {
            holders.push(h);
        }
    }
    holders.sort_by_key(|h| h.pid);
    holders.truncate(MAX_HOLDERS);
    HolderScan {
        holders,
        skipped_unreadable,
    }
}

fn resolve_mount_dev(mountpoint: &Path) -> Option<u64> {
    if let Ok(meta) = std::fs::metadata(mountpoint) {
        return Some(meta.dev());
    }
    MountTable::read().ok()?.dev_at(mountpoint)
}

fn inspect_process(
    proc_dir: &Path,
    pid: u32,
    target_dev: u64,
    mp: &str,
) -> (Option<MountHolder>, bool) {
    let mut kinds: BTreeSet<&'static str> = BTreeSet::new();
    let mut paths: BTreeSet<String> = BTreeSet::new();
    let mut unreadable = false;

    inspect_cwd(
        proc_dir,
        target_dev,
        mp,
        &mut kinds,
        &mut paths,
        &mut unreadable,
    );
    inspect_fds(
        proc_dir,
        target_dev,
        mp,
        &mut kinds,
        &mut paths,
        &mut unreadable,
    );
    inspect_maps(
        proc_dir,
        target_dev,
        mp,
        &mut kinds,
        &mut paths,
        &mut unreadable,
    );

    if kinds.is_empty() {
        return (None, unreadable);
    }
    let comm = std::fs::read_to_string(proc_dir.join("comm"))
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|_| "?".into());
    (
        Some(MountHolder {
            pid,
            comm,
            kinds: kinds.into_iter().map(str::to_string).collect(),
            paths: paths.into_iter().collect(),
        }),
        unreadable,
    )
}

fn inspect_cwd(
    proc_dir: &Path,
    target_dev: u64,
    mp: &str,
    kinds: &mut BTreeSet<&'static str>,
    paths: &mut BTreeSet<String>,
    unreadable: &mut bool,
) {
    let cwd_link = proc_dir.join("cwd");
    match std::fs::metadata(&cwd_link) {
        Ok(meta) if meta.dev() == target_dev => {
            kinds.insert("cwd");
            if let Ok(target) = std::fs::read_link(&cwd_link) {
                push_display_path(paths, &target.to_string_lossy(), mp);
            }
        }
        Err(e) if e.kind() == ErrorKind::PermissionDenied => *unreadable = true,
        _ => {}
    }
}

fn inspect_fds(
    proc_dir: &Path,
    target_dev: u64,
    mp: &str,
    kinds: &mut BTreeSet<&'static str>,
    paths: &mut BTreeSet<String>,
    unreadable: &mut bool,
) {
    let fds = match std::fs::read_dir(proc_dir.join("fd")) {
        Ok(d) => d,
        Err(e) if e.kind() == ErrorKind::PermissionDenied => {
            *unreadable = true;
            return;
        }
        Err(_) => return,
    };
    for fd in fds.flatten() {
        let fd_path = fd.path();
        if let Ok(meta) = std::fs::metadata(&fd_path)
            && meta.dev() == target_dev
        {
            kinds.insert("fd");
            if let Ok(target) = std::fs::read_link(&fd_path) {
                push_display_path(paths, &target.to_string_lossy(), mp);
            }
        }
    }
}

fn inspect_maps(
    proc_dir: &Path,
    target_dev: u64,
    mp: &str,
    kinds: &mut BTreeSet<&'static str>,
    paths: &mut BTreeSet<String>,
    unreadable: &mut bool,
) {
    let raw = match std::fs::read(proc_dir.join("maps")) {
        Ok(b) => b,
        Err(e) if e.kind() == ErrorKind::PermissionDenied => {
            *unreadable = true;
            return;
        }
        Err(_) => return,
    };
    for line in raw.split(|&b| b == b'\n') {
        if let Some((dev, pathname)) = parse_maps_line(line)
            && dev == target_dev
        {
            kinds.insert("mmap");
            if let Some(raw_path) = pathname {
                let unescaped = unescape_proc_octal(raw_path);
                let text = String::from_utf8_lossy(&unescaped);
                push_display_path(paths, &text, mp);
            }
        }
    }
}

/// 解析 `/proc/<pid>/maps` 单行：`addr perms offset dev inode [pathname...]`，返回 `(st_dev, Option<raw_path>)`。
pub(crate) fn parse_maps_line(line: &[u8]) -> Option<(u64, Option<&[u8]>)> {
    if line.is_empty() {
        return None;
    }
    let mut parts = line.splitn(6, |&b| b == b' ');
    let _addr = parts.next()?;
    let _perms = parts.next()?;
    let _offset = parts.next()?;
    let dev_field = parts.next()?;
    let _inode = parts.next()?;
    let dev = parse_hex_dev(dev_field)?;
    let path = parts
        .next()
        .map(|rest| {
            let start = rest.iter().position(|&b| b != b' ').unwrap_or(rest.len());
            &rest[start..]
        })
        .filter(|p| p.starts_with(b"/"));
    Some((dev, path))
}

fn parse_hex_dev(field: &[u8]) -> Option<u64> {
    let s = std::str::from_utf8(field).ok()?;
    let (maj, min) = s.split_once(':')?;
    let major = u32::from_str_radix(maj, 16).ok()?;
    let minor = u32::from_str_radix(min, 16).ok()?;
    Some(libc::makedev(major, minor) as u64)
}

fn push_display_path(paths: &mut BTreeSet<String>, full_path: &str, mp: &str) {
    if paths.len() >= MAX_PATHS_PER_HOLDER || full_path.is_empty() {
        return;
    }
    let display = display_relative(full_path, mp);
    if !display.is_empty() {
        paths.insert(display.to_string());
    }
}

/// 把已由 `st_dev` 确认的占用路径尽量简写成相对 `mp` 的样子；
/// 若经 bind mount 或不同路径访问（前缀不匹配），原样保留完整路径，不丢信息。
pub(crate) fn display_relative<'a>(path: &'a str, mp: &str) -> &'a str {
    if !mp.is_empty() {
        if path == mp {
            return ".";
        }
        if let Some(rest) = path.strip_prefix(mp).and_then(|r| r.strip_prefix('/')) {
            return rest;
        }
    }
    path
}

/// 把占用者列表格式化成简短的一行中文说明；若列表为空且遇到读不到的进程或内核报忙，给出明确提示。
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

/// 组装 `EBUSY` 提示文案：有可见占用者则列出；为空时说明可能有读不到的进程（别的用户或权限）（C9）。
pub fn format_busy_message(mountpoint: &Path, scan: &HolderScan, why: &str) -> String {
    let detail = format_holders(&scan.holders);
    if !detail.is_empty() {
        return format!(
            "挂载点 {} 正被占用，未卸载（{detail}）；请先关闭占用进程，或加 --lazy 强行懒卸载",
            mountpoint.display()
        );
    }
    let hint = if scan.skipped_unreadable {
        "可能有读不到的进程（别的用户或权限）"
    } else {
        "可能有读不到的进程（别的用户或权限）或尚未释放的内核引用"
    };
    if why.is_empty() {
        format!(
            "挂载点 {} 正被占用，未卸载（{hint}）；请先关闭占用进程，或加 --lazy 强行懒卸载",
            mountpoint.display()
        )
    } else {
        format!(
            "挂载点 {} 正被占用，未卸载（{hint}；{why}）；请先关闭占用进程，或加 --lazy 强行懒卸载",
            mountpoint.display()
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_line_parses_hex_dev_and_unescapes_octal_path() {
        let line = b"7f00-7f01 r--p 00000000 00:2f 123   /tmp/mp/a\\040b\\012c.txt";
        let (dev, path) = parse_maps_line(line).unwrap();
        assert_eq!(dev, libc::makedev(0, 0x2f) as u64);
        let decoded = String::from_utf8(unescape_proc_octal(path.unwrap())).unwrap();
        assert_eq!(decoded, "/tmp/mp/a b\nc.txt");
        assert_eq!(display_relative(&decoded, "/tmp/mp"), "a b\nc.txt");
        // bind mount 等路径前缀不同时保留完整路径。
        assert_eq!(
            display_relative("/other/bind/f.txt", "/tmp/mp"),
            "/other/bind/f.txt"
        );
        // 文件名本身以 ` (deleted)` 结尾时不被错误截断。
        assert_eq!(
            display_relative("/tmp/mp/foo (deleted)", "/tmp/mp"),
            "foo (deleted)"
        );
    }

    #[test]
    fn empty_holders_message_mentions_unreadable_processes() {
        let msg = format_busy_message(
            Path::new("/tmp/mp"),
            &HolderScan {
                holders: Vec::new(),
                skipped_unreadable: true,
            },
            "Device or resource busy",
        );
        assert!(
            msg.contains("可能有读不到的进程（别的用户或权限）"),
            "{msg}"
        );
    }
}
