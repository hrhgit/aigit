//! `aigit-disk` 集成测试共用辅助：临时仓库、缓存构造、时间回拨、`GIT_TRACE2` 统计。
#![allow(dead_code, unused_imports)]

pub use aigit_test_kit::{RunOut as Out, TestRepo, expensive};
use serde_json::Value;
use std::fs::{self, File, OpenOptions};
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, SystemTime};

pub mod setup_lab;

pub fn disk_bin() -> &'static str {
    aigit_test_kit::cargo_bin!("aigit-disk")
}
pub const TAG_LINE: &str = "Signature: 8a477f597d28d172789f06886806bc55\n";
pub const SHARED_TAG: &str = "Signature: 8a477f597d28d172789f06886806bc55\n# aigit-disk: shared\n";

/// 测试仓库只模拟本场景的进程，不依赖测试机上无关程序的可见性。
fn configure_processes(repo: &mut TestRepo) {
    repo.set_env("AIGIT_PLATFORM_NO_ADMIN_PROMPT", "1");
    if cfg!(debug_assertions) && aigit_plugin_kit::platform::supports_process_table() {
        repo.set_env("AIGIT_DISK_TEST_ROOT", repo.root.display().to_string());
        process_snapshot(repo, &[], 0);
    }
}

pub fn process_snapshot(repo: &TestRepo, pids: &[u32], skipped: usize) {
    use aigit_plugin_kit::platform::{self, ProcessTable};
    let mut procs = Vec::new();
    if !pids.is_empty() {
        let table = platform::read_process_table().unwrap();
        for pid in pids {
            let p = table
                .procs
                .iter()
                .find(|p| p.pid == *pid)
                .expect("测试子进程应可见");
            procs.push(p.clone());
        }
    }
    let bytes = serde_json::to_vec(&ProcessTable { procs, skipped }).unwrap();
    fs::write(repo.root.join("processes.json"), bytes).unwrap();
}

pub fn aigit_bin() -> &'static Path {
    aigit_test_kit::aigit_bin(disk_bin())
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
    /// 创建一个已 `aigit init` 的临时仓库，PATH 上有 `aigit-disk`（尚未 `install`）。
    pub fn new(name: &str) -> Self {
        let mut inner = TestRepo::new("aigit-disk-it", name, disk_bin());
        configure_processes(&mut inner);
        inner.link_bin(disk_bin(), "aigit-disk");
        inner.add_extra_lock(inner.data_dir().join("disk").join("lock"));
        let lab = Self { inner };
        let repo = lab.repo();
        lab.write(&repo, "README.md", "# demo\n");
        lab.write(
            &repo,
            ".gitignore",
            "target/\n.env\nother_ignored/\nnode_modules\nbuild/\nlink_cache\n",
        );
        lab.git(&repo, &["add", "-A"]);
        lab.git(&repo, &["commit", "-q", "-m", "init"]);
        lab.init_aigit();
        // 空间够时什么都不清。各场景验证清什么、留什么，所以默认当成空间紧。
        lab.config_set("aigit-disk.minFree", "100%");
        lab
    }

    pub fn repo(&self) -> PathBuf {
        self.inner.repo.clone()
    }

    pub fn install(&self) -> Value {
        let r = self.disk(&["install", "--json"]);
        assert_eq!(r.code, 0, "install failed: {} {}", r.out, r.err);
        assert_eq!(r.json["ok"], true, "{}", r.out);
        r.json
    }

    pub fn run(&self, dir: &Path, args: &[&str], stdin: Option<&str>) -> Out {
        self.inner
            .aigit_plain(dir, args, &[], stdin.map(str::as_bytes))
    }

    pub fn disk(&self, args: &[&str]) -> Out {
        self.disk_in(&self.repo(), args)
    }

    pub fn disk_in(&self, dir: &Path, args: &[&str]) -> Out {
        let mut full = vec!["disk"];
        full.extend_from_slice(args);
        self.run(dir, &full, None)
    }

    pub fn config_set(&self, key: &str, value: &str) {
        self.git(&self.repo(), &["config", key, value]);
    }

    pub fn config_add(&self, key: &str, value: &str) {
        self.git(&self.repo(), &["config", "--add", key, value]);
    }

    pub fn config_unset(&self, key: &str) {
        let _ = self.git_try(&self.repo(), &["config", "--unset-all", key]);
    }

    /// 用 `aigit plugin run` 把欠着 `aigit-disk` 的事件送完。
    pub fn deliver(&self) {
        let env = [("AIGIT_NO_RUNNER", "1")];
        aigit_test_kit::wait_for_ok("disk 事件送完", || {
            let _ = self
                .inner
                .aigit_raw(&self.repo(), &["plugin", "run"], &env, None);
            let ls = self
                .inner
                .aigit_raw(&self.repo(), &["plugin", "ls"], &env, None);
            assert_eq!(ls.code, 0, "{} {}", ls.out, ls.err);
            let row = ls.json["plugins"]
                .as_array()
                .and_then(|arr| arr.iter().find(|p| p["name"] == "disk"))
                .cloned()
                .expect("disk plugin registered");
            assert!(row["failed"].is_null(), "disk 没接住：{row}");
            if row["behind"] == 0 { Ok(()) } else { Err(row) }
        });
    }

    /// 直接调用 `aigit-disk on-event`（带可选环境变量，如 `GIT_TRACE2_EVENT`）。
    pub fn on_event_env(&self, events: &[Value], envs: &[(&str, &str)]) -> Out {
        let input: String = events.iter().map(|e| format!("{e}\n")).collect();
        let aigit_exe = self.inner.aigit.to_string_lossy().into_owned();
        let data_dir = self.data_dir().to_string_lossy().into_owned();
        let mut all_envs: Vec<(&str, &str)> = vec![
            ("AIGIT_EXE", aigit_exe.as_str()),
            ("AIGIT_DIR", data_dir.as_str()),
        ];
        all_envs.extend_from_slice(envs);
        self.inner.exec(
            disk_bin(),
            &self.repo().join(".git"),
            &["on-event"],
            &all_envs,
            Some(input.as_bytes()),
        )
    }

    /// 直接调用 `aigit-disk sweep`（模拟脱开后的自动一圈）。
    pub fn sweep(&self) -> Out {
        let aigit_exe = self.inner.aigit.to_string_lossy().into_owned();
        let data_dir = self.data_dir().to_string_lossy().into_owned();
        self.inner.exec(
            disk_bin(),
            &self.repo().join(".git"),
            &["sweep"],
            &[
                ("AIGIT_EXE", aigit_exe.as_str()),
                ("AIGIT_DIR", data_dir.as_str()),
            ],
            None,
        )
    }
}

/// 在 `dir/rel` 建一块带 `CACHEDIR.TAG` 的缓存并把里面所有文件与目录修改时间拨回 `age_secs` 秒前。
pub fn make_tagged_cache(dir: &Path, rel: &str, age_secs: u64, payload_bytes: usize) -> PathBuf {
    let root = dir.join(rel);
    let sub = root.join("debug");
    fs::create_dir_all(&sub).unwrap();
    fs::write(root.join("CACHEDIR.TAG"), TAG_LINE).unwrap();
    fs::write(sub.join("artifact.bin"), vec![b'z'; payload_bytes]).unwrap();
    if age_secs > 0 {
        set_tree_age(&root, age_secs);
    }
    root
}

pub fn make_shared_cache(dir: &Path, rel: &str, age_secs: u64, bytes: usize) -> PathBuf {
    let cache = make_tagged_cache(dir, rel, 0, bytes);
    fs::write(cache.join("CACHEDIR.TAG"), SHARED_TAG).unwrap();
    if age_secs > 0 {
        set_tree_age(&cache, age_secs);
    }
    cache
}

/// 建一块不带标记的目录并拨回修改时间（用于 `aigit-disk.cache` 或普通被忽略目录测试）。
pub fn make_plain_dir(dir: &Path, rel: &str, age_secs: u64, payload_bytes: usize) -> PathBuf {
    let root = dir.join(rel);
    let sub = root.join("pkg");
    fs::create_dir_all(&sub).unwrap();
    fs::write(sub.join("index.js"), vec![b'a'; payload_bytes]).unwrap();
    if age_secs > 0 {
        set_tree_age(&root, age_secs);
    }
    root
}

/// 把一棵目录树里所有普通文件与目录（含根）的修改时间设为 `age_secs` 秒之前。
pub fn set_tree_age(root: &Path, age_secs: u64) {
    let ts = SystemTime::now()
        .checked_sub(Duration::from_secs(age_secs))
        .unwrap_or(SystemTime::UNIX_EPOCH);
    let mut dirs = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(d) = stack.pop() {
        dirs.push(d.clone());
        let Ok(rd) = fs::read_dir(&d) else {
            continue;
        };
        for entry in rd.flatten() {
            let p = entry.path();
            let Ok(meta) = fs::symlink_metadata(&p) else {
                continue;
            };
            if meta.file_type().is_dir() {
                stack.push(p);
            } else if meta.file_type().is_file() {
                let f = OpenOptions::new().write(true).open(&p).unwrap();
                f.set_modified(ts).unwrap();
            }
        }
    }
    // 自底向上设置目录的 mtime，避免改子项覆盖父目录时间。
    for d in dirs.into_iter().rev() {
        let f = File::open(&d).unwrap();
        f.set_modified(ts).unwrap();
    }
}

/// 把整个工作目录（含其 git 管理目录的 `index`、`HEAD`、`logs/HEAD`）的修改时间拨回 `age_secs` 秒前。
pub fn set_worktree_age(wt: &Path, age_secs: u64) {
    set_tree_age(wt, age_secs);
    let ts = SystemTime::now()
        .checked_sub(Duration::from_secs(age_secs))
        .unwrap_or(SystemTime::UNIX_EPOCH);
    if let Ok(dirs) = aigit_plugin_kit::git::discover_dirs(wt, false) {
        for rel in ["index", "HEAD", "logs/HEAD"] {
            let p = dirs.git_dir.join(rel);
            if p.is_file() {
                let f = OpenOptions::new().write(true).open(&p).unwrap();
                f.set_modified(ts).unwrap();
            }
        }
    }
}

/// 解析 `GIT_TRACE2_EVENT` 目录下所有记录下来的 `git` 子命令名。
pub fn collect_git_trace(trace_dir: &Path) -> Vec<String> {
    let mut gits = Vec::new();
    let Ok(entries) = fs::read_dir(trace_dir) else {
        return gits;
    };
    for entry in entries.flatten() {
        let Ok(text) = fs::read_to_string(entry.path()) else {
            continue;
        };
        for line in text.lines() {
            let Ok(event) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            if event["event"] != "start" {
                continue;
            }
            let Some(argv) = event["argv"].as_array() else {
                continue;
            };
            let mut words = argv.iter().skip(1).filter_map(Value::as_str);
            while let Some(word) = words.next() {
                if word == "-C" || word == "-c" {
                    words.next();
                } else if !word.starts_with('-') {
                    gits.push(word.to_string());
                    break;
                }
            }
        }
    }
    gits
}
