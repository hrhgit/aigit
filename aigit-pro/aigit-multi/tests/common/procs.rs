//! 测试子进程守卫（`Drop` 强杀整棵进程树）与常驻进程收尾/残留检查。

use crate::common::{Machine, multi_bin};
use aigit_plugin_kit::fsutil;
use aigit_plugin_kit::platform::{self, ProcessGroupChild};
use std::fs::{self, File};
use std::io::Read;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

const GRACEFUL_STOP_LIMIT: Duration = Duration::from_secs(5);
const FORCE_KILL_WAIT: Duration = Duration::from_secs(5);

/// 受管的测试子进程（独立进程组 / Job Object）：
/// 未显式等待回收时，`Drop`（含断言失败 unwind）自动强杀整棵进程树并回收句柄。
pub struct ManagedChild {
    child: Option<ProcessGroupChild>,
}

impl ManagedChild {
    pub fn spawn(cmd: &mut Command) -> Self {
        let child = ProcessGroupChild::spawn(cmd).expect("spawn managed child");
        Self { child: Some(child) }
    }

    pub fn id(&self) -> Option<u32> {
        self.child.as_ref().map(ProcessGroupChild::id)
    }

    pub fn kill_and_wait(&mut self) {
        if let Some(mut c) = self.child.take() {
            let _ = c.kill_tree();
        }
    }

    /// 只用于等待这个子进程独自负责的结果。先看退出状态再查结果，避免漏掉退出前的最后一次写入。
    pub fn wait_for_result(&mut self, what: &str, mut ready: impl FnMut() -> bool) {
        let child = self.child.as_mut().expect("managed child already waited");
        crate::common::wait_for(what, || {
            let exit = child.try_wait().unwrap();
            if ready() {
                return true;
            }
            if let Some(status) = exit {
                panic!("等待 {what} 时子进程已退出（pid={}，{status}）", child.id());
            }
            false
        });
    }

    /// 限时等待子进程结束并收集输出；超时则强杀整棵进程树并 panic 报出卡在哪。
    pub fn wait_output(mut self, what: &str, limit: Duration) -> Output {
        let mut child = self.child.take().expect("managed child already waited");
        let stdout = child.take_stdout().map(|mut pipe| {
            std::thread::spawn(move || {
                let mut buf = Vec::new();
                let _ = pipe.read_to_end(&mut buf);
                buf
            })
        });
        let stderr = child.take_stderr().map(|mut pipe| {
            std::thread::spawn(move || {
                let mut buf = Vec::new();
                let _ = pipe.read_to_end(&mut buf);
                buf
            })
        });
        let start = Instant::now();
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) if start.elapsed() < limit => {
                    std::thread::sleep(Duration::from_millis(15));
                }
                Ok(None) => {
                    let pid = child.id();
                    let _ = child.kill_tree();
                    let out = stdout
                        .and_then(|h| h.join().ok())
                        .map(|b| String::from_utf8_lossy(&b).into_owned())
                        .unwrap_or_default();
                    let err = stderr
                        .and_then(|h| h.join().ok())
                        .map(|b| String::from_utf8_lossy(&b).into_owned())
                        .unwrap_or_default();
                    panic!(
                        "等了 {limit:?} 子进程（pid={pid}）仍未结束，已杀整棵进程树：{what}\nstdout:\n{out}\nstderr:\n{err}"
                    );
                }
                Err(e) => {
                    let _ = child.kill_tree();
                    panic!("等待子进程失败（{what}）：{e}");
                }
            }
        };
        let out = stdout.and_then(|h| h.join().ok()).unwrap_or_default();
        let err = stderr.and_then(|h| h.join().ok()).unwrap_or_default();
        Output {
            status,
            stdout: out,
            stderr: err,
        }
    }
}

impl Drop for ManagedChild {
    fn drop(&mut self) {
        self.kill_and_wait();
    }
}

/// 启动受管的常驻 `aigit-multi run`（`Drop` 时自动强杀整棵进程树）。
pub fn spawn_daemon(m: &Machine, extra: &[(&str, &str)]) -> ManagedChild {
    let mut cmd = m.inner.command(multi_bin(), m.repo());
    cmd.args(["run"])
        .env("AIGIT_EXE", &m.inner.aigit)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in extra {
        cmd.env(k, v);
    }
    ManagedChild::spawn(&mut cmd)
}

/// 启动受管的常驻 `aigit-multi run`，并把标准错误接到给定日志文件。
pub fn spawn_daemon_with_log(m: &Machine, log_file: File, extra: &[(&str, &str)]) -> ManagedChild {
    let mut cmd = m.inner.command(multi_bin(), m.repo());
    cmd.args(["run"])
        .env("AIGIT_EXE", &m.inner.aigit)
        .stdout(Stdio::piped())
        .stderr(Stdio::from(log_file));
    for (k, v) in extra {
        cmd.env(k, v);
    }
    ManagedChild::spawn(&mut cmd)
}

/// 启动受管的带 `AIGIT_TEST_PAUSE` 暂停点的 `aigit-multi` 子进程。
pub fn spawn_paused(
    m: &Machine,
    args: &[&str],
    pause_spec: &str,
    extra: &[(&str, &str)],
) -> ManagedChild {
    let mut cmd = m.inner.command(multi_bin(), m.repo());
    cmd.args(args)
        .env("AIGIT_EXE", &m.inner.aigit)
        .env("AIGIT_NO_RUNNER", "1")
        .env("AIGIT_TEST_PAUSE", pause_spec)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in extra {
        cmd.env(k, v);
    }
    ManagedChild::spawn(&mut cmd)
}

/// 封装暂停点目录创建、等待 `reached`、写 `go` 放行与收尾等待的测试帮手。
pub struct PausedRun {
    dir: PathBuf,
    child: ManagedChild,
}

impl PausedRun {
    pub fn spawn(
        m: &Machine,
        args: &[&str],
        point: &str,
        dir: PathBuf,
        extra: &[(&str, &str)],
    ) -> Self {
        fs::create_dir_all(&dir).expect("create pause dir");
        let spec = format!("{point}={}", dir.display());
        let child = spawn_paused(m, args, &spec, extra);
        Self { dir, child }
    }

    pub fn wait_ready(&self, what: &str) {
        crate::common::wait_until(what, crate::common::WAIT_LIMIT, || {
            self.dir.join("reached").exists()
        });
    }

    pub fn release(&self) {
        fs::write(self.dir.join("go"), "").expect("write pause go");
    }

    pub fn release_and_wait(self, what: &str) -> Output {
        self.release();
        self.child.wait_output(what, crate::common::WAIT_LIMIT)
    }

    pub fn kill_and_wait(&mut self) {
        self.child.kill_and_wait();
    }
}

/// 停止试验场里所有机器的常驻进程与后台锁：先删配置温和停机，超限未退则强杀残留进程。
pub fn stop_cluster_daemons(machines: &[Machine], roots: &[PathBuf], multi_locks: &[PathBuf]) {
    for m in machines {
        if m.inner.repo.join(".git").exists() {
            let _ = m.inner.git_try(
                &m.inner.repo,
                &["config", "--unset-all", "aigit-multi.remote"],
            );
            let _ = m
                .inner
                .git_try(&m.inner.repo, &["config", "--unset-all", "aigit.onEvent"]);
        }
    }

    let data_dirs: Vec<_> = machines.iter().map(Machine::data_dir).collect();
    aigit_test_kit::wait_centers_idle(&data_dirs, multi_locks, GRACEFUL_STOP_LIMIT);

    // 锁释放后给刚退出的进程极短窗口完成内核态收尾，再核对是否还有残留进程。
    let settle_until = Instant::now() + Duration::from_millis(500);
    while Instant::now() < settle_until {
        if residual_cluster_processes(roots, multi_locks).is_empty() {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }

    // 仍有进程或锁未退（例如断言失败时常驻卡在暂停点/挂起远端）：强杀并等干净。
    let force_until = Instant::now() + FORCE_KILL_WAIT;
    while Instant::now() < force_until {
        let residual = residual_cluster_processes(roots, multi_locks);
        if residual.is_empty() {
            return;
        }
        kill_residual_pids(machines, roots);
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn kill_residual_pids(machines: &[Machine], roots: &[PathBuf]) {
    for (pid, _) in matching_os_processes(roots) {
        let _ = platform::kill_pid(pid);
    }
    for m in machines {
        let lock_path = m.data_dir().join("multi").join("daemon.lock");
        if fsutil::probe_lock_busy(&lock_path).unwrap_or(false)
            && let Ok(text) = fs::read_to_string(&lock_path)
            && let Ok(pid) = text.trim().parse::<u32>()
        {
            let _ = platform::kill_pid(pid);
        }
    }
}

/// 列出仍挂在本试验场目录或锁上的残留进程 / 占锁记录；空列表表示已清干净。
pub fn residual_cluster_processes(roots: &[PathBuf], multi_locks: &[PathBuf]) -> Vec<String> {
    let mut found: Vec<String> = matching_os_processes(roots)
        .into_iter()
        .map(|(pid, desc)| format!("pid={pid} ({desc})"))
        .collect();
    for lock in multi_locks {
        if fsutil::probe_lock_busy(lock).unwrap_or(false) {
            found.push(format!("busy lock {}", lock.display()));
        }
    }
    found
}

/// 本机的一个进程，以及它的程序文件和当前目录。只给测试收尾和核对用。
pub struct OsProcess {
    pub pid: u32,
    pub ppid: u32,
    pub places: Vec<PathBuf>,
}

#[cfg(target_os = "linux")]
pub fn os_processes() -> Vec<OsProcess> {
    let entries = fs::read_dir("/proc").unwrap();
    entries
        .filter_map(|entry| {
            let dir = entry.ok()?.path();
            let pid = dir.file_name()?.to_str()?.parse().ok()?;
            let stat = fs::read_to_string(dir.join("stat")).ok()?;
            // 进程名可以含空格和右括号，最后一个右括号之后才是状态和父进程号。
            let ppid = stat.rsplit_once(')')?.1.split_whitespace().nth(1)?;
            let places = ["exe", "cwd"].map(|name| fs::read_link(dir.join(name)).ok());
            Some(OsProcess {
                pid,
                ppid: ppid.parse().ok()?,
                places: places.into_iter().flatten().collect(),
            })
        })
        .collect()
}

#[cfg(target_os = "macos")]
pub fn os_processes() -> Vec<OsProcess> {
    // 每行首字母说明内容：p 进程号，R 父进程号，n 路径。没有权限看的进程自动略过。
    let out = Command::new("/usr/sbin/lsof")
        .args(["-nPw", "-d", "cwd,txt", "-F", "pRn"])
        .output()
        .unwrap();
    let mut found: Vec<OsProcess> = Vec::new();
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        let (kind, value) = line.split_at(1);
        match (kind, found.last_mut()) {
            ("p", _) => found.push(OsProcess {
                pid: value.parse().unwrap(),
                ppid: 0,
                places: Vec::new(),
            }),
            ("R", Some(process)) => process.ppid = value.parse().unwrap(),
            ("n", Some(process)) => process.places.push(value.into()),
            _ => {}
        }
    }
    found
}

/// Windows 上没有轻便的办法列出当前目录，只靠进程树和锁收尾。
#[cfg(windows)]
pub fn os_processes() -> Vec<OsProcess> {
    Vec::new()
}

fn matching_os_processes(roots: &[PathBuf]) -> Vec<(u32, String)> {
    let mut prefixes = roots.to_vec();
    prefixes.extend(roots.iter().filter_map(|root| fs::canonicalize(root).ok()));
    os_processes()
        .into_iter()
        .filter(|process| process.pid != std::process::id())
        .filter_map(|process| {
            let hit = process
                .places
                .iter()
                .find(|place| prefixes.iter().any(|root| place.starts_with(root)))?;
            Some((process.pid, hit.display().to_string()))
        })
        .collect()
}
