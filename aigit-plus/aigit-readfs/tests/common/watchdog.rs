//! 挂载测试硬限时守卫：整条测试超限时立刻 `SIGKILL` 本测试启动的子进程（含 `SIGSTOP` 冻结的守护），
//! 懒卸载本测试根目录下的所有 FUSE 挂载点，并报出卡在哪一步，避免单条卡死拖住全套测试。

#![cfg(target_os = "linux")]

use super::{CLEAN_PREFIX_ENV, Scratch, mounts_under, readfs, send_sig, try_output_timeout};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

/// 每条挂载相关测试的总时长上限。
pub const TEST_DEADLINE: Duration = Duration::from_secs(120);

/// 单条测试的作用域状态：记录当前步骤、已启动子进程 PID 与临时根目录，供超时/panic 强制收场。
pub struct TestScope {
    root: PathBuf,
    canon_root: PathBuf,
    step: Mutex<String>,
    pids: Mutex<Vec<u32>>,
}

impl TestScope {
    pub fn new(root: PathBuf) -> Self {
        let canon_root = std::fs::canonicalize(&root).unwrap_or_else(|_| root.clone());
        Self {
            root,
            canon_root,
            step: Mutex::new("初始化".to_string()),
            pids: Mutex::new(Vec::new()),
        }
    }

    pub fn step(&self, label: impl Into<String>) {
        *self.step.lock().unwrap_or_else(|e| e.into_inner()) = label.into();
    }

    pub fn current_step(&self) -> String {
        self.step.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn track_pid(&self, pid: u32) {
        let mut list = self.pids.lock().unwrap_or_else(|e| e.into_inner());
        if !list.contains(&pid) {
            list.push(pid);
        }
    }

    /// 构造只扫描本测试根目录的 `aigit-readfs clean` 命令。
    pub fn clean_cmd(&self) -> Command {
        let mut cmd = readfs();
        cmd.env(CLEAN_PREFIX_ENV, &self.canon_root).arg("clean");
        cmd
    }

    /// 强杀本测试全部受管与根目录关联子进程（含 `SIGSTOP` 冻结进程），并卸载本根目录下全部挂载。
    pub fn force_cleanup(&self) {
        let me = std::process::id();
        let mut targets: BTreeSet<u32> = self
            .pids
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .copied()
            .filter(|&p| p != me)
            .collect();
        for pid in proc_pids_for_root(&self.root, &self.canon_root, me) {
            targets.insert(pid);
        }
        // 一并收掉这些进程派生的直接子进程（如 `aigit-readfs run` 下的 `sleep`）。
        for child in direct_children_of(&targets, me) {
            targets.insert(child);
        }
        for &pid in &targets {
            let _ = send_sig(pid, "-KILL");
        }
        let wait_end = Instant::now() + Duration::from_secs(2);
        while Instant::now() < wait_end && targets.iter().any(|&p| pid_alive(p)) {
            std::thread::sleep(Duration::from_millis(20));
        }
        for mp in mounts_under(&self.canon_root) {
            let mut fm = Command::new("fusermount3");
            fm.args(["-u", "-z", "--"]).arg(&mp);
            let _ = try_output_timeout(&mut fm, Duration::from_secs(5));
        }
        let mp_end = Instant::now() + Duration::from_secs(2);
        while Instant::now() < mp_end && !mounts_under(&self.canon_root).is_empty() {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

fn proc_pids_for_root(root: &Path, canon_root: &Path, skip_pid: u32) -> Vec<u32> {
    let r1 = root.to_string_lossy();
    let r2 = canon_root.to_string_lossy();
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let Ok(pid) = entry.file_name().to_string_lossy().parse::<u32>() else {
            continue;
        };
        if pid == skip_pid {
            continue;
        }
        let Ok(raw) = std::fs::read(entry.path().join("cmdline")) else {
            continue;
        };
        let cmdline = String::from_utf8_lossy(&raw);
        if cmdline.contains(r1.as_ref()) || cmdline.contains(r2.as_ref()) {
            out.push(pid);
        }
    }
    out
}

fn direct_children_of(parents: &BTreeSet<u32>, skip_pid: u32) -> Vec<u32> {
    if parents.is_empty() {
        return Vec::new();
    }
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let Ok(pid) = entry.file_name().to_string_lossy().parse::<u32>() else {
            continue;
        };
        if pid == skip_pid || parents.contains(&pid) {
            continue;
        }
        let Ok(stat) = std::fs::read_to_string(entry.path().join("stat")) else {
            continue;
        };
        let Some(rparen) = stat.rfind(')') else {
            continue;
        };
        let mut fields = stat[rparen + 1..].split_whitespace();
        let _state = fields.next();
        if let Some(ppid) = fields.next().and_then(|s| s.parse::<u32>().ok())
            && parents.contains(&ppid)
        {
            out.push(pid);
        }
    }
    out
}

fn pid_alive(pid: u32) -> bool {
    let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
        return false;
    };
    let Some(rparen) = stat.rfind(')') else {
        return false;
    };
    let state = stat[rparen + 1..].split_whitespace().next().unwrap_or("");
    !matches!(state, "Z" | "X" | "x" | "")
}

/// 清理路径（`Drop`）专用：带上限超时的挂载点清理（先 `clean --mountpoint`，再 `fusermount3 -u -z`），绝不无限阻塞。
pub fn clean_mountpoint_bounded(mp: &Path) {
    let mut clean = readfs();
    clean.args(["clean", "--mountpoint"]).arg(mp);
    let _ = try_output_timeout(&mut clean, Duration::from_secs(10));
    if super::mounted(mp) {
        let mut fm = Command::new("fusermount3");
        fm.args(["-u", "-z", "--"]).arg(mp);
        let _ = try_output_timeout(&mut fm, Duration::from_secs(10));
    }
}

/// 在独立工作线程上运行整条测试并施加重限时 `timeout`：
/// 超时时先 `SIGKILL` 本测试全部子进程（含被 `SIGSTOP` 停住的）并卸载本根目录下挂载点，
/// 再以明确步骤名 panic。
pub fn run_bounded_test(
    tag: &str,
    timeout: Duration,
    body: impl FnOnce(&Scratch, &TestScope) + Send + 'static,
) {
    let lab = Scratch::new(tag);
    let scope = Arc::new(TestScope::new(lab.root.clone()));
    let worker_scope = Arc::clone(&scope);
    let (tx, rx) = mpsc::channel();
    let handle = std::thread::spawn(move || {
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            body(&lab, &worker_scope);
        }));
        drop(lab);
        let _ = tx.send(res);
    });
    match rx.recv_timeout(timeout) {
        Ok(Ok(())) => {
            let _ = handle.join();
            let leftover = mounts_under(&scope.canon_root);
            if !leftover.is_empty() {
                scope.force_cleanup();
                panic!("测试 {tag} 结束后仍残留挂载点：{leftover:?}");
            }
        }
        Ok(Err(payload)) => {
            scope.force_cleanup();
            let _ = handle.join();
            std::panic::resume_unwind(payload);
        }
        Err(_) => {
            let stuck = scope.current_step();
            scope.force_cleanup();
            let _ = rx.recv_timeout(Duration::from_secs(3));
            let _ = std::fs::remove_dir_all(&scope.canon_root);
            panic!(
                "测试 {tag} 超过 {timeout:?} 仍未结束，卡在步骤：{stuck}；已 SIGKILL 子进程并卸载本测试挂载点"
            );
        }
    }
}
