//! Native macOS process paths from Apple's `libproc` interface.
//!
//! The process table is limited to the current account. Mapped files use the
//! SDK-listed `PROC_PIDREGIONPATHINFO` query and are checked by `probe` before
//! the platform advertises process-table support.

use super::{ProcessInfo, ProcessTable};
use std::collections::HashSet;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;

const PROC_UID_ONLY: u32 = 4;
const PROC_PIDLISTFDS: i32 = 1;
const PROC_PIDFDVNODEPATHINFO: i32 = 2;
const PROC_PIDTBSDINFO: i32 = 3;
const PROC_PIDREGIONPATHINFO: i32 = 8;
const PROC_PIDVNODEPATHINFO: i32 = 9;
const PROC_PIDPATHINFO_MAXSIZE: usize = libc::PROC_PIDPATHINFO_MAXSIZE as usize;
const PROC_PIDLISTFD_SIZE: usize = std::mem::size_of::<libc::proc_fdinfo>();
const PROC_FILETYPE_VNODE: u32 = 1;
const ZOMBIE: u32 = 5;

#[repr(C)]
struct VnodeInfoPath {
    info: libc::vnode_info,
    // MAXPATHLEN is 1024 in the macOS SDK, including its terminating NUL.
    path: [libc::c_char; 1024],
}

#[repr(C)]
struct ProcFileInfo {
    open_flags: u32,
    status: u32,
    offset: libc::off_t,
    file_type: i32,
    guard_flags: u32,
}

#[repr(C)]
struct VnodeFdInfoWithPath {
    file: ProcFileInfo,
    vnode: VnodeInfoPath,
}

#[repr(C)]
struct ProcRegionInfo {
    protection: u32,
    max_protection: u32,
    inheritance: u32,
    flags: u32,
    offset: u64,
    behavior: u32,
    user_wired_count: u32,
    user_tag: u32,
    resident_pages: u32,
    shared_private_pages: u32,
    swapped_pages: u32,
    dirtied_pages: u32,
    reference_count: u32,
    shadow_depth: u32,
    share_mode: u32,
    private_resident_pages: u32,
    shared_resident_pages: u32,
    object_id: u32,
    depth: u32,
    address: u64,
    size: u64,
}

#[repr(C)]
struct ProcRegionWithPathInfo {
    region: ProcRegionInfo,
    vnode: VnodeInfoPath,
}

// These C layouts match the public structures in the macOS SDK's sys/proc_info.h.
// Fail at compile time if the libc-backed SDK pieces drift from this backend.
const _: [(); 1176] = [(); std::mem::size_of::<VnodeInfoPath>()];
const _: [(); 1200] = [(); std::mem::size_of::<VnodeFdInfoWithPath>()];
const _: [(); 96] = [(); std::mem::size_of::<ProcRegionInfo>()];
const _: [(); 1272] = [(); std::mem::size_of::<ProcRegionWithPathInfo>()];

enum Read<T> {
    Found(T),
    Gone,
    Denied,
}

fn last_error() -> io::Error {
    let error = io::Error::last_os_error();
    if error.raw_os_error().unwrap_or_default() == 0 {
        io::Error::other("libproc returned no process information")
    } else {
        error
    }
}

fn errno_error() -> Option<io::Error> {
    // SAFETY: __error returns this thread's readable errno slot on macOS.
    let code = unsafe { *libc::__error() };
    (code != 0).then(|| io::Error::from_raw_os_error(code))
}

fn zero_result_error() -> Option<io::Error> {
    errno_error()
}

fn clear_errno() {
    // SAFETY: __error returns this thread's writable errno slot on macOS.
    unsafe { *libc::__error() = 0 };
}

fn is_denied(error: &io::Error) -> bool {
    matches!(error.raw_os_error(), Some(libc::EACCES | libc::EPERM))
}

fn is_gone(error: &io::Error) -> bool {
    error.raw_os_error() == Some(libc::ESRCH)
}

fn path_from_buffer(buffer: &[libc::c_char]) -> Option<PathBuf> {
    // SAFETY: the kernel fills this fixed-size field and NUL-terminates it.
    let bytes = unsafe { std::slice::from_raw_parts(buffer.as_ptr().cast::<u8>(), buffer.len()) };
    let end = bytes
        .iter()
        .position(|&byte| byte == 0)
        .unwrap_or(bytes.len());
    (end > 0).then(|| PathBuf::from(std::ffi::OsStr::from_bytes(&bytes[..end])))
}

fn path_from_segments(path: &[[libc::c_char; 32]; 32]) -> Option<PathBuf> {
    // SAFETY: the SDK defines the nested 32-byte arrays as MAXPATHLEN bytes.
    let bytes = unsafe { std::slice::from_raw_parts(path.as_ptr().cast(), 1024) };
    path_from_buffer(bytes)
}

fn process_info(pid: libc::pid_t) -> io::Result<Read<libc::proc_bsdinfo>> {
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    clear_errno();
    // SAFETY: the buffer is writable and exactly matches proc_bsdinfo.
    let read = unsafe {
        libc::proc_pidinfo(
            pid,
            PROC_PIDTBSDINFO,
            0,
            (&raw mut info).cast(),
            std::mem::size_of::<libc::proc_bsdinfo>() as i32,
        )
    };
    if read == std::mem::size_of::<libc::proc_bsdinfo>() as i32 {
        return Ok(Read::Found(info));
    }
    let error = last_error();
    if is_denied(&error) {
        Ok(Read::Denied)
    } else if is_gone(&error) {
        Ok(Read::Gone)
    } else {
        Err(error)
    }
}

fn cwd(pid: libc::pid_t) -> io::Result<Read<Option<PathBuf>>> {
    let mut info: libc::proc_vnodepathinfo = unsafe { std::mem::zeroed() };
    clear_errno();
    // SAFETY: the buffer is writable and matches proc_vnodepathinfo.
    let read = unsafe {
        libc::proc_pidinfo(
            pid,
            PROC_PIDVNODEPATHINFO,
            0,
            (&raw mut info).cast(),
            std::mem::size_of::<libc::proc_vnodepathinfo>() as i32,
        )
    };
    if read == std::mem::size_of::<libc::proc_vnodepathinfo>() as i32 {
        return Ok(Read::Found(path_from_segments(&info.pvi_cdir.vip_path)));
    }
    let error = last_error();
    if is_denied(&error) {
        Ok(Read::Denied)
    } else if is_gone(&error) {
        Ok(Read::Gone)
    } else {
        Err(error)
    }
}

fn executable(pid: libc::pid_t) -> io::Result<Read<Option<PathBuf>>> {
    let mut path = [0u8; PROC_PIDPATHINFO_MAXSIZE];
    clear_errno();
    // SAFETY: path is a writable buffer of the documented maximum capacity.
    let read = unsafe { libc::proc_pidpath(pid, path.as_mut_ptr().cast(), path.len() as u32) };
    if read > 0 {
        let end = (read as usize).min(path.len());
        let end = path[..end]
            .iter()
            .position(|&byte| byte == 0)
            .unwrap_or(end);
        return Ok(Read::Found((end > 0).then(|| {
            PathBuf::from(std::ffi::OsStr::from_bytes(&path[..end]))
        })));
    }
    let error = last_error();
    if is_denied(&error) {
        Ok(Read::Denied)
    } else if is_gone(&error) {
        Ok(Read::Gone)
    } else {
        Ok(Read::Found(None))
    }
}

pub(super) fn probe() -> io::Result<()> {
    let pid = unsafe { libc::getpid() };
    let mut mapped = HashSet::new();
    if !matches!(process_info(pid)?, Read::Found(_))
        || !matches!(cwd(pid)?, Read::Found(Some(_)))
        || !matches!(mapped_paths(pid, &mut mapped)?, Read::Found(()))
        || mapped.is_empty()
    {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "macOS libproc cannot inspect this process's mapped files",
        ));
    }
    let Read::Found(fds) = fd_list(pid)? else {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "macOS libproc cannot enumerate this process's file descriptors",
        ));
    };
    let mut has_vnode = false;
    let mut denied = false;
    for fd in fds {
        if fd.proc_fdtype == PROC_FILETYPE_VNODE {
            has_vnode = true;
            match fd_path(pid, fd)? {
                Read::Found(_) => return Ok(()),
                Read::Denied => denied = true,
                Read::Gone => {}
            }
        }
    }
    if has_vnode && denied {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "macOS libproc cannot inspect this process's open files",
        ));
    }
    Ok(())
}

fn all_pids(uid: u32) -> io::Result<Vec<libc::pid_t>> {
    clear_errno();
    // SAFETY: a null buffer asks libproc for the current byte size.
    let bytes = unsafe { libc::proc_listpids(PROC_UID_ONLY, uid, std::ptr::null_mut(), 0) };
    if bytes < 0 {
        return Err(last_error());
    }
    if let Some(error) = zero_result_error().filter(|_| bytes == 0) {
        return Err(error);
    }
    let mut capacity = (bytes as usize / std::mem::size_of::<libc::pid_t>() + 64).max(256);
    loop {
        let mut pids = vec![0; capacity];
        clear_errno();
        // SAFETY: pids is writable for its full byte capacity.
        let written = unsafe {
            libc::proc_listpids(
                PROC_UID_ONLY,
                uid,
                pids.as_mut_ptr().cast(),
                (capacity * std::mem::size_of::<libc::pid_t>()) as i32,
            )
        };
        if written < 0 {
            return Err(last_error());
        }
        if let Some(error) = zero_result_error().filter(|_| written == 0) {
            return Err(error);
        }
        let count = written as usize / std::mem::size_of::<libc::pid_t>();
        if count < pids.len() {
            pids.truncate(count);
            pids.retain(|&pid| pid > 0);
            pids.sort_unstable();
            pids.dedup();
            return Ok(pids);
        }
        capacity = capacity
            .checked_mul(2)
            .ok_or_else(|| io::Error::other("macOS process list is too large to represent"))?;
    }
}

fn fd_list(pid: libc::pid_t) -> io::Result<Read<Vec<libc::proc_fdinfo>>> {
    clear_errno();
    // SAFETY: a null buffer asks libproc for the current list size.
    let required = unsafe { libc::proc_pidinfo(pid, PROC_PIDLISTFDS, 0, std::ptr::null_mut(), 0) };
    if required < 0 {
        return classify_error(last_error());
    }
    if let Some(error) = zero_result_error().filter(|_| required == 0) {
        return classify_error(error);
    }
    let mut capacity = required as usize;
    loop {
        if capacity == 0 {
            return Ok(Read::Found(Vec::new()));
        }
        let slots = (capacity / PROC_PIDLISTFD_SIZE).max(1);
        let mut entries: Vec<std::mem::MaybeUninit<libc::proc_fdinfo>> = (0..slots)
            .map(|_| std::mem::MaybeUninit::zeroed())
            .collect();
        clear_errno();
        // SAFETY: the writable slice has exactly slots entries.
        let written = unsafe {
            libc::proc_pidinfo(
                pid,
                PROC_PIDLISTFDS,
                0,
                entries.as_mut_ptr().cast(),
                (slots * PROC_PIDLISTFD_SIZE) as i32,
            )
        };
        if written < 0 {
            return classify_error(last_error());
        }
        if let Some(error) = zero_result_error().filter(|_| written == 0) {
            return classify_error(error);
        }
        if written as usize >= slots * PROC_PIDLISTFD_SIZE {
            capacity = slots
                .checked_mul(PROC_PIDLISTFD_SIZE)
                .and_then(|size| size.checked_mul(2))
                .ok_or_else(|| io::Error::other("macOS file descriptor list is too large"))?;
            continue;
        }
        let count = written as usize / PROC_PIDLISTFD_SIZE;
        let entries = entries
            .into_iter()
            .take(count)
            .map(|slot| {
                // SAFETY: libproc wrote the complete proc_fdinfo records.
                unsafe { slot.assume_init() }
            })
            .collect();
        return Ok(Read::Found(entries));
    }
}

fn classify_error<T>(error: io::Error) -> io::Result<Read<T>> {
    if is_denied(&error) {
        Ok(Read::Denied)
    } else if is_gone(&error) {
        Ok(Read::Gone)
    } else {
        Err(error)
    }
}

fn fd_path(pid: libc::pid_t, fd: libc::proc_fdinfo) -> io::Result<Read<Option<PathBuf>>> {
    if fd.proc_fdtype != PROC_FILETYPE_VNODE {
        return Ok(Read::Found(None));
    }
    let mut info: VnodeFdInfoWithPath = unsafe { std::mem::zeroed() };
    clear_errno();
    // SAFETY: the buffer matches vnode_fdinfowithpath from sys/proc_info.h.
    let read = unsafe {
        libc::proc_pidfdinfo(
            pid,
            fd.proc_fd,
            PROC_PIDFDVNODEPATHINFO,
            (&raw mut info).cast(),
            std::mem::size_of::<VnodeFdInfoWithPath>() as i32,
        )
    };
    if read == std::mem::size_of::<VnodeFdInfoWithPath>() as i32 {
        return Ok(Read::Found(path_from_buffer(&info.vnode.path)));
    }
    let error = last_error();
    if matches!(error.raw_os_error(), Some(libc::EBADF | libc::EINVAL)) {
        // The process is still live, but this descriptor closed or changed
        // after fd_list took its snapshot.
        Ok(Read::Found(None))
    } else {
        classify_error(error)
    }
}

fn mapped_paths(pid: libc::pid_t, paths: &mut HashSet<PathBuf>) -> io::Result<Read<()>> {
    let mut address = 0u64;
    loop {
        let mut info: ProcRegionWithPathInfo = unsafe { std::mem::zeroed() };
        clear_errno();
        // SAFETY: flavor 8 returns the mapped region at/after address.
        let read = unsafe {
            libc::proc_pidinfo(
                pid,
                PROC_PIDREGIONPATHINFO,
                address,
                (&raw mut info).cast(),
                std::mem::size_of::<ProcRegionWithPathInfo>() as i32,
            )
        };
        if read != std::mem::size_of::<ProcRegionWithPathInfo>() as i32 {
            let error = last_error();
            if error.raw_os_error() == Some(libc::EINVAL) {
                return Ok(Read::Found(()));
            }
            return if is_denied(&error) {
                Ok(Read::Denied)
            } else if is_gone(&error) {
                Ok(Read::Gone)
            } else {
                Err(error)
            };
        }
        if let Some(path) = path_from_buffer(&info.vnode.path) {
            paths.insert(path);
        }
        let next = info
            .region
            .address
            .checked_add(info.region.size)
            .ok_or_else(|| io::Error::other("macOS process returned an invalid mapped region"))?;
        if next <= address {
            return Err(io::Error::other("macOS mapped-region scan did not advance"));
        }
        address = next;
    }
}

fn read_process(pid: libc::pid_t) -> io::Result<Read<(ProcessInfo, bool)>> {
    let bsd = match process_info(pid)? {
        Read::Found(info) => info,
        Read::Gone => return Ok(Read::Gone),
        Read::Denied => return Ok(Read::Denied),
    };
    if bsd.pbi_status == ZOMBIE {
        return Ok(Read::Gone);
    }
    let mut incomplete = false;
    let exe = match executable(pid)? {
        Read::Found(path) => path,
        Read::Denied => {
            incomplete = true;
            None
        }
        Read::Gone => return Ok(Read::Gone),
    };
    let cwd = match cwd(pid)? {
        Read::Found(path) => path,
        Read::Denied => {
            incomplete = true;
            None
        }
        Read::Gone => return Ok(Read::Gone),
    };
    let mut open_files = HashSet::new();
    match fd_list(pid)? {
        Read::Found(fds) => {
            for fd in fds {
                match fd_path(pid, fd)? {
                    Read::Found(Some(path)) => {
                        open_files.insert(path);
                    }
                    Read::Found(None) => {}
                    Read::Denied => incomplete = true,
                    Read::Gone => return Ok(Read::Gone),
                }
            }
        }
        Read::Denied => incomplete = true,
        Read::Gone => return Ok(Read::Gone),
    }
    match mapped_paths(pid, &mut open_files)? {
        Read::Found(()) => {}
        Read::Denied => incomplete = true,
        Read::Gone => return Ok(Read::Gone),
    }
    let mut open_files: Vec<_> = open_files.into_iter().collect();
    open_files.sort();
    Ok(Read::Found((
        ProcessInfo {
            pid: pid as u32,
            ppid: bsd.pbi_ppid,
            start_time: i64::try_from(bsd.pbi_start_tvsec).unwrap_or(i64::MAX),
            exe,
            cwd,
            open_files,
        },
        incomplete,
    )))
}

pub(super) fn snapshot() -> io::Result<ProcessTable> {
    // SAFETY: geteuid has no preconditions and returns the current account's UID.
    snapshot_for_uid(unsafe { libc::geteuid() })
}

pub(super) fn snapshot_for_uid(uid: u32) -> io::Result<ProcessTable> {
    let mut procs = Vec::new();
    let mut skipped = 0usize;
    for pid in all_pids(uid)? {
        match read_process(pid)? {
            Read::Found((info, incomplete)) => {
                skipped += usize::from(incomplete);
                procs.push(info);
            }
            Read::Gone => {}
            Read::Denied => skipped += 1,
        }
    }
    Ok(ProcessTable { procs, skipped })
}

pub(super) fn is_wsl() -> bool {
    false
}

#[cfg(test)]
mod tests {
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
}
