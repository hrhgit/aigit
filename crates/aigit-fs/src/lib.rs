//! Shared filesystem observations. Callers decide which paths matter and
//! when to recheck them before acting on an observation.
mod disk_entries;
#[cfg(all(target_os = "macos", feature = "history"))]
pub mod history;
mod space;
mod walk;
pub mod watch;

pub use disk_entries::{DiskEntry, DiskMetadata, DiskReader};
pub use space::{FileDiskInfo, FsSpace, file_disk_info, fs_space};
pub use walk::{has_mount, is_different_fs, visit_files};

/// 目录条目类型（不跟随符号链接）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EntryType {
    Dir,
    File,
    Symlink,
    Other,
}
