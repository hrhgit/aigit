//! 判断 macOS 上一个进程组是否已经退完。只问这个组，不看别的进程。

use std::io;

const PROC_PGRP_ONLY: u32 = 2;
const PROC_PIDTBSDINFO: i32 = 3;
const ZOMBIE: u32 = 5;

/// Darwin can report EPERM for a group consisting only of zombies. Query
/// just this group and process states, never the account's files or paths.
pub(super) fn group_finished(pgid: u32) -> io::Result<bool> {
    for pid in group_pids(pgid)? {
        match process_info(pid)? {
            Some(info) if info.pbi_status != ZOMBIE && info.pbi_pgid == pgid => return Ok(false),
            _ => {}
        }
    }
    Ok(true)
}

fn group_pids(pgid: u32) -> io::Result<Vec<libc::pid_t>> {
    clear_errno();
    // SAFETY: a null buffer asks libproc for the current byte size.
    let bytes = unsafe { libc::proc_listpids(PROC_PGRP_ONLY, pgid, std::ptr::null_mut(), 0) };
    if bytes < 0 {
        return Err(last_error());
    }
    if let Some(error) = errno_error().filter(|_| bytes == 0) {
        return Err(error);
    }
    let mut capacity = (bytes as usize / std::mem::size_of::<libc::pid_t>() + 64).max(256);
    loop {
        let mut pids = vec![0; capacity];
        clear_errno();
        // SAFETY: pids is writable for its full byte capacity.
        let written = unsafe {
            libc::proc_listpids(
                PROC_PGRP_ONLY,
                pgid,
                pids.as_mut_ptr().cast(),
                (capacity * std::mem::size_of::<libc::pid_t>()) as i32,
            )
        };
        if written < 0 {
            return Err(last_error());
        }
        if let Some(error) = errno_error().filter(|_| written == 0) {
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

/// 已经退出的进程返回 `None`。
fn process_info(pid: libc::pid_t) -> io::Result<Option<libc::proc_bsdinfo>> {
    // SAFETY: proc_bsdinfo is plain data, for which all zeroes is a valid value.
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as i32;
    clear_errno();
    // SAFETY: the buffer is writable and exactly matches proc_bsdinfo.
    let read =
        unsafe { libc::proc_pidinfo(pid, PROC_PIDTBSDINFO, 0, (&raw mut info).cast(), size) };
    if read == size {
        return Ok(Some(info));
    }
    let error = last_error();
    if error.raw_os_error() == Some(libc::ESRCH) {
        return Ok(None);
    }
    Err(error)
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

fn clear_errno() {
    // SAFETY: __error returns this thread's writable errno slot on macOS.
    unsafe { *libc::__error() = 0 };
}

#[cfg(test)]
mod tests {
    use super::*;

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
        aigit_test_kit::wait_for("group leader has exited but has not been reaped", || {
            matches!(process_info(pgid as i32), Ok(None))
        });
        let finished = group_finished(pgid);
        let recovered = crate::platform::finish_orphan_group(pgid, 0, std::time::Duration::ZERO);
        child.wait().unwrap();
        assert!(finished.unwrap());
        recovered.unwrap();
    }
}
