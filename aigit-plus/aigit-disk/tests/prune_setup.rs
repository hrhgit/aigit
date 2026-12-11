//! `aigit setup` + `aigit disk` 联动集成测试：
//! `aigit setup` 装过项目级宿主 hook 的工作目录能被 `prune` 删掉；
//! 装 hook 前就有的 `.env` 以及 `.claude/` 里非生成物文件必须挡下；
//! `aigit disk du` 把匹配 `aigit.generated` 的生成物单列成一块报出来。

mod common;

use aigit_plugin_kit::testing::{TestRepo, build_bin, link_bin, write_exec};
use common::DISK;
use serde_json::Value;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

const HOST_BINS: [&str; 4] = ["claude", "codex", "agy", "dsh"];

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
                let is_host = HOST_BINS.contains(&stem);
                (is_aigit || is_host) && e.path().is_file()
            })
        })
        .collect();
    std::env::join_paths(std::iter::once(own.to_path_buf()).chain(kept)).unwrap()
}

fn find_dir<'a>(json: &'a Value, suffix: &str) -> &'a Value {
    json["dirs"]
        .as_array()
        .expect("dirs array")
        .iter()
        .find(|d| d["dir"].as_str().is_some_and(|p| p.ends_with(suffix)))
        .unwrap_or_else(|| panic!("missing dir ending with {suffix} in {json}"))
}

#[test]
fn prune_deletes_setup_hooked_worktree_blocks_preexisting_env_and_du_splits_generated() {
    let mut repo = TestRepo::new("aigit-disk-setup-it", "generated", DISK);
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

    copy_tree(
        &source_hosts_dir().join("claude"),
        &repo.root.join("hosts/claude"),
    );
    copy_tree(
        &source_hosts_dir().join("agy"),
        &repo.root.join("hosts/agy"),
    );

    // 假 claude 与假 agy（项目级分别写 .claude/settings.json 与 .agents/plugins/aigit-agent/）。
    write_exec(
        repo.bin_dir.join("claude"),
        r#"#!/bin/sh
set -eu
if [ "${1:-}" = "plugin" ] && [ "${2:-}" = "list" ]; then
  if [ -f ".claude/settings.json" ]; then
    printf '[{"id":"aigit-agent@aigit","scope":"project","enabled":true,"projectPath":"%s"}]\n' "$PWD"
  else
    printf '[]\n'
  fi
  exit 0
fi
if [ "${1:-}" = "plugin" ] && [ "${2:-}" = "install" ]; then
  mkdir -p ".claude"
  printf '{"enabledPlugins":{"aigit-agent@aigit":true}}\n' > ".claude/settings.json"
  printf '{"outcome":"ok"}\n'
  exit 0
fi
exit 1
"#,
    );
    write_exec(repo.bin_dir.join("agy"), "#!/bin/sh\necho '[]'\n");

    repo.write(&repo.repo, "README.md", "# demo\n");
    repo.write(&repo.repo, ".gitignore", ".env\ntarget/\n");
    repo.git(&repo.repo, &["add", "-A"]);
    repo.git(&repo.repo, &["commit", "-qm", "init"]);
    repo.init_aigit();

    // 建三个工作目录：
    // 1) wt-hook-only：只有 aigit setup 装的 hook；
    // 2) wt-with-env：装 hook 之前就已有 .env；
    // 3) wt-claude-extra：.claude/ 里既有生成的 settings.json，又有用户自己的 local-secret.json。
    let wt_hook = repo.connect("wt-hook-only");
    let wt_env = repo.connect("wt-with-env");
    let wt_extra = repo.connect("wt-claude-extra");
    repo.write(&wt_env, ".env", "DB_PASS=keep-before-setup\n");
    repo.write(&wt_extra, ".claude/local-secret.json", "{\"token\":1}\n");

    // 运行真实的 `aigit setup --only agent` 给所有工作目录装 hook 并写 aigit.generated。
    let setup_out = repo.aigit_raw(&repo.repo, &["setup", "--only", "agent"], &[], None);
    assert_eq!(
        setup_out.code, 0,
        "aigit setup failed: {} {}",
        setup_out.out, setup_out.err
    );
    assert!(wt_hook.join(".claude/settings.json").is_file());
    assert!(
        wt_hook
            .join(".agents/plugins/aigit-agent/hooks.json")
            .is_file()
    );
    assert!(wt_env.join(".claude/settings.json").is_file());
    assert!(wt_extra.join(".claude/settings.json").is_file());

    let gen_cfg = repo.git(&repo.repo, &["config", "--get-all", "aigit.generated"]);
    assert!(gen_cfg.contains(".claude/settings.json"), "{gen_cfg}");
    assert!(
        gen_cfg.contains(".agents/plugins/aigit-agent/"),
        "{gen_cfg}"
    );

    // 1. `aigit disk du --json` 把生成物单列成一块，不混进其它忽略。
    let du = repo.aigit_plain(&repo.repo, &["disk", "du", "--json"], &[], None);
    assert_eq!(du.code, 0, "{} {}", du.out, du.err);
    assert!(
        du.json["totals"]["generated"].as_u64().unwrap() > 0,
        "totals.generated must be > 0: {}",
        du.out
    );
    let du_hook = find_dir(&du.json, "wt-hook-only");
    assert!(
        du_hook["generated"]["files"].as_u64().unwrap() >= 2,
        "{du_hook}"
    );
    assert!(
        du_hook["generated"]["bytes"].as_u64().unwrap() > 0,
        "{du_hook}"
    );
    assert_eq!(
        du_hook["ignored"]["files"], 0,
        "hook-only worktree must have 0 other ignored files: {du_hook}"
    );
    let du_env = find_dir(&du.json, "wt-with-env");
    assert!(
        du_env["generated"]["files"].as_u64().unwrap() >= 2,
        "{du_env}"
    );
    assert_eq!(du_env["ignored"]["files"], 1, "{du_env}");

    // 文字版 du 也单列“生成物”。
    let du_txt = repo.aigit_plain(&repo.repo, &["disk", "du"], &[], None);
    assert_eq!(du_txt.code, 0, "{} {}", du_txt.out, du_txt.err);
    assert!(du_txt.out.contains("生成物"), "{}", du_txt.out);

    // 2. `aigit disk prune --expire now`：
    //    wt-hook-only 被删；wt-with-env 因 .env 留下；wt-claude-extra 因 .claude/local-secret.json 留下。
    let pr = repo.aigit_plain(
        &repo.repo,
        &["disk", "prune", "--expire", "now", "--json"],
        &[],
        None,
    );
    assert_eq!(pr.code, 0, "{} {}", pr.out, pr.err);

    let r_hook = find_dir(&pr.json, "wt-hook-only");
    assert_eq!(r_hook["verdict"], "prune", "{r_hook}");
    assert_eq!(r_hook["pruned"], true, "{r_hook}");
    assert!(!wt_hook.exists(), "hooked worktree must be pruned");

    let r_env = find_dir(&pr.json, "wt-with-env");
    assert_eq!(r_env["verdict"], "keep", "{r_env}");
    assert_eq!(r_env["pruned"], false, "{r_env}");
    assert_eq!(r_env["reason"], "other_ignored", "{r_env}");
    assert_eq!(r_env["ignored"], serde_json::json!([".env"]), "{r_env}");
    assert_eq!(repo.read(&wt_env, ".env"), "DB_PASS=keep-before-setup\n");

    let r_extra = find_dir(&pr.json, "wt-claude-extra");
    assert_eq!(r_extra["verdict"], "keep", "{r_extra}");
    assert_eq!(r_extra["reason"], "other_ignored", "{r_extra}");
    assert_eq!(
        r_extra["ignored"],
        serde_json::json!([".claude/local-secret.json"]),
        "{r_extra}"
    );
    assert!(wt_extra.join(".claude/local-secret.json").is_file());
}
