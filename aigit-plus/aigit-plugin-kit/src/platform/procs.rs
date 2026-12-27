//! 进程表快照与 WSL 检测（由 `platform/mod.rs` 导出）。
//!
//! 轻量探测只用于状态与事件。决定文件是否在用时，应以当次快照为准。

use std::path::{Path, PathBuf};

/// 进程表中的单条进程信息。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ProcessInfo {
    pub pid: u32,
    pub ppid: u32,
    /// 启动时间（Unix 秒）。
    pub start_time: i64,
    /// 程序文件路径。
    pub exe: Option<PathBuf>,
    /// 当前工作目录。
    pub cwd: Option<PathBuf>,
    /// 打开的文件及映射进来的文件路径（已去重）。
    pub open_files: Vec<PathBuf>,
    /// Linux 可执行文件已经没有任何目录链接。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub exe_unlinked: bool,
    /// Linux 打开或映射路径存在失效引用或真实删除后缀时，给出仍可能占用的路径。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live_open_files: Option<Vec<PathBuf>>,
}

impl ProcessInfo {
    pub fn files_in_use(&self) -> impl Iterator<Item = &Path> {
        self.exe
            .iter()
            .filter(|_| !self.exe_unlinked)
            .chain(self.live_open_files.as_ref().unwrap_or(&self.open_files))
            .map(PathBuf::as_path)
    }
}

/// 当前账号进程的一次快照。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ProcessTable {
    pub procs: Vec<ProcessInfo>,
    /// 当前账号中未能完整读取的进程数。
    pub skipped: usize,
}

/// 进程占用信息不可用的原因。权限不足和系统未实现需要不同的处理。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcessIssue {
    Unsupported,
    PermissionDenied,
    Partial,
    Unavailable,
}

impl From<std::io::Error> for ProcessIssue {
    fn from(error: std::io::Error) -> Self {
        match error.kind() {
            std::io::ErrorKind::Unsupported => Self::Unsupported,
            std::io::ErrorKind::PermissionDenied => Self::PermissionDenied,
            _ => Self::Unavailable,
        }
    }
}

impl ProcessIssue {
    pub fn code(self) -> &'static str {
        match self {
            Self::Unsupported => "unsupported",
            Self::PermissionDenied => "permission_denied",
            Self::Partial => "partial",
            Self::Unavailable => "unavailable",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::Unsupported => "当前平台尚未实现进程占用检查",
            Self::PermissionDenied => "系统拒绝读取进程信息，请检查当前运行环境的权限",
            Self::Partial => "当前账号的进程信息读取不完整",
            Self::Unavailable => "当前无法读取进程信息",
        }
    }
}

/// 不枚举进程，也不保证之后一定能取得完整快照。
pub fn probe_process_table() -> Result<(), ProcessIssue> {
    imp::probe().map_err(Into::into)
}

pub fn supports_process_table() -> bool {
    probe_process_table().is_ok()
}

/// 空表或看不到自身不能证明没有人使用目录。
pub fn read_process_table() -> Result<ProcessTable, ProcessIssue> {
    let table = imp::snapshot()?;
    if !table.procs.iter().any(|p| p.pid == std::process::id()) {
        return Err(ProcessIssue::Unavailable);
    }
    Ok(table)
}

/// Read the process table for a selected account. This is available only on macOS and is
/// intended for the platform helper after an explicit administrator authorization prompt.
pub fn read_process_table_for_uid(uid: u32) -> Result<ProcessTable, ProcessIssue> {
    #[cfg(target_os = "macos")]
    {
        imp::snapshot_for_uid(uid).map_err(Into::into)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = uid;
        Err(ProcessIssue::Unsupported)
    }
}

/// 读取完整的当前账号进程表；信息不全时返回 `Partial`。
pub fn complete_process_table() -> Result<ProcessTable, ProcessIssue> {
    let table = read_process_table()?;
    if table.skipped == 0 {
        Ok(table)
    } else {
        Err(ProcessIssue::Partial)
    }
}

/// 仅供无需区分失败原因的只读调用者。
pub fn list_processes() -> Option<ProcessTable> {
    complete_process_table().ok()
}

/// 当前是否运行在 WSL 环境里（Linux 上检查 `/proc/version` 是否含 `microsoft`）。
pub fn is_wsl() -> bool {
    imp::is_wsl()
}

/// 纯函数：判断 `/proc/version` 文本是否表明运行在 WSL。
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn is_wsl_version(text: &str) -> bool {
    text.to_ascii_lowercase().contains("microsoft")
}

/// 从 `/proc/stat` 提取 `btime`（系统启动的 Unix 秒数）。
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn parse_proc_btime(content: &str) -> Option<u64> {
    for line in content.lines() {
        if let Some(rest) = line.strip_prefix("btime ") {
            return rest.trim().parse::<u64>().ok();
        }
    }
    None
}

/// 从 `/proc/<pid>/stat` 提取 `(state, ppid, starttime_ticks)`。
/// 进程名 `comm` 允许含空格和 `)`，因此以最后一个 `)` 分隔。
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn parse_proc_stat(content: &str) -> Option<(char, u32, u64)> {
    let (_, after_comm) = content.rsplit_once(')')?;
    let mut fields = after_comm.split_whitespace();
    let state = fields.next()?.chars().next()?;
    let ppid = fields.next()?.parse::<u32>().ok()?;
    // 字段 3 为 state（索引 0）、字段 4 为 ppid（索引 1），字段 22 为 starttime（索引 19）。
    // 已经消耗了索引 0 与 1，再跳过 17 项拿到索引 19。
    let starttime = fields.nth(17)?.parse::<u64>().ok()?;
    Some((state, ppid, starttime))
}

#[cfg(target_os = "linux")]
fn maps_line_path(line: &str) -> Option<&str> {
    let mut rest = line;
    for _ in 0..5 {
        rest = rest.trim_start_matches([' ', '\t']);
        let end = rest.find([' ', '\t'])?;
        rest = &rest[end..];
    }
    let path = rest.trim_start_matches([' ', '\t']);
    (!path.is_empty()).then_some(path)
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn strip_deleted_suffix(path: PathBuf) -> PathBuf {
    let Some(s) = path.to_str() else {
        return path;
    };
    match s.strip_suffix(" (deleted)") {
        Some(clean) if !clean.is_empty() => PathBuf::from(clean),
        _ => path,
    }
}

#[cfg(target_os = "linux")]
mod imp {
    use super::{
        ProcessInfo, ProcessTable, is_wsl_version, maps_line_path, parse_proc_btime,
        parse_proc_stat, strip_deleted_suffix,
    };
    use std::collections::HashMap;
    use std::fs;
    use std::io::{self, ErrorKind};
    use std::os::unix::{ffi::OsStrExt, fs::MetadataExt};
    use std::path::{Path, PathBuf};
    use std::sync::OnceLock;

    pub(super) fn probe() -> io::Result<()> {
        boot_time_and_ticks()?;
        fs::read_dir("/proc")?;
        Ok(())
    }

    pub(super) fn is_wsl() -> bool {
        fs::read_to_string("/proc/version")
            .ok()
            .is_some_and(|s| is_wsl_version(&s))
    }

    fn boot_time_and_ticks() -> io::Result<(u64, u64)> {
        static INFO: OnceLock<(u64, u64)> = OnceLock::new();
        if let Some(info) = INFO.get() {
            return Ok(*info);
        }
        let stat = fs::read_to_string("/proc/stat")?;
        let btime = parse_proc_btime(&stat).ok_or(ErrorKind::InvalidData)?;
        // SAFETY: sysconf reads a kernel constant.
        let hz = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
        if hz <= 0 {
            return Err(ErrorKind::InvalidData.into());
        }
        Ok(*INFO.get_or_init(|| (btime, hz as u64)))
    }

    fn is_gone(err: &io::Error) -> bool {
        err.kind() == ErrorKind::NotFound || err.raw_os_error() == Some(libc::ESRCH)
    }

    fn is_denied(err: &io::Error) -> bool {
        err.kind() == ErrorKind::PermissionDenied
            || matches!(err.raw_os_error(), Some(libc::EACCES | libc::EPERM))
    }

    fn is_current_user_process(pid: u32) -> io::Result<bool> {
        let metadata = fs::metadata(format!("/proc/{pid}"))?;
        // SAFETY: geteuid has no preconditions and reads the current process's effective UID.
        Ok(metadata.uid() == unsafe { libc::geteuid() })
    }

    enum ReadOutcome<T> {
        Ok(T),
        Denied,
        Gone,
    }

    fn read_link_path(path: &Path) -> ReadOutcome<Option<PathBuf>> {
        match fs::read_link(path) {
            Ok(target) => ReadOutcome::Ok(Some(target)),
            Err(e) if is_denied(&e) => ReadOutcome::Denied,
            Err(e) if is_gone(&e) => ReadOutcome::Ok(None),
            Err(_) => ReadOutcome::Denied,
        }
    }

    #[derive(Debug, PartialEq, Eq)]
    pub(super) enum Reference {
        Live,
        Unlinked,
        Literal(PathBuf),
    }

    // 普通链接只读路径。只有内核可能追加删除后缀时才问链接数。
    fn link_reference(path: &Path, target: PathBuf) -> (PathBuf, Reference) {
        if !target.as_os_str().as_bytes().ends_with(b" (deleted)") {
            return (target, Reference::Live);
        }
        let status = if fs::metadata(path).is_ok_and(|meta| meta.nlink() == 0) {
            Reference::Unlinked
        } else {
            // 有硬链接的引用仍占用原缓存。无法核实时也保留原判断。
            Reference::Live
        };
        (strip_deleted_suffix(target), status)
    }

    pub(super) fn maps_reference(line: &str) -> Option<(PathBuf, Reference)> {
        let path = maps_line_path(line)?;
        if !path.starts_with('/') {
            return None;
        }
        let Some(stripped) = path.strip_suffix(" (deleted)") else {
            return Some((PathBuf::from(path), Reference::Live));
        };
        let mut fields = line.split_whitespace();
        let (major, minor) = fields.nth(3)?.split_once(':')?;
        let major = u64::from_str_radix(major, 16).ok()?;
        let minor = u64::from_str_radix(minor, 16).ok()?;
        let inode = fields.next()?.parse::<u64>().ok()?;
        let matches = |path: &str| match fs::metadata(path) {
            Ok(meta) => {
                meta.ino() == inode
                    && u64::from(libc::major(meta.dev())) == major
                    && u64::from(libc::minor(meta.dev())) == minor
            }
            Err(e) => !is_gone(&e),
        };
        let status = if matches(stripped) {
            Reference::Live
        } else if matches(path) {
            Reference::Literal(PathBuf::from(path))
        } else {
            Reference::Unlinked
        };
        Some((PathBuf::from(stripped), status))
    }

    fn add_reference(
        paths: &mut HashMap<PathBuf, bool>,
        legacy: PathBuf,
        status: Reference,
        literals: &mut Vec<PathBuf>,
    ) {
        let live = status == Reference::Live;
        paths
            .entry(legacy)
            .and_modify(|valid| *valid |= live)
            .or_insert(live);
        if let Reference::Literal(path) = status {
            literals.push(path);
        }
    }

    fn read_process(pid: u32, btime: u64, hz: u64) -> ReadOutcome<Option<ProcessInfo>> {
        let base = PathBuf::from(format!("/proc/{pid}"));
        let stat_text = match fs::read_to_string(base.join("stat")) {
            Ok(s) => s,
            Err(e) if is_denied(&e) => return ReadOutcome::Denied,
            Err(e) if is_gone(&e) => return ReadOutcome::Gone,
            Err(_) => return ReadOutcome::Denied,
        };
        let Some((state, ppid, start_ticks)) = parse_proc_stat(&stat_text) else {
            return ReadOutcome::Denied;
        };
        if matches!(state, 'Z' | 'X') {
            return ReadOutcome::Ok(None);
        }
        let start_time = i64::try_from(btime.saturating_add(start_ticks / hz)).unwrap_or(i64::MAX);

        let exe_link = base.join("exe");
        let (exe, exe_status) = match read_link_path(&exe_link) {
            ReadOutcome::Ok(Some(target)) => {
                let (legacy, live) = link_reference(&exe_link, target);
                (Some(legacy), live)
            }
            ReadOutcome::Ok(None) => (None, Reference::Live),
            ReadOutcome::Denied => return ReadOutcome::Denied,
            ReadOutcome::Gone => return ReadOutcome::Gone,
        };
        let cwd = match read_link_path(&base.join("cwd")) {
            ReadOutcome::Ok(p) => p,
            ReadOutcome::Denied => return ReadOutcome::Denied,
            ReadOutcome::Gone => return ReadOutcome::Gone,
        };

        let cwd = cwd.map(strip_deleted_suffix);
        let mut open_set = HashMap::new();
        let mut extra = Vec::new();
        let fd_entries = match fs::read_dir(base.join("fd")) {
            Ok(rd) => rd,
            Err(e) if is_denied(&e) => return ReadOutcome::Denied,
            Err(e) if is_gone(&e) => return ReadOutcome::Gone,
            Err(_) => return ReadOutcome::Denied,
        };
        for entry in fd_entries {
            let entry = match entry {
                Ok(entry) => entry,
                Err(e) if is_gone(&e) => return ReadOutcome::Gone,
                Err(_) => return ReadOutcome::Denied,
            };
            let fd = entry.path();
            match fs::read_link(&fd) {
                Ok(target) if target.is_absolute() => {
                    let (legacy, live) = link_reference(&fd, target);
                    add_reference(&mut open_set, legacy, live, &mut extra);
                }
                Ok(_) => {}
                Err(e) if is_gone(&e) => {}
                Err(_) => return ReadOutcome::Denied,
            }
        }

        match fs::read_to_string(base.join("maps")) {
            Ok(maps) => {
                for (legacy, live) in maps.lines().filter_map(maps_reference) {
                    add_reference(&mut open_set, legacy, live, &mut extra);
                }
            }
            Err(e) if is_denied(&e) => return ReadOutcome::Denied,
            Err(e) if is_gone(&e) => return ReadOutcome::Gone,
            Err(_) => return ReadOutcome::Denied,
        }

        let live_open_files = (!extra.is_empty() || open_set.values().any(|v| !v)).then(|| {
            extra.extend(
                open_set
                    .iter()
                    .filter(|(_, live)| **live)
                    .map(|(path, _)| path.clone()),
            );
            extra.sort();
            extra.dedup();
            extra
        });
        let mut open_files: Vec<PathBuf> = open_set.into_keys().collect();
        open_files.sort();
        ReadOutcome::Ok(Some(ProcessInfo {
            pid,
            ppid,
            start_time,
            exe,
            cwd,
            open_files,
            exe_unlinked: exe_status == Reference::Unlinked,
            live_open_files,
        }))
    }

    pub(super) fn snapshot() -> io::Result<ProcessTable> {
        let (btime, hz) = boot_time_and_ticks()?;
        let entries = fs::read_dir("/proc")?;
        let mut procs = Vec::new();
        let mut skipped = 0usize;
        for entry in entries {
            let name = entry?.file_name();
            let Some(pid) = name.to_str().and_then(|s| s.parse::<u32>().ok()) else {
                continue;
            };
            match is_current_user_process(pid) {
                Ok(true) => {}
                Ok(false) => continue,
                Err(e) if is_gone(&e) => continue,
                Err(e) if is_denied(&e) => {
                    skipped += 1;
                    continue;
                }
                Err(_) => {
                    skipped += 1;
                    continue;
                }
            }
            match read_process(pid, btime, hz) {
                ReadOutcome::Ok(Some(info)) => procs.push(info),
                ReadOutcome::Ok(None) | ReadOutcome::Gone => {}
                ReadOutcome::Denied => skipped += 1,
            }
        }
        Ok(ProcessTable { procs, skipped })
    }
}

#[cfg(target_os = "macos")]
#[path = "procs_macos.rs"]
mod imp;

#[cfg(target_os = "macos")]
pub(super) use imp::group_finished;

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
mod imp {
    use super::ProcessTable;
    use std::io;

    pub(super) fn probe() -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }

    pub(super) fn snapshot() -> io::Result<ProcessTable> {
        Err(io::ErrorKind::Unsupported.into())
    }

    pub fn is_wsl() -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_proc_stat_handles_spaces_and_parens_in_comm() {
        let sample =
            "1234 (my (weird) proc) R 567 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 987654 999";
        assert_eq!(parse_proc_stat(sample), Some(('R', 567, 987654)));
    }

    #[test]
    fn parse_proc_btime_and_wsl_version_work() {
        assert_eq!(
            parse_proc_btime("cpu 1 2\nbtime 1700000000\n"),
            Some(1700000000)
        );
        assert_eq!(parse_proc_btime("cpu 1 2\n"), None);
        assert!(is_wsl_version(
            "Linux version 6.18.58.1-microsoft-standard-WSL2"
        ));
        assert!(is_wsl_version("Linux version 5.15.0-Microsoft"));
        assert!(!is_wsl_version("Linux version 6.8.0-generic"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn parse_proc_maps_extracts_file_paths_with_spaces_and_deleted() {
        let maps = "\
55aa-55bb r-xp 00000000 08:30 100 /usr/bin/my app
55bb-55cc rw-p 00000000 00:00 0   [heap]
7f00-7f01 r--p 00000000 08:30 200 /tmp/cache/libfoo.so (deleted)
7f01-7f02 rw-p 00000000 00:00 0
";
        assert_eq!(
            maps.lines()
                .filter_map(imp::maps_reference)
                .collect::<Vec<_>>(),
            vec![
                (PathBuf::from("/usr/bin/my app"), imp::Reference::Live),
                (
                    PathBuf::from("/tmp/cache/libfoo.so"),
                    imp::Reference::Unlinked
                ),
            ]
        );
    }
}

#[cfg(test)]
#[cfg(target_os = "linux")]
#[path = "procs_linux_tests.rs"]
mod linux_tests;
