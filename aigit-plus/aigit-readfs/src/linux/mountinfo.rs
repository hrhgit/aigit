//! 读取 `/proc/self/mountinfo` 快照与复用探活线程的断连（`ENOTCONN`）探测（M1、S15、M13、C9）。

use crate::{Result, timeouts};
use std::ffi::CString;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, mpsc};

/// `/proc/self/mountinfo` 里属于当前用户的一条 `fuse.aigit-readfs` 挂载记录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadfsMount {
    /// 内核挂载表第 1 列的唯一 `mount_id`（用于清理前复核，杜绝 S15 TOCTOU 误卸新挂）。
    pub kernel_mount_id: u64,
    /// 该挂载点对应的设备号（`st_dev`，由第 3 列 `major:minor` 算出）。
    pub dev: u64,
    pub mountpoint: PathBuf,
    /// FUSE 挂载源名（新版含 `aigit-readfs.<layer_id>.<mount_id>`，用于身份核对）。
    pub fsname: String,
}

#[derive(Debug, Clone)]
struct MountEntry {
    kernel_mount_id: u64,
    dev: u64,
    mountpoint: PathBuf,
    is_readfs: bool,
    fsname: String,
    user_id: Option<u32>,
}

/// 一次完整读取 `/proc/self/mountinfo` 得到的只读快照，供单次操作往下传递复用（C9）。
#[derive(Debug, Clone)]
pub struct MountTable {
    entries: Vec<MountEntry>,
    uid: u32,
}

impl MountTable {
    /// 读取 `/proc/self/mountinfo`；读失败直接向上报错，不静默猜成已挂或未挂（C2）。
    pub fn read() -> Result<Self> {
        let info = std::fs::read("/proc/self/mountinfo")
            .map_err(|e| crate::slots::io_error(Path::new("/proc/self/mountinfo"), e))?;
        let uid = super::security::current_uid();
        Ok(Self::parse(&info, uid))
    }

    pub(crate) fn parse(info: &[u8], uid: u32) -> Self {
        let mut entries = Vec::new();
        for line in info.split(|&b| b == b'\n') {
            if let Some(entry) = parse_line(line) {
                entries.push(entry);
            }
        }
        Self { entries, uid }
    }

    /// `mountpoint` 上是否挂着任何文件系统。
    pub fn is_mounted(&self, mountpoint: &Path) -> bool {
        self.entries.iter().any(|e| e.mountpoint == mountpoint)
    }

    /// 挂载点最上层挂载的设备号 `st_dev`。
    pub fn dev_at(&self, mountpoint: &Path) -> Option<u64> {
        self.entries
            .iter()
            .rfind(|e| e.mountpoint == mountpoint)
            .map(|e| e.dev)
    }

    /// 挂载点最上层的本用户 `fuse.aigit-readfs` 记录。
    pub fn find_readfs(&self, mountpoint: &Path) -> Option<ReadfsMount> {
        self.entries
            .iter()
            .rfind(|e| e.mountpoint == mountpoint && e.is_owned_readfs(self.uid))
            .map(MountEntry::to_readfs)
    }

    /// 当前用户全部 `fuse.aigit-readfs` 挂载（按挂载点与 `kernel_mount_id` 排序）。
    pub fn readfs_mounts(&self) -> Vec<ReadfsMount> {
        let mut out: Vec<ReadfsMount> = self
            .entries
            .iter()
            .filter(|e| e.is_owned_readfs(self.uid))
            .map(MountEntry::to_readfs)
            .collect();
        out.sort_by(|a, b| {
            a.mountpoint
                .cmp(&b.mountpoint)
                .then_with(|| a.kernel_mount_id.cmp(&b.kernel_mount_id))
        });
        out
    }

    /// 核对指定 `mountpoint` 上是否挂着 `fsname` 精确匹配的本用户 `aigit-readfs` 挂载（C1）。
    #[allow(dead_code)]
    pub fn has_live_mount(&self, mountpoint: &Path, fsname: &str) -> bool {
        self.entries.iter().any(|e| {
            e.mountpoint == mountpoint && e.is_owned_readfs(self.uid) && e.fsname == fsname
        })
    }

    /// 按精确 `fsname` 查找本用户活着的 `fuse.aigit-readfs` 挂载。
    #[allow(dead_code)]
    pub fn find_by_fsname(&self, fsname: &str) -> Option<ReadfsMount> {
        self.entries
            .iter()
            .rfind(|e| e.is_owned_readfs(self.uid) && e.fsname == fsname)
            .map(MountEntry::to_readfs)
    }
}

impl MountEntry {
    fn is_owned_readfs(&self, uid: u32) -> bool {
        self.is_readfs && self.user_id.is_none_or(|u| u == uid)
    }

    fn to_readfs(&self) -> ReadfsMount {
        ReadfsMount {
            kernel_mount_id: self.kernel_mount_id,
            dev: self.dev,
            mountpoint: self.mountpoint.clone(),
            fsname: self.fsname.clone(),
        }
    }
}

fn parse_line(line: &[u8]) -> Option<MountEntry> {
    if line.is_empty() {
        return None;
    }
    let fields: Vec<&[u8]> = line.split(|&b| b == b' ').collect();
    let id_f = *fields.first()?;
    let dev_f = *fields.get(2)?;
    let mp_f = *fields.get(4)?;
    let kernel_mount_id = std::str::from_utf8(id_f).ok()?.parse::<u64>().ok()?;
    let dev = parse_decimal_dev(dev_f).unwrap_or(0);
    let sep = fields.iter().skip(6).position(|f| *f == b"-")? + 6;
    let fstype = fields.get(sep + 1).copied().unwrap_or_default();
    let is_readfs = fstype == b"fuse.aigit-readfs";
    let fsname = fields
        .get(sep + 2)
        .map(|b| String::from_utf8_lossy(&unescape_proc_octal(b)).into_owned())
        .unwrap_or_default();
    let user_id = fields.get(sep + 3).and_then(|opts| {
        opts.split(|&b| b == b',')
            .find_map(|o| o.strip_prefix(b"user_id="))
            .and_then(|v| std::str::from_utf8(v).ok())
            .and_then(|s| s.parse::<u32>().ok())
    });
    Some(MountEntry {
        kernel_mount_id,
        dev,
        mountpoint: super::path_from_bytes(&unescape_proc_octal(mp_f)),
        is_readfs,
        fsname,
        user_id,
    })
}

fn parse_decimal_dev(field: &[u8]) -> Option<u64> {
    let s = std::str::from_utf8(field).ok()?;
    let (maj, min) = s.split_once(':')?;
    let major: u32 = maj.parse().ok()?;
    let minor: u32 = min.parse().ok()?;
    Some(libc::makedev(major, minor) as u64)
}

/// 读当前用户在 `/proc/self/mountinfo` 中的全部 `fuse.aigit-readfs` 挂载（单次读完）。
pub fn read_readfs_mounts() -> Result<Vec<ReadfsMount>> {
    Ok(MountTable::read()?.readfs_mounts())
}

/// 查挂载点 `mountpoint` 上当前挂着的最后一条（最上层）本用户 `fuse.aigit-readfs` 记录。
pub fn find_readfs_mount(mountpoint: &Path) -> Result<Option<ReadfsMount>> {
    Ok(MountTable::read()?.find_readfs(mountpoint))
}

/// `/proc/self/mountinfo` 里有没有挂在 `mountpoint` 上的（任何文件系统类型）。
pub fn is_mounted(mountpoint: &Path) -> Result<bool> {
    Ok(MountTable::read()?.is_mounted(mountpoint))
}

/// 复用单个常驻探活线程执行 `statfs`，避免每次探测都起新线程；
/// 仅当遇冻结挂载超时后丢弃卡住的线程并按需重建（C9 / M13）。
struct ProbeWorker {
    req_tx: mpsc::Sender<(CString, mpsc::Sender<bool>)>,
}

impl ProbeWorker {
    fn spawn() -> Option<Self> {
        let (req_tx, req_rx) = mpsc::channel::<(CString, mpsc::Sender<bool>)>();
        std::thread::Builder::new()
            .name("readfs-probe".into())
            .spawn(move || {
                while let Ok((c, rep_tx)) = req_rx.recv() {
                    let mut buf: libc::statfs = unsafe { std::mem::zeroed() };
                    // SAFETY: `c` 是有效 C 字符串，`buf` 可写。
                    let rc = unsafe { libc::statfs(c.as_ptr(), &mut buf) };
                    let dead = rc != 0
                        && std::io::Error::last_os_error().raw_os_error() == Some(libc::ENOTCONN);
                    let _ = rep_tx.send(dead);
                }
            })
            .ok()?;
        Some(Self { req_tx })
    }
}

static PROBE_WORKER: Mutex<Option<ProbeWorker>> = Mutex::new(None);

/// 用 `statfs` 探测断连（`ENOTCONN`）：绕开 60 秒属性缓存，且带超时保护（M13）。
/// 若在超时内无响应（如守护被 `SIGSTOP` 冻结），保守返回 `false`（不当成死挂载，不卡死调用方）。
pub fn is_enotconn_timeout(path: &Path) -> bool {
    let Ok(c) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    let mut slot = PROBE_WORKER.lock().unwrap_or_else(|e| e.into_inner());
    let (rep_tx, rep_rx) = mpsc::channel();
    let sent = if let Some(worker) = slot.as_ref() {
        worker.req_tx.send((c.clone(), rep_tx.clone())).is_ok()
    } else {
        false
    };
    if !sent {
        *slot = ProbeWorker::spawn();
        let Some(worker) = slot.as_ref() else {
            return false;
        };
        if worker.req_tx.send((c, rep_tx)).is_err() {
            *slot = None;
            return false;
        }
    }
    match rep_rx.recv_timeout(timeouts::STATFS_PROBE) {
        Ok(dead) => dead,
        Err(_) => {
            // 线程被冻结挂载卡住或已断开：丢掉引用，下次探测按需重建。
            *slot = None;
            false
        }
    }
}

/// `mountpoint` 是不是一个已断连（进程被强杀、`ENOTCONN`）的 `aigit-readfs` 残留挂载。
pub fn is_dead_readfs_mount(mountpoint: &Path) -> Result<bool> {
    Ok(find_readfs_mount(mountpoint)?.is_some() && is_enotconn_timeout(mountpoint))
}

/// 反解内核 `/proc` 路径里的八进制转义（如 `\040`、`\012`、`\134`）；供 `mountinfo` 与 `maps` 共用。
pub(super) fn unescape_proc_octal(field: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(field.len());
    let mut i = 0;
    while i < field.len() {
        let oct = field
            .get(i + 1..i + 4)
            .filter(|d| d.iter().all(|c| (b'0'..=b'7').contains(c)));
        match (field[i], oct) {
            (b'\\', Some(d)) => {
                out.push(
                    d.iter()
                        .fold(0u8, |acc, c| acc.wrapping_mul(8) + (c - b'0')),
                );
                i += 4;
            }
            (b, _) => {
                out.push(b);
                i += 1;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mountinfo_escapes_dev_and_filtering() {
        assert_eq!(unescape_proc_octal(br"/tmp/a\040b"), b"/tmp/a b");
        assert_eq!(unescape_proc_octal(br"/tmp/a\012b"), b"/tmp/a\nb");
        assert_eq!(unescape_proc_octal(br"/tmp/x\\y"), br"/tmp/x\\y");
        assert_eq!(unescape_proc_octal(b"/plain"), b"/plain");

        let sample = b"11 0 0:41 / /work/w1 rw shared:1 - fuse.aigit-readfs aigit-readfs.aaa.bbb rw,user_id=1000,group_id=1000\n\
                       22 0 0:42 / /work/w2 rw - fuse.aigit-readfs aigit-readfs rw,user_id=2000\n\
                       33 0 8:48 / /work/ext rw - ext4 /dev/sda1 rw\n\
                       44 0 0:44 / /work/w\\0403 rw master:2 shared:3 - fuse.aigit-readfs aigit-readfs.ccc.ddd rw,user_id=1000\n";
        let table = MountTable::parse(sample, 1000);
        assert!(table.is_mounted(Path::new("/work/ext")));
        assert_eq!(
            table.dev_at(Path::new("/work/ext")),
            Some(libc::makedev(8, 48) as u64)
        );
        assert!(table.has_live_mount(Path::new("/work/w1"), "aigit-readfs.aaa.bbb"));
        assert!(!table.has_live_mount(Path::new("/work/w1"), "aigit-readfs.aaa.other"));
        assert!(!table.has_live_mount(Path::new("/work/w2"), "aigit-readfs"));

        let parsed = table.readfs_mounts();
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].kernel_mount_id, 44);
        assert_eq!(parsed[0].dev, libc::makedev(0, 44) as u64);
        assert_eq!(parsed[0].mountpoint, PathBuf::from("/work/w 3"));
        assert_eq!(parsed[0].fsname, "aigit-readfs.ccc.ddd");
        assert_eq!(parsed[1].kernel_mount_id, 11);
        assert_eq!(parsed[1].mountpoint, PathBuf::from("/work/w1"));
    }
}
