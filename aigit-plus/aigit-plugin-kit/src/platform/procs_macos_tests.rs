use super::*;
use std::ffi::c_void;
use std::fs::{self, File};
use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

struct Mapping {
    address: *mut c_void,
    length: usize,
}

impl Drop for Mapping {
    fn drop(&mut self) {
        // SAFETY: this guard owns the exact mapping returned by mmap.
        unsafe { libc::munmap(self.address, self.length) };
    }
}

#[test]
fn snapshot_finds_open_and_fd_closed_mapped_files() {
    probe().unwrap();
    let root = std::env::temp_dir().join(format!(
        "aigit-procs-macos-{}-{}",
        std::process::id(),
        NEXT_DIR.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir(&root).unwrap();
    let open_path = root.join("open-file");
    let mapped_path = root.join("mapped-only-file");
    fs::write(&open_path, b"open").unwrap();
    fs::write(&mapped_path, vec![b'm'; 4096]).unwrap();
    let open_path = fs::canonicalize(open_path).unwrap();
    let mapped_path = fs::canonicalize(mapped_path).unwrap();
    let open_file = File::open(&open_path).unwrap();
    let mapped_file = File::open(&mapped_path).unwrap();
    // SAFETY: the mapped file contains 4096 bytes and remains mapped until
    // the Mapping guard is dropped after the process snapshot.
    let address = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            4096,
            libc::PROT_READ,
            libc::MAP_PRIVATE,
            mapped_file.as_raw_fd(),
            0,
        )
    };
    assert_ne!(address, -1isize as *mut c_void);
    let mapping = Mapping {
        address,
        length: 4096,
    };
    drop(mapped_file);

    let table = snapshot().unwrap();
    let self_info = table
        .procs
        .iter()
        .find(|process| process.pid == std::process::id())
        .expect("the process table includes this test process");
    assert!(self_info.open_files.contains(&open_path));
    assert!(self_info.open_files.contains(&mapped_path));

    drop(mapping);
    drop(open_file);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn zero_byte_query_uses_errno_to_distinguish_denied_access() {
    clear_errno();
    assert!(zero_result_error().is_none());

    // SAFETY: __error returns this test thread's writable errno slot.
    unsafe { *libc::__error() = libc::EPERM };
    let error = zero_result_error().expect("EPERM is an error even when libproc returns zero");
    assert!(is_denied(&error));
    clear_errno();
}

#[test]
fn process_probe_keeps_denied_access_distinct_from_unsupported() {
    let denied = require_probe::<()>(Read::Denied, "denied").unwrap_err();
    assert_eq!(denied.kind(), std::io::ErrorKind::PermissionDenied);

    let unsupported = require_probe::<()>(Read::Incomplete, "incomplete").unwrap_err();
    assert_eq!(unsupported.kind(), std::io::ErrorKind::Unsupported);
}

#[test]
fn finished_group_with_unreaped_leader_is_not_a_permission_failure() {
    use std::os::unix::process::CommandExt;
    use std::process::Command;
    let mut child = Command::new("sleep")
        .arg("60")
        .process_group(0)
        .spawn()
        .unwrap();
    let pgid = child.id();
    assert!(!group_finished(pgid).unwrap());
    child.kill().unwrap();
    crate::testing::wait_for("group leader has exited but has not been reaped", || {
        matches!(process_info(pgid as i32), Ok(Read::Gone))
    });
    let finished = group_finished(pgid);
    let recovered = crate::platform::finish_orphan_group(pgid, 0, std::time::Duration::ZERO);
    child.wait().unwrap();
    assert!(finished.unwrap());
    recovered.unwrap();
}
