//! 文件系统剩余空间、文件系统标识、文件实际占用与硬链接身份（由 `platform/mod.rs` 导出）。

use std::fs::Metadata;
use std::io;
use std::path::Path;

/// 路径所在文件系统的容量与标识。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FsSpace {
    /// 文件系统总大小（字节）。
    pub total: u64,
    /// 当前调用者可用的剩余大小（字节）。
    pub free: u64,
    /// 区分不同文件系统的标识（Unix 为 `st_dev`，Windows 为卷序列号或卷前缀哈希）。
    pub fs_id: u64,
}

/// 单个文件或目录的磁盘占用、硬链接身份与文件系统标识。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileDiskInfo {
    /// 实际占用字节数（Unix 为 `st_blocks × 512`，Windows 为逻辑长度）。
    pub disk_bytes: u64,
    /// Unix 下的 `(st_dev, st_ino, st_nlink)`；Windows 返回 `None`（不去重）。
    pub hardlink: Option<(u64, u64, u64)>,
    /// 所在文件系统标识（Unix 为 `st_dev`；Windows 返回 `None`）。
    pub fs_id: Option<u64>,
}

/// 查询 `path` 所在文件系统的总大小、可用大小和文件系统标识。
pub fn fs_space(path: &Path) -> io::Result<FsSpace> {
    imp::fs_space(path)
}

/// 从已读取的元数据提取实际占用字节数、硬链接身份与文件系统标识。
pub fn file_disk_info(meta: &Metadata) -> FileDiskInfo {
    imp::file_disk_info(meta)
}

#[cfg(unix)]
mod imp {
    use super::{FileDiskInfo, FsSpace};
    use std::ffi::CString;
    use std::fs::Metadata;
    use std::io;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::MetadataExt;
    use std::path::Path;

    pub fn fs_space(path: &Path) -> io::Result<FsSpace> {
        let meta = std::fs::metadata(path)?;
        let c_path = CString::new(path.as_os_str().as_bytes()).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("路径包含 NUL 字节：{}", path.display()),
            )
        })?;
        // SAFETY: `statvfs` is plain C data; zero-initialization before syscall is valid.
        let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
        // SAFETY: `c_path` is a valid NUL-terminated path string and `st` is writable.
        let rc = unsafe { libc::statvfs(c_path.as_ptr(), &raw mut st) };
        if rc != 0 {
            return Err(io::Error::last_os_error());
        }
        #[allow(clippy::unnecessary_cast)]
        let frsize = st.f_frsize as u64;
        #[allow(clippy::unnecessary_cast)]
        let bsize = st.f_bsize as u64;
        let unit = if frsize > 0 { frsize } else { bsize };
        #[allow(clippy::unnecessary_cast)]
        let blocks = st.f_blocks as u64;
        #[allow(clippy::unnecessary_cast)]
        let avail = st.f_bavail as u64;
        Ok(FsSpace {
            total: blocks.saturating_mul(unit),
            free: avail.saturating_mul(unit),
            fs_id: meta.dev(),
        })
    }

    pub fn file_disk_info(meta: &Metadata) -> FileDiskInfo {
        FileDiskInfo {
            disk_bytes: meta.blocks().saturating_mul(512),
            hardlink: Some((meta.dev(), meta.ino(), meta.nlink())),
            fs_id: Some(meta.dev()),
        }
    }
}

#[cfg(windows)]
mod imp {
    use super::{FileDiskInfo, FsSpace};
    use std::ffi::c_void;
    use std::fs::Metadata;
    use std::io;
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;
    use std::ptr::null_mut;

    const FILE_SHARE_ALL: u32 = 0x1 | 0x2 | 0x4;
    const OPEN_EXISTING: u32 = 3;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const INVALID_HANDLE_VALUE: *mut c_void = -1isize as *mut c_void;

    #[repr(C)]
    struct FileTime {
        low: u32,
        high: u32,
    }

    #[repr(C)]
    struct ByHandleFileInformation {
        file_attributes: u32,
        creation_time: FileTime,
        last_access_time: FileTime,
        last_write_time: FileTime,
        volume_serial_number: u32,
        file_size_high: u32,
        file_size_low: u32,
        number_of_links: u32,
        file_index_high: u32,
        file_index_low: u32,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetDiskFreeSpaceExW(
            directory_name: *const u16,
            free_bytes_available_to_caller: *mut u64,
            total_number_of_bytes: *mut u64,
            total_number_of_free_bytes: *mut u64,
        ) -> i32;
        fn CreateFileW(
            name: *const u16,
            access: u32,
            share: u32,
            sec: *mut c_void,
            disp: u32,
            flags: u32,
            tmpl: *mut c_void,
        ) -> *mut c_void;
        fn GetFileInformationByHandle(
            handle: *mut c_void,
            info: *mut ByHandleFileInformation,
        ) -> i32;
        fn CloseHandle(handle: *mut c_void) -> i32;
    }

    fn to_wide(path: &Path) -> Vec<u16> {
        let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
        wide.push(0);
        wide
    }

    fn volume_serial(path: &Path) -> Option<u64> {
        let wide = to_wide(path);
        // SAFETY: `wide` is NUL-terminated; access=0 queries metadata only.
        let handle = unsafe {
            CreateFileW(
                wide.as_ptr(),
                0,
                FILE_SHARE_ALL,
                null_mut(),
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS,
                null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE || handle.is_null() {
            return None;
        }
        let mut info = std::mem::MaybeUninit::<ByHandleFileInformation>::zeroed();
        // SAFETY: `handle` is valid and `info` points to writable storage.
        let ok = unsafe { GetFileInformationByHandle(handle, info.as_mut_ptr()) };
        unsafe {
            CloseHandle(handle);
        }
        if ok == 0 {
            return None;
        }
        let info = unsafe { info.assume_init() };
        Some(u64::from(info.volume_serial_number))
    }

    fn prefix_fallback_id(path: &Path) -> u64 {
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        let key = path
            .components()
            .next()
            .map(|c| c.as_os_str().to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        for b in key.as_bytes() {
            hash ^= u64::from(*b);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        hash
    }

    pub fn fs_space(path: &Path) -> io::Result<FsSpace> {
        let query = if path.is_file() {
            path.parent().unwrap_or(path)
        } else {
            path
        };
        let wide = to_wide(query);
        let mut free_avail: u64 = 0;
        let mut total: u64 = 0;
        let mut total_free: u64 = 0;
        // SAFETY: `wide` is NUL-terminated and output pointers are valid writable u64s.
        let ok = unsafe {
            GetDiskFreeSpaceExW(
                wide.as_ptr(),
                &raw mut free_avail,
                &raw mut total,
                &raw mut total_free,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        let fs_id = volume_serial(query).unwrap_or_else(|| prefix_fallback_id(query));
        Ok(FsSpace {
            total,
            free: free_avail,
            fs_id,
        })
    }

    pub fn file_disk_info(meta: &Metadata) -> FileDiskInfo {
        FileDiskInfo {
            disk_bytes: meta.len(),
            hardlink: None,
            fs_id: None,
        }
    }
}
