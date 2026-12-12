//! `aigit-multi` 集成测试共用帮手：临时裸远端、多台隔离机器、事件投递、`GIT_TRACE2` 统计。
#![allow(dead_code, unused_imports)]

mod procs;

pub use aigit_plugin_kit::testing::{
    RunOut as Out, TestRepo, WAIT_LIMIT, expensive, wait_for, wait_for_ok, wait_until,
    wait_until_ok,
};
pub use procs::{
    ManagedChild, residual_cluster_processes, spawn_daemon, spawn_daemon_with_log, spawn_paused,
    stop_cluster_daemons,
};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

pub const MULTI: &str = env!("CARGO_BIN_EXE_aigit-multi");

static CLUSTER_SEQ: AtomicUsize = AtomicUsize::new(0);

pub fn aigit_bin() -> &'static Path {
    aigit_plugin_kit::testing::aigit_bin(MULTI)
}

/// 一套多机试验场：一个临时裸远端 + 若干台各自独立 `aigit init` 的机器（从同一种子克隆）。
pub struct Cluster {
    pub root: PathBuf,
    pub remote: PathBuf,
    pub seed: PathBuf,
    pub machines: Vec<Machine>,
}

/// 试验场里的一台机器（隔离的 `TestRepo`，已链接 `aigit-multi`，可独立运行 `aigit` / `aigit multi`）。
pub struct Machine {
    pub name: String,
    pub inner: TestRepo,
}

impl Cluster {
    /// 建一个含初始提交的裸远端，再克隆出 `names` 指定的各台机器并各自 `aigit init`。
    pub fn new(tag: &str, names: &[&str]) -> Self {
        Self::new_with_remote_main(tag, names, true)
    }

    /// 建一个裸远端（`seed_remote_main == false` 时远端初始为空）与同源历史的多台机器。
    pub fn new_with_remote_main(tag: &str, names: &[&str], seed_remote_main: bool) -> Self {
        let id = CLUSTER_SEQ.fetch_add(1, Ordering::SeqCst);
        let root =
            std::env::temp_dir().join(format!("aigit-multi-it-{}-{id}-{tag}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let remote = root.join("remote.git");
        let seed = root.join("seed");
        fs::create_dir_all(&remote).unwrap();
        fs::create_dir_all(&seed).unwrap();

        let _aigit = aigit_bin();
        let gitconfig = root.join("seed.gitconfig");
        fs::write(
            &gitconfig,
            "[user]\n\tname = tester\n\temail = tester@example.invalid\n[init]\n\tdefaultBranch = main\n",
        )
        .unwrap();

        run_git(&remote, &gitconfig, &["init", "-q", "--bare", "-b", "main"]);
        run_git(&seed, &gitconfig, &["init", "-q", "-b", "main"]);
        fs::write(seed.join("README.md"), "# demo\nline2\nline3\n").unwrap();
        fs::write(seed.join("shared.txt"), "base line 1\nbase line 2\n").unwrap();
        run_git(&seed, &gitconfig, &["add", "-A"]);
        run_git(&seed, &gitconfig, &["commit", "-q", "-m", "initial"]);
        if seed_remote_main {
            run_git(
                &seed,
                &gitconfig,
                &["remote", "add", "origin", remote.to_str().unwrap()],
            );
            run_git(&seed, &gitconfig, &["push", "-q", "origin", "main"]);
        }

        let mut machines = Vec::new();
        for name in names {
            machines.push(Self::make_machine(&seed, &remote, tag, name));
        }

        Self {
            root,
            remote,
            seed,
            machines,
        }
    }

    fn make_machine(seed: &Path, remote: &Path, tag: &str, name: &str) -> Machine {
        let mut inner = TestRepo::new("aigit-multi-m", &format!("{tag}-{name}"), MULTI);
        inner.link_bin(MULTI, "aigit-multi");
        inner.add_extra_lock(inner.data_dir().join("multi").join("daemon.lock"));
        inner.add_extra_lock(inner.data_dir().join("multi").join("round.lock"));
        fs::remove_dir_all(&inner.repo).unwrap();
        let out = inner.git_try(
            &inner.root,
            &[
                "clone",
                "-q",
                seed.to_str().unwrap(),
                inner.repo.to_str().unwrap(),
            ],
        );
        assert_eq!(out.code, 0, "clone seed: {} {}", out.out, out.err);
        inner.git(
            &inner.repo,
            &["remote", "set-url", "origin", remote.to_str().unwrap()],
        );
        inner.config("aigit.machineName", name);
        inner.init_aigit();
        Machine {
            name: name.to_string(),
            inner,
        }
    }

    /// 列出裸远端上的全部引用 `(refname -> oid)`。
    pub fn remote_refs(&self) -> BTreeMap<String, String> {
        let out = self.machines[0].inner.git_try(
            &self.remote,
            &["for-each-ref", "--format=%(refname)\t%(objectname)"],
        );
        assert_eq!(out.code, 0, "for-each-ref remote: {} {}", out.out, out.err);
        let mut map = BTreeMap::new();
        for line in out.out.lines() {
            if let Some((r, o)) = line.split_once('\t') {
                map.insert(r.to_string(), o.to_string());
            }
        }
        map
    }

    /// 读裸远端上某台机器的 `manifest.json`。
    pub fn remote_manifest_json(&self, machine_id: &str) -> Value {
        let spec = format!("refs/aigit/machines/{machine_id}:manifest.json");
        let raw = self.machines[0].inner.git(&self.remote, &["show", &spec]);
        serde_json::from_str(&raw).expect("valid remote manifest json")
    }

    /// 把裸远端清空换成一个新的空裸仓库（场景 12）。
    pub fn replace_remote_with_empty(&self) {
        let _ = fs::remove_dir_all(&self.remote);
        fs::create_dir_all(&self.remote).unwrap();
        let out = self.machines[0]
            .inner
            .git_try(&self.remote, &["init", "-q", "--bare", "-b", "main"]);
        assert_eq!(out.code, 0, "reinit bare: {} {}", out.out, out.err);
    }

    /// 在裸远端上安装拒收 `refs/aigit/*` 的 `pre-receive` 钩子。
    pub fn install_reject_aigit_refs_hook(&self) {
        let hook = self.remote.join("hooks").join("pre-receive");
        aigit_plugin_kit::testing::write_exec(
            &hook,
            "#!/bin/sh\nwhile read old new ref; do\n  case \"$ref\" in\n    refs/aigit/*) echo \"custom refs refused: $ref\" >&2; exit 1 ;;\n  esac\ndone\n",
        );
    }

    /// 删除裸远端上指定引用。
    pub fn delete_remote_ref(&self, refname: &str) {
        self.machines[0]
            .inner
            .git(&self.remote, &["update-ref", "-d", refname]);
    }
    /// 收集试验场与各台机器的全部临时根目录（用于残留进程检查）。
    pub fn all_roots(&self) -> Vec<PathBuf> {
        let mut roots = vec![self.root.clone()];
        for m in &self.machines {
            roots.push(m.inner.root.clone());
        }
        roots
    }

    /// 收集全部机器的 `daemon.lock` 与 `round.lock` 路径。
    pub fn all_multi_locks(&self) -> Vec<PathBuf> {
        let mut locks = Vec::with_capacity(self.machines.len() * 2);
        for m in &self.machines {
            locks.push(m.inner.data_dir().join("multi").join("daemon.lock"));
            locks.push(m.inner.data_dir().join("multi").join("round.lock"));
        }
        locks
    }

    /// 显式停掉全部机器的常驻同步程序并断言无残留进程。
    pub fn stop_and_assert_clean(&self) {
        let roots = self.all_roots();
        let locks = self.all_multi_locks();
        procs::stop_cluster_daemons(&self.machines, &roots, &locks);
        let residual = procs::residual_cluster_processes(&roots, &locks);
        assert!(
            residual.is_empty(),
            "试验场仍有残留进程或未释放锁：{residual:?}"
        );
    }
}

impl Drop for Cluster {
    fn drop(&mut self) {
        let roots = self.all_roots();
        let locks = self.all_multi_locks();
        procs::stop_cluster_daemons(&self.machines, &roots, &locks);
        let residual = procs::residual_cluster_processes(&roots, &locks);
        self.machines.clear();
        if std::env::var_os("AIGIT_TEST_KEEP").is_none() && !std::thread::panicking() {
            let _ = fs::remove_dir_all(&self.root);
        }
        if !std::thread::panicking() {
            assert!(
                residual.is_empty(),
                "测试结束仍有残留进程或未释放锁：{residual:?}"
            );
        }
    }
}

impl Machine {
    pub fn repo(&self) -> &Path {
        &self.inner.repo
    }

    pub fn data_dir(&self) -> PathBuf {
        self.inner.data_dir()
    }

    pub fn machine_id(&self) -> String {
        let ans = self.request(&serde_json::json!({"op": "main"}));
        ans["machine"].as_str().unwrap().to_string()
    }

    pub fn main_commit(&self) -> String {
        self.inner.main_commit()
    }

    pub fn config(&self, k: &str, v: &str) {
        self.inner.config(k, v);
    }

    pub fn config_unset(&self, k: &str) {
        let _ = self
            .inner
            .git_try(&self.inner.repo, &["config", "--unset-all", k]);
    }

    pub fn connect(&self, name: &str) -> PathBuf {
        self.inner.connect(name)
    }

    pub fn write(&self, dir: &Path, rel: &str, content: &str) {
        self.inner.write(dir, rel, content);
    }

    /// 在主检出 `main` 上做一次手工 git 提交，并经内核 `advance` 并入本机主干，返回该提交号。
    pub fn manual_commit_on_main(&self, rel: &str, content: &str, msg: &str) -> String {
        self.inner.write(&self.inner.repo, rel, content);
        self.inner.git(&self.inner.repo, &["add", rel]);
        self.inner
            .git(&self.inner.repo, &["commit", "-q", "-m", msg]);
        let sha = self.inner.git(&self.inner.repo, &["rev-parse", "HEAD"]);
        let adv = self.request(&serde_json::json!({
            "op": "advance",
            "commit": sha,
        }));
        assert_eq!(adv["ok"], true, "advance manual commit: {adv}");
        sha
    }

    /// 运行一次 `aigit queue run` 与 `aigit sync` 让指定工作目录跟上主干。
    pub fn sync_workdir(&self, wt: &Path) {
        let env = [("AIGIT_NO_RUNNER", "1")];
        let q = self
            .inner
            .aigit_raw(&self.inner.repo, &["queue", "run"], &env, None);
        assert_eq!(
            q.code, 0,
            "{} queue run failed: {} {}",
            self.name, q.out, q.err
        );
        let s = self.inner.aigit_raw(wt, &["sync"], &env, None);
        assert_eq!(s.code, 0, "{} sync failed: {} {}", self.name, s.out, s.err);
        // 只等内核队列与中心锁空闲，不等长期运行的常驻 daemon.lock。
        self.inner
            .settle_at(&self.inner.repo, &self.inner.data_dir(), &[]);
    }

    /// 跑 `aigit multi <args>`（不自动加 `--json`，不触发后台事件 runner）。
    pub fn multi(&self, args: &[&str]) -> Out {
        self.multi_env(args, &[])
    }

    pub fn multi_env(&self, args: &[&str], envs: &[(&str, &str)]) -> Out {
        let mut full = vec!["multi"];
        full.extend_from_slice(args);
        let mut all_envs: Vec<(&str, &str)> = vec![("AIGIT_NO_RUNNER", "1")];
        all_envs.extend_from_slice(envs);
        self.inner
            .aigit_plain(&self.inner.repo, &full, &all_envs, None)
    }

    /// 跑 `aigit multi install origin --json` 并保持后台常驻运行（真实上手行为）。
    pub fn install_origin_live(&self) -> Value {
        let r = self.multi(&["install", "origin", "--json"]);
        assert_eq!(
            r.code, 0,
            "{} install failed: {} {}",
            self.name, r.out, r.err
        );
        assert_eq!(r.json["ok"], true, "{}", r.out);
        assert_eq!(r.json["running"], true, "{}", r.out);
        self.config("aigit-multi.pushInterval", "0");
        self.config("aigit-multi.pollInterval", "1");
        r.json
    }

    /// 跑 `aigit multi install origin --json` 后立即 `stop` 停掉常驻，供确定性单步测试使用。
    pub fn install_origin(&self) -> Value {
        let v = self.install_origin_live();
        self.stop_sync();
        v
    }

    pub fn stop_sync(&self) -> Value {
        let r = self.multi(&["stop", "--json"]);
        assert_eq!(r.code, 0, "{} stop failed: {} {}", self.name, r.out, r.err);
        assert_eq!(r.json["ok"], true, "{}", r.out);
        r.json
    }

    pub fn start_sync(&self) -> Value {
        let r = self.multi(&["start", "--json"]);
        assert_eq!(r.code, 0, "{} start failed: {} {}", self.name, r.out, r.err);
        assert_eq!(r.json["ok"], true, "{}", r.out);
        r.json
    }

    pub fn run_once(&self) -> Out {
        self.multi(&["run", "--once", "--json"])
    }

    pub fn run_once_ok(&self) -> Value {
        let r = self.run_once();
        assert_eq!(
            r.code, 0,
            "{} run --once failed: {} {}",
            self.name, r.out, r.err
        );
        assert_eq!(r.json["ok"], true, "{} run --once: {}", self.name, r.out);
        r.json
    }

    pub fn status_json(&self) -> Value {
        let r = self.multi(&["status", "--json"]);
        assert_eq!(
            r.code, 0,
            "{} status failed: {} {}",
            self.name, r.out, r.err
        );
        r.json
    }

    pub fn publish(&self, wt: &Path) -> Value {
        let r = self
            .inner
            .aigit_raw(wt, &["publish"], &[("AIGIT_NO_RUNNER", "1")], None);
        assert_eq!(
            r.code, 0,
            "{} publish failed: {} {}",
            self.name, r.out, r.err
        );
        r.json
    }

    /// 在工作目录记版本且允许后台事件投递（用于测试 `on-event` 拉起守护进程）。
    pub fn publish_live(&self, wt: &Path) -> Value {
        let r = self.inner.aigit_raw(wt, &["publish"], &[], None);
        assert_eq!(
            r.code, 0,
            "{} publish_live failed: {} {}",
            self.name, r.out, r.err
        );
        r.json
    }

    pub fn land(&self, wt: &Path) -> Value {
        let env = [("AIGIT_NO_RUNNER", "1")];
        let r = self.inner.aigit_raw(wt, &["land", "--no-wait"], &env, None);
        assert_eq!(r.code, 0, "{} land failed: {} {}", self.name, r.out, r.err);
        let q = self
            .inner
            .aigit_raw(&self.inner.repo, &["queue", "run"], &env, None);
        assert_eq!(
            q.code, 0,
            "{} queue run failed: {} {}",
            self.name, q.out, q.err
        );
        let s = self.inner.aigit_raw(wt, &["sync"], &env, None);
        assert_eq!(
            s.code, 0,
            "{} sync after land failed: {} {}",
            self.name, s.out, s.err
        );
        // 只等内核队列与中心锁空闲，不等长期运行的常驻 daemon.lock。
        self.inner
            .settle_at(&self.inner.repo, &self.inner.data_dir(), &[]);
        r.json
    }

    /// 向本机中心发一条内核请求（protocol: 2 自动补全）。
    pub fn request(&self, req: &Value) -> Value {
        let mut copy = req.clone();
        if copy.get("protocol").is_none() {
            copy["protocol"] = serde_json::json!(2);
        }
        let body = copy.to_string();
        let r = self.inner.aigit_plain(
            &self.inner.repo,
            &["request"],
            &[("AIGIT_NO_RUNNER", "1")],
            Some(body.as_bytes()),
        );
        assert_eq!(
            r.code, 0,
            "{} request {req}: {} {}",
            self.name, r.out, r.err
        );
        r.json
    }

    pub fn open_changes(&self) -> Vec<Value> {
        let ans = self.request(&serde_json::json!({
            "op": "changes",
            "open": true,
            "with": ["dir", "conflicts"],
        }));
        ans["changes"].as_array().cloned().unwrap_or_default()
    }

    pub fn events(&self, kind: &str) -> Vec<Value> {
        let ans = self.request(&serde_json::json!({
            "op": "events",
            "since": 0,
            "kinds": [kind],
        }));
        ans["events"].as_array().cloned().unwrap_or_default()
    }

    pub fn local_refs(&self, prefix: &str) -> BTreeMap<String, String> {
        let out = self.inner.git_try(
            &self.inner.repo,
            &["for-each-ref", "--format=%(refname)\t%(objectname)", prefix],
        );
        assert_eq!(
            out.code, 0,
            "for-each-ref {prefix}: {} {}",
            out.out, out.err
        );
        let mut map = BTreeMap::new();
        for line in out.out.lines() {
            if let Some((r, o)) = line.split_once('\t') {
                map.insert(r.to_string(), o.to_string());
            }
        }
        map
    }
}

/// 在 `m` 仓库里手写一个无父现状单提交并指到 `refname`（检查每一步退出码）。
pub fn write_manifest_commit(m: &Machine, json_bytes: &[u8]) -> String {
    let git = aigit_plugin_kit::platform::git_program();
    let blob = m.inner.exec(
        git,
        m.repo(),
        &["hash-object", "-w", "--stdin"],
        &[],
        Some(json_bytes),
    );
    assert_eq!(blob.code, 0, "hash-object: {}", blob.err);
    let tree = m.inner.exec(
        git,
        m.repo(),
        &["mktree"],
        &[],
        Some(format!("100644 blob {}\tmanifest.json\n", blob.out.trim()).as_bytes()),
    );
    assert_eq!(tree.code, 0, "mktree: {}", tree.err);
    let commit = m.inner.exec(
        git,
        m.repo(),
        &["commit-tree", tree.out.trim()],
        &[],
        Some(b"manifest\n"),
    );
    assert_eq!(commit.code, 0, "commit-tree: {}", commit.err);
    commit.out.trim().to_string()
}

fn run_git(dir: &Path, gitconfig: &Path, args: &[&str]) {
    let mut cmd = std::process::Command::new(aigit_plugin_kit::platform::git_program());
    cmd.current_dir(dir)
        .args(args)
        .env("GIT_CONFIG_GLOBAL", gitconfig)
        .env("GIT_CONFIG_NOSYSTEM", "1");
    for v in aigit_plugin_kit::git::LOCATION_VARS {
        cmd.env_remove(v);
    }
    let out = cmd.output().unwrap();
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// 统计 `GIT_TRACE2_EVENT` 目录下所有记录下来的 `git` 子命令名（按文件名时间顺序排序）。
pub fn collect_git_trace(trace_dir: &Path) -> Vec<String> {
    let mut gits = Vec::new();
    let Ok(entries) = fs::read_dir(trace_dir) else {
        return gits;
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();
    for path in paths {
        let Ok(text) = fs::read_to_string(&path) else {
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

/// 计算目录内全部文件的总字节数。
pub fn dir_bytes(root: &Path) -> u64 {
    let mut total = 0u64;
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in rd.flatten() {
            let p = entry.path();
            let Ok(meta) = fs::symlink_metadata(&p) else {
                continue;
            };
            if meta.is_dir() {
                stack.push(p);
            } else if meta.is_file() {
                total += meta.len();
            }
        }
    }
    total
}
