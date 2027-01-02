//! 跨目录升级与自定义覆写集成测试共用夹具（纯本地临时仓库、临时家目录与隔离 gitconfig）。

use super::setup_bin;
use aigit_test_kit::{RunOut, TestRepo, build_bin, wait_for_ok, write_exec};
use serde_json::Value;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const DEMO_ADAPTER: &str = r#"#!/bin/sh
set -eu
[ "${1:-}" = "setup" ] || exit 2
req=$(cat)
op=$(printf '%s' "$req" | sed 's/.*"op":"\([a-z_]*\)".*/\1/')
dirs=$(printf '%s' "$req" | sed 's/.*"dirs":\[\([^]]*\)\].*/\1/')
items=""
if [ -n "$dirs" ]; then
  list=$(printf '%s' "$dirs" | sed 's/^"//; s/"$//; s/","/\n/g')
  old_ifs=$IFS
  IFS='
'
  for d in $list; do
    m="$d/.demo-hook.json"
    if [ -f "$m" ]; then had=true; else had=false; fi
    case "$op" in
      plan) inst=$had; if $had; then ch=false; else ch=true; fi ;;
      install)
        inst=true
        if $had; then ch=false; else ch=true; printf '{"host":"demo"}\n' > "$m"; fi ;;
      check) inst=$had; ch=false ;;
      remove_plan) inst=$had; ch=$had ;;
      remove) inst=false; ch=$had; rm -f "$m" ;;
    esac
    item=$(printf '{"dir":"%s","installed":%s,"changed":%s,"message":""}' "$d" "$inst" "$ch")
    items="${items:+$items,}$item"
  done
  IFS=$old_ifs
fi
printf '{"version":1,"id":"demo","ok":true,"message":"%s ok","items":[%s],"scopes":["project"],"wake":{"can_wake":false,"checks_idle":false},"affects":[".demo-hook.json"]}\n' "$op" "$items"
"#;

/// 准备两套独立安装目录 `install-v1/bin` 与 `install-v2/bin` 的隔离临时仓库。
pub struct UpgradeEnv {
    pub repo: TestRepo,
    pub v1_bin: PathBuf,
    pub v2_bin: PathBuf,
    pub agent_bin: PathBuf,
    pub setup_bin: PathBuf,
    sys_path: Vec<PathBuf>,
}

impl UpgradeEnv {
    pub fn new(name: &str) -> Self {
        let repo = TestRepo::new("aigit-setup-refresh", name, setup_bin());
        let setup_bin = PathBuf::from(setup_bin());
        let agent_bin = build_bin(&setup_bin, "aigit-agent", "aigit-agent");
        let v1_bin = repo.root.join("install-v1").join("bin");
        let v2_bin = repo.root.join("install-v2").join("bin");
        copy_install(&v1_bin, &repo.aigit, &setup_bin, &agent_bin);
        copy_install(&v2_bin, &repo.aigit, &setup_bin, &agent_bin);
        let sys_path = clean_sys_path();
        repo.write(&repo.repo, "README.md", "hello\n");
        repo.git(&repo.repo, &["add", "README.md"]);
        repo.git(&repo.repo, &["commit", "-qm", "init"]);
        Self {
            repo,
            v1_bin,
            v2_bin,
            agent_bin,
            setup_bin,
            sys_path,
        }
    }

    pub fn path_with(&self, first: &Path) -> OsString {
        std::env::join_paths(
            std::iter::once(first.to_path_buf()).chain(self.sys_path.iter().cloned()),
        )
        .unwrap()
    }

    pub fn exec_with_path(&self, bin: &Path, path_dir: &Path, dir: &Path, args: &[&str]) -> RunOut {
        let path_env = self.path_with(path_dir);
        let mut cmd = Command::new(bin);
        aigit_test_kit::isolate_test_env(&mut cmd);
        cmd.args(args)
            .current_dir(dir)
            .env("HOME", &self.repo.root)
            .env("AIGIT_INSTALL_ROOT", &self.repo.root)
            .env("CLAUDE_CONFIG_DIR", self.repo.root.join(".claude"))
            .env("XDG_CONFIG_HOME", self.repo.root.join(".config"))
            .env("GIT_CONFIG_GLOBAL", &self.repo.gitconfig)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("PATH", &path_env)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let out = cmd.output().unwrap();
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

    pub fn run_aigit(&self, path_dir: &Path, dir: &Path, args: &[&str]) -> RunOut {
        let exe = path_dir.join(bin_name("aigit"));
        self.exec_with_path(&exe, path_dir, dir, args)
    }

    pub fn run_setup_bin(&self, setup_bin: &Path, path_dir: &Path, args: &[&str]) -> RunOut {
        self.exec_with_path(setup_bin, path_dir, &self.repo.repo, args)
    }

    /// Run the setup binary for the current repository, explicitly selecting
    /// the project scope for tests that install project-only hosts.
    pub fn run_setup_bin_project(
        &self,
        setup_bin: &Path,
        path_dir: &Path,
        args: &[&str],
    ) -> RunOut {
        let mut full = Vec::with_capacity(args.len() + 1);
        full.push("--project");
        full.extend_from_slice(args);
        self.run_setup_bin(setup_bin, path_dir, &full)
    }

    pub fn register_demo(&self) -> PathBuf {
        let adapter = self.repo.root.join("adapters").join("aigit-agent-demo");
        write_exec(&adapter, DEMO_ADAPTER);
        self.set_local("aigit-agent.host.demo.path", adapter.to_str().unwrap());
        adapter
    }

    pub fn set_local(&self, key: &str, val: &str) {
        self.repo
            .git(&self.repo.repo, &["config", "--local", key, val]);
    }

    pub fn config_local(&self, key: &str) -> Option<String> {
        let out = self
            .repo
            .git_try(&self.repo.repo, &["config", "--local", "--get", key]);
        (out.code == 0).then(|| out.out.trim().to_string())
    }

    pub fn settle_setup_events(&self, path_dir: &Path) {
        wait_for_ok("setup on-event settled", || {
            let r = self.run_aigit(path_dir, &self.repo.repo, &["plugin", "run", "--json"]);
            if r.code == 0 && r.json["running"] == true {
                return Err(format!("plugin run still running: {}", r.json));
            }
            let ls = self.run_aigit(path_dir, &self.repo.repo, &["plugin", "ls", "--json"]);
            let entry = ls.json["plugins"]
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
}

pub fn bin_name(stem: &str) -> String {
    format!("{stem}{}", std::env::consts::EXE_SUFFIX)
}

pub fn same_canon(a: &str, b: &Path) -> bool {
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => Path::new(a) == b,
    }
}

/// 把 `install-v1/bin` 里的 `aigit-setup`/`aigit-agent` 换成带旧提交号与调用日志的包装脚本，
/// 模拟旧版仍在盘上但提交号不同（且旧版 `on-event` 不认识额外宿主）。
pub fn replace_v1_with_old_stubs(env: &UpgradeEnv, log: &Path) {
    // 开发构建的提交号为 unknown，用旧版本号也能核对错配。
    let ver = "0.0.1";
    let v1_setup = env.v1_bin.join(bin_name("aigit-setup"));
    let v1_agent = env.v1_bin.join(bin_name("aigit-agent"));
    let _ = fs::remove_file(&v1_setup);
    let _ = fs::remove_file(&v1_agent);
    let setup_script = format!(
        r#"#!/bin/sh
set -eu
if [ "${{1:-}}" = "--version" ]; then
  printf '{{"name":"aigit-setup","version":"{ver}","commit":"f743b07c","dirty":false}}\n'
  exit 0
fi
printf 'v1-setup:%s\n' "$*" >> "{log}"
if [ "${{1:-}}" = "on-event" ]; then
  cat >/dev/null
  exit 0
fi
if [ "${{1:-}}" = "status" ]; then
  printf '{{"ok":true,"installed":true,"alarms":[],"held":[]}}\n'
  exit 0
fi
exit 1
"#,
        log = log.display(),
    );
    let agent_script = format!(
        r#"#!/bin/sh
set -eu
if [ "${{1:-}}" = "--version" ]; then
  printf '{{"name":"aigit-agent","version":"{ver}","commit":"f743b07c","dirty":false}}\n'
  exit 0
fi
printf 'v1-agent:%s\n' "$*" >> "{log}"
exec "{real}" "$@"
"#,
        log = log.display(),
        real = env.agent_bin.display(),
    );
    write_exec(&v1_setup, &setup_script);
    write_exec(&v1_agent, &agent_script);
}

fn copy_install(dir: &Path, aigit: &Path, setup: &Path, agent: &Path) {
    fs::create_dir_all(dir).unwrap();
    for (name, src) in [
        ("aigit", aigit),
        ("aigit-setup", setup),
        ("aigit-agent", agent),
    ] {
        aigit_test_kit::copy_bin(src, dir.join(bin_name(name)));
    }
}

fn clean_sys_path() -> Vec<PathBuf> {
    let inherited = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&inherited)
        .filter(|dir| !dir_has_aigit_or_host(dir))
        .collect()
}

fn dir_has_aigit_or_host(dir: &Path) -> bool {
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
        let is_host = matches!(stem, "claude" | "codex" | "agy" | "dsh");
        (is_aigit || is_host) && e.path().is_file()
    })
}
