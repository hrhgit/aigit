//! `aigit-setup` + `aigit-agent` + 独立 `demo-host` + `aigit-disk` 真实联测共用夹具：
//! 隔离宿主机 `aigit*` 与真实宿主 CLI，使用本次构建目录里的真实 `aigit`、`aigit-setup`、
//! `aigit-agent`、`aigit-disk` 与 `examples/demo-host/aigit-agent-demo`，并预置隔离家目录设置以核对零丢失。

use aigit_plugin_kit::platform;
use aigit_test_kit::{
    RunOut, TestRepo, build_bin, link_bin, link_python3, wait_for_ok, write_exec,
};
use serde_json::Value;
use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, SystemTime};

pub fn setup_bin() -> &'static str {
    aigit_test_kit::cargo_bin!("aigit-setup")
}
pub const DEMO_CFG: &str = ".demo-host/aigit-agent.json";
pub const DEMO_EVIDENCE: &str = "aigit-agent-demo-owned.json";
pub const CLAUDE_CFG: &str = ".claude/settings.json";
pub const AGY_HOOKS: &str = ".agents/plugins/aigit-agent/hooks.json";
pub const TAG_LINE: &str = "Signature: 8a477f597d28d172789f06886806bc55\n";

const HOST_BINS: [&str; 4] = ["claude", "codex", "agy", "dsh"];
const USER_GLOBAL_CLAUDE: &str = "{\"theme\":\"solarized\",\"keepGlobal\":true}\n";

const JSON_MERGING_CLAUDE: &str = include_str!("../common/claude.py");

const FAKE_AGY: &str = "#!/bin/sh\necho '[]'\n";

/// 检查真实 `aigit-agent-demo` 运行前提（Unix + Python 3.10+ + sh）。
/// 缺工具时显式打印跳过说明；在全量级（`AIGIT_TEST_LONG=1`）下直接失败，避免静默通过。
pub fn require_demo_tools(test_name: &str) -> bool {
    let missing = if !cfg!(unix) {
        Some("需要 Unix 环境运行 aigit-agent-demo 与假宿主脚本")
    } else if !Command::new("python3")
        .args([
            "-c",
            "import sys; raise SystemExit(0 if sys.version_info >= (3, 10) else 1)",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
    {
        Some("PATH 上缺少 Python 3.10+（aigit-agent-demo 需要）")
    } else if !Command::new("sh")
        .args(["-c", "exit 0"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
    {
        Some("PATH 上缺少 sh")
    } else {
        None
    };
    if let Some(reason) = missing {
        assert!(
            !aigit_test_kit::expensive(),
            "{test_name}: 全量级测试不允许缺工具跳过：{reason}"
        );
        eprintln!("SKIPPED {test_name}: {reason}");
        return false;
    }
    true
}

/// 缓存本次构建目录下的 `aigit-agent` 与 `aigit-disk`（沿用现有 `build_bin` 常规）。
fn cached_real_bins() -> &'static (PathBuf, PathBuf) {
    static BINS: OnceLock<(PathBuf, PathBuf)> = OnceLock::new();
    BINS.get_or_init(|| {
        let setup = Path::new(setup_bin());
        let agent = build_bin(setup, "aigit-agent", "aigit-agent");
        let disk = build_bin(setup, "aigit-disk", "aigit-disk");
        (agent, disk)
    })
}

pub fn cached_bigfile_bin() -> &'static PathBuf {
    static BIN: OnceLock<PathBuf> = OnceLock::new();
    BIN.get_or_init(|| build_bin(Path::new(setup_bin()), "aigit-bigfile", "aigit-bigfile"))
}

pub fn agent_asset(parts: &[&str]) -> PathBuf {
    let mut path = aigit_test_kit::manifest_dir()
        .parent()
        .expect("aigit-plus")
        .join("aigit-agent");
    for part in parts {
        path = path.join(part);
    }
    assert!(path.exists(), "missing asset: {}", path.display());
    path
}

fn copy_tree(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).unwrap();
    for entry in fs::read_dir(src).unwrap() {
        let entry = entry.unwrap();
        let from = entry.path();
        let to = dst.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&from, &to);
        } else {
            fs::copy(&from, &to).unwrap();
        }
    }
}

fn isolated_path(own: &Path) -> OsString {
    let inherited = std::env::var_os("PATH").unwrap_or_default();
    let suffix = std::env::consts::EXE_SUFFIX;
    let kept: Vec<PathBuf> = std::env::split_paths(&inherited)
        .filter(|dir| {
            let Ok(entries) = fs::read_dir(dir) else {
                return true;
            };
            !entries.flatten().any(|e| {
                let name = e.file_name().to_string_lossy().to_ascii_lowercase();
                let stem = match name.strip_suffix(suffix) {
                    Some(s) if !suffix.is_empty() => s,
                    _ => &name,
                };
                let is_aigit = stem == "aigit" || stem.starts_with("aigit-");
                (is_aigit || HOST_BINS.contains(&stem)) && e.path().is_file()
            })
        })
        .collect();
    std::env::join_paths(std::iter::once(own.to_path_buf()).chain(kept)).unwrap()
}

/// `aigit-disk` 的 debug 构建在临时仓库里读这份快照，避免联测依赖宿主机的
/// `/proc` 可见性和 `aigit-platform` 授权流程。
fn configure_disk_processes(repo: &mut TestRepo) {
    repo.set_env("AIGIT_PLATFORM_NO_ADMIN_PROMPT", "1");
    if cfg!(debug_assertions) && platform::supports_process_table() {
        repo.set_env("AIGIT_DISK_TEST_ROOT", repo.root.display().to_string());
        let table = aigit_plugin_kit::platform::ProcessTable {
            procs: Vec::new(),
            skipped: 0,
        };
        fs::write(
            repo.root.join("processes.json"),
            serde_json::to_vec(&table).unwrap(),
        )
        .unwrap();
    }
}

pub struct LifecycleLab {
    pub repo: TestRepo,
    pub home: PathBuf,
    pub adapter: PathBuf,
    pub global_claude: PathBuf,
    pub initial_gitconfig: String,
}

impl LifecycleLab {
    /// 建好隔离临时仓库：带 `.gitignore`、真实 `aigit`/`aigit-setup`/`aigit-agent`/`aigit-disk`、
    /// 复制到临时路径的独立单文件 `aigit-agent-demo`、真实 `hosts/{claude,agy}` 包、假宿主 CLI，
    /// 以及带预置用户设置的隔离 `HOME` 与 `GIT_CONFIG_GLOBAL`。
    pub fn new(name: &str) -> Self {
        Self::build(name, true)
    }

    /// 仅启用项目级 `claude`（不放 `agy`、不登记 `demo`），复用同一套隔离仓库、临时 `HOME`、
    /// 假 Claude CLI 与真实 `aigit`/`aigit-setup`/`aigit-agent`/`aigit-disk`。
    pub fn claude_only(name: &str) -> Self {
        Self::build(name, false)
    }

    fn build(name: &str, with_agy_and_demo: bool) -> Self {
        let mut repo = TestRepo::new("aigit-setup-disk-it", name, setup_bin());
        configure_disk_processes(&mut repo);
        let (agent_bin, disk_bin) = cached_real_bins();
        let aigit_bin = repo.aigit.clone();
        repo.link_bin(&aigit_bin, "aigit");
        repo.link_bin(setup_bin(), "aigit-setup");
        link_bin(&repo.bin_dir, agent_bin, "aigit-agent");
        let claude = build_bin(
            Path::new(setup_bin()),
            "aigit-host-claude",
            "aigit-agent-claude",
        );
        link_bin(&repo.bin_dir, &claude, "aigit-agent-claude");
        let agy = build_bin(Path::new(setup_bin()), "aigit-host-agy", "aigit-agent-agy");
        link_bin(&repo.bin_dir, &agy, "aigit-agent-agy");
        link_bin(&repo.bin_dir, disk_bin, "aigit-disk");
        let _ = link_python3(&repo.bin_dir);
        let path_env = isolated_path(&repo.bin_dir);
        repo.set_env("PATH", path_env.to_string_lossy().into_owned());

        let home = repo.root.join("home");
        let global_claude = home.join(".claude/settings.json");
        fs::create_dir_all(global_claude.parent().unwrap()).unwrap();
        fs::write(&global_claude, USER_GLOBAL_CLAUDE).unwrap();
        repo.append_gitconfig("[user]\n\tcustomKeep = keep-global-setting\n");
        let initial_gitconfig = fs::read_to_string(&repo.gitconfig).unwrap();

        let linked_agent = repo.bin_dir.join("aigit-agent");
        for (k, v) in [
            ("HOME", home.display().to_string()),
            (
                "XDG_CONFIG_HOME",
                home.join(".config").display().to_string(),
            ),
            (
                "CLAUDE_CONFIG_DIR",
                home.join(".claude").display().to_string(),
            ),
            (
                "CODEX_HOME",
                repo.root
                    .canonicalize()
                    .unwrap()
                    .join("home/.codex")
                    .display()
                    .to_string(),
            ),
            ("DSH_HOME", home.join(".dsh").display().to_string()),
            ("AIGIT_DEMO_HOST_ID", "demo".into()),
            ("AIGIT_DEMO_DROP_ACK", String::new()),
            ("AIGIT_DEMO_WAKE_OUTCOME", String::new()),
            ("AIGIT_AGENT_BIN", linked_agent.display().to_string()),
        ] {
            repo.set_env(k, v);
        }

        copy_tree(
            &agent_asset(&["hosts", "claude"]),
            &repo.root.join("hosts").join("claude"),
        );
        write_exec(repo.bin_dir.join("claude"), JSON_MERGING_CLAUDE);

        let adapter = repo.root.join("adapters").join("aigit-agent-demo");
        if with_agy_and_demo {
            copy_tree(
                &agent_asset(&["hosts", "agy"]),
                &repo.root.join("hosts").join("agy"),
            );
            write_exec(repo.bin_dir.join("agy"), FAKE_AGY);

            // 复制 `aigit-agent-demo` 及其伴随 `demo_host/` 最小包到隔离目录，验证独立外部部署。
            let src = agent_asset(&["examples", "demo-host", "aigit-agent-demo"]);
            let adapter_dir = adapter.parent().unwrap();
            fs::create_dir_all(adapter_dir).unwrap();
            fs::copy(&src, &adapter).unwrap();
            aigit_plugin_kit::platform::set_executable(&adapter).unwrap();
            let pkg_src = src.parent().unwrap().join("demo_host");
            let pkg_dst = adapter_dir.join("demo_host");
            fs::create_dir_all(&pkg_dst).unwrap();
            for entry in fs::read_dir(&pkg_src).unwrap() {
                let entry = entry.unwrap();
                let path = entry.path();
                if path.is_file() && path.extension().is_some_and(|e| e == "py") {
                    fs::copy(&path, pkg_dst.join(entry.file_name())).unwrap();
                }
            }
        }

        repo.write(&repo.repo, "README.md", "# lifecycle\n");
        repo.write(&repo.repo, ".gitignore", ".env\ntarget/\n");
        repo.write(&repo.repo, "src/base.txt", "base\n");
        repo.git(&repo.repo, &["add", "-A"]);
        repo.git(&repo.repo, &["commit", "-qm", "init"]);
        repo.init_aigit();
        if with_agy_and_demo {
            repo.git(
                &repo.repo,
                &[
                    "config",
                    "--local",
                    "aigit-agent.host.demo.path",
                    adapter.to_str().unwrap(),
                ],
            );
        }

        Self {
            repo,
            home,
            adapter,
            global_claude,
            initial_gitconfig,
        }
    }

    pub fn link_bigfile(&self) {
        link_bin(&self.repo.bin_dir, cached_bigfile_bin(), "aigit-bigfile");
    }

    pub fn setup_in(&self, dir: &Path, args: &[&str]) -> RunOut {
        let mut full = Vec::with_capacity(args.len() + 2);
        full.extend(["setup", "--project"]);
        full.extend_from_slice(args);
        self.repo.aigit_raw(dir, &full, &[], None)
    }

    pub fn setup(&self, args: &[&str]) -> RunOut {
        self.setup_in(&self.repo.repo, args)
    }

    pub fn disk(&self, args: &[&str]) -> RunOut {
        let mut full = Vec::with_capacity(args.len() + 1);
        full.push("disk");
        full.extend_from_slice(args);
        self.repo.aigit_plain(&self.repo.repo, &full, &[], None)
    }

    pub fn prune(&self, expire: &str, dry_run: bool) -> RunOut {
        let mut args = vec!["prune", "--expire", expire, "--json"];
        if dry_run {
            args.push("-n");
        }
        let out = self.disk(&args);
        assert_eq!(out.code, 0, "disk prune failed: {} {}", out.out, out.err);
        out
    }

    /// 有进程表时可立即回收。否则将指定工作目录的时间拨旧，满足一小时的过期条件。
    fn prune_expire(wts: &[&Path]) -> &'static str {
        if platform::supports_process_table() {
            return "now";
        }
        for wt in wts {
            if wt.is_dir() {
                set_worktree_age(wt, 7200);
            }
        }
        "1h"
    }

    pub fn prune_ready(&self, wts: &[&Path], dry_run: bool) -> RunOut {
        self.prune(Self::prune_expire(wts), dry_run)
    }

    /// 按平台规则定向回收单个工作目录。
    pub fn prune_one_ready(&self, wt: &Path) -> RunOut {
        let expire = Self::prune_expire(&[wt]);
        let out = self.disk(&["prune", "--expire", expire, "--json", wt.to_str().unwrap()]);
        assert_eq!(
            out.code, 0,
            "disk prune one failed: {} {}",
            out.out, out.err
        );
        out
    }

    pub fn is_ignored(&self, wt: &Path, rel: &str) -> bool {
        self.repo
            .git_try(wt, &["check-ignore", "-q", "--", rel])
            .code
            == 0
    }

    pub fn du(&self) -> Value {
        let out = self.disk(&["du", "--json"]);
        assert_eq!(out.code, 0, "disk du failed: {} {}", out.out, out.err);
        out.json
    }

    pub fn demo_hook(&self, wt: &Path, hook_name: &str, payload: &Value) -> RunOut {
        let body = serde_json::to_vec(payload).unwrap();
        let out = self
            .repo
            .exec(&self.adapter, wt, &["hook", hook_name], &[], Some(&body));
        assert_eq!(
            out.code, 0,
            "demo hook {hook_name} failed: {} {}",
            out.out, out.err
        );
        out
    }

    pub fn connect_and_wait_hosts(&self, name: &str) -> PathBuf {
        let wt = self.repo.connect(name);
        self.wait_setup_events();
        wt
    }

    pub fn wait_setup_events(&self) {
        wait_for_ok("setup on-event settled", || {
            let r = self
                .repo
                .aigit_raw(&self.repo.repo, &["plugin", "run"], &[], None);
            if r.code == 0 && r.json["running"] == true {
                return Err(format!("plugin run still running: {}", r.json));
            }
            let ls = self.repo.aigit(&self.repo.repo, &["plugin", "ls"]);
            let entry = ls["plugins"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|p| p["name"] == "setup" && p["point"] == "on-event");
            match entry {
                Some(e) if e["behind"].as_i64() == Some(0) || !e["failed"].is_null() => Ok(()),
                Some(e) => Err(format!("setup plugin behind: {e}")),
                None => Ok(()),
            }
        });
    }

    pub fn wait_queue_and_plugins(&self) {
        wait_for_ok("queue and plugins idle", || {
            let qr = self
                .repo
                .aigit_raw(&self.repo.repo, &["queue", "run"], &[], None);
            if qr.code == 0 && qr.json["running"] == true {
                return Err(format!("queue run still running: {}", qr.json));
            }
            let ls = self.repo.aigit(&self.repo.repo, &["queue", "ls"]);
            let pending = ls["entries"]
                .as_array()
                .map_or(0, |a| a.iter().filter(|e| e["state"] == "pending").count());
            if pending > 0 {
                return Err(format!("queue still has {pending} pending: {ls}"));
            }
            let pr = self
                .repo
                .aigit_raw(&self.repo.repo, &["plugin", "run"], &[], None);
            if pr.code == 0 && pr.json["running"] == true {
                return Err(format!("plugin run still running: {}", pr.json));
            }
            Ok(())
        });
    }

    /// 在工作树里做一次真实提交、发布、落地到主干并同步，使其成为已完成的干净工作树。
    pub fn finish_worktree_with_commit(&self, wt: &Path, rel: &str, content: &str, msg: &str) {
        // 队列空时别的工作树仍可在追赶。等本目录包含上一笔落地，避免跟随和 git commit 同时改 HEAD。
        let main = self.repo.main_commit();
        wait_for_ok(&format!("{} to follow {main}", wt.display()), || {
            let r = self
                .repo
                .git_try(wt, &["merge-base", "--is-ancestor", &main, "HEAD"]);
            (r.code == 0).then_some(()).ok_or_else(|| {
                format!(
                    "HEAD={} {}",
                    self.repo.git(wt, &["rev-parse", "HEAD"]),
                    r.err
                )
            })
        });
        self.repo.write(wt, rel, content);
        self.repo.git(wt, &["add", rel]);
        self.repo.git(wt, &["commit", "-qm", msg]);
        let pub_out = self.repo.aigit_raw(wt, &["publish"], &[], None);
        assert_eq!(pub_out.code, 0, "{} {}", pub_out.out, pub_out.err);
        let land_out = self.repo.aigit_raw(wt, &["land"], &[], None);
        assert_eq!(land_out.code, 0, "{} {}", land_out.out, land_out.err);
        self.wait_queue_and_plugins();
        let sync_out = self.repo.aigit_raw(wt, &["sync"], &[], None);
        assert_eq!(sync_out.code, 0, "{} {}", sync_out.out, sync_out.err);
        self.wait_queue_and_plugins();
    }

    pub fn trunk_has_file(&self, rel: &str, expected: &str) {
        let got = self.repo.git(
            &self.repo.repo,
            &["show", &format!("refs/aigit/main:{rel}")],
        );
        assert_eq!(
            got,
            expected.trim_end_matches('\n'),
            "trunk mismatch: {rel}"
        );
    }

    pub fn manifest_of(&self, wt: &Path) -> PathBuf {
        let git_dir = self.repo.git(wt, &["rev-parse", "--absolute-git-dir"]);
        Path::new(&git_dir).join("aigit-generated.json")
    }

    pub fn demo_evidence_of(&self, wt: &Path) -> PathBuf {
        let git_dir = self.repo.git(wt, &["rev-parse", "--absolute-git-dir"]);
        Path::new(&git_dir).join(DEMO_EVIDENCE)
    }

    pub fn exclude_path(&self) -> PathBuf {
        self.repo.repo.join(".git/info/exclude")
    }

    pub fn exclude_text(&self) -> String {
        fs::read_to_string(self.exclude_path()).unwrap_or_default()
    }

    pub fn local_config_all(&self, key: &str) -> Vec<String> {
        let r = self
            .repo
            .git_try(&self.repo.repo, &["config", "--local", "--get-all", key]);
        if r.code != 0 {
            return Vec::new();
        }
        r.out
            .lines()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect()
    }

    pub fn claude_log(&self) -> Vec<Value> {
        fs::read_to_string(self.repo.bin_dir.join("claude.log"))
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    pub fn branch_exists(&self, branch: &str) -> bool {
        let refname = format!("refs/heads/{branch}");
        self.repo
            .git_try(&self.repo.repo, &["show-ref", "--verify", &refname])
            .code
            == 0
    }

    pub fn assert_demo_registration(&self) {
        let got = self.repo.git(
            &self.repo.repo,
            &["config", "--local", "--get", "aigit-agent.host.demo.path"],
        );
        assert_eq!(got, self.adapter.to_string_lossy());
    }

    pub fn assert_global_settings_intact(&self) {
        assert_eq!(
            fs::read_to_string(&self.global_claude).unwrap(),
            USER_GLOBAL_CLAUDE,
            "isolated user global claude settings changed"
        );
        assert_eq!(
            fs::read_to_string(&self.repo.gitconfig).unwrap(),
            self.initial_gitconfig,
            "isolated GIT_CONFIG_GLOBAL changed"
        );
        assert!(
            !self.home.join(".demo-host").exists(),
            "isolated HOME must not receive demo config"
        );
        assert!(
            !self.home.join(".gemini").exists(),
            "isolated HOME must not receive global agy config"
        );
    }
}

pub fn find_dir<'a>(json: &'a Value, suffix: &str) -> &'a Value {
    json["dirs"]
        .as_array()
        .expect("dirs array")
        .iter()
        .find(|d| d["dir"].as_str().is_some_and(|p| p.ends_with(suffix)))
        .unwrap_or_else(|| panic!("missing dir ending with {suffix} in {json}"))
}

pub fn assert_kept<'a>(pr_json: &'a Value, name: &str, reason: &str) -> &'a Value {
    let row = find_dir(pr_json, name);
    assert_eq!(row["verdict"], "keep", "{name}: {row}");
    assert_eq!(row["reason"], reason, "{name}: {row}");
    row
}

pub fn make_tagged_cache(wt: &Path, rel: &str, age_secs: u64) -> PathBuf {
    let root = wt.join(rel);
    let sub = root.join("debug");
    fs::create_dir_all(&sub).unwrap();
    fs::write(root.join("CACHEDIR.TAG"), TAG_LINE).unwrap();
    fs::write(sub.join("out.bin"), vec![b'x'; 2048]).unwrap();
    set_tree_age(&root, age_secs);
    root
}

pub fn set_tree_age(root: &Path, age_secs: u64) {
    let ts = SystemTime::now()
        .checked_sub(Duration::from_secs(age_secs))
        .unwrap_or(SystemTime::UNIX_EPOCH);
    let mut dirs = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(d) = stack.pop() {
        dirs.push(d.clone());
        for entry in fs::read_dir(&d).into_iter().flatten().flatten() {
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
    for d in dirs.into_iter().rev() {
        let f = File::open(&d).unwrap();
        f.set_modified(ts).unwrap();
    }
}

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
