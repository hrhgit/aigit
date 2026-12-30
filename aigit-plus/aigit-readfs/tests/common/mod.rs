//! aigit-readfs 测试共用：临时目录、仓库构造、后台守护、信号、暂停守卫与跨进程清理锁（C14）。
#![allow(dead_code, unused_imports)]

mod proc;
#[cfg(target_os = "linux")]
mod watchdog;

pub use aigit_plugin_kit::testing::{
    TestRepo, WAIT_LIMIT, expensive, run_output_timeout, wait_center_idle, wait_child_output,
    wait_for, wait_for_ok, wait_until,
};
pub use proc::{read_line_timeout, run_timeout, try_output_timeout, wait_dead_mount, wait_head};
#[cfg(target_os = "linux")]
pub use watchdog::{TEST_DEADLINE, TestScope, clean_mountpoint_bounded, run_bounded_test};

/// 测试隔离无参 `aigit-readfs clean` 所用的环境变量名（对应 `testhook::ENV_CLEAN_PREFIX`）。
pub const CLEAN_PREFIX_ENV: &str = "AIGIT_READFS_TEST_CLEAN_PREFIX";
use serde_json::Value;
use std::ffi::OsStr;
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, SystemTime};

/// 用完删掉的临时目录。
pub struct Scratch {
    inner: TestRepo,
}

impl Deref for Scratch {
    type Target = TestRepo;

    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        if std::env::var_os("AIGIT_TEST_KEEP").is_some() || std::thread::panicking() {
            return;
        }
        let data = self.inner.root.join("repo").join(".git").join("aigit");
        if data.is_dir() {
            let lowers = data.join("cow").join("lowers");
            wait_center_idle(
                &data,
                &[
                    lowers.join(".prune.lock"),
                    lowers.join(".prune-schedule.lock"),
                ],
                Duration::from_secs(30),
            );
        }
    }
}

impl Scratch {
    pub fn new(tag: &str) -> Self {
        Self {
            inner: TestRepo::scratch("aigit-readfs-test", tag),
        }
    }

    pub fn path(&self, rel: &str) -> PathBuf {
        self.inner.root.join(rel)
    }

    pub fn write(&self, rel: &str, text: &str) {
        self.inner.write(&self.inner.root, rel, text);
    }

    pub fn read(&self, rel: &str) -> String {
        self.inner.read(&self.inner.root, rel)
    }
}

/// 这台机器能不能挂；不能时打印原因，测试就此跳过（不算失败）。
pub fn fuse_or_skip(test: &str) -> bool {
    match aigit_readfs::check() {
        Ok(()) => true,
        Err(e) => {
            eprintln!("跳过 {test}：{}", e.message);
            false
        }
    }
}

pub fn readfs() -> Command {
    aigit_plugin_kit::testing::test_command(env!("CARGO_BIN_EXE_aigit-readfs"))
}

/// `aigit-readfs run --dir <dir> --out <out> -- <args>`，返回退出码和 JSON。
/// 隔离 `TMPDIR` 防止并行测试或宿主机上其他 `aigit-readfs` 扫描共享槽位目录干扰严格卸载（规则 3）。
pub fn run_in(dir: &Path, args: &[&str]) -> (i32, Value, Output) {
    let out = dir.with_extension("json");
    let tmpdir = dir.with_extension("tmpdir");
    let _ = std::fs::remove_dir_all(&tmpdir);
    std::fs::create_dir_all(&tmpdir).unwrap();
    let mut cmd = readfs();
    cmd.env("TMPDIR", &tmpdir)
        .arg("run")
        .arg("--dir")
        .arg(dir)
        .arg("--out")
        .arg(&out)
        .arg("--")
        .args(args);
    let output = run_timeout("aigit-readfs run", &mut cmd);
    let text = std::fs::read_to_string(&out).unwrap_or_default();
    let _ = std::fs::remove_file(&out);
    let _ = std::fs::remove_dir_all(&tmpdir);
    let json = serde_json::from_str(&text).unwrap_or(Value::Null);
    (output.status.code().unwrap_or(-1), json, output)
}

/// JSON 里某一组的路径。
pub fn set(json: &Value, kind: &str) -> Vec<String> {
    json[kind]
        .as_array()
        .unwrap_or_else(|| panic!("没有 {kind}：{json}"))
        .iter()
        .map(|v| v.as_str().unwrap().to_string())
        .collect()
}

/// `/proc/self/mountinfo` 里挂在 `root`（含子目录）下的所有挂载点。
pub fn mounts_under(root: &Path) -> Vec<PathBuf> {
    let info = std::fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
    let canon = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    info.lines()
        .filter_map(|l| l.split(' ').nth(4))
        .map(|f| PathBuf::from(f.replace("\\040", " ")))
        .filter(|p| p.starts_with(&canon))
        .collect()
}

/// `/proc/self/mountinfo` 里有没有这个挂载点。
pub fn mounted(mountpoint: &Path) -> bool {
    let info = std::fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
    let want = mountpoint.to_string_lossy().replace(' ', "\\040");
    info.lines()
        .any(|l| l.split(' ').nth(4) == Some(want.as_str()))
}

/// 跨进程（跨多个集成测试二进制）互斥全局 `aigit-readfs clean` 的文件锁（带超时上限，防无限等待）。
pub fn global_clean_lock() -> aigit_plugin_kit::fsutil::FileLock {
    let path = std::env::temp_dir().join("aigit-readfs-test-global-clean.lock");
    aigit_plugin_kit::fsutil::try_lock_exclusive_within(&path, WAIT_LIMIT)
        .expect("acquire global clean test lock")
        .unwrap_or_else(|| panic!("等待全局清理测试锁 {} 超过 {WAIT_LIMIT:?}", path.display()))
}

/// 隔离 git 全局/系统配置，把 `AIGIT_EXE` 与 `PATH` 指到本工作区编出的 `aigit` 与 `aigit-readfs`，
/// 防止宿主机已装的旧版本混入 `aigit.followCommand = "aigit readfs cow follow"` 调用。
pub fn git_env<'a>(lab: &Scratch, cmd: &'a mut Command) -> &'a mut Command {
    let config = lab.path("gitconfig");
    if !config.exists() {
        lab.write(
            "gitconfig",
            "[user]\n\tname = t\n\temail = t@example.invalid\n[init]\n\tdefaultBranch = main\n",
        );
    }
    let home = lab.path("home");
    let _ = std::fs::create_dir_all(&home);
    let readfs_bin = Path::new(env!("CARGO_BIN_EXE_aigit-readfs"));
    let aigit = aigit_plugin_kit::testing::aigit_bin(readfs_bin);
    let mut own_dirs = vec![readfs_bin.parent().unwrap().to_path_buf()];
    if let Some(aigit_dir) = aigit.parent()
        && !own_dirs.iter().any(|d| d == aigit_dir)
    {
        own_dirs.push(aigit_dir.to_path_buf());
    }
    let path = aigit_plugin_kit::testing::test_path(own_dirs);
    let has_home = cmd.get_envs().any(|(k, _)| k == "HOME");
    let has_xdg = cmd.get_envs().any(|(k, _)| k == "XDG_CONFIG_HOME");
    aigit_plugin_kit::aigit::clear_detached_env(cmd);
    if !has_home {
        cmd.env("HOME", &home);
    }
    if !has_xdg {
        cmd.env("XDG_CONFIG_HOME", home.join(".config"));
    }
    cmd.env("PATH", path)
        .env("GIT_CONFIG_GLOBAL", config)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("AIGIT_EXE", aigit)
}

pub fn git(lab: &Scratch, dir: &Path, args: &[&str]) -> String {
    let mut cmd = Command::new(aigit_plugin_kit::platform::git_program());
    cmd.current_dir(dir).args(args);
    let out = run_timeout("git", git_env(lab, &mut cmd));
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

pub fn parse_json(out: &Output) -> Value {
    serde_json::from_slice(&out.stdout).unwrap_or_else(|_| {
        panic!(
            "not json (code={:?}): stdout={} stderr={}",
            out.status.code(),
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
    })
}

fn aigit_with_env(lab: &Scratch, dir: &Path, args: &[&str], envs: &[(&str, &str)]) -> Value {
    let bin = aigit_plugin_kit::testing::aigit_bin(env!("CARGO_BIN_EXE_aigit-readfs"));
    let mut cmd = Command::new(bin);
    cmd.current_dir(dir).arg("--json").args(args);
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let out = run_timeout("aigit", git_env(lab, &mut cmd));
    assert!(
        out.status.success(),
        "aigit {args:?}: stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    parse_json(&out)
}

pub fn aigit_quiet(lab: &Scratch, dir: &Path, args: &[&str]) -> Value {
    aigit_with_env(lab, dir, args, &[("AIGIT_NO_RUNNER", "1")])
}

/// 等待 `repo` 中心上的后台 `queue run`、中心锁与自动下层清理锁全部释放。
pub fn settle_repo(lab: &Scratch, repo: &Path) {
    wait_for_ok("readfs repo queue runner to settle", || {
        let r = aigit_quiet(lab, repo, &["queue", "run"]);
        if r["running"] == false {
            Ok(())
        } else {
            Err(r)
        }
    });
    let data = repo.join(".git").join("aigit");
    let lowers = data.join("cow").join("lowers");
    wait_center_idle(
        &data,
        &[
            lowers.join(".prune.lock"),
            lowers.join(".prune-schedule.lock"),
        ],
        WAIT_LIMIT,
    );
}

pub fn aigit(lab: &Scratch, dir: &Path, args: &[&str]) -> Value {
    aigit_with_env(lab, dir, args, &[])
}

/// 等文件出现（用于测试暂停点 `reached` 或子进程就绪文件，统一 120s 截止时间并报最后状态）。
pub fn wait_for_file(path: &Path, what: &str) {
    wait_for_ok(what, || {
        if path.exists() {
            Ok(())
        } else {
            let siblings = path
                .parent()
                .and_then(|p| std::fs::read_dir(p).ok())
                .map(|rd| {
                    rd.flatten()
                        .map(|e| e.file_name().to_string_lossy().into_owned())
                        .collect::<Vec<_>>()
                });
            Err(format!(
                "path={} 不存在，父目录内容={siblings:?}",
                path.display()
            ))
        }
    });
}

/// `AIGIT_READFS_TEST_PAUSE` 守卫：`Drop` 时自动写 `go`，防止测试 panic 后子进程卡在暂停点（C14）。
pub struct PauseGuard {
    dir: PathBuf,
}

impl PauseGuard {
    pub fn new(dir: PathBuf) -> Self {
        Self { dir }
    }

    pub fn env_val(&self, name: &str) -> String {
        format!("{name}:{}", self.dir.display())
    }

    pub fn reached_path(&self) -> PathBuf {
        self.dir.join("reached")
    }

    pub fn wait_reached(&self, what: &str) {
        wait_for_file(&self.reached_path(), what);
    }

    pub fn release(&self) {
        let _ = std::fs::create_dir_all(&self.dir);
        let _ = std::fs::write(self.dir.join("go"), "go\n");
    }
}

impl Drop for PauseGuard {
    fn drop(&mut self) {
        self.release();
    }
}

/// 统一把文件或目录的修改时间回拨 `secs` 秒，不吞错误（C14）。
pub fn set_mtime_ago(path: &Path, secs: u64) {
    let old = SystemTime::now() - Duration::from_secs(secs);
    let times = std::fs::FileTimes::new().set_modified(old);
    let file = std::fs::OpenOptions::new()
        .write(true)
        .open(path)
        .or_else(|_| std::fs::File::open(path))
        .unwrap_or_else(|e| panic!("open {} for set_times failed: {e}", path.display()));
    file.set_times(times)
        .unwrap_or_else(|e| panic!("set_times {} failed: {e}", path.display()));
}

/// 统一给进程发信号（替代各测试内联 `Command::new("kill")`）。
pub fn send_sig(pid: u32, sig: &str) -> bool {
    Command::new("kill")
        .args([sig, &pid.to_string()])
        .status()
        .is_ok_and(|s| s.success())
}

/// 建一个含 `count` 次提交并已 `aigit init` 的隔离仓库，返回 `(repo, commits)`。
pub fn repo_with_commits(lab: &Scratch, count: usize) -> (PathBuf, Vec<String>) {
    let repo = lab.path("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(lab, &repo, &["init", "-q", "-b", "main"]);
    let mut commits = Vec::new();
    for i in 0..count {
        lab.write("repo/foo.txt", &format!("v{i}\n"));
        lab.write(&format!("repo/f{i}.txt"), &format!("body-{i}\n"));
        git(lab, &repo, &["add", "-A"]);
        git(lab, &repo, &["commit", "-q", "-m", &format!("c{i}")]);
        commits.push(git(lab, &repo, &["rev-parse", "HEAD"]));
    }
    aigit_quiet(lab, &repo, &["init"]);
    aigit_quiet(lab, &repo, &["queue", "run"]);
    (repo, commits)
}

/// 运行 `aigit-readfs cow prune <args>` 并断言成功返回 JSON。
pub fn run_prune(lab: &Scratch, cwd: &Path, args: &[&str]) -> Value {
    let mut cmd = readfs();
    cmd.current_dir(cwd).args(["cow", "prune"]).args(args);
    let out = run_timeout("cow prune", git_env(lab, &mut cmd));
    assert!(
        out.status.success(),
        "cow prune {args:?} failed: stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    parse_json(&out)
}

/// 通过 `cow connect` 建出的写时复制工作目录元数据。
#[cfg(target_os = "linux")]
pub struct CowDir {
    pub path: PathBuf,
    pub layer: PathBuf,
    pub store: PathBuf,
    pub pid: u32,
}

/// 保证测试结束或 panic 时卸载所有由测试挂上的写时复制目录并收回 FUSE 守护进程。
#[cfg(target_os = "linux")]
pub struct MountCleanup {
    pub layers: Vec<PathBuf>,
    pub pids: Vec<u32>,
    pub root: PathBuf,
}

#[cfg(target_os = "linux")]
impl MountCleanup {
    pub fn new(root: PathBuf) -> Self {
        Self {
            layers: Vec::new(),
            pids: Vec::new(),
            root,
        }
    }
}

#[cfg(target_os = "linux")]
fn readfs_daemon_alive(pid: u32) -> bool {
    let Ok(raw) = std::fs::read(format!("/proc/{pid}/cmdline")) else {
        return false;
    };
    String::from_utf8_lossy(&raw).contains("aigit-readfs")
}

#[cfg(target_os = "linux")]
fn wait_pid_gone(pid: u32, timeout: Duration) -> bool {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        if !readfs_daemon_alive(pid) {
            return true;
        }
        if std::time::Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[cfg(target_os = "linux")]
impl Drop for MountCleanup {
    fn drop(&mut self) {
        let mut pids = self.pids.clone();
        for layer in &self.layers {
            if let Ok(raw) = std::fs::read_to_string(layer.join("control"))
                && let Ok(v) = serde_json::from_str::<Value>(&raw)
                && let Some(pid) = v["pid"].as_u64().map(|p| p as u32)
                && !pids.contains(&pid)
            {
                pids.push(pid);
            }
        }
        for layer in &self.layers {
            let mut polite_cmd = readfs();
            polite_cmd.args(["cow", "unmount", "--layer"]).arg(layer);
            let polite = try_output_timeout(&mut polite_cmd, Duration::from_secs(10));
            if !polite.is_some_and(|o| o.status.success()) {
                let mut lazy_cmd = readfs();
                lazy_cmd
                    .args(["cow", "unmount", "--lazy", "--layer"])
                    .arg(layer);
                let _ = try_output_timeout(&mut lazy_cmd, Duration::from_secs(10));
            }
        }
        for pid in pids {
            if !wait_pid_gone(pid, Duration::from_millis(400)) {
                let _ = send_sig(pid, "-TERM");
                if !wait_pid_gone(pid, Duration::from_millis(800)) {
                    let _ = send_sig(pid, "-KILL");
                    let _ = wait_pid_gone(pid, Duration::from_millis(400));
                }
            }
        }
        for mp in mounts_under(&self.root) {
            clean_mountpoint_bounded(&mp);
        }
        let deadline = std::time::Instant::now() + Duration::from_secs(1);
        while !mounts_under(&self.root).is_empty() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

#[cfg(target_os = "linux")]
pub fn cow_connect(lab: &Scratch, repo: &Path, path: &Path, cleanup: &mut MountCleanup) -> CowDir {
    let mut cmd = readfs();
    cmd.current_dir(repo).args(["cow", "connect"]).arg(path);
    let out = run_timeout("cow connect", git_env(lab, &mut cmd));
    assert!(
        out.status.success(),
        "cow connect {} failed: stdout={} stderr={}",
        path.display(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let said = parse_json(&out);
    let layer = PathBuf::from(said["layer"].as_str().unwrap());
    let pid = said["pid"].as_u64().unwrap() as u32;
    cleanup.layers.push(layer.clone());
    cleanup.pids.push(pid);
    CowDir {
        path: PathBuf::from(said["path"].as_str().unwrap()),
        layer,
        store: PathBuf::from(said["store"].as_str().unwrap()),
        pid,
    }
}

#[cfg(target_os = "linux")]
pub fn cow_unmount(lab: &Scratch, layer: &Path) {
    let mut cmd = readfs();
    cmd.args(["cow", "unmount", "--layer"]).arg(layer);
    let out = run_timeout("cow unmount", git_env(lab, &mut cmd));
    assert!(
        out.status.success(),
        "cow unmount failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[cfg(target_os = "linux")]
pub fn init_cow_repo(lab: &Scratch) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let repo = lab.path("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(lab, &repo, &["init", "-q", "-b", "main"]);
    lab.write("repo/run.sh", "#!/bin/sh\necho v0\n");
    lab.write("repo/other.txt", "o0\n");
    lab.write("repo/d/a.txt", "da0\n");
    lab.write("repo/x", "x0\n");
    std::fs::set_permissions(repo.join("run.sh"), std::fs::Permissions::from_mode(0o644)).unwrap();
    git(lab, &repo, &["add", "-A"]);
    git(lab, &repo, &["commit", "-q", "-m", "init"]);
    aigit_quiet(lab, &repo, &["init"]);
    aigit_quiet(lab, &repo, &["queue", "run"]);
    repo
}

/// 保证测试结束或 panic 时干净停掉并卸载后台 `cow mount` 进程（保留 `stdout` 避免 BrokenPipe）。
#[cfg(target_os = "linux")]
pub struct DaemonGuard {
    pub child: Option<std::process::Child>,
    pub stdout: Option<std::io::BufReader<std::process::ChildStdout>>,
    pub mp: PathBuf,
}

#[cfg(target_os = "linux")]
impl DaemonGuard {
    /// 仅解除 `Drop` 时的挂载点清理（供测试故意留下断连挂载点验证自动清理；调用方须另用 `MountCleanup` 兜底）。
    pub fn disarm_mount_cleanup(&mut self) {
        self.mp.clear();
    }

    /// 读取守护退出前的第二行 JSON（如 `cow unmount` 或 `SIGTERM` 后的退出汇报，带截止时间）。
    pub fn read_exit_json(&mut self) -> Value {
        let child = self.child.as_mut().expect("daemon child alive");
        let line = read_line_timeout("cow mount 退出汇报", child, &mut self.stdout, WAIT_LIMIT);
        serde_json::from_str(&line).unwrap_or_else(|e| panic!("exit line not json ({e}): {line:?}"))
    }
}

#[cfg(target_os = "linux")]
impl Drop for DaemonGuard {
    fn drop(&mut self) {
        if let Some(mut c) = self.child.take()
            && c.try_wait().ok().flatten().is_none()
        {
            let _ = send_sig(c.id(), "-TERM");
            let deadline = std::time::Instant::now() + Duration::from_millis(800);
            let exited = loop {
                if c.try_wait().ok().flatten().is_some() {
                    break true;
                }
                if std::time::Instant::now() >= deadline {
                    break false;
                }
                std::thread::sleep(Duration::from_millis(20));
            };
            if !exited {
                let _ = c.kill();
                let kill_end = std::time::Instant::now() + Duration::from_secs(2);
                while c.try_wait().ok().flatten().is_none() && std::time::Instant::now() < kill_end
                {
                    std::thread::sleep(Duration::from_millis(20));
                }
            }
        }
        if !self.mp.as_os_str().is_empty() && mounted(&self.mp) {
            clean_mountpoint_bounded(&self.mp);
        }
    }
}

/// 统一的 `cow mount` 后台拉起：可选 `--mountpoint`、自定义环境变量，返回带自动清理的 `DaemonGuard`。
#[cfg(target_os = "linux")]
pub fn spawn_cow_mount_opts<K: AsRef<OsStr>, V: AsRef<OsStr>>(
    lower: Option<&Path>,
    layer: &Path,
    mp: Option<&Path>,
    extra_env: &[(K, V)],
) -> (DaemonGuard, Value) {
    let mut cmd = readfs();
    cmd.args(["cow", "mount"]);
    if let Some(low) = lower {
        cmd.arg("--lower").arg(low);
    }
    cmd.arg("--layer").arg(layer);
    if let Some(m) = mp {
        cmd.arg("--mountpoint").arg(m);
    }
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    let mut child = cmd
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdout = Some(std::io::BufReader::new(child.stdout.take().unwrap()));
    let line = read_line_timeout("cow mount 就绪 JSON", &mut child, &mut stdout, WAIT_LIMIT);
    let ready: Value = serde_json::from_str(&line)
        .unwrap_or_else(|e| panic!("cow mount 首行非 JSON（{e}）：{line:?}"));
    assert_eq!(ready["ok"], true, "{ready}");
    let mp_canon = PathBuf::from(ready["mountpoint"].as_str().unwrap());
    (
        DaemonGuard {
            child: Some(child),
            stdout,
            mp: mp_canon,
        },
        ready,
    )
}

#[cfg(target_os = "linux")]
pub fn spawn_cow_mount(lower: &Path, layer: &Path, mp: &Path) -> (DaemonGuard, Value) {
    spawn_cow_mount_opts::<&str, &str>(Some(lower), layer, Some(mp), &[])
}
