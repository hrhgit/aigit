//! 在临时仓库里用真的 `aigit` 和 `aigit-bigfile` 跑场景。`aigit-agent` 是一个假的脚本，
//! 把每次 `aigit agent …` 的参数记进 `agent.log`，回答 `{"ok":true}`。
#![allow(dead_code, unused_imports)]

pub use aigit_test_kit::{RunOut as Out, TestRepo, expensive};
use serde_json::Value;
use std::fs;
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

pub fn bigfile_bin() -> &'static str {
    aigit_test_kit::cargo_bin!("aigit-bigfile")
}

/// 和 `aigit-bigfile` 同一个构建目录里的 `aigit`；每进程首次用到时按源码变化重编一次。
pub fn aigit_bin() -> &'static Path {
    aigit_test_kit::aigit_bin(bigfile_bin())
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
    /// 一个 `aigit init` 过的仓库，PATH 上有 `aigit-bigfile`，登记好了。
    pub fn new(name: &str) -> Self {
        let inner = TestRepo::new("aigit-bigfile-it", name, bigfile_bin());
        inner.link_bin(bigfile_bin(), "aigit-bigfile");
        static FIX: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
        inner.link_bin(
            FIX.get_or_init(|| {
                aigit_test_kit::build_bin(Path::new(bigfile_bin()), "aigit-fix", "aigit-fix")
            }),
            "aigit-fix",
        );
        let lab = Self { inner };
        let repo = lab.repo();
        lab.write(&repo, "README.md", "# demo\n");
        lab.git(&repo, &["add", "-A"]);
        lab.git(&repo, &["commit", "-q", "-m", "init"]);
        lab.init_aigit();
        lab.config("aigit-dispatch.guard.fix", "v1");
        let r = lab.bigfile(&["install", "--json"]);
        assert_eq!(r.json["changed"], true, "{} {}", r.out, r.err);
        lab
    }

    pub fn repo(&self) -> PathBuf {
        self.inner.repo.clone()
    }

    pub fn run(&self, dir: &Path, args: &[&str], stdin: Option<&str>) -> Out {
        self.run_env(dir, args, &[], stdin)
    }

    pub fn run_env(
        &self,
        dir: &Path,
        args: &[&str],
        envs: &[(&str, &str)],
        stdin: Option<&str>,
    ) -> Out {
        self.inner
            .aigit_plain(dir, args, envs, stdin.map(str::as_bytes))
    }

    /// `aigit <args>`，要成功。
    pub fn aigit(&self, dir: &Path, args: &[&str]) -> Value {
        self.aigit_env(dir, args, &[])
    }

    /// `aigit <args>`，带额外环境变量，要成功。
    pub fn aigit_env(&self, dir: &Path, args: &[&str], envs: &[(&str, &str)]) -> Value {
        let r = self.run_env(dir, args, envs, None);
        assert_eq!(r.code, 0, "aigit {args:?}: {} {}", r.out, r.err);
        r.json
    }

    /// 关闭后台队列进程（`AIGIT_NO_RUNNER=1`）并驱动队列直到指定条目落地，
    /// 避免和后台 `queue run` 抢锁返回 `running: true` 而条目尚未落地。
    pub fn run_queue_until_landed(&self, entry_id: i64) {
        let env = [("AIGIT_NO_RUNNER", "1")];
        aigit_test_kit::wait_for_ok(&format!("queue entry {entry_id} landed"), || {
            let _ = self.aigit_env(&self.repo(), &["--json", "queue", "run"], &env);
            let ls = self.aigit_env(&self.repo(), &["--json", "queue", "ls", "--all"], &env);
            let found = ls["entries"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|e| e["entry"].as_i64() == Some(entry_id))
                .cloned();
            match found {
                Some(e) => {
                    let state = e["state"].as_str().unwrap_or("");
                    assert!(
                        matches!(state, "queued" | "landed"),
                        "entry {entry_id} unexpected state: {e}"
                    );
                    if state == "landed" { Ok(()) } else { Err(e) }
                }
                None => Err(ls),
            }
        });
        aigit_test_kit::wait_center_idle(&self.data_dir(), &[], aigit_test_kit::WAIT_LIMIT);
    }

    /// `aigit bigfile <args>`，在仓库顶层。
    pub fn bigfile(&self, args: &[&str]) -> Out {
        let mut full = vec!["bigfile"];
        full.extend_from_slice(args);
        self.run(&self.repo(), &full, None)
    }

    pub fn status(&self) -> Value {
        self.deliver();
        let r = self.bigfile(&["status", "--json"]);
        assert_eq!(r.json["ok"], true, "{} {}", r.out, r.err);
        r.json
    }

    pub fn config(&self, key: &str, value: &str) {
        self.git(&self.repo(), &["config", "--add", key, value]);
    }

    /// 写文件、记一个版本，等事件都送到。
    pub fn publish(&self, dir: &Path, file: &str, content: &str) {
        self.write(dir, file, content);
        self.aigit(dir, &["--json", "publish"]);
        self.deliver();
    }

    /// 落地这个目录现在的内容，等后台 runner 与事件都送完。
    pub fn land(&self, dir: &Path) {
        let r = self.aigit(dir, &["--json", "land"]);
        assert_eq!(r["entry"]["state"], "landed", "{r}");
        self.settle();
        self.deliver();
    }

    /// 把欠着 `aigit-bigfile` 的事件都送完（不顺手拉起后台队列 runner）。
    pub fn deliver(&self) {
        let env = [("AIGIT_NO_RUNNER", "1")];
        aigit_test_kit::wait_for_ok("事件送完", || {
            self.aigit_env(&self.repo(), &["--json", "plugin", "run"], &env);
            let ls = self.aigit_env(&self.repo(), &["--json", "plugin", "ls"], &env);
            let row = ls["plugins"]
                .as_array()
                .unwrap()
                .iter()
                .find(|p| p["name"] == "bigfile")
                .cloned()
                .unwrap();
            assert!(row["failed"].is_null(), "bigfile 没接住：{row}");
            if row["behind"] == 0 { Ok(()) } else { Err(row) }
        });
    }

    /// 直接叫 `aigit-bigfile on-event`，标准输入是这些事件，和 aigit 叫它时一样。
    pub fn on_event(&self, events: &[Value]) {
        let input: String = events.iter().map(|e| format!("{e}\n")).collect();
        let mut c = self.inner.command(bigfile_bin(), &self.repo().join(".git"));
        c.arg("on-event")
            .env("AIGIT_EXE", aigit_bin())
            .env("AIGIT_DIR", self.data_dir())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = c.spawn().unwrap();
        aigit_test_kit::write_stdin(child.stdin.take().unwrap(), input.as_bytes());
        let out = child.wait_with_output().unwrap();
        assert!(
            out.status.success(),
            "on-event: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    /// 装上假的 `aigit-agent`。
    pub fn mock_agent(&self) {
        self.mock_agent_with_hook("");
    }

    pub fn mock_agent_with_hook(&self, after: &str) {
        let hook = &format!(
            r#"printf '%s\n' "$PWD" >> "$HOME/agent.cwd"
printf '%s %s\n' "$1" "$stdin" >> "$HOME/agent.log"
{after}"#
        );
        let script =
            include_str!("../../../aigit-test-kit/src/mock-notices.sh").replace("# HOOK", hook);
        self.write_exec(self.bin_dir.join("aigit-agent"), &script);
    }

    /// 假的 `aigit-agent` 每次被调用时的工作目录。
    pub fn agent_cwds(&self) -> Vec<String> {
        fs::read_to_string(self.root.join("agent.cwd"))
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    /// 假的 `aigit-agent` 收到的每次调用，参数按顺序。
    pub fn agent_calls(&self) -> Vec<Vec<String>> {
        let log = fs::read_to_string(self.root.join("agent.log")).unwrap_or_default();
        log.lines()
            .flat_map(|line| {
                let (op, raw) = line.split_once(' ').unwrap();
                let batch: serde_json::Value = serde_json::from_str(raw).unwrap();
                batch["items"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|item| {
                        let mut fields =
                            vec![op.to_owned(), item["key"].as_str().unwrap().to_owned()];
                        if op == "say" {
                            assert_eq!(item["to"], "claude/test");
                            assert_eq!(item["check"], true);
                            fields.push(item["need"].as_str().unwrap().to_owned());
                            fields.push(item["text"].as_str().unwrap().to_owned());
                            fields.push(item["when"][0]["path"].to_string());
                        }
                        fields
                    })
                    .collect::<Vec<_>>()
            })
            .collect()
    }

    /// 某个键上的送话和撤回。
    pub fn tells(&self, key: &str) -> Vec<Vec<String>> {
        self.agent_calls()
            .into_iter()
            .filter(|c| c.iter().any(|a| a == key))
            .collect()
    }
}

/// `n` 行的文件内容。
pub fn lines(prefix: &str, n: usize) -> String {
    (0..n).map(|i| format!("{prefix} {i}\n")).collect()
}

/// 送话的正文，撤回时没有。
pub fn text_of(call: &[String]) -> Option<&str> {
    call.get(3).map(String::as_str)
}
