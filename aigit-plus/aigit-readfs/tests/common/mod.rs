//! aigit-readfs 测试共用：临时目录、跑命令、看能不能挂。
#![allow(dead_code, unused_imports)]

pub use aigit_plugin_kit::testing::{TestRepo, expensive};
use serde_json::Value;
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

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
    Command::new(env!("CARGO_BIN_EXE_aigit-readfs"))
}

/// `aigit-readfs run --dir <dir> --out <out> -- <args>`，返回退出码和 JSON。
pub fn run_in(dir: &Path, args: &[&str]) -> (i32, Value, Output) {
    let out = dir.with_extension("json");
    let output = readfs()
        .arg("run")
        .arg("--dir")
        .arg(dir)
        .arg("--out")
        .arg(&out)
        .arg("--")
        .args(args)
        .output()
        .unwrap();
    let text = std::fs::read_to_string(&out).unwrap_or_default();
    let _ = std::fs::remove_file(&out);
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
    let readfs_bin = Path::new(env!("CARGO_BIN_EXE_aigit-readfs"));
    let aigit = aigit_plugin_kit::testing::aigit_bin(readfs_bin);
    let mut own_dirs = vec![readfs_bin.parent().unwrap().to_path_buf()];
    if let Some(aigit_dir) = aigit.parent()
        && !own_dirs.iter().any(|d| d == aigit_dir)
    {
        own_dirs.push(aigit_dir.to_path_buf());
    }
    let path = aigit_plugin_kit::testing::test_path(own_dirs);
    aigit_plugin_kit::aigit::clear_detached_env(cmd);
    cmd.env("PATH", path)
        .env("GIT_CONFIG_GLOBAL", config)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("AIGIT_EXE", aigit)
}

pub fn git(lab: &Scratch, dir: &Path, args: &[&str]) -> String {
    let out = git_env(
        lab,
        Command::new(aigit_plugin_kit::platform::git_program())
            .current_dir(dir)
            .args(args),
    )
    .output()
    .unwrap();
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

pub fn aigit(lab: &Scratch, dir: &Path, args: &[&str]) -> Value {
    let bin = aigit_plugin_kit::testing::aigit_bin(env!("CARGO_BIN_EXE_aigit-readfs"));
    let mut cmd = Command::new(bin);
    let out = git_env(lab, cmd.current_dir(dir).arg("--json").args(args))
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "aigit {args:?}: stdout={} stderr={}",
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

/// 保证测试结束或 panic 时卸载所有由测试挂上的写时复制目录。
#[cfg(target_os = "linux")]
pub struct MountCleanup {
    pub layers: Vec<PathBuf>,
    pub root: PathBuf,
}

#[cfg(target_os = "linux")]
impl Drop for MountCleanup {
    fn drop(&mut self) {
        for layer in &self.layers {
            let _ = readfs()
                .args(["cow", "unmount", "--layer"])
                .arg(layer)
                .output();
        }
        for mp in mounts_under(&self.root) {
            let _ = aigit_readfs::clean_mountpoint(&mp);
        }
    }
}

#[cfg(target_os = "linux")]
pub fn cow_connect(lab: &Scratch, repo: &Path, path: &Path, cleanup: &mut MountCleanup) -> CowDir {
    let mut cmd = readfs();
    cmd.current_dir(repo).args(["cow", "connect"]).arg(path);
    let out = git_env(lab, &mut cmd).output().unwrap();
    assert!(
        out.status.success(),
        "cow connect {} failed: stdout={} stderr={}",
        path.display(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let said = parse_json(&out);
    let layer = PathBuf::from(said["layer"].as_str().unwrap());
    cleanup.layers.push(layer.clone());
    CowDir {
        path: PathBuf::from(said["path"].as_str().unwrap()),
        layer,
        store: PathBuf::from(said["store"].as_str().unwrap()),
        pid: said["pid"].as_u64().unwrap() as u32,
    }
}

#[cfg(target_os = "linux")]
pub fn cow_unmount(lab: &Scratch, layer: &Path) {
    let mut cmd = readfs();
    cmd.args(["cow", "unmount", "--layer"]).arg(layer);
    let out = git_env(lab, &mut cmd).output().unwrap();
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
    aigit(lab, &repo, &["init"]);
    repo
}

/// 保证测试结束或 panic 时干净停掉并卸载后台 `cow mount` 进程。
#[cfg(target_os = "linux")]
pub struct DaemonGuard {
    pub child: Option<std::process::Child>,
    pub stdout: Option<std::io::BufReader<std::process::ChildStdout>>,
    pub mp: PathBuf,
}

#[cfg(target_os = "linux")]
impl Drop for DaemonGuard {
    fn drop(&mut self) {
        if let Some(mut c) = self.child.take()
            && c.try_wait().ok().flatten().is_none()
        {
            let pid = c.id().to_string();
            let _ = Command::new("kill").args(["-TERM", &pid]).status();
            let deadline = std::time::Instant::now() + std::time::Duration::from_millis(800);
            let exited = loop {
                if c.try_wait().ok().flatten().is_some() {
                    break true;
                }
                if std::time::Instant::now() >= deadline {
                    break false;
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            };
            if !exited {
                let _ = c.kill();
                let _ = c.wait();
            }
        }
        if mounted(&self.mp) {
            let _ = aigit_readfs::clean_mountpoint(&self.mp);
            if mounted(&self.mp) {
                let _ = Command::new("fusermount3")
                    .args(["-u", "-z", "--"])
                    .arg(&self.mp)
                    .status();
            }
        }
    }
}

#[cfg(target_os = "linux")]
pub fn spawn_cow_mount(lower: &Path, layer: &Path, mp: &Path) -> (DaemonGuard, Value) {
    use std::io::BufRead;
    let mut child = readfs()
        .args(["cow", "mount", "--lower"])
        .arg(lower)
        .arg("--layer")
        .arg(layer)
        .arg("--mountpoint")
        .arg(mp)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut reader = std::io::BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    let n = reader.read_line(&mut line).unwrap();
    assert!(n > 0, "cow mount 提前退出");
    let ready: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(ready["ok"], true, "{ready}");
    let mp_canon = PathBuf::from(ready["mountpoint"].as_str().unwrap());
    (
        DaemonGuard {
            child: Some(child),
            stdout: Some(reader),
            mp: mp_canon,
        },
        ready,
    )
}
