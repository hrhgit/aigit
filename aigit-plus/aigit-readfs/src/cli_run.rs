//! `aigit-readfs run` 与 `cow run` 共用的执行和信号转发逻辑。
//!
//! 挂载前先屏蔽 `SIGINT`/`SIGTERM`/`SIGHUP`，并由独立线程监听：
//! - 信号在子进程启动前到达：跳过启动，立即干净卸载。
//! - 信号在启动中或运行中到达：仅由监听线程向子进程（非交互终端时向其独立进程组）转发一次，
//!   宽限 2 秒内继续转发后续信号，超时仍未退出则补发 `SIGKILL`，保证不卡住卸载。

use crate::{EXIT_NOT_FOUND, EXIT_SPAWN, add_record, emit, fail};
use aigit_readfs::{Error, Mount, signal};
use serde_json::json;
use std::path::Path;
use std::process::{Command, ExitStatus};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// 收到叫停信号后，给子进程（组）多长时间自行退出，超时再补 `SIGKILL`。
const STOP_GRACE: Duration = Duration::from_secs(2);

#[derive(Default)]
struct RunSignals {
    pid: Option<u32>,
    /// 主子进程已被 `child.wait()` 回收（M27：防止向已回收 PID 发信号或覆写正常退出码）。
    child_reaped: bool,
    done: bool,
    first_sig: Option<i32>,
}

enum ChildOutcome {
    Skipped(i32),
    Ran(ExitStatus, Option<i32>),
    SpawnError(std::io::Error),
}

/// 挂上（`mount` 拿到当前目录），在挂载点里跑命令，卸载，输出 JSON。
pub(crate) fn run(
    mount: impl FnOnce(&Path) -> Result<Mount, Error>,
    out: Option<&Path>,
    command: &[String],
) -> i32 {
    let cwd = match std::env::current_dir() {
        Ok(cwd) => cwd,
        Err(e) => return fail(&Error::new("io", format!("当前目录：{e}")), out),
    };
    let signals_blocked = signal::block_stop().is_ok();
    let own_pgrp = !signal::stdin_is_tty();
    let sig_state = Arc::new((Mutex::new(RunSignals::default()), Condvar::new()));
    if signals_blocked {
        spawn_signal_watcher(Arc::clone(&sig_state), own_pgrp);
    }

    let mount = match mount(&cwd) {
        Ok(mount) => mount,
        Err(e) => {
            finish_signals(&sig_state);
            return fail(&e, out);
        }
    };
    let cmd = build_command(&mount, &cwd, command, signals_blocked, own_pgrp);
    let source = mount.source().display().to_string();
    let lower = mount.lower().map(|p| p.display().to_string());
    let layer = mount.layer().map(|p| p.display().to_string());
    let mountpoint = mount.mountpoint().display().to_string();

    let outcome = run_child(cmd, &sig_state, own_pgrp);
    let unmounted = mount.unmount();
    finish_run(
        outcome,
        unmounted,
        &source,
        lower.as_deref(),
        layer.as_deref(),
        &mountpoint,
        out,
        &command[0],
    )
}

fn build_command(
    mount: &Mount,
    cwd: &Path,
    command: &[String],
    signals_blocked: bool,
    own_pgrp: bool,
) -> Command {
    // 当前目录在原目录里时，命令在挂载点里对应的位置跑；不然在挂载点的根上跑。
    let here = std::fs::canonicalize(cwd)
        .ok()
        .and_then(|c| mount.translate(&c))
        .unwrap_or_else(|| mount.mountpoint().to_path_buf());
    let mut cmd = Command::new(&command[0]);
    cmd.args(&command[1..])
        .current_dir(&here)
        .env("PWD", &here)
        .env("AIGIT_READFS_MOUNT", mount.mountpoint());
    if let (Some(lower), Some(layer)) = (mount.lower(), mount.layer()) {
        cmd.env("AIGIT_READFS_LOWER", lower)
            .env("AIGIT_READFS_LAYER", layer)
            .env_remove("AIGIT_READFS_SOURCE");
    } else {
        cmd.env("AIGIT_READFS_SOURCE", mount.source())
            .env_remove("AIGIT_READFS_LOWER")
            .env_remove("AIGIT_READFS_LAYER");
    }
    signal::prepare_child(&mut cmd, signals_blocked, own_pgrp);
    cmd
}

fn spawn_signal_watcher(state: Arc<(Mutex<RunSignals>, Condvar)>, own_pgrp: bool) {
    let _ = std::thread::Builder::new()
        .name("readfs-sig".into())
        .spawn(move || {
            watch_signals_with(
                &state,
                own_pgrp,
                STOP_GRACE,
                signal::wait_stop,
                signal::try_take_stop,
                |pid, sig| signal::send(pid, sig, own_pgrp),
            );
        });
}

fn watch_signals_with(
    state: &(Mutex<RunSignals>, Condvar),
    own_pgrp: bool,
    grace: Duration,
    wait_first: impl FnOnce() -> Result<i32, Error>,
    mut take_more: impl FnMut() -> Option<i32>,
    mut send: impl FnMut(u32, i32),
) {
    let Ok(sig) = wait_first() else {
        return;
    };
    let (lock, cvar) = state;
    let pid = {
        let mut s = lock.lock().unwrap_or_else(|e| e.into_inner());
        if s.done || (!own_pgrp && s.child_reaped) {
            return;
        }
        s.first_sig.get_or_insert(sig);
        while s.pid.is_none() && !s.done {
            s = cvar.wait(s).unwrap_or_else(|e| e.into_inner());
        }
        if s.done || (!own_pgrp && s.child_reaped) {
            return;
        }
        match s.pid {
            Some(pid) => pid,
            None => return,
        }
    };
    send(pid, sig);

    let deadline = Instant::now() + grace;
    loop {
        while let Some(next_sig) = take_more() {
            send(pid, next_sig);
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        let step = remaining.min(Duration::from_millis(50));
        let s = lock.lock().unwrap_or_else(|e| e.into_inner());
        if s.done || (!own_pgrp && s.child_reaped) {
            return;
        }
        if remaining.is_zero() {
            send(pid, signal::SIGKILL);
            return;
        }
        let (s, _) = cvar
            .wait_timeout(s, step)
            .unwrap_or_else(|e| e.into_inner());
        if s.done || (!own_pgrp && s.child_reaped) {
            return;
        }
    }
}

fn finish_signals(state: &(Mutex<RunSignals>, Condvar)) {
    let (lock, cvar) = state;
    let mut s = lock.lock().unwrap_or_else(|e| e.into_inner());
    s.pid = None;
    s.done = true;
    cvar.notify_all();
}

fn run_child(
    mut cmd: Command,
    state: &(Mutex<RunSignals>, Condvar),
    own_pgrp: bool,
) -> ChildOutcome {
    let (lock, cvar) = state;
    {
        let mut s = lock.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(sig) = s.first_sig {
            s.done = true;
            cvar.notify_all();
            return ChildOutcome::Skipped(sig);
        }
    }
    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(e) => {
            finish_signals(state);
            return ChildOutcome::SpawnError(e);
        }
    };
    let pid = child.id();
    {
        let mut s = lock.lock().unwrap_or_else(|e| e.into_inner());
        s.pid = Some(pid);
        cvar.notify_all();
    }
    let status = child.wait();
    // M27：回收主子进程后立刻单次加锁标记 `child_reaped`；若无信号或在非独立进程组下立刻清 pid
    // 并标记 done，避免延迟信号向已回收 PID 发 kill 或覆写正常退出码。
    let stop_sig = {
        let mut s = lock.lock().unwrap_or_else(|e| e.into_inner());
        s.child_reaped = true;
        let sig = s.first_sig;
        if sig.is_none() || !own_pgrp {
            s.pid = None;
            s.done = true;
            cvar.notify_all();
        }
        sig
    };
    if stop_sig.is_some() && own_pgrp {
        wait_pgrp_exit(pid, STOP_GRACE + Duration::from_millis(500));
        finish_signals(state);
    }
    match status {
        Ok(st) => ChildOutcome::Ran(st, stop_sig),
        Err(e) => ChildOutcome::SpawnError(e),
    }
}

fn wait_pgrp_exit(pid: u32, max_wait: Duration) {
    let deadline = Instant::now() + max_wait;
    while signal::pgrp_alive(pid) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[allow(clippy::too_many_arguments)]
fn finish_run(
    outcome: ChildOutcome,
    unmounted: aigit_readfs::Result<aigit_readfs::Unmounted>,
    source: &str,
    lower: Option<&str>,
    layer: Option<&str>,
    mountpoint: &str,
    out: Option<&Path>,
    prog: &str,
) -> i32 {
    let (code, sig) = match outcome {
        ChildOutcome::Skipped(sig) => (128 + sig, Some(sig)),
        ChildOutcome::Ran(status, stop_sig) => {
            let (mut code, mut sig) = aigit_readfs::exit_code(&status);
            if let Some(s) = stop_sig
                && sig.is_none()
            {
                sig = Some(s);
                code = 128 + s;
            }
            (code, sig)
        }
        ChildOutcome::SpawnError(e) => {
            let not_found = e.kind() == std::io::ErrorKind::NotFound;
            let err = Error::new("command", format!("运行不了 {prog}：{e}"));
            fail(&err, out);
            return if not_found {
                EXIT_NOT_FOUND
            } else {
                EXIT_SPAWN
            };
        }
    };
    let unmounted = match unmounted {
        Ok(u) => u,
        Err(e) => return fail(&e, out),
    };
    let mut res = json!({
        "ok": true,
        "exit_code": code,
        "signal": sig,
        "mountpoint": mountpoint,
        "lazy_unmount": unmounted.lazy,
    });
    if let (Some(lower), Some(layer)) = (lower, layer) {
        res["lower"] = json!(lower);
        res["layer"] = json!(layer);
    } else {
        res["source"] = json!(source);
    }
    add_record(&mut res, &unmounted.record);
    if unmounted.lazy {
        eprintln!("aigit-readfs：命令留下的进程还在用挂载点，只能懒卸载；记录截到卸载那一刻");
    }
    match emit(&res, out) {
        Ok(()) => code,
        Err(e) => fail(&e, None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    #[test]
    fn early_signal_waits_for_pid_forwards_once_and_escalates_to_sigkill() {
        let state = Arc::new((Mutex::new(RunSignals::default()), Condvar::new()));
        let sent = Arc::new(Mutex::new(Vec::<(u32, i32)>::new()));
        let watcher_state = Arc::clone(&state);
        let watcher_sent = Arc::clone(&sent);
        let mut extra = VecDeque::from([15]);

        let handle = std::thread::spawn(move || {
            watch_signals_with(
                &watcher_state,
                true,
                Duration::from_millis(80),
                || Ok(1), // 早到 SIGHUP
                || extra.pop_front(),
                |pid, sig| watcher_sent.lock().unwrap().push((pid, sig)),
            );
        });

        // 等监听线程先记下早到信号并开始等 pid。
        let deadline = Instant::now() + Duration::from_secs(2);
        while state.0.lock().unwrap().first_sig.is_none() {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(2));
        }
        // 模拟 spawn 在早到信号之后完成：填上 pid 并通知。
        {
            let mut s = state.0.lock().unwrap();
            s.pid = Some(4242);
            state.1.notify_all();
        }
        handle.join().unwrap();

        let got = sent.lock().unwrap().clone();
        assert_eq!(
            got,
            vec![(4242, 1), (4242, 15), (4242, signal::SIGKILL)],
            "早到信号应只转发一次，期间后续信号继续转发，超时补发 SIGKILL"
        );
    }

    #[test]
    fn early_signal_before_spawn_skips_sending_when_marked_done() {
        let state = Arc::new((Mutex::new(RunSignals::default()), Condvar::new()));
        let sent = Arc::new(Mutex::new(Vec::<(u32, i32)>::new()));
        let watcher_state = Arc::clone(&state);
        let watcher_sent = Arc::clone(&sent);

        let handle = std::thread::spawn(move || {
            watch_signals_with(
                &watcher_state,
                true,
                Duration::from_millis(80),
                || Ok(1),
                || None,
                |pid, sig| watcher_sent.lock().unwrap().push((pid, sig)),
            );
        });

        let deadline = Instant::now() + Duration::from_secs(2);
        while state.0.lock().unwrap().first_sig.is_none() {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(2));
        }
        finish_signals(&state);
        handle.join().unwrap();
        assert!(sent.lock().unwrap().is_empty());
    }

    #[test]
    fn m27_late_signal_after_reap_skips_send_and_keeps_exit_code() {
        let state = Arc::new((Mutex::new(RunSignals::default()), Condvar::new()));
        {
            let mut s = state.0.lock().unwrap();
            s.pid = Some(9999);
            s.child_reaped = true;
        }
        let sent = Arc::new(Mutex::new(Vec::<(u32, i32)>::new()));
        let watcher_sent = Arc::clone(&sent);

        // 非独立进程组模式下子进程已被回收，晚到信号既不向已复用风险的 PID 发信号，也不写入 first_sig。
        watch_signals_with(
            &state,
            false,
            Duration::from_millis(50),
            || Ok(15),
            || None,
            |pid, sig| watcher_sent.lock().unwrap().push((pid, sig)),
        );
        assert!(sent.lock().unwrap().is_empty());
        assert_eq!(state.0.lock().unwrap().first_sig, None);
    }
}
