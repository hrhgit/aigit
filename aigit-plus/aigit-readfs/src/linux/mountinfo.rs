//! 读取 `/proc/self/mountinfo` 与带超时的断连（`ENOTCONN`）探测（M1、S15、M13）。

use crate::Result;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

/// 探测断连 `statfs` 的单次超时：防止任一被 `SIGSTOP` 冻结的挂载卡死全局 `clean`（M13）。
pub(crate) const STATFS_PROBE_TIMEOUT: Duration = Duration::from_millis(500);

/// `/proc/self/mountinfo` 里属于当前用户的一条 `fuse.aigit-readfs` 挂载记录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadfsMount {
    /// 内核挂载表第 1 列的唯一 `mount_id`（用于清理前复核，杜绝 S15 TOCTOU 误卸新挂）。
    pub kernel_mount_id: u64,
    pub mountpoint: PathBuf,
    /// FUSE 挂载源名（新版含 `aigit-readfs.<layer_id>.<mount_id>`，用于身份核对）。
    pub fsname: String,
}

fn parse_mountpoints(info: &[u8]) -> impl Iterator<Item = PathBuf> + '_ {
    info.split(|&b| b == b'\n')
        .filter_map(|line| line.split(|&b| b == b' ').nth(4))
        .map(|field| super::path_from_bytes(&unescape(field)))
}

/// `/proc/self/mountinfo` 里属于当前用户的全部 `fuse.aigit-readfs` 挂载。
pub(crate) fn parse_readfs_mounts(info: &[u8], uid: u32) -> Vec<ReadfsMount> {
    let want_uid = format!("user_id={uid}");
    let mut out = Vec::new();
    for line in info.split(|&b| b == b'\n') {
        if line.is_empty() {
            continue;
        }
        let fields: Vec<&[u8]> = line.split(|&b| b == b' ').collect();
        let (Some(id_f), Some(mp)) = (fields.first(), fields.get(4)) else {
            continue;
        };
        let Ok(kernel_mount_id) = std::str::from_utf8(id_f).unwrap_or_default().parse::<u64>()
        else {
            continue;
        };
        let Some(sep) = fields.iter().skip(6).position(|f| *f == b"-") else {
            continue;
        };
        let sep = sep + 6;
        if fields.get(sep + 1) != Some(&b"fuse.aigit-readfs".as_slice()) {
            continue;
        }
        if let Some(opts) = fields.get(sep + 3) {
            let mut uid_opt = opts
                .split(|&b| b == b',')
                .filter(|o| o.starts_with(b"user_id="));
            if let Some(found) = uid_opt.next()
                && found != want_uid.as_bytes()
            {
                continue;
            }
        }
        let fsname = fields
            .get(sep + 2)
            .map(|b| String::from_utf8_lossy(&unescape(b)).into_owned())
            .unwrap_or_default();
        out.push(ReadfsMount {
            kernel_mount_id,
            mountpoint: super::path_from_bytes(&unescape(mp)),
            fsname,
        });
    }
    out.sort_by(|a, b| {
        a.mountpoint
            .cmp(&b.mountpoint)
            .then_with(|| a.kernel_mount_id.cmp(&b.kernel_mount_id))
    });
    out
}

/// 读当前用户在 `/proc/self/mountinfo` 中的全部 `fuse.aigit-readfs` 挂载（单次读完）。
pub fn read_readfs_mounts() -> Result<Vec<ReadfsMount>> {
    let info = std::fs::read("/proc/self/mountinfo")
        .map_err(|e| crate::slots::io_error(Path::new("/proc/self/mountinfo"), e))?;
    // SAFETY: geteuid 不会失败，也不碰内存。
    let uid = unsafe { libc::geteuid() };
    Ok(parse_readfs_mounts(&info, uid))
}

/// 查挂载点 `mountpoint` 上当前挂着的最后一条（最上层）本用户 `fuse.aigit-readfs` 记录。
pub fn find_readfs_mount(mountpoint: &Path) -> Result<Option<ReadfsMount>> {
    Ok(read_readfs_mounts()?
        .into_iter()
        .rfind(|m| m.mountpoint == mountpoint))
}

/// `/proc/self/mountinfo` 里有没有挂在 `mountpoint` 上的（任何文件系统类型）。
pub fn is_mounted(mountpoint: &Path) -> Result<bool> {
    let info = std::fs::read("/proc/self/mountinfo")
        .map_err(|e| crate::slots::io_error(Path::new("/proc/self/mountinfo"), e))?;
    Ok(parse_mountpoints(&info).any(|p| p == mountpoint))
}

/// 用 `statfs` 探测断连（`ENOTCONN`）：绕开 60 秒属性缓存，且带超时保护（M13）。
/// 若在超时内无响应（如守护被 `SIGSTOP` 冻结），保守返回 `false`（不当成死挂载，不卡死调用方）。
pub fn is_enotconn_timeout(path: &Path) -> bool {
    let Ok(c) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    let (tx, rx) = mpsc::channel();
    let _ = std::thread::Builder::new()
        .name("readfs-probe".into())
        .spawn(move || {
            let mut buf: libc::statfs = unsafe { std::mem::zeroed() };
            // SAFETY: `c` 是以 0 结尾的有效 C 字符串，`buf` 可写。
            let rc = unsafe { libc::statfs(c.as_ptr(), &mut buf) };
            let dead =
                rc != 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ENOTCONN);
            let _ = tx.send(dead);
        });
    rx.recv_timeout(STATFS_PROBE_TIMEOUT).unwrap_or(false)
}

/// `mountpoint` 是不是一个已断连（进程被强杀、`ENOTCONN`）的 `aigit-readfs` 残留挂载。
pub fn is_dead_readfs_mount(mountpoint: &Path) -> Result<bool> {
    Ok(find_readfs_mount(mountpoint)?.is_some() && is_enotconn_timeout(mountpoint))
}

/// mountinfo 把空格等写成 `\040` 这样的八进制。
fn unescape(field: &[u8]) -> Vec<u8> {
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
    fn mountinfo_escapes_and_filtering() {
        assert_eq!(unescape(br"/tmp/a\040b"), b"/tmp/a b");
        assert_eq!(unescape(br"/tmp/x\\y"), br"/tmp/x\\y");
        assert_eq!(unescape(b"/plain"), b"/plain");

        let sample = b"1 0 0:1 / /tmp/base/dir-1 rw - fuse.aigit-readfs aigit-readfs rw\n\
                       2 0 0:2 / /tmp/base/dir\\0402 rw - fuse.aigit-readfs aigit-readfs rw\n\
                       3 0 0:3 / /tmp/base/dir-1/nested rw - fuse.aigit-readfs aigit-readfs rw\n\
                       4 0 0:4 / /tmp/other/dir-3 rw - fuse.aigit-readfs aigit-readfs rw\n";
        let base = Path::new("/tmp/base");
        let under: Vec<PathBuf> = parse_mountpoints(sample)
            .filter(|p| p.parent() == Some(base))
            .collect();
        assert_eq!(
            under,
            vec![
                PathBuf::from("/tmp/base/dir-1"),
                PathBuf::from("/tmp/base/dir 2")
            ]
        );

        let mixed = b"11 0 0:1 / /work/w1 rw shared:1 - fuse.aigit-readfs aigit-readfs.aaa.bbb rw,user_id=1000,group_id=1000\n\
                      22 0 0:2 / /work/w2 rw - fuse.aigit-readfs aigit-readfs rw,user_id=2000\n\
                      33 0 0:3 / /work/ext rw - ext4 /dev/sda1 rw\n\
                      44 0 0:4 / /work/w\\0403 rw master:2 shared:3 - fuse.aigit-readfs aigit-readfs.ccc.ddd rw,user_id=1000\n";
        let parsed = parse_readfs_mounts(mixed, 1000);
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].kernel_mount_id, 44);
        assert_eq!(parsed[0].mountpoint, PathBuf::from("/work/w 3"));
        assert_eq!(parsed[0].fsname, "aigit-readfs.ccc.ddd");
        assert_eq!(parsed[1].kernel_mount_id, 11);
        assert_eq!(parsed[1].mountpoint, PathBuf::from("/work/w1"));
        assert_eq!(parsed[1].fsname, "aigit-readfs.aaa.bbb");
    }
}
