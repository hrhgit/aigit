//! 插件集成测试共用的隔离临时仓库与命令执行器（`TestRepo` / `RunOut`）。

use crate::{aigit_bin, link_bin, test_path, wait_center_idle, write_exec, write_stdin};
use aigit_plugin_kit::run_lock::RunLock;
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

/// 中心主干引用名。
pub const MAIN_REF: &str = aigit_plugin_kit::git::MAIN_REF;

static NEXT_ID: AtomicUsize = AtomicUsize::new(0);

/// 一条子进程命令的结构化结果。
#[derive(Debug, Clone)]
pub struct RunOut {
    pub code: i32,
    pub out: String,
    pub err: String,
    pub json: Value,
}

/// 隔离的临时测试仓库：自带 `bin/`、`gitconfig` 和新建或克隆的 `repo/`，
/// 屏蔽宿主机 `PATH` 上的 `aigit`/`aigit-*` 与全部 7 个 git 指路变量 / 4 个 hook 变量，
/// `Drop` 时自动等待中心后台锁释放再清理目录。
pub struct TestRepo {
    pub root: PathBuf,
    pub repo: PathBuf,
    pub bin_dir: PathBuf,
    pub gitconfig: PathBuf,
    pub aigit: PathBuf,
    extra_env: Vec<(String, String)>,
    extra_locks: Vec<PathBuf>,
    wait_idle: bool,
    run_lock: Option<RunLock>,
}

// Use the same root as Git even when the system temporary directory is an alias.
fn test_root(prefix: &str, name: &str) -> PathBuf {
    let n = NEXT_ID.fetch_add(1, Ordering::SeqCst);
    aigit_plugin_kit::git::normalize_repo_path(std::env::temp_dir())
        .join(format!("{prefix}-{}-{n}-{name}", std::process::id()))
}

impl TestRepo {
    /// 创建一个新的隔离临时目录与空的 git 仓库（`main` 分支），尚未提交也尚未 `aigit init`。
    pub fn new(prefix: &str, name: &str, plugin_bin: impl AsRef<Path>) -> Self {
        let this = Self::isolated(prefix, name, aigit_bin(plugin_bin));
        fs::create_dir_all(&this.repo).unwrap();
        this.git(&this.repo, &["init", "-q", "-b", "main"]);
        this
    }

    /// 从本地种子仓库直接克隆，沿用新建仓库时的隔离配置和清理流程。
    pub fn from_seed(prefix: &str, name: &str, plugin_bin: impl AsRef<Path>, seed: &Path) -> Self {
        let this = Self::isolated(prefix, name, aigit_bin(plugin_bin));
        this.git(
            &this.root,
            &[
                "clone",
                "-q",
                seed.to_str().unwrap(),
                this.repo.to_str().unwrap(),
            ],
        );
        this
    }

    // 让 init 和 clone 各自负责创建 repo，避免先初始化再删除同一个目录。
    fn isolated(prefix: &str, name: &str, aigit: &Path) -> Self {
        let mut this = Self::scratch(prefix, name);
        fs::create_dir_all(&this.bin_dir).unwrap();
        fs::write(
            &this.gitconfig,
            "[user]\n\tname = tester\n\temail = tester@example.invalid\n[init]\n\tdefaultBranch = main\n",
        )
        .unwrap();
        this.aigit = aigit.to_path_buf();
        this.wait_idle = true;
        this
    }

    /// 创建隔离临时目录并持有运行锁（不建 git 仓库、不定位 `aigit`），适合非仓库测试（如 `aigit-readfs`）。
    pub fn scratch(prefix: &str, name: &str) -> Self {
        let root = test_root(prefix, name);
        let _ = fs::remove_dir_all(&root);
        let bin_dir = root.join("bin");
        let repo = root.join("repo");
        let gitconfig = root.join("gitconfig");
        fs::create_dir_all(&root).unwrap();
        let run_lock = RunLock::acquire(&root.join("run.lock")).unwrap();
        Self {
            root,
            repo,
            bin_dir,
            gitconfig,
            aigit: PathBuf::from("aigit"),
            extra_env: Vec::new(),
            extra_locks: Vec::new(),
            wait_idle: false,
            run_lock: Some(run_lock),
        }
    }

    /// 本夹具的运行锁。重放临时目录时必须保留这个文件。
    pub fn run_lock_path(&self) -> &Path {
        self.run_lock.as_ref().unwrap().path()
    }

    /// 指向中心数据目录 `<repo>/.git/aigit`。
    pub fn data_dir(&self) -> PathBuf {
        self.repo.join(".git").join("aigit")
    }

    /// 往隔离 `gitconfig` 追加配置片段（如 `[aigit]\n\thookTimeout = 120\n`）。
    pub fn append_gitconfig(&self, extra: &str) {
        let mut cur = fs::read_to_string(&self.gitconfig).unwrap_or_default();
        if !cur.is_empty() && !cur.ends_with('\n') {
            cur.push('\n');
        }
        cur.push_str(extra);
        fs::write(&self.gitconfig, cur).unwrap();
    }

    /// 把可执行文件硬链接（或复制）到 `<root>/bin/<name><EXE_SUFFIX>`。
    pub fn link_bin(&self, src: impl AsRef<Path>, name: &str) -> PathBuf {
        link_bin(&self.bin_dir, src, name)
    }

    /// 写入可执行脚本（如测试用的假插件或 hook）。
    pub fn write_exec(&self, path: impl AsRef<Path>, content: &str) {
        write_exec(path, content);
    }

    /// 设置对本仓库下每条子命令生效的额外环境变量。
    pub fn set_env(&mut self, key: impl Into<String>, value: impl Into<String>) {
        let key = key.into();
        let value = value.into();
        if let Some(slot) = self.extra_env.iter_mut().find(|(k, _)| k == &key) {
            slot.1 = value;
        } else {
            self.extra_env.push((key, value));
        }
    }

    /// 追加在 `Drop` 清理前需要一并等待释放的锁文件（如 `aigit-test` 的 `worker.lock`）。
    pub fn add_extra_lock(&mut self, path: PathBuf) {
        self.extra_locks.push(path);
    }

    /// 构造隔离环境下的子进程命令：清掉全部 7 个 git 指路变量、4 个 hook 变量和 `AIGIT_EXE`，
    /// 使用只含 `<root>/bin`（不含宿主机 aigit）的 `PATH`。
    pub fn command(&self, program: impl AsRef<Path>, dir: &Path) -> Command {
        let mut cmd = Command::new(program.as_ref());
        super::isolate_test_env(&mut cmd);
        // 用例会编译同名的小项目，不能挤进外面指定的同一个构建目录。
        cmd.env_remove("CARGO_TARGET_DIR");
        cmd.current_dir(dir)
            .env("HOME", &self.root)
            .env("XDG_CONFIG_HOME", self.root.join(".config"))
            .env("GIT_CONFIG_GLOBAL", &self.gitconfig)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("PATH", test_path([self.bin_dir.clone()]))
            .stdin(Stdio::null());
        self.run_lock.as_ref().unwrap().pass_to(&mut cmd);
        for (k, v) in &self.extra_env {
            cmd.env(k, v);
        }
        cmd
    }

    /// 在 `dir` 里执行 `program args…`，支持额外环境变量与标准输入，返回完整 [`RunOut`]。
    pub fn exec(
        &self,
        program: impl AsRef<Path>,
        dir: &Path,
        args: &[&str],
        envs: &[(&str, &str)],
        input: Option<&[u8]>,
    ) -> RunOut {
        let mut cmd = self.command(program, dir);
        cmd.args(args).stdout(Stdio::piped()).stderr(Stdio::piped());
        for (k, v) in envs {
            cmd.env(k, v);
        }
        if input.is_some() {
            cmd.stdin(Stdio::piped());
        }
        let mut child = cmd.spawn().unwrap();
        if let Some(data) = input {
            write_stdin(child.stdin.take().unwrap(), data);
        }
        let out = child.wait_with_output().unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
        let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
        let json = serde_json::from_str(stdout.trim()).unwrap_or(Value::Null);
        RunOut {
            code: out.status.code().unwrap_or(-1),
            out: stdout,
            err: stderr,
            json,
        }
    }

    /// 运行 `git <args>`，返回完整 [`RunOut`]。
    pub fn git_try(&self, dir: &Path, args: &[&str]) -> RunOut {
        self.exec(
            aigit_plugin_kit::platform::git_program(),
            dir,
            args,
            &[],
            None,
        )
    }

    /// 运行 `git <args>`，断言退出码为 0，返回去掉末尾空白的标准输出。
    pub fn git(&self, dir: &Path, args: &[&str]) -> String {
        let r = self.git_try(dir, args);
        assert_eq!(r.code, 0, "git {args:?}: {} {}", r.out, r.err);
        r.out.trim_end().to_string()
    }

    /// 运行 `aigit --json <args>`，返回完整 [`RunOut`]。
    pub fn aigit_raw(
        &self,
        dir: &Path,
        args: &[&str],
        envs: &[(&str, &str)],
        input: Option<&[u8]>,
    ) -> RunOut {
        let mut full = Vec::with_capacity(args.len() + 1);
        full.push("--json");
        full.extend_from_slice(args);
        self.exec(&self.aigit, dir, &full, envs, input)
    }

    /// 运行原样 `aigit <args>`（不自动加 `--json`），返回完整 [`RunOut`]。
    pub fn aigit_plain(
        &self,
        dir: &Path,
        args: &[&str],
        envs: &[(&str, &str)],
        input: Option<&[u8]>,
    ) -> RunOut {
        self.exec(&self.aigit, dir, args, envs, input)
    }

    /// 运行 `aigit --json <args>`，断言退出码为 0 并返回解析后的 JSON。
    pub fn aigit(&self, dir: &Path, args: &[&str]) -> Value {
        let r = self.aigit_raw(dir, args, &[], None);
        assert_eq!(r.code, 0, "aigit {args:?}: {} {}", r.out, r.err);
        r.json
    }

    /// 在 `self.repo` 里执行 `aigit init` 并同步排空一次 `queue run`，
    /// 避免遗留后台 runner 与后续测试步骤竞态。
    pub fn init_aigit(&self) -> Value {
        let env = [("AIGIT_NO_RUNNER", "1")];
        let r = self.aigit_raw(&self.repo, &["init"], &env, None);
        assert_eq!(r.code, 0, "aigit init: {} {}", r.out, r.err);
        let q = self.aigit_raw(&self.repo, &["queue", "run"], &env, None);
        assert_eq!(q.code, 0, "aigit queue run: {} {}", q.out, q.err);
        r.json
    }

    /// 等待后台队列处理程序、分支对齐与铺主干全部结束，且中心锁全部释放。
    pub fn settle(&self) {
        self.settle_at(&self.repo, &self.data_dir(), &self.extra_locks);
    }

    /// 在指定目录与数据目录上等待后台队列与中心锁全部释放。
    pub fn settle_at(&self, dir: &Path, data_dir: &Path, extra_locks: &[PathBuf]) {
        let env = [("AIGIT_NO_RUNNER", "1")];
        super::wait_for_ok("queue runner to settle", || {
            let r = self.aigit_raw(dir, &["queue", "run"], &env, None);
            assert_eq!(r.code, 0, "aigit queue run: {} {}", r.out, r.err);
            if r.json["running"] == false {
                Ok(())
            } else {
                Err(r.out)
            }
        });
        wait_center_idle(data_dir, extra_locks, super::WAIT_LIMIT);
    }

    /// 在仓库里写一个本地配置项。
    pub fn config(&self, key: &str, value: &str) {
        self.git(&self.repo, &["config", key, value]);
    }

    /// 经 `aigit connect` 建一个名为 `name` 的工作目录并返回路径（不拉起后台 runner）。
    pub fn connect(&self, name: &str) -> PathBuf {
        let path = self.root.join(name);
        let r = self.aigit_raw(
            &self.repo,
            &["connect", path.to_str().unwrap()],
            &[("AIGIT_NO_RUNNER", "1")],
            None,
        );
        assert_eq!(r.code, 0, "aigit connect {name}: {} {}", r.out, r.err);
        path
    }

    /// 写文本文件（自动建父目录）。
    pub fn write(&self, dir: &Path, rel: &str, content: &str) {
        self.write_bytes(dir, rel, content.as_bytes());
    }

    /// 写二进制文件（自动建父目录）。
    pub fn write_bytes(&self, dir: &Path, rel: &str, content: &[u8]) {
        let path = dir.join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, content).unwrap();
    }

    /// 读文本文件。
    pub fn read(&self, dir: &Path, rel: &str) -> String {
        fs::read_to_string(dir.join(rel)).unwrap()
    }

    /// 当前主干提交号（`refs/aigit/main`）。
    pub fn main_commit(&self) -> String {
        self.git(&self.repo, &["rev-parse", MAIN_REF])
    }

    /// 读主干上的文件内容。
    pub fn on_main(&self, rel: &str) -> String {
        self.git(&self.repo, &["show", &format!("{MAIN_REF}:{rel}")])
    }
}

impl Drop for TestRepo {
    fn drop(&mut self) {
        drop(self.run_lock.take());
        if std::env::var_os("AIGIT_TEST_KEEP").is_some() || std::thread::panicking() {
            return;
        }
        if self.wait_idle {
            wait_center_idle(&self.data_dir(), &self.extra_locks, Duration::from_secs(30));
        }
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[cfg(test)]
mod tests {
    use super::TestRepo;
    use aigit_plugin_kit::aigit::HOOK_ENV_VARS;
    use aigit_plugin_kit::git::LOCATION_VARS;

    #[test]
    fn isolated_environment_leaves_repository_creation_to_git() {
        let exe = std::env::current_exe().unwrap();
        let prepared = TestRepo::isolated("aigit-kit-repo-test", "prepared", &exe);
        assert!(!prepared.repo.exists());
        assert_eq!(prepared.aigit, exe);
        assert!(prepared.bin_dir.is_dir() && prepared.gitconfig.is_file());
        assert!(prepared.wait_idle);
        let root = prepared.root.clone();
        drop(prepared);
        assert_eq!(root.exists(), std::env::var_os("AIGIT_TEST_KEEP").is_some());
    }

    #[test]
    fn command_strips_all_location_and_hook_vars() {
        let scratch = TestRepo::scratch("aigit-kit-repo-test", "env");
        let cmd = scratch.command("git", &scratch.root);
        let removed: Vec<String> = cmd
            .get_envs()
            .filter_map(|(k, v)| v.is_none().then_some(k.to_string_lossy().into_owned()))
            .collect();
        for var in LOCATION_VARS {
            assert!(
                removed.iter().any(|k| k == var),
                "missing strip of {var}: {removed:?}"
            );
        }
        for var in HOOK_ENV_VARS {
            assert!(
                removed.iter().any(|k| k == var),
                "missing strip of {var}: {removed:?}"
            );
        }
        for var in ["AIGIT_EXE", "AIGIT_AGENT", "GIT_QUARANTINE_PATH"] {
            assert!(removed.iter().any(|k| k == var), "{var}");
        }
    }
}
