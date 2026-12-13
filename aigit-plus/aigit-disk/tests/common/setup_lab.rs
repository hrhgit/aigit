//! `aigit setup` + `aigit disk` 联动测试的环境：隔离 `HOME`/`PATH`、真实 `aigit-setup`/`aigit-agent`、
//! 假的 `claude`（像真宿主一样只增删自己的键）与假的 `agy`，宿主插件包放在 `<root>/hosts/`。

use super::DISK;
use aigit_plugin_kit::testing::{RunOut, TestRepo, build_bin, link_bin, write_exec};
use serde_json::Value;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

const HOST_BINS: [&str; 4] = ["claude", "codex", "agy", "dsh"];

/// 假 claude：项目级安装往 `.claude/settings.json` 里加自己的键（已有用户内容时保留），
/// 卸载只去掉自己的键、留下 `{"enabledPlugins":{}}`（和真宿主一样）。
pub const FAKE_CLAUDE: &str = r#"#!/bin/sh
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

/// 假 agy：没有全局安装（项目级由 `aigit setup` 自己复制插件包）。
pub const FAKE_AGY: &str = "#!/bin/sh\necho '[]'\n";

fn cached_bins() -> &'static (PathBuf, PathBuf) {
    static BINS: OnceLock<(PathBuf, PathBuf)> = OnceLock::new();
    BINS.get_or_init(|| {
        let disk = Path::new(DISK);
        let setup = build_bin(disk, "aigit-setup", "aigit-setup");
        let agent = build_bin(disk, "aigit-agent", "aigit-agent");
        (setup, agent)
    })
}

fn source_hosts_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("aigit-plus")
        .join("aigit-agent")
        .join("hosts")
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

/// 建一个已 `aigit init`、带 `.gitignore`（`.env`、`target/`）、PATH 上有真实
/// `aigit`/`aigit-disk`/`aigit-setup`/`aigit-agent` 与假 `claude`/`agy` 的临时仓库。
pub fn setup_lab(name: &str) -> TestRepo {
    let mut repo = TestRepo::new("aigit-disk-setup-it", name, DISK);
    let (setup_bin, agent_bin) = cached_bins();
    let aigit_path = repo.aigit.clone();
    repo.link_bin(aigit_path, "aigit");
    repo.link_bin(DISK, "aigit-disk");
    link_bin(&repo.bin_dir, setup_bin, "aigit-setup");
    link_bin(&repo.bin_dir, agent_bin, "aigit-agent");
    let path_env = isolated_path(&repo.bin_dir);
    repo.set_env("PATH", path_env.to_string_lossy().into_owned());
    repo.set_env(
        "CLAUDE_CONFIG_DIR",
        repo.root
            .join(".claude-home")
            .to_string_lossy()
            .into_owned(),
    );
    for host in ["claude", "agy"] {
        copy_tree(
            &source_hosts_dir().join(host),
            &repo.root.join("hosts").join(host),
        );
    }
    write_exec(repo.bin_dir.join("claude"), FAKE_CLAUDE);
    write_exec(repo.bin_dir.join("agy"), FAKE_AGY);
    repo.write(&repo.repo, "README.md", "# demo\n");
    repo.write(&repo.repo, ".gitignore", ".env\ntarget/\n");
    repo.git(&repo.repo, &["add", "-A"]);
    repo.git(&repo.repo, &["commit", "-qm", "init"]);
    repo.init_aigit();
    repo
}

/// 运行 `aigit setup --only agent`，断言成功。
pub fn run_setup(repo: &TestRepo) -> RunOut {
    let out = repo.aigit_raw(&repo.repo, &["setup", "--only", "agent"], &[], None);
    assert_eq!(out.code, 0, "aigit setup failed: {} {}", out.out, out.err);
    out
}

/// 运行 `aigit disk prune --expire now [-n] --json`。
pub fn prune(repo: &TestRepo, dry_run: bool) -> RunOut {
    let mut args = vec!["disk", "prune", "--expire", "now", "--json"];
    if dry_run {
        args.push("-n");
    }
    let out = repo.aigit_plain(&repo.repo, &args, &[], None);
    assert_eq!(out.code, 0, "{} {}", out.out, out.err);
    out
}

pub fn find_dir<'a>(json: &'a Value, suffix: &str) -> &'a Value {
    json["dirs"]
        .as_array()
        .expect("dirs array")
        .iter()
        .find(|d| d["dir"].as_str().is_some_and(|p| p.ends_with(suffix)))
        .unwrap_or_else(|| panic!("missing dir ending with {suffix} in {json}"))
}
