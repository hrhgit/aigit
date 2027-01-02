//! Shared filesystem observations. Callers decide which paths matter and
//! when to recheck them before acting on an observation.
mod platform;
mod walk;

pub use platform::{
    DiskEntry, DiskMetadata, DiskReader, FileDiskInfo, FileStat, FsSpace, file_disk_info, fs_space,
    watch,
};
pub use walk::{has_mount, is_different_fs, visit_files};

/// 目录条目类型（不跟随符号链接）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EntryType {
    Dir,
    File,
    Symlink,
    Other,
}
