//! 集成测试共用环境：隔离宿主机 `aigit*` 与真实宿主 CLI（`claude`/`codex`/`agy`/`dsh`），
//! 按需链接工作区真实二进制和假的宿主脚本。

#![allow(dead_code)]

pub mod upgrade;

use aigit_test_kit::{RunOut, TestRepo, build_bin, link_bin, wait_for_ok, write_exec};
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

pub fn setup_bin() -> &'static str {
    aigit_test_kit::cargo_bin!("aigit-setup")
}

const HOST_BINS: [&str; 4] = ["claude", "codex", "agy", "dsh"];

const REAL_PLUGINS: [(&str, &str); 24] = [
    ("aigit-agent", "aigit-agent-hook"),
    ("aigit-agent", "aigit-agent-scripts"),
    ("aigit-autoland", "aigit-autoland"),
    ("aigit-notice", "aigit-notice"),
    ("aigit-delivery", "aigit-delivery"),
    ("aigit-who", "aigit-who"),
    ("aigit-agent", "aigit-agent"),
    ("aigit-crosscheck", "aigit-crosscheck"),
    ("aigit-card", "aigit-card"),
    ("aigit-bigfile", "aigit-bigfile"),
    ("aigit-mergedriver", "aigit-mergedriver"),
    ("aigit-test", "aigit-test"),
    ("aigit-run", "aigit-run"),
    ("aigit-issue", "aigit-issue"),
    ("aigit-sample", "aigit-sample"),
    ("aigit-dispatch", "aigit-dispatch"),
    ("aigit-fix", "aigit-fix"),
    ("aigit-line", "aigit-line"),
    ("aigit-files", "aigit-files"),
    ("aigit-keep", "aigit-keep"),
    ("aigit-disk", "aigit-disk"),
    ("aigit-web", "aigit-web"),
    ("aigit-daemon", "aigit-daemon"),
    ("aigit-park", "aigit-park"),
];

/// 按需缓存编译好的全部真实插件路径，整个测试进程只检查/编一次。
fn cached_real_bins() -> &'static Vec<(&'static str, PathBuf)> {
    static BINS: OnceLock<Vec<(&'static str, PathBuf)>> = OnceLock::new();
    BINS.get_or_init(|| {
        let setup = Path::new(setup_bin());
        REAL_PLUGINS
            .iter()
            .map(|&(pkg, bin)| (bin, build_bin(setup, pkg, bin)))
            .collect()
    })
}

/// 按需缓存编译好的 `aigit-multi` 路径（与 `aigit-setup` 同构建目录，照 `testing/build.rs`）。
pub fn cached_multi_bin() -> &'static PathBuf {
    static BIN: OnceLock<PathBuf> = OnceLock::new();
    BIN.get_or_init(|| build_bin(Path::new(setup_bin()), "aigit-multi", "aigit-multi"))
}

/// 源码仓库里的 `aigit-plus/aigit-agent/hosts` 目录。
pub fn source_hosts_dir() -> PathBuf {
    aigit_test_kit::manifest_dir()
        .parent()
        .expect("aigit-plus")
        .join("aigit-agent")
        .join("hosts")
}

/// 构造既屏蔽宿主机 `aigit*` 又屏蔽宿主机 `claude`/`codex`/`agy`/`dsh` 的隔离 `PATH`。
fn isolated_path(own: &Path) -> OsString {
    let inherited = std::env::var_os("PATH").unwrap_or_default();
    let kept: Vec<PathBuf> = std::env::split_paths(&inherited)
        .filter(|dir| !holds_any(dir))
        .collect();
    std::env::join_paths(std::iter::once(own.to_path_buf()).chain(kept)).unwrap()
}

fn holds_any(dir: &Path) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    let suffix = std::env::consts::EXE_SUFFIX;
    entries.flatten().any(|e| {
        let name = e.file_name().to_string_lossy().to_ascii_lowercase();
        let stem = match name.strip_suffix(suffix) {
            Some(s) if !suffix.is_empty() => s,
            _ => &name,
        };
        let is_aigit = stem == "aigit" || stem.starts_with("aigit-");
        let is_host = HOST_BINS.contains(&stem);
        (is_aigit || is_host) && e.path().is_file()
    })
}

/// 测试环境：带隔离 `HOME`、`PATH`、`bin/` 和临时仓库。
pub struct Env {
    pub repo: TestRepo,
    pub path_env: OsString,
}

impl Env {
    /// 创建带一个初始提交的新仓库，链接真实程序、插件与随包宿主适配器。
    pub fn new(name: &str) -> Self {
        let env = Self::empty(name);
        env.link_all_plugins();
        env.commit_init();
        env
    }

    /// 创建只链接了 `aigit` 与 `aigit-setup`、还没提交的仓库。
    pub fn empty(name: &str) -> Self {
        let mut repo = TestRepo::new("aigit-setup-test", name, setup_bin());
        repo.link_bin(&repo.aigit, "aigit");
        repo.link_bin(setup_bin(), "aigit-setup");
        let path_env = isolated_path(&repo.bin_dir);
        repo.set_env("PATH", path_env.to_string_lossy().into_owned());
        repo.set_env(
            "CLAUDE_CONFIG_DIR",
            repo.root.join(".claude").to_string_lossy().into_owned(),
        );
        repo.set_env(
            "CODEX_HOME",
            repo.root
                .canonicalize()
                .unwrap()
                .join(".codex")
                .to_string_lossy()
                .into_owned(),
        );
        repo.set_env(
            "DSH_HOME",
            repo.root.join(".dsh").to_string_lossy().into_owned(),
        );
        Self { repo, path_env }
    }

    pub fn link_all_plugins(&self) {
        for (name, path) in cached_real_bins() {
            link_bin(&self.repo.bin_dir, path, name);
        }
    }

    /// 真实插件程序的路径（供假程序转发用）。
    pub fn real_bin(&self, bin_name: &str) -> PathBuf {
        cached_real_bins()
            .iter()
            .find(|(n, _)| *n == bin_name)
            .map(|(_, p)| p.clone())
            .unwrap_or_else(|| panic!("unknown plugin {bin_name}"))
    }

    pub fn link_plugin(&self, bin_name: &str) {
        let path = cached_real_bins()
            .iter()
            .find(|(n, _)| *n == bin_name)
            .map(|(_, p)| p)
            .unwrap_or_else(|| panic!("unknown plugin {bin_name}"));
        link_bin(&self.repo.bin_dir, path, bin_name);
    }

    /// 按需链接真实 `aigit-multi` 程序到隔离 `bin/`。
    pub fn link_multi(&self) {
        link_bin(&self.repo.bin_dir, cached_multi_bin(), "aigit-multi");
        let versions = build_bin(Path::new(setup_bin()), "aigit-versions", "aigit-versions");
        link_bin(&self.repo.bin_dir, &versions, "aigit-versions");
    }

    pub fn remove_bin(&self, bin_name: &str) {
        let p = self
            .repo
            .bin_dir
            .join(format!("{bin_name}{}", std::env::consts::EXE_SUFFIX));
        let _ = fs::remove_file(p);
    }

    pub fn commit_init(&self) {
        self.repo.write(&self.repo.repo, "README.md", "hello\n");
        self.repo.git(&self.repo.repo, &["add", "README.md"]);
        self.repo.git(&self.repo.repo, &["commit", "-qm", "init"]);
    }

    /// 把源码仓库里的 `hosts/<name>` 复制到 `<root>/hosts/<name>`（模拟安装包 `../hosts/` 布局）。
    pub fn copy_host_package(&self, host: &str) -> PathBuf {
        let src = source_hosts_dir().join(host);
        let dst = self.repo.root.join("hosts").join(host);
        copy_tree(&src, &dst);
        dst
    }

    /// 往隔离 `bin/` 里放一个可执行脚本（假宿主或假插件）。
    pub fn write_bin(&self, name: &str, script: &str) -> PathBuf {
        let path = self.repo.bin_dir.join(name);
        write_exec(&path, script);
        path
    }

    /// 真实适配器经假 CLI 装卸隔离目录里的 Codex 市场和缓存，返回 CLI 调用日志路径。
    pub fn fake_codex(&self) -> PathBuf {
        self.write_bin("codex", include_str!("codex.py"));
        self.repo.root.join("codex.log")
    }

    /// 运行项目范围的 `aigit --json setup <args…>`。
    ///
    /// 这里保留项目范围是为了让已有场景继续验证它们原本关注的目录文件。
    /// 真正的默认范围由 `setup_default` 覆盖。
    pub fn setup_in(&self, dir: &Path, args: &[&str]) -> RunOut {
        let mut full = Vec::with_capacity(args.len() + 1);
        full.push("setup");
        if !args
            .iter()
            .any(|arg| matches!(*arg, "--global" | "--project"))
            && !matches!(args.first(), Some(&"status" | &"on-event"))
        {
            full.push("--project");
        }
        full.extend_from_slice(args);
        self.repo.aigit_raw(dir, &full, &[], None)
    }

    /// 在 `self.repo.repo` 运行项目范围的 `aigit --json setup <args…>`。
    pub fn setup(&self, args: &[&str]) -> RunOut {
        self.setup_in(&self.repo.repo, args)
    }

    /// 运行不带范围参数的真实默认 `aigit --json setup <args…>`。
    pub fn setup_default_in(&self, dir: &Path, args: &[&str]) -> RunOut {
        let mut full = Vec::with_capacity(args.len() + 1);
        full.push("setup");
        full.extend_from_slice(args);
        self.repo.aigit_raw(dir, &full, &[], None)
    }

    /// 在 `self.repo.repo` 运行不带范围参数的真实默认 `aigit --json setup <args…>`。
    pub fn setup_default(&self, args: &[&str]) -> RunOut {
        self.setup_default_in(&self.repo.repo, args)
    }

    /// 运行给人看的项目范围 `aigit setup <args…>`（不加 `--json`）。
    pub fn setup_plain(&self, dir: &Path, args: &[&str]) -> RunOut {
        let mut full = Vec::with_capacity(args.len() + 1);
        full.push("setup");
        if !args
            .iter()
            .any(|arg| matches!(*arg, "--global" | "--project"))
            && !matches!(args.first(), Some(&"status" | &"on-event"))
        {
            full.push("--project");
        }
        full.extend_from_slice(args);
        self.repo.aigit_plain(dir, &full, &[], None)
    }
}

pub fn copy_tree(src: &Path, dst: &Path) {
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

/// 像真宿主一样的假 claude：项目级安装只往 `.claude/settings.json` 里加自己的键（保留已有用户内容），
/// 卸载只去掉自己的键、留下 `{"enabledPlugins":{}}`。
pub const MERGING_CLAUDE: &str = r#"#!/bin/sh
set -eu
f=".claude/settings.json"
if [ "${1:-}" = "plugin" ] && [ "${2:-}" = "list" ]; then
  if [ -f "$f" ] && grep -q '"aigit-agent@aigit":true' "$f"; then
    printf '[{"id":"aigit-agent@aigit","scope":"project","enabled":true,"projectPath":"%s"}]\n' "$PWD"
  else
    printf '[]\n'
  fi
  exit 0
fi
if [ "${1:-}" = "plugin" ] && [ "${2:-}" = "install" ]; then
  mkdir -p ".claude"
  if [ -f "$f" ] && [ "$(cat "$f")" != "{}" ]; then
    if ! grep -q '"aigit-agent@aigit":true' "$f"; then
      rest=$(cat "$f"); rest=${rest#\{}
      printf '{"enabledPlugins":{"aigit-agent@aigit":true},%s\n' "$rest" > "$f"
    fi
  else
    printf '{"enabledPlugins":{"aigit-agent@aigit":true}}\n' > "$f"
  fi
  printf '{"outcome":"ok"}\n'
  exit 0
fi
if [ "${1:-}" = "plugin" ] && [ "${2:-}" = "uninstall" ]; then
  if [ -f "$f" ]; then
    sed 's/"aigit-agent@aigit":true//' "$f" > "$f.tmp" && mv "$f.tmp" "$f"
  fi
  printf '{"outcome":"ok"}\n'
  exit 0
fi
exit 1
"#;

/// `git check-ignore -q <rel>` 在 `dir` 里是否认为它被忽略。
pub fn is_ignored(env: &Env, dir: &Path, rel: &str) -> bool {
    env.repo
        .git_try(dir, &["check-ignore", "-q", "--", rel])
        .code
        == 0
}

/// 某个工作目录的生成物清单路径（在它自己的 git 目录里）。
pub fn manifest_path(env: &Env, dir: &Path) -> PathBuf {
    let git_dir = env.repo.git(dir, &["rev-parse", "--absolute-git-dir"]);
    PathBuf::from(git_dir).join("aigit-generated.json")
}

/// 读出 `steps[]` 里某一步的 JSON。
pub fn step<'a>(json: &'a serde_json::Value, id: &str) -> &'a serde_json::Value {
    json["steps"]
        .as_array()
        .and_then(|a| a.iter().find(|s| s["id"].as_str() == Some(id)))
        .unwrap_or_else(|| panic!("no step {id} in {json}"))
}

/// 等后台 `plugin run` 把 `setup` 的事件都送完（或显式补跑一次）。
pub fn wait_setup_events(env: &Env) {
    wait_for_ok("setup on-event settled", || {
        let r = env
            .repo
            .aigit_raw(&env.repo.repo, &["plugin", "run"], &[], None);
        if r.code == 0 && r.json["running"] == true {
            return Err(format!("plugin run still running: {}", r.json));
        }
        let ls = env.repo.aigit(&env.repo.repo, &["plugin", "ls"]);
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
