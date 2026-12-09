//! Linux 信号屏蔽、等待、进程组转发与后台守护脱离（`setsid`）。

use crate::{Error, Result, StopReason};
use std::io::ErrorKind;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::process::Command;

/// 强杀信号号（`SIGKILL`）。
pub const SIGKILL: i32 = libc::SIGKILL;

/// 叫停的信号：`SIGINT`、`SIGTERM`、`SIGHUP`。
fn stop_signals() -> libc::sigset_t {
    // SAFETY: sigemptyset/sigaddset 只写这个本地的集合。
    unsafe {
        let mut set: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        for sig in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
            libc::sigaddset(&mut set, sig);
        }
        set
    }
}

/// 挡住叫停的信号，留给 [`wait_stop_signal`] 收。要在起别的线程之前调，它们照样挡着。
pub fn block_stop_signals() -> Result<()> {
    let set = stop_signals();
    // SAFETY: `set` 是合法的信号集合，不要旧的。
    let rc = unsafe { libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut()) };
    if rc != 0 {
        return Err(Error::new("io", format!("挡不住信号：{rc}")));
    }
    Ok(())
}

/// 等到收到叫停的信号，返回信号号。
pub fn wait_stop_signal() -> Result<i32> {
    let set = stop_signals();
    let mut sig = 0;
    // SAFETY: `set` 合法，`sig` 可写。
    let rc = unsafe { libc::sigwait(&set, &mut sig) };
    if rc != 0 {
        return Err(Error::new("io", format!("等信号失败：{rc}")));
    }
    Ok(sig)
}

/// 同时等待外部终止信号（`signalfd`）或控制端 `stop` 发来的 `eventfd` 唤醒（不再自发 `SIGTERM`，C2）。
pub fn wait_stop_or_event(event_fd: RawFd) -> Result<StopReason> {
    let set = stop_signals();
    // SAFETY: `set` 已初始化，创建非阻塞 CLOEXEC signalfd。
    let sfd = unsafe { libc::signalfd(-1, &set, libc::SFD_CLOEXEC | libc::SFD_NONBLOCK) };
    if sfd < 0 {
        return Err(Error::new(
            "io",
            format!("创建 signalfd 失败：{}", std::io::Error::last_os_error()),
        ));
    }
    // SAFETY: `sfd` 刚由 libc::signalfd 成功返回。
    let sig_fd = unsafe { OwnedFd::from_raw_fd(sfd) };

    loop {
        let mut pfds = [
            libc::pollfd {
                fd: sig_fd.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: event_fd,
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        // SAFETY: `pfds` 是长度为 2 的有效栈数组。
        let rc = unsafe { libc::poll(pfds.as_mut_ptr(), 2, -1) };
        if rc < 0 {
            let e = std::io::Error::last_os_error();
            if e.kind() == ErrorKind::Interrupted {
                continue;
            }
            return Err(Error::new("io", format!("等停止事件失败：{e}")));
        }
        if (pfds[1].revents & libc::POLLIN) != 0 {
            return Ok(StopReason::Unmount);
        }
        if (pfds[0].revents & libc::POLLIN) != 0 {
            let mut info: libc::signalfd_siginfo = unsafe { std::mem::zeroed() };
            let n = unsafe {
                libc::read(
                    sig_fd.as_raw_fd(),
                    (&mut info as *mut libc::signalfd_siginfo).cast::<libc::c_void>(),
                    std::mem::size_of::<libc::signalfd_siginfo>(),
                )
            };
            if n == std::mem::size_of::<libc::signalfd_siginfo>() as isize {
                return Ok(StopReason::Signal(info.ssi_signo as i32));
            }
            let e = std::io::Error::last_os_error();
            if e.kind() == ErrorKind::WouldBlock || e.kind() == ErrorKind::Interrupted {
                continue;
            }
            return Err(Error::new("io", format!("读取 signalfd 失败：{e}")));
        }
    }
}

/// 非阻塞取走一个待处理的叫停信号；没有则返回 `None`。
pub fn try_take_stop_signal() -> Option<i32> {
    let set = stop_signals();
    let ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `set`、`ts` 均合法；info 指针可为 null。
    let rc = unsafe { libc::sigtimedwait(&set, std::ptr::null_mut(), &ts) };
    (rc > 0).then_some(rc)
}

/// 标准输入是不是终端（TTY）。交互终端里保留前台进程组，非交互时给子命令建独立进程组。
pub fn stdin_is_tty() -> bool {
    // SAFETY: isatty 只查询 fd 属性，无内存副作用。
    unsafe { libc::isatty(libc::STDIN_FILENO) != 0 }
}

/// 为子进程配置信号屏蔽字与独立进程组（`exec` 前生效）。
pub fn prepare_child(cmd: &mut Command, unblock_stop: bool, own_pgrp: bool) {
    use std::os::unix::process::CommandExt;
    if own_pgrp {
        cmd.process_group(0);
    }
    if unblock_stop {
        let set = stop_signals();
        // SAFETY: `sigprocmask` 是 POSIX 异步信号安全函数，只读局部拷贝的 `set`。
        unsafe {
            cmd.pre_exec(move || {
                if libc::sigprocmask(libc::SIG_UNBLOCK, &set, std::ptr::null_mut()) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
}

/// 给子进程或整个子进程组转发信号（`sig <= 0` 或非正 PID 时忽略）。
pub fn send_signal(pid: u32, sig: i32, pgrp: bool) {
    if let Ok(pid) = i32::try_from(pid)
        && pid > 0
        && sig > 0
    {
        let target = if pgrp { -pid } else { pid };
        // SAFETY: 向已确认的子进程或子进程组发信号。
        unsafe {
            libc::kill(target, sig);
        }
    }
}

/// 进程组 `pid` 里是否还有活着的进程。
pub fn pgrp_alive(pid: u32) -> bool {
    let Ok(pid) = i32::try_from(pid) else {
        return false;
    };
    if pid <= 0 {
        return false;
    }
    // SAFETY: 信号 0 只探测进程组存在性，不发送真实信号。
    let rc = unsafe { libc::kill(-pid, 0) };
    rc == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

/// 让后台守护子进程建独立会话（`setsid`），不随调用方终端退出收到 `SIGHUP`。
pub fn prepare_detached(cmd: &mut Command) {
    use std::os::unix::process::CommandExt;
    // SAFETY: `setsid` 是 POSIX 异步信号安全函数，无内存访问。
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
}
