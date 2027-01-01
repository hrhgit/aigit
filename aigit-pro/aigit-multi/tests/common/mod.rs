//! `aigit-multi` 集成测试共用帮手：临时裸远端、多台隔离机器、警报查询、`GIT_TRACE2` 统计。
#![allow(dead_code, unused_imports)]

mod checkpoint;
mod machine;
mod procs;

pub use aigit_test_kit::{
    RunOut as Out, TestRepo, WAIT_LIMIT, expensive, wait_for, wait_for_ok, wait_until,
    wait_until_ok,
};
pub use machine::Machine;
pub use procs::{
    ManagedChild, PausedRun, os_processes, residual_cluster_processes, spawn_daemon,
    spawn_daemon_with_log, spawn_paused, stop_cluster_daemons,
};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

pub fn multi_bin() -> &'static str {
    aigit_test_kit::cargo_bin!("aigit-multi")
}

static CLUSTER_SEQ: AtomicUsize = AtomicUsize::new(0);

pub fn aigit_bin() -> &'static Path {
    aigit_test_kit::aigit_bin(multi_bin())
}

/// 每个测试进程对配套程序只查一次源码。显式要求重编时仍交给 build_bin 判断。
pub fn plugin_bin(cache: &OnceLock<PathBuf>, package: &str, bin: &str) -> PathBuf {
    let build = || aigit_test_kit::build_bin(Path::new(multi_bin()), package, bin);
    if std::env::var_os("AIGIT_TEST_REBUILD").is_some() {
        build()
    } else {
        cache.get_or_init(build).clone()
    }
}

/// 一套多机试验场：一个临时裸远端 + 若干台各自独立 `aigit init` 的机器（从同一种子克隆）。
pub struct Cluster {
    pub root: PathBuf,
    pub remote: PathBuf,
    pub seed: PathBuf,
    pub machines: Vec<Machine>,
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
                &["push", "-q", remote.to_str().unwrap(), "main"],
            );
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
        let mut inner =
            TestRepo::from_seed("aigit-multi-m", &format!("{tag}-{name}"), multi_bin(), seed);
        static VERSIONS: OnceLock<PathBuf> = OnceLock::new();
        let versions = plugin_bin(&VERSIONS, "aigit-versions", "aigit-versions");
        for (src, name) in [
            (Path::new(multi_bin()), "aigit-multi"),
            (versions.as_path(), "aigit-versions"),
        ] {
            // macOS 的 lsof 会把同一文件的所有硬链接报成同一路径，
            // 收尾检查可能误认甚至杀掉别的试验场里仍在运行的程序。
            if cfg!(target_os = "macos") {
                aigit_test_kit::copy_bin(src, inner.bin_dir.join(name));
            } else {
                inner.link_bin(src, name);
            }
        }
        inner.add_extra_lock(inner.data_dir().join("multi").join("daemon.lock"));
        inner.add_extra_lock(inner.data_dir().join("multi").join("round.lock"));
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
        let repo = aigit_multi_kit::Repo::discover(&self.remote, false).unwrap();
        let parsed = aigit_multi_kit::manifest::parse(raw.as_bytes(), |ids| {
            aigit_multi_kit::manifest::read_parts_with(repo.command(), ids)
        })
        .unwrap();
        match parsed {
            aigit_multi_kit::manifest::ParsedManifest::Active(m) => {
                serde_json::to_value(m).unwrap()
            }
            _ => serde_json::from_str(&raw).unwrap(),
        }
    }

    /// 在 `m` 中造一份现状单提交并直接写入裸远端 `refs/aigit/machines/{machine_id}`，返回提交号。
    pub fn set_remote_manifest_bytes(
        &self,
        m: &Machine,
        machine_id: &str,
        json_bytes: &[u8],
    ) -> String {
        let oid = write_manifest_commit(m, json_bytes);
        m.inner.git(
            &self.remote,
            &["fetch", "-q", m.repo().to_str().unwrap(), &oid],
        );
        m.inner.git(
            &self.remote,
            &[
                "update-ref",
                &format!("refs/aigit/machines/{machine_id}"),
                &oid,
            ],
        );
        oid
    }

    /// 在 `m` 中序列化 JSON 现状单并直接写入裸远端 `refs/aigit/machines/{machine_id}`，返回提交号。
    pub fn set_remote_manifest_json(&self, m: &Machine, machine_id: &str, val: &Value) -> String {
        let bytes = serde_json::to_vec(val).expect("serialize manifest json");
        self.set_remote_manifest_bytes(m, machine_id, &bytes)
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
        aigit_test_kit::write_exec(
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

    /// 提前结束试验场。停机和残留断言都由 Drop 执行一次。
    pub fn stop_and_assert_clean(self) {
        drop(self);
    }
}

impl Drop for Cluster {
    fn drop(&mut self) {
        let roots = self.all_roots();
        let locks = self.all_multi_locks();
        procs::stop_cluster_daemons(&self.machines, &roots, &locks);
        let residual = procs::residual_cluster_processes(&roots, &locks);
        if !std::thread::panicking() {
            assert!(
                residual.is_empty(),
                "测试结束仍有残留进程或未释放锁：{residual:?}"
            );
        }
        self.machines.clear();
        if std::env::var_os("AIGIT_TEST_KEEP").is_none() && !std::thread::panicking() {
            let _ = fs::remove_dir_all(&self.root);
        }
    }
}

/// 在 `status_json()` 结果里按 `kind` 查找第一条匹配的警报。
pub fn find_alarm<'a>(st: &'a Value, kind: &str) -> Option<&'a Value> {
    st["alarms"]
        .as_array()?
        .iter()
        .find(|a| a["kind"].as_str() == Some(kind))
}

/// 判断 `status_json()` 结果里是否包含指定 `kind` 的警报。
pub fn has_alarm(st: &Value, kind: &str) -> bool {
    find_alarm(st, kind).is_some()
}

/// 有效单子按当前协议写入；旧版、未知或损坏的单子原样交给 Git。
pub fn write_manifest_commit(m: &Machine, json_bytes: &[u8]) -> String {
    if let Ok(sheet) = serde_json::from_slice::<aigit_multi_kit::manifest::Manifest>(json_bytes)
        && sheet.format == aigit_multi_kit::MANIFEST_FORMAT
    {
        let repo = aigit_multi_kit::Repo::discover(m.repo(), false).unwrap();
        return aigit_multi_kit::manifest::write_active_commit(&repo, &sheet, None).unwrap();
    }
    write_raw_manifest_commit(m, json_bytes)
}

/// 保留手工构造的清单，用于测试正常写入器不会生成的损坏内容。
pub fn write_raw_manifest_commit(m: &Machine, json_bytes: &[u8]) -> String {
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
