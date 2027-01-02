//! 用真的 `aigit` 和 `aigit-crosscheck` 在临时仓库里跑场景。
#![allow(dead_code, unused_imports)]

pub use aigit_test_kit::{MAIN_REF as MAIN, TestRepo};
use serde_json::Value;
use std::fs;
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub fn crosscheck_bin() -> &'static str {
    aigit_test_kit::cargo_bin!("aigit-crosscheck")
}

/// 和 `aigit-crosscheck` 在同一个目录里的 `aigit`；每进程首次用到时按源码变化重编一次。
pub fn aigit_bin() -> &'static Path {
    aigit_test_kit::aigit_bin(crosscheck_bin())
}

pub struct Lab {
    inner: TestRepo,
}

impl Deref for Lab {
    type Target = TestRepo;

    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}

impl Lab {
    /// 新仓库：`src/lib.rs` 里有 `old_helper` 和 `keep_me`，一个迁移、一张错误码表。
    pub fn new(name: &str) -> Self {
        let inner = TestRepo::new("aigit-crosscheck-it", name, crosscheck_bin());
        inner.link_bin(crosscheck_bin(), "aigit-crosscheck");
        static FIX: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
        inner.link_bin(
            FIX.get_or_init(|| {
                aigit_test_kit::build_bin(Path::new(crosscheck_bin()), "aigit-fix", "aigit-fix")
            }),
            "aigit-fix",
        );
        let lab = Self { inner };
        let repo = lab.repo();
        lab.write(
            &repo,
            "src/lib.rs",
            "pub fn old_helper() {}\npub fn keep_me() {}\n",
        );
        lab.write(&repo, "src/main.rs", "fn main() {\n    keep_me();\n}\n");
        lab.write(&repo, "migrations/0001_init.sql", "create table t;\n");
        lab.write(&repo, "errors.txt", "E100 not found\nE200 denied\n");
        lab.git(&repo, &["add", "-A"]);
        lab.git(&repo, &["commit", "-q", "-m", "init"]);
        lab.init_aigit();
        lab.config("aigit-dispatch.guard.fix", "v1");
        lab
    }

    pub fn repo(&self) -> PathBuf {
        self.inner.repo.clone()
    }

    /// `aigit --json <args>`，带额外环境变量，要求成功。
    pub fn aigit_with_env(&self, dir: &Path, args: &[&str], envs: &[(&str, &str)]) -> Value {
        let r = self.inner.aigit_raw(dir, args, envs, None);
        assert_eq!(r.code, 0, "aigit {args:?}: {} {}", r.out, r.err);
        r.json
    }

    /// `aigit crosscheck <args> --json`，经 aigit 转给插件。
    pub fn crosscheck(&self, args: &[&str]) -> Value {
        let mut full = vec!["crosscheck"];
        full.extend_from_slice(args);
        let v = self.aigit(&self.repo(), &full);
        assert_eq!(v["ok"], true, "{v}");
        v
    }

    /// Run `aigit-crosscheck` directly with isolated lab environment and return stdout text.
    pub fn crosscheck_text(&self, args: &[&str]) -> String {
        let r = self
            .inner
            .exec(crosscheck_bin(), &self.repo(), args, &[], None);
        assert_eq!(r.code, 0, "aigit-crosscheck {args:?}: {}", r.err);
        r.out
    }

    pub fn check(&self) -> Value {
        self.crosscheck(&["check"])
    }

    pub fn status(&self) -> Value {
        self.crosscheck(&["status"])
    }

    /// 还在的命中。
    pub fn active(&self) -> Vec<Value> {
        self.status()["hits"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|h| h["active"] == true)
            .cloned()
            .collect()
    }

    pub fn remove(&self, dir: &Path, file: &str) {
        fs::remove_file(dir.join(file)).unwrap();
    }

    /// 记下目录现在的版本，给出改动号。
    pub fn publish(&self, dir: &Path) -> String {
        self.aigit(dir, &["publish"]);
        let st = self.aigit(dir, &["status"]);
        st["status"]["change"]["id"].as_str().unwrap().to_string()
    }

    /// 在目录里落地，等后台 runner 结束，给出新的主干提交。
    pub fn land(&self, dir: &Path) -> String {
        let r = self.aigit(dir, &["land"]);
        assert_eq!(r["entry"]["state"], "landed", "{r}");
        self.settle();
        self.main_commit()
    }

    /// 落地当前这一版但不关闭该工作目录的改动（模拟中途落地、目录接着改的窗口）。
    /// 关闭后台队列进程（`AIGIT_NO_RUNNER=1`）并确认入队条目落到主干后才返回，
    /// 避免和后台 `queue run` 抢锁导致条目尚未落地就继续。
    /// 目录和主干一样时，跟上主干就会关掉改动（`docs/core/workdir.md`）；
    /// 所以入队之后、落地期间先留一处没记下的修改，模拟 agent 还在改，落地后再删掉。
    pub fn land_keep_open(&self, dir: &Path) -> String {
        let env = [("AIGIT_NO_RUNNER", "1")];
        let enq = self.aigit_with_env(dir, &["land", "--no-wait"], &env);
        let entry_id = enq["entry"]["entry"]
            .as_i64()
            .unwrap_or_else(|| panic!("missing entry id: {enq}"));
        let wip = dir.join("land-keep-open.wip");
        fs::write(&wip, "still editing\n").unwrap();
        self.wait_until("queue entry landed", || {
            let run = self.aigit_with_env(&self.repo(), &["queue", "run"], &env);
            let ls = self.aigit_with_env(&self.repo(), &["queue", "ls", "--all"], &env);
            run["running"] == false
                && ls["entries"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .find(|e| e["entry"].as_i64() == Some(entry_id))
                    .is_some_and(|e| {
                        let state = e["state"].as_str().unwrap_or("");
                        assert!(
                            matches!(state, "queued" | "landed"),
                            "entry {entry_id} unexpected state: {e}"
                        );
                        state == "landed"
                    })
        });
        aigit_test_kit::wait_center_idle(&self.data_dir(), &[], aigit_test_kit::WAIT_LIMIT);
        fs::remove_file(&wip).unwrap();
        self.main_commit()
    }

    pub fn wait_until(&self, what: &str, done: impl FnMut() -> bool) {
        aigit_test_kit::wait_for(what, done);
    }

    pub fn wait_until_ok<T, E: std::fmt::Display>(
        &self,
        what: &str,
        check: impl FnMut() -> Result<T, E>,
    ) -> T {
        aigit_test_kit::wait_for_ok(what, check)
    }

    /// 假的 `aigit-agent`：把每次的工作目录、参数和标准输入记一行到 `<root>/agent.log`。
    pub fn install_mock_agent(&self) {
        self.mock_agent_with_hook(
            r#"printf 'cwd=%s args=%s stdin=%s\n' "$PWD" "$*" "$stdin" >> "$HOME/agent.log""#,
        );
    }

    /// 先让测试记录或阻塞调用，再按收到的请求顺序逐项确认。
    pub fn mock_agent_with_hook(&self, hook: &str) {
        let script =
            include_str!("../../../aigit-test-kit/src/mock-notices.sh").replace("# HOOK", hook);
        self.write_exec(self.bin_dir.join("aigit-agent"), &script);
    }

    pub fn install_failing_tell_mock_agent(&self) {
        self.mock_agent_with_hook(
            r#"printf 'cwd=%s args=%s stdin=%s\n' "$PWD" "$*" "$stdin" >> "$HOME/agent.log"
if test "$1" = say; then exit 1; fi"#,
        );
    }

    pub fn install_always_failing_mock_agent(&self) {
        self.mock_agent_with_hook(
            r#"printf 'cwd=%s args=%s stdin=%s\n' "$PWD" "$*" "$stdin" >> "$HOME/agent.log"
exit 1"#,
        );
    }

    pub fn checked_version(&self, key: &str, version: &str) -> bool {
        let state: Value =
            serde_json::from_slice(&fs::read(self.data_dir().join("fix/state.json")).unwrap())
                .unwrap();
        state["jobs"].as_object().unwrap().values().any(|job| {
            job["items"]
                .as_array()
                .unwrap()
                .iter()
                .any(|it| it["key"] == key && it["version"] == version)
        })
    }

    pub fn crosscheck_with_env(&self, dir: &Path, args: &[&str], envs: &[(&str, &str)]) -> Value {
        let r = self.inner.exec(crosscheck_bin(), dir, args, envs, None);
        assert_eq!(r.code, 0, "aigit-crosscheck {args:?}: {} {}", r.out, r.err);
        r.json
    }

    pub fn agent_log(&self) -> String {
        fs::read_to_string(self.root.join("agent.log")).unwrap_or_default()
    }
}

/// Wait until the wall-clock Unix second advances.
pub fn next_second() {
    let now_sec = || {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs()
    };
    let start = now_sec();
    while now_sec() == start {
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[cfg(unix)]
pub mod barrier {
    use super::{Lab, crosscheck_bin};
    use aigit_crosscheck::locks::dir_lock_key;
    use aigit_plugin_kit::fsutil::probe_lock_busy;
    use aigit_test_kit::{WAIT_LIMIT, wait_child_output, wait_for, write_stdin};
    use serde_json::Value;
    use std::fs;
    use std::path::Path;
    use std::process::{Child, Stdio};

    pub fn start(lab: &Lab, op: &str, env: &[(&str, &str)]) -> Child {
        let mut cmd = lab.command(crosscheck_bin(), &lab.repo());
        cmd.env("AIGIT_EXE", &lab.aigit).env("AIGIT_NO_RUNNER", "1");
        for (k, v) in env {
            cmd.env(k, v);
        }
        let mut child = cmd
            .args([op, "--json"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take().unwrap();
        if op == "on-event" {
            write_stdin(stdin, b"{\"kind\":\"version\"}\n");
        }
        child
    }

    pub fn finish(child: Child) -> Value {
        let out = wait_child_output("crosscheck", child, WAIT_LIMIT);
        assert!(out.status.success(), "{out:?}");
        if out.stdout.is_empty() {
            return Value::Null;
        }
        let report: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(report["ok"], true, "{report}");
        report
    }

    pub fn finish_error(child: Child) -> Value {
        let out = wait_child_output("crosscheck", child, WAIT_LIMIT);
        assert!(!out.status.success(), "命令意外成功：{out:?}");
        let report: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(report["ok"], false, "{report}");
        report
    }

    pub fn wait_at(lab: &Lab, child: &mut Child, name: &str) {
        let ready = lab.root.join(format!("{name}.ready"));
        wait_for(&format!("{name} 进入屏障"), || {
            assert!(child.try_wait().unwrap().is_none(), "{name} 提前退出");
            ready.is_file()
        });
    }

    pub fn release(lab: &Lab, name: &str) {
        fs::write(lab.root.join(format!("{name}.go")), "").unwrap();
    }

    pub fn check_lock_busy(lab: &Lab) -> bool {
        probe_lock_busy(&lab.data_dir().join("crosscheck/check.lock")).unwrap()
    }

    pub fn dir_lock_busy(lab: &Lab, dir: &Path) -> bool {
        let key = dir_lock_key(dir.to_str().unwrap());
        probe_lock_busy(
            &lab.data_dir()
                .join("fix/tell-locks")
                .join(format!("{key}.lock")),
        )
        .unwrap()
    }

    pub fn dir_seq(lab: &Lab, _dir: &Path) -> u64 {
        lab.aigit(&lab.repo(), &["fix", "status", "--source", "crosscheck"])["seq"]
            .as_u64()
            .unwrap_or(0)
    }

    pub fn state(lab: &Lab) -> Value {
        let mut st: Value = serde_json::from_slice(
            &fs::read(lab.data_dir().join("crosscheck/state.json")).unwrap(),
        )
        .unwrap();
        let progress = lab.aigit(&lab.repo(), &["fix", "status", "--source", "crosscheck"]);
        st["told_keys"] = progress["told_keys"].clone();
        st["held"] = progress["held"].clone();
        st
    }
}

/// 在一次实际送话或撤回中同时核对键、收件人和文件条件。
pub fn notice(log: &str, dir: Option<&Path>, key: &str, need: &str, path: &str) -> bool {
    log.lines().any(|line| {
        let Some((args, raw)) = line.split_once(" stdin=") else {
            return false;
        };
        if let Some(d) = dir {
            if !args.starts_with(&format!("cwd={} ", d.display())) {
                return false;
            }
        }
        let batch: Value = serde_json::from_str(raw).unwrap();
        batch["items"].as_array().unwrap().iter().any(|it| {
            if it["key"] != key || it["from"] != "fix" {
                return false;
            }
            if need == "recall" {
                return args.contains("args=recall --input");
            }
            args.contains("args=say --input")
                && it["check"] == true
                && it["to"] == "claude/test"
                && it["need"] == need
                && it["when"][0]["path"] == serde_json::json!([path])
                && it["text"].is_string()
        })
    })
}
