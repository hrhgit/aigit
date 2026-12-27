use super::*;
use std::fs::{self, File};
use std::os::fd::AsRawFd;
use std::path::Path;

fn this_process() -> ProcessInfo {
    read_process_table()
        .unwrap()
        .procs
        .into_iter()
        .find(|p| p.pid == std::process::id())
        .unwrap()
}

fn live(process: &ProcessInfo, path: &Path) -> bool {
    process.files_in_use().any(|p| p == path)
}

#[test]
fn unlinked_fds_are_ignored_but_live_hardlinks_and_literal_suffixes_are_kept() {
    let dir = tempfile::tempdir().unwrap();
    let deleted = dir.path().join("deleted");
    let linked = dir.path().join("linked");
    let alias = dir.path().join("alias");
    let literal = dir.path().join("literal (deleted)");
    let deleted_fd = File::create(&deleted).unwrap();
    let linked_fd = File::create(&linked).unwrap();
    let literal_fd = File::create(&literal).unwrap();
    fs::hard_link(&linked, &alias).unwrap();
    fs::remove_file(&linked).unwrap();
    fs::remove_file(&deleted).unwrap();

    let proc = this_process();
    assert!(proc.open_files.contains(&deleted));
    assert!(!live(&proc, &deleted));
    assert!(live(&proc, &linked));
    assert!(live(&proc, &dir.path().join("literal")));
    drop((deleted_fd, linked_fd, literal_fd));
}

struct Map(*mut libc::c_void);

impl Map {
    fn new(file: &File) -> Self {
        // SAFETY: file remains open during mmap and contains one page of readable bytes.
        let ptr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                4096,
                libc::PROT_READ,
                libc::MAP_PRIVATE,
                file.as_raw_fd(),
                0,
            )
        };
        assert_ne!(ptr, libc::MAP_FAILED);
        Self(ptr)
    }
}

impl Drop for Map {
    fn drop(&mut self) {
        // SAFETY: unmap the range acquired in Map::new exactly once.
        unsafe {
            libc::munmap(self.0, 4096);
        }
    }
}

#[test]
fn only_mmap_uses_device_and_inode_and_accepts_literal_names() {
    let dir = tempfile::tempdir().unwrap();
    let mapped = dir.path().join("mapped");
    let alias = dir.path().join("alias");
    let literal = dir.path().join("literal (deleted)");
    for path in [&mapped, &literal] {
        fs::write(path, vec![b'x'; 4096]).unwrap();
    }
    let _map = Map::new(&File::open(&mapped).unwrap());
    let _literal_map = Map::new(&File::open(&literal).unwrap());
    assert!(live(&this_process(), &mapped));
    assert!(live(&this_process(), &literal));

    fs::hard_link(&mapped, &alias).unwrap();
    fs::remove_file(&mapped).unwrap();
    fs::write(&mapped, vec![b'y'; 4096]).unwrap();
    let proc = this_process();
    assert!(proc.open_files.contains(&mapped));
    assert!(!live(&proc, &mapped));

    fs::remove_file(&mapped).unwrap();
    fs::hard_link(&alias, &mapped).unwrap();
    assert!(live(&this_process(), &mapped));
}
