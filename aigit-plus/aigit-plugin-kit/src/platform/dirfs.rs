//! 目录句柄相对的安全文件系统原语（当前仅 Linux 实现并实机验证）。
//!
//! 绝对路径从 `/` 起逐段以 `O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC` 打开并钉住目录描述符；
//! 后续扫描、加锁、原子写、不覆盖改名（`renameat2(RENAME_NOREPLACE)`）与删除（`unlinkat`）
//! 全部相对已钉住的目录句柄并仅接收单个 basename，不经路径重走祖先目录。
//!
//! 非 Linux 平台（macOS、Windows）尚未实机验证对应目录句柄原语：[`supports_pinned_dir_ops`]
//! 返回 `false`，全部构造与操作均明确返回 [`io::ErrorKind::Unsupported`]。

#[cfg(target_os = "linux")]
#[path = "dirfs_linux.rs"]
mod imp;

use super::FileIdentity;
use std::io::{self, ErrorKind};

/// 当前平台是否提供经过实机验证的目录句柄相对安全文件系统原语（当前仅 Linux）。
pub const fn supports_pinned_dir_ops() -> bool {
    cfg!(target_os = "linux")
}

/// 目录条目类型（不跟随符号链接）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EntryType {
    Dir,
    File,
    Symlink,
    Other,
}

/// 来自 `fstat` / `fstatat(..., AT_SYMLINK_NOFOLLOW)` 的元数据快照。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DirStat {
    pub kind: EntryType,
    pub dev: u64,
    pub ino: u64,
    pub nlink: u64,
    pub len: u64,
    pub disk_bytes: u64,
    pub mtime_secs: i64,
    pub mtime_nsec: i64,
    pub ctime_secs: i64,
    pub ctime_nsec: i64,
}

impl DirStat {
    pub fn identity(&self) -> FileIdentity {
        FileIdentity::new(self.dev, self.ino)
    }

    pub fn is_dir(&self) -> bool {
        self.kind == EntryType::Dir
    }
}

/// 某次 IO 错误是否表明路径组件为符号链接、非目录或非法单组件名。
pub fn is_symlink_or_not_dir_error(err: &io::Error) -> bool {
    #[cfg(unix)]
    if matches!(err.raw_os_error(), Some(libc::ELOOP | libc::ENOTDIR)) {
        return true;
    }
    matches!(
        err.kind(),
        ErrorKind::InvalidInput | ErrorKind::NotADirectory
    )
}

/// 已钉住的真实目录描述符。
#[derive(Debug)]
pub struct DirFd {
    #[cfg(target_os = "linux")]
    pub(super) fd: std::os::fd::OwnedFd,
    #[cfg(not(target_os = "linux"))]
    _unsupported: (),
}

/// 经 `O_PATH | O_NOFOLLOW | O_CLOEXEC` 钉住的单个条目句柄（保持内核 inode 引用，阻止改名前后 inode 复用）。
#[derive(Debug)]
pub struct PinnedNode {
    #[cfg(target_os = "linux")]
    pub(super) fd: std::os::fd::OwnedFd,
    #[cfg(not(target_os = "linux"))]
    _unsupported: (),
}

#[cfg(not(target_os = "linux"))]
mod imp {
    use super::{DirFd, DirStat, PinnedNode};
    use crate::fsutil::FileLock;
    use crate::platform::FileIdentity;
    use std::ffi::{OsStr, OsString};
    use std::fs::File;
    use std::io::{self, ErrorKind};
    use std::path::{Path, PathBuf};

    fn unsupported<T>() -> io::Result<T> {
        Err(io::Error::new(
            ErrorKind::Unsupported,
            "当前平台尚未提供经过实机验证的目录句柄安全文件系统原语（仅 Linux 支持）",
        ))
    }

    impl DirFd {
        pub fn open_absolute(_path: &Path) -> io::Result<(Self, Vec<FileIdentity>)> {
            unsupported()
        }

        pub fn open_parent_and_name(
            _path: &Path,
        ) -> io::Result<(Self, OsString, Vec<FileIdentity>)> {
            unsupported()
        }

        pub fn ensure_absolute(_path: &Path) -> io::Result<(Self, Vec<FileIdentity>)> {
            unsupported()
        }

        pub fn open_dir(&self, _name: &OsStr) -> io::Result<Self> {
            unsupported()
        }

        pub fn ensure_dir(&self, _name: &OsStr) -> io::Result<Self> {
            unsupported()
        }

        pub fn ensure_private_dir(&self, _name: &OsStr) -> io::Result<Self> {
            unsupported()
        }

        pub fn create_private_dir(&self, _name: &OsStr) -> io::Result<Self> {
            unsupported()
        }

        pub fn try_clone(&self) -> io::Result<Self> {
            unsupported()
        }

        pub fn stat(&self) -> io::Result<DirStat> {
            unsupported()
        }

        pub fn stat_entry(&self, _name: &OsStr) -> io::Result<DirStat> {
            unsupported()
        }

        pub fn read_link(&self, _name: &OsStr) -> io::Result<PathBuf> {
            unsupported()
        }

        pub fn read_entries(&self) -> io::Result<Vec<OsString>> {
            unsupported()
        }

        pub fn open_file_ro(&self, _name: &OsStr) -> io::Result<File> {
            unsupported()
        }

        pub fn pin_entry(&self, _name: &OsStr) -> io::Result<PinnedNode> {
            unsupported()
        }

        pub fn read_file(&self, _name: &OsStr) -> io::Result<Vec<u8>> {
            unsupported()
        }

        pub fn write_file_atomic(
            &self,
            _name: &OsStr,
            _bytes: &[u8],
            _sync_file: bool,
        ) -> io::Result<()> {
            unsupported()
        }

        pub fn try_lock_file(&self, _name: &OsStr) -> io::Result<Option<FileLock>> {
            unsupported()
        }

        pub fn rename_noreplace(
            &self,
            _old_name: &OsStr,
            _new_dir: &Self,
            _new_name: &OsStr,
        ) -> io::Result<()> {
            unsupported()
        }

        pub fn unlink_file(&self, _name: &OsStr) -> io::Result<()> {
            unsupported()
        }

        pub fn unlink_dir(&self, _name: &OsStr) -> io::Result<()> {
            unsupported()
        }
    }

    impl PinnedNode {
        pub fn stat(&self) -> io::Result<DirStat> {
            unsupported()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(not(target_os = "linux"))]
    #[test]
    fn non_linux_reports_unsupported() {
        use std::path::Path;
        assert!(!supports_pinned_dir_ops());
        let err = DirFd::open_absolute(Path::new("/")).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::Unsupported);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_dirfd_pins_inodes_blocks_symlinks_and_noreplace_protects_all_types() {
        use std::ffi::OsStr;
        use std::fs;
        use std::os::unix::fs::symlink;
        use std::sync::atomic::{AtomicU64, Ordering};

        static SEQ: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "aigit-kit-dirfs-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let root = fs::canonicalize(&root).unwrap();

        assert!(supports_pinned_dir_ops());

        // 1. 逐段打开拒绝路径中任意软链接，且单组件名校验拒绝斜杠与 ..。
        let real = root.join("real");
        let link = root.join("link");
        fs::create_dir_all(real.join("sub")).unwrap();
        symlink(&real, &link).unwrap();
        assert!(is_symlink_or_not_dir_error(
            &DirFd::open_absolute(&link.join("sub")).unwrap_err()
        ));
        let (real_fd, _) = DirFd::open_absolute(&real).unwrap();
        assert!(real_fd.open_dir(OsStr::new("sub/child")).is_err());
        assert!(real_fd.open_dir(OsStr::new("..")).is_err());

        // 2. renameat2(RENAME_NOREPLACE) 不覆盖普通文件、软链接（含悬空）、空目录与非空目录。
        let src_dir = root.join("src");
        let dst_dir = root.join("dst");
        fs::create_dir_all(src_dir.join("payload")).unwrap();
        fs::write(src_dir.join("payload/data.txt"), b"payload").unwrap();
        fs::create_dir_all(&dst_dir).unwrap();
        fs::write(dst_dir.join("file_hit"), b"keep-file").unwrap();
        symlink(root.join("nowhere"), dst_dir.join("link_hit")).unwrap();
        fs::create_dir(dst_dir.join("empty_dir_hit")).unwrap();
        fs::create_dir_all(dst_dir.join("full_dir_hit/inner")).unwrap();

        let (src_fd, _) = DirFd::open_absolute(&src_dir).unwrap();
        let (dst_fd, _) = DirFd::open_absolute(&dst_dir).unwrap();
        for blocked in ["file_hit", "link_hit", "empty_dir_hit", "full_dir_hit"] {
            let err = src_fd
                .rename_noreplace(OsStr::new("payload"), &dst_fd, OsStr::new(blocked))
                .unwrap_err();
            assert_eq!(err.kind(), ErrorKind::AlreadyExists, "{blocked}: {err}");
        }
        assert!(src_dir.join("payload/data.txt").is_file());
        assert_eq!(fs::read(dst_dir.join("file_hit")).unwrap(), b"keep-file");
        assert!(
            dst_dir
                .join("link_hit")
                .symlink_metadata()
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert!(dst_dir.join("empty_dir_hit").is_dir());

        // 3. 钉住父目录句柄后把原路径换成指向外部的软链接，rename_noreplace 仍只操作原 inode。
        let wt = root.join("wt");
        let moved_wt = root.join("moved_wt");
        let outside = root.join("outside");
        fs::create_dir_all(wt.join("target")).unwrap();
        fs::write(wt.join("target/a.bin"), b"orig").unwrap();
        fs::create_dir_all(outside.join("target")).unwrap();
        fs::write(outside.join("target/precious.bin"), b"victim").unwrap();
        let (wt_fd, _) = DirFd::open_absolute(&wt).unwrap();
        fs::rename(&wt, &moved_wt).unwrap();
        symlink(&outside, &wt).unwrap();

        wt_fd
            .rename_noreplace(OsStr::new("target"), &dst_fd, OsStr::new("staged"))
            .unwrap();
        assert_eq!(
            fs::read(outside.join("target/precious.bin")).unwrap(),
            b"victim"
        );
        assert_eq!(fs::read(dst_dir.join("staged/a.bin")).unwrap(), b"orig");

        // 4. 钉住目录上的锁与原子写不受父目录被换成软链接影响。
        let disk = root.join("disk");
        let moved_disk = root.join("moved_disk");
        let (disk_fd, _) = DirFd::ensure_absolute(&disk).unwrap();
        let lock = disk_fd.try_lock_file(OsStr::new("lock")).unwrap().unwrap();
        assert!(disk_fd.try_lock_file(OsStr::new("lock")).unwrap().is_none());
        fs::rename(&disk, &moved_disk).unwrap();
        symlink(&outside, &disk).unwrap();
        disk_fd
            .write_file_atomic(OsStr::new("state.json"), b"{\"ok\":true}", true)
            .unwrap();
        assert!(!outside.join("state.json").exists());
        assert_eq!(
            disk_fd.read_file(OsStr::new("state.json")).unwrap(),
            b"{\"ok\":true}"
        );
        drop(lock);

        // 5. create_private_dir 创建 0700 独占目录且拒绝复用同名目录；pin_entry 阻止内核复用 inode。
        let priv_parent = disk_fd.ensure_private_dir(OsStr::new("qroot")).unwrap();
        let _q1 = priv_parent.create_private_dir(OsStr::new("slot1")).unwrap();
        assert_eq!(
            priv_parent
                .create_private_dir(OsStr::new("slot1"))
                .unwrap_err()
                .kind(),
            ErrorKind::AlreadyExists
        );
        let pin_file = root.join("pin-me.bin");
        fs::write(&pin_file, b"orig").unwrap();
        let (root_fd, _) = DirFd::open_absolute(&root).unwrap();
        let pinned = root_fd.pin_entry(OsStr::new("pin-me.bin")).unwrap();
        let pinned_ino = pinned.stat().unwrap().ino;
        fs::remove_file(&pin_file).unwrap();
        fs::write(&pin_file, b"new!").unwrap();
        assert_ne!(
            root_fd.stat_entry(OsStr::new("pin-me.bin")).unwrap().ino,
            pinned_ino
        );
        drop(pinned);

        let _ = fs::remove_dir_all(&root);
    }
}
