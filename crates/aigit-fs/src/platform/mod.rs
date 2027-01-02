//! Filesystem operations that depend on the operating system.
mod disk_entries;
mod space;
pub mod watch;

pub use disk_entries::{DiskEntry, DiskMetadata, DiskReader, FileStat};
pub use space::{FileDiskInfo, FsSpace, file_disk_info, fs_space};
