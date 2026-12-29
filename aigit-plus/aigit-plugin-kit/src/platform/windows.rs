//! Windows 平台专有实现（由 `platform/mod.rs` 按 `#[cfg(windows)]` 载入）。

use super::on_path;
use std::ffi::{OsStr, OsString, c_void};
use std::fs::{File, Metadata, OpenOptions};
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::ptr::{null, null_mut};
use std::time::Duration;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
const HANDLE_FLAG_INHERIT: u32 = 1;
const PROCESS_TERMINATE: u32 = 0x0001;
const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
const STILL_ACTIVE: u32 = 259;
const JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS: u32 = 9;
const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x0000_2000;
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

#[repr(C)]
struct JobObjectBasicLimitInformation {
    per_process_user_time_limit: i64,
    per_job_user_time_limit: i64,
    limit_flags: u32,
    minimum_working_set_size: usize,
    maximum_working_set_size: usize,
    active_process_limit: u32,
    affinity: usize,
    priority_class: u32,
    scheduling_class: u32,
}

#[repr(C)]
struct IoCounters {
    read_operation_count: u64,
    write_operation_count: u64,
    other_operation_count: u64,
    read_transfer_count: u64,
    write_transfer_count: u64,
    other_transfer_count: u64,
}

#[repr(C)]
struct JobObjectExtendedLimitInformation {
    basic_limit_information: JobObjectBasicLimitInformation,
    io_info: IoCounters,
    process_memory_limit: usize,
    job_memory_limit: usize,
    peak_process_memory_used: usize,
    peak_job_memory_used: usize,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn SetHandleInformation(handle: *mut c_void, mask: u32, flags: u32) -> i32;
    fn OpenProcess(access: u32, inherit: i32, pid: u32) -> *mut c_void;
    fn TerminateProcess(handle: *mut c_void, exit_code: u32) -> i32;
    fn GetExitCodeProcess(handle: *mut c_void, exit_code: *mut u32) -> i32;
    fn CloseHandle(handle: *mut c_void) -> i32;
    fn CreateJobObjectW(attributes: *mut c_void, name: *const u16) -> *mut c_void;
    fn SetInformationJobObject(
        job: *mut c_void,
        info_class: u32,
        info: *const c_void,
        info_len: u32,
    ) -> i32;
    fn AssignProcessToJobObject(job: *mut c_void, process: *mut c_void) -> i32;
    fn TerminateJobObject(job: *mut c_void, exit_code: u32) -> i32;
    fn GetComputerNameW(buf: *mut u16, size: *mut u32) -> i32;
    fn CreateFileW(
        name: *const u16,
        access: u32,
        share: u32,
        sec: *mut c_void,
        disp: u32,
        flags: u32,
        tmpl: *mut c_void,
    ) -> *mut c_void;
    fn GetFileInformationByHandle(handle: *mut c_void, info: *mut ByHandleFileInformation) -> i32;
}

pub fn hostname() -> Option<String> {
    let mut buf = [0u16; 256];
    let mut size = buf.len() as u32;
    // SAFETY: `buf` is valid for `size` UTF-16 code units during the call.
    if unsafe { GetComputerNameW(buf.as_mut_ptr(), &mut size) } != 0 {
        return String::from_utf16(&buf[..size as usize]).ok();
    }
    std::env::var("COMPUTERNAME").ok()
}

fn pathext_list() -> Vec<String> {
    let raw = std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".into());
    let exts: Vec<String> = raw
        .split(';')
        .map(str::trim)
        .filter(|s| s.starts_with('.') && s.len() > 1)
        .map(str::to_string)
        .collect();
    if exts.is_empty() {
        vec![".COM".into(), ".EXE".into(), ".BAT".into(), ".CMD".into()]
    } else {
        exts
    }
}

fn find_in_dir_with_exts(dir: &Path, name: &str, exts: &[String]) -> Option<PathBuf> {
    let has_ext = Path::new(name).extension().is_some();
    if has_ext {
        let exact = dir.join(name);
        if exact.is_file() {
            return Some(exact);
        }
    }
    for ext in exts {
        let candidate = dir.join(format!("{name}{ext}"));
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    if !has_ext {
        let plain = dir.join(name);
        if plain.is_file() {
            return Some(plain);
        }
    }
    None
}

pub(super) fn can_execute(_meta: &Metadata) -> bool {
    true
}

pub fn find_in_dir(dir: &Path, name: &str) -> Option<PathBuf> {
    let exts = pathext_list();
    find_in_dir_with_exts(dir, name, &exts)
}

pub fn on_path_in(name: &str, path_var: &OsStr) -> Option<PathBuf> {
    let exts = pathext_list();
    std::env::split_paths(path_var)
        .filter(|d| d.is_absolute())
        .find_map(|dir| find_in_dir_with_exts(&dir, name, &exts))
}

/// Git for Windows 放在 PATH 上的 `cmd\git.exe` 只是个转手的启动器，
/// 每次多起一个进程：找得到真的那个就直接用它。
pub fn git_program() -> PathBuf {
    if let Some(launcher) = on_path("git.exe")
        && let Some(dir) = launcher.parent()
        && dir
            .file_name()
            .is_some_and(|n| n.eq_ignore_ascii_case("cmd"))
        && let Some(root) = dir.parent()
    {
        for arch in ["mingw64", "clangarm64", "mingw32"] {
            let real = root.join(arch).join("bin").join("git.exe");
            if real.is_file() {
                return real;
            }
        }
    }
    "git".into()
}

/// Git for Windows 带的 `sh.exe`。
pub fn shell_program() -> PathBuf {
    if let Some(sh) = on_path("sh.exe") {
        return sh;
    }
    let git = on_path("git.exe");
    for root in git.iter().flat_map(|g| g.ancestors().skip(2).take(2)) {
        for dir in ["bin", "usr\\bin"] {
            let sh = root.join(dir).join("sh.exe");
            if sh.is_file() {
                return sh;
            }
        }
    }
    "sh".into()
}

pub fn fallback_home() -> Option<PathBuf> {
    let set = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty());
    if let (Some(drive), Some(path)) = (set("HOMEDRIVE"), set("HOMEPATH")) {
        let mut joined = drive;
        joined.push(path);
        let dir = PathBuf::from(joined);
        if dir.is_dir() {
            return Some(dir);
        }
    }
    set("USERPROFILE").map(PathBuf::from)
}

pub fn system_git_config() -> Option<PathBuf> {
    None
}

pub fn git_printed_path(path: &Path) -> Option<PathBuf> {
    let text = path.to_str()?;
    Some(PathBuf::from(super::normalize_windows_verbatim(text)))
}

/// Windows has no fixed `/var`-style system alias that needs to be crossed
/// while validating an application home directory.
pub fn is_system_path_alias(path: &Path) -> bool {
    let _ = path;
    false
}

/// 后台进程自己一个没窗口的控制台；不拿我们的标准输入输出，见 [`keep_std_handles`]
/// （每个插件启动时已调过，这里给没调的库调用方再做一次）。
pub fn detach(cmd: &mut Command) {
    cmd.creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP);
    keep_std_handles();
}

/// Windows 起程序时把所有“可交下去”的句柄都交给它，不只是指定给它的那几个；我们的标准
/// 输入输出就是这样交下来的，所以也可交下去。不清掉的话，隔两三层起的后台进程仍拿着调用方
/// 读我们输出的管道，调用方要一直等到它退出（`aigit setup` 的输出接进管道时，等的是多机
/// 同步的常驻程序）。清掉不丢东西：标准库给要写到同一处的子进程另复制一份。
pub fn keep_std_handles() {
    let ours = [
        std::io::stdin().as_raw_handle(),
        std::io::stdout().as_raw_handle(),
        std::io::stderr().as_raw_handle(),
    ];
    for handle in ours {
        // SAFETY: 只把句柄的值交给系统，不留着它；无效的句柄调用失败，无害。
        unsafe {
            SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0);
        }
    }
}

pub struct ProcessGroup {
    job: *mut c_void,
}

impl Drop for ProcessGroup {
    fn drop(&mut self) {
        if !self.job.is_null() {
            // SAFETY: `self.job` is a valid Win32 Job Object handle owned by `ProcessGroup`.
            unsafe {
                CloseHandle(self.job);
            }
            self.job = null_mut();
        }
    }
}

fn create_kill_on_close_job() -> *mut c_void {
    // SAFETY: standard Win32 Job Object creation and limit configuration.
    unsafe {
        let job = CreateJobObjectW(null_mut(), null());
        if job.is_null() {
            return null_mut();
        }
        let mut info: JobObjectExtendedLimitInformation = std::mem::zeroed();
        info.basic_limit_information.limit_flags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let ok = SetInformationJobObject(
            job,
            JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS,
            (&raw const info).cast::<c_void>(),
            std::mem::size_of::<JobObjectExtendedLimitInformation>() as u32,
        );
        if ok == 0 {
            CloseHandle(job);
            return null_mut();
        }
        job
    }
}

pub fn spawn_in_group(cmd: &mut Command) -> io::Result<(Child, ProcessGroup)> {
    cmd.creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP);
    let group = ProcessGroup {
        job: create_kill_on_close_job(),
    };
    let child = cmd.spawn()?;
    if !group.job.is_null() {
        // SAFETY: `group.job` and `child.as_raw_handle()` are valid Win32 handles.
        let assigned = unsafe { AssignProcessToJobObject(group.job, child.as_raw_handle()) != 0 };
        if !assigned {
            return Ok((child, ProcessGroup { job: null_mut() }));
        }
    }
    Ok((child, group))
}

impl ProcessGroup {
    pub fn require_job(&self) -> io::Result<()> {
        if self.job.is_null() {
            return Err(io::Error::other(
                "未能建立独立的 Windows 作业，未启动测试命令",
            ));
        }
        Ok(())
    }

    pub fn finish(&self, child: &mut Child, _grace: Duration) -> io::Result<()> {
        self.require_job()?;
        // SAFETY: the job belongs to this invocation, including after its leader exits.
        if unsafe { TerminateJobObject(self.job, 1) } == 0 {
            return Err(io::Error::last_os_error());
        }
        child.wait().map(|_| ())
    }

    pub fn kill_tree(&mut self, child: &mut Child) -> io::Result<()> {
        if !self.job.is_null() {
            // SAFETY: `self.job` is a valid Job Object handle; terminating it kills all processes in the tree.
            unsafe {
                TerminateJobObject(self.job, 1);
            }
        }
        let _ = child.kill();
        let _ = child.wait();
        Ok(())
    }
}

pub fn create_private_file(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(path)
}

pub fn same_inode(_file: &File, path: &Path) -> io::Result<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(m) => Ok(!m.file_type().is_symlink()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

pub fn open_for_lock_probe(path: &Path) -> io::Result<File> {
    OpenOptions::new().read(true).write(true).open(path)
}

pub fn is_sharing_violation(err: &io::Error) -> bool {
    matches!(err.raw_os_error(), Some(32 | 33))
}

pub fn is_transient_fs_lock_error(err: &io::Error) -> bool {
    is_sharing_violation(err) || err.kind() == io::ErrorKind::PermissionDenied
}

pub fn file_inode(_meta: &Metadata) -> u64 {
    0
}

pub fn file_stamp(path: &Path) -> Option<super::FileStamp> {
    let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    wide.push(0);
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
    // SAFETY: `handle` is valid and `info` points to writable memory.
    let ok = unsafe { GetFileInformationByHandle(handle, info.as_mut_ptr()) };
    unsafe {
        CloseHandle(handle);
    }
    if ok == 0 {
        return None;
    }
    let info = unsafe { info.assume_init() };
    let idx = (u64::from(info.file_index_high) << 32) | u64::from(info.file_index_low);
    let len = (u64::from(info.file_size_high) << 32) | u64::from(info.file_size_low);
    let mtime = (u64::from(info.last_write_time.high) << 32) | u64::from(info.last_write_time.low);
    Some(super::FileStamp {
        id: super::FileIdentity::new(u64::from(info.volume_serial_number), idx),
        len,
        modified: u128::from(mtime),
    })
}

pub fn stderr_is_file(path: &Path) -> bool {
    let Some(target) = super::file_identity(path) else {
        return false;
    };
    let handle = std::io::stderr().as_raw_handle();
    if handle.is_null() || handle == INVALID_HANDLE_VALUE {
        return false;
    }
    let mut info = std::mem::MaybeUninit::<ByHandleFileInformation>::zeroed();
    // SAFETY: `handle` is stderr's Win32 handle and `info` points to writable memory.
    let ok = unsafe { GetFileInformationByHandle(handle, info.as_mut_ptr()) };
    if ok == 0 {
        return false;
    }
    let info = unsafe { info.assume_init() };
    let idx = (u64::from(info.file_index_high) << 32) | u64::from(info.file_index_low);
    let id = super::FileIdentity::new(u64::from(info.volume_serial_number), idx);
    id == target
}

pub fn set_executable(_path: &Path) -> io::Result<()> {
    Ok(())
}

fn terminate_handle(pid: u32) -> bool {
    // SAFETY: OpenProcess/TerminateProcess/CloseHandle are standard Win32 calls.
    unsafe {
        let handle = OpenProcess(PROCESS_TERMINATE, 0, pid);
        if handle.is_null() {
            return false;
        }
        let ok = TerminateProcess(handle, 1) != 0;
        CloseHandle(handle);
        ok
    }
}

pub fn kill_pid(pid: u32) -> bool {
    terminate_handle(pid)
}

pub fn terminate_pid(pid: u32) -> bool {
    terminate_handle(pid)
}

pub fn is_process_alive(pid: u32) -> bool {
    // SAFETY: OpenProcess/GetExitCodeProcess/CloseHandle are standard Win32 calls.
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return false;
        }
        let mut code: u32 = 0;
        let ok = GetExitCodeProcess(handle, &mut code) != 0;
        CloseHandle(handle);
        ok && code == STILL_ACTIVE
    }
}

pub fn local_socket_connectable(_path: &Path, _timeout: Duration) -> bool {
    false
}

pub fn send_local_socket(_path: &Path, _bytes: &[u8], _timeout: Duration) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "这个平台还不支持 Unix 域套接字",
    ))
}

pub fn sleep_command(secs: u32) -> (OsString, Vec<String>) {
    (
        OsString::from("cmd"),
        vec!["/C".into(), format!("ping -n {} 127.0.0.1 >nul", secs + 1)],
    )
}

pub fn grandchild_sleep_command(_pid_file: &Path, _secs: u32) -> Option<(OsString, Vec<String>)> {
    None
}

pub struct TestLocalSocket;

pub fn bind_test_local_socket(_path: &Path) -> Option<TestLocalSocket> {
    None
}
