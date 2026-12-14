//! 集成测试：项目级 `agy` 安装保留额外用户文件且不误判升级，同时仍检测包内文件缺失、
//! 手改和包内同名符号链接，不误删、不改变文件归属链。

mod common;

use aigit_plugin_kit::testing::{build_bin, link_bin};
use common::{Env, MERGING_CLAUDE, SETUP_BIN, is_ignored, manifest_path};
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};

fn env_with_agent(name: &str) -> Env {
    let env = Env::empty(name);
    let agent = build_bin(Path::new(SETUP_BIN), "aigit-agent", "aigit-agent");
    link_bin(&env.repo.bin_dir, &agent, "aigit-agent");
    let agy = build_bin(Path::new(SETUP_BIN), "aigit-host-agy", "aigit-agent-agy");
    link_bin(&env.repo.bin_dir, &agy, "aigit-agent-agy");
    env.commit_init();
    env
}

fn step_status<'a>(json: &'a Value, id: &str) -> Option<&'a str> {
    json["steps"]
        .as_array()?
        .iter()
        .find(|s| s["id"].as_str() == Some(id))
        .and_then(|s| s["status"].as_str())
}

fn agy_host(chk: &Value) -> &Value {
    chk["hosts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|h| h["name"] == "agy")
        .unwrap_or_else(|| panic!("missing agy host in {chk}"))
}

fn manifest(env: &Env, dir: &Path) -> String {
    fs::read_to_string(manifest_path(env, dir)).unwrap_or_default()
}

fn unclaimed_paths(chk: &Value) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = chk["unclaimed"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|u| {
            (
                u["path"].as_str().unwrap_or("").to_string(),
                u["why"].as_str().unwrap_or("").to_string(),
            )
        })
        .collect();
    out.sort();
    out
}

fn collect_backup_paths(repo: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![repo.join(".git/aigit/setup/backup")];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if entry.file_type().is_ok_and(|t| t.is_dir()) {
                stack.push(path);
            } else {
                out.push(path);
            }
        }
    }
    out.sort();
    out
}

fn write_fake_agy(env: &Env, global_installed: bool) {
    let script = r#"#!/bin/sh
set -eu
dst="$HOME/.gemini/config/plugins/aigit-agent"
if [ "${1:-}" = "plugin" ] && [ "${2:-}" = "list" ]; then
  if [ -f "$dst/plugin.json" ] && [ -f "$dst/hooks.json" ]; then
    echo '[{"name":"aigit-agent","enabled":true}]'
  else
    echo '[]'
  fi
  exit 0
fi
if [ "${1:-}" = "plugin" ] && [ "${2:-}" = "install" ]; then
  mkdir -p "$dst"
  cp -R "$3"/. "$dst"/
  exit 0
fi
if [ "${1:-}" = "plugin" ] && [ "${2:-}" = "uninstall" ]; then
  rm -rf "$dst"
  exit 0
fi
exit 1
"#;
    env.write_bin("agy", script);
    if global_installed {
        let res = env.setup(&["--global", "--host", "agy"]);
        assert_eq!(
            res.code, 0,
            "global agy seed failed: {} {}",
            res.out, res.err
        );
    }
}

fn assert_clean_pkg_manifest(m: &str) {
    for rel in [
        ".agents/plugins/aigit-agent/plugin.json",
        ".agents/plugins/aigit-agent/hooks.json",
        ".agents/plugins/aigit-agent/README.md",
        ".agents/plugins/aigit-agent/assets/logo.svg",
    ] {
        assert!(m.contains(rel), "missing {rel} in manifest:\n{m}");
    }
}

fn assert_text(path: &Path, expected: &str) {
    assert_eq!(fs::read_to_string(path).unwrap(), expected);
}

fn assert_check_outdated(env: &Env, ctx: &str) -> Value {
    let chk = env.setup(&["--check"]);
    assert_eq!(chk.code, 1, "{ctx}:\n{}", chk.out);
    assert_eq!(agy_host(&chk.json)["dirs"][0]["ok"], false, "{ctx}");
    chk.json
}

#[cfg(unix)]
fn is_regular(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_file())
}

#[cfg(unix)]
fn is_symlink(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink())
}

fn seed_path2_user_files(env: &Env) {
    let repo = &env.repo.repo;
    env.repo
        .write(repo, ".agents/skills/my-skill/SKILL.md", "# my skill\n");
    env.repo.write(repo, ".claude/settings.json", "{}");
    env.repo.write(
        repo,
        ".agents/plugins/aigit-agent/user-custom.json",
        "{\"custom\":true}\n",
    );
    env.repo.write(
        repo,
        ".agents/plugins/aigit-agent/notes/todo.md",
        "keep me\n",
    );
    env.repo.write(
        repo,
        ".agents/plugins/aigit-agent/assets/custom.svg",
        "<svg>mine</svg>\n",
    );
}

#[test]
fn clean_agy_install_without_extras_passes_control() {
    let env = env_with_agent("agy-clean-control");
    env.copy_host_package("agy");
    write_fake_agy(&env, false);

    let r1 = env.setup(&["--only", "agent"]);
    assert_eq!(r1.code, 0, "{} {}", r1.out, r1.err);
    assert_eq!(step_status(&r1.json, "extra-hosts"), Some("done"));
    assert_clean_pkg_manifest(&manifest(&env, &env.repo.repo));

    let chk = env.setup(&["--check"]);
    assert_eq!(chk.code, 0, "{}", chk.out);
    assert_eq!(agy_host(&chk.json)["dirs"][0]["ok"], true);
    assert!(unclaimed_paths(&chk.json).is_empty());

    let r2 = env.setup(&[]);
    assert_eq!(r2.code, 0);
    assert_eq!(r2.json["changed"], false);
    assert_eq!(step_status(&r2.json, "extra-hosts"), Some("done"));

    let rm = env.setup(&["--remove"]);
    assert_eq!(rm.code, 0, "{} {}", rm.out, rm.err);
    assert!(!env.repo.repo.join(".agents").exists());
}

#[test]
fn preexisting_user_files_in_agy_dir_pass_check_and_skip_rerun() {
    let env = env_with_agent("agy-preexisting-extras");
    env.copy_host_package("agy");
    env.link_plugin("aigit-agent-claude");
    write_fake_agy(&env, false);
    env.write_bin("claude", MERGING_CLAUDE);
    seed_path2_user_files(&env);

    let r1 = env.setup(&["--only", "agent"]);
    assert_eq!(r1.code, 0, "{} {}", r1.out, r1.err);
    assert!(!is_ignored(
        &env,
        &env.repo.repo,
        ".agents/skills/my-skill/SKILL.md"
    ));
    let st = env
        .repo
        .git(&env.repo.repo, &["status", "--porcelain", "-uall"]);
    assert!(st.contains(".agents/skills/my-skill/SKILL.md"), "{st}");
    let generated = env.repo.git_try(
        &env.repo.repo,
        &["config", "--local", "--get-all", "aigit.generated"],
    );
    assert_eq!(generated.code, 1);

    let m = manifest(&env, &env.repo.repo);
    assert_clean_pkg_manifest(&m);
    for extra in [
        "user-custom.json",
        "notes/todo.md",
        "assets/custom.svg",
        ".claude/settings.json",
    ] {
        assert!(!m.contains(extra), "must not claim {extra}:\n{m}");
    }

    let chk = env.setup(&["--check"]);
    assert_eq!(chk.code, 0, "extras must not fail --check:\n{}", chk.out);
    assert_eq!(agy_host(&chk.json)["dirs"][0]["ok"], true);
    let expected_unclaimed: Vec<(String, String)> = [
        ".agents/plugins/aigit-agent/assets/custom.svg",
        ".agents/plugins/aigit-agent/notes/todo.md",
        ".agents/plugins/aigit-agent/user-custom.json",
        ".claude/settings.json",
    ]
    .into_iter()
    .map(|p| (p.to_string(), "unrecorded".to_string()))
    .collect();
    assert_eq!(unclaimed_paths(&chk.json), expected_unclaimed);

    let dry = env.setup(&["--dry-run"]);
    assert_eq!(dry.code, 0, "{} {}", dry.out, dry.err);
    assert_eq!(step_status(&dry.json, "extra-hosts"), Some("skip"));
    assert_eq!(step_status(&dry.json, "owned"), Some("skip"));

    let r2 = env.setup(&[]);
    assert_eq!(r2.code, 0, "{} {}", r2.out, r2.err);
    assert_eq!(r2.json["changed"], false, "{}", r2.out);
    assert_eq!(step_status(&r2.json, "extra-hosts"), Some("done"));
    assert!(collect_backup_paths(&env.repo.repo).is_empty());

    let rm = env.setup(&["--remove"]);
    assert_eq!(rm.code, 0, "{} {}", rm.out, rm.err);
    let dst = env.repo.repo.join(".agents/plugins/aigit-agent");
    assert!(!dst.join("hooks.json").exists() && !dst.join("plugin.json").exists());
    assert!(!dst.join("assets/logo.svg").exists());
    assert_text(&dst.join("user-custom.json"), "{\"custom\":true}\n");
    assert_text(&dst.join("notes/todo.md"), "keep me\n");
    assert_text(&dst.join("assets/custom.svg"), "<svg>mine</svg>\n");
    assert!(env.repo.repo.join(".claude/settings.json").is_file());
    assert!(
        env.repo
            .repo
            .join(".agents/skills/my-skill/SKILL.md")
            .is_file()
    );
}

#[test]
fn post_install_extras_skip_rerun_and_survive_package_upgrade() {
    let env = env_with_agent("agy-post-extras-upgrade");
    env.copy_host_package("agy");
    write_fake_agy(&env, false);

    assert_eq!(env.setup(&["--only", "agent"]).code, 0);
    let dst = env.repo.repo.join(".agents/plugins/aigit-agent");
    fs::write(dst.join("user-custom.json"), "{\"v\":1}\n").unwrap();
    fs::create_dir_all(dst.join("extra")).unwrap();
    fs::write(dst.join("extra/readme.txt"), "extra\n").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(env.repo.root.join("no-such-target"), dst.join("extra-link"))
        .unwrap();

    // 装好后再添用户文件与额外软链接：--check 通过，重跑跳过。
    let chk = env.setup(&["--check"]);
    assert_eq!(chk.code, 0, "post extras must pass --check:\n{}", chk.out);
    assert_eq!(agy_host(&chk.json)["dirs"][0]["ok"], true);
    let rerun = env.setup(&[]);
    assert_eq!(rerun.code, 0, "{} {}", rerun.out, rerun.err);
    assert_eq!(rerun.json["changed"], false, "{}", rerun.out);
    assert_eq!(step_status(&rerun.json, "extra-hosts"), Some("done"));

    // 适配器路径切换模拟真正升级：--check 检出过期，setup 仅原地更新已认领包内文件并保留额外文件且不认领它们。
    let v2_dir = env.repo.root.join("bin-v2");
    fs::create_dir_all(&v2_dir).unwrap();
    let agy_real = build_bin(Path::new(SETUP_BIN), "aigit-host-agy", "aigit-agent-agy");
    let v2_bin = link_bin(&v2_dir, &agy_real, "aigit-agent-agy");
    env.repo.git(
        &env.repo.repo,
        &[
            "config",
            "--local",
            "aigit-agent.host.agy.path",
            v2_bin.to_str().unwrap(),
        ],
    );
    assert_check_outdated(&env, "real package upgrade must fail --check");

    let up = env.setup(&[]);
    assert_eq!(up.code, 0, "{} {}", up.out, up.err);
    assert_eq!(step_status(&up.json, "extra-hosts"), Some("done"));
    assert!(
        fs::read_to_string(dst.join("hooks.json"))
            .unwrap()
            .contains(v2_bin.to_str().unwrap())
    );
    assert_text(&dst.join("user-custom.json"), "{\"v\":1}\n");
    assert_text(&dst.join("extra/readme.txt"), "extra\n");
    #[cfg(unix)]
    assert!(is_symlink(&dst.join("extra-link")));
    assert!(collect_backup_paths(&env.repo.repo).is_empty());
    let m = manifest(&env, &env.repo.repo);
    assert!(!m.contains("user-custom.json") && !m.contains("extra/readme.txt"));

    assert_eq!(env.setup(&["--check"]).code, 0);
    let after = env.setup(&[]);
    assert_eq!(after.code, 0);
    assert_eq!(after.json["changed"], false, "{}", after.out);
    assert_eq!(step_status(&after.json, "extra-hosts"), Some("done"));
}

#[test]
fn missing_or_edited_package_files_are_still_detected_alongside_extras() {
    let env = env_with_agent("agy-missing-edited");
    let pkg = env.copy_host_package("agy");
    write_fake_agy(&env, false);

    // 预置一份和包内一样的 plugin.json（验证不改变归属链）和一个额外用户文件。
    let pkg_plugin = fs::read_to_string(pkg.join("plugin.json")).unwrap();
    let repo = &env.repo.repo;
    env.repo
        .write(repo, ".agents/plugins/aigit-agent/plugin.json", &pkg_plugin);
    env.repo.write(
        repo,
        ".agents/plugins/aigit-agent/user-custom.json",
        "keep\n",
    );
    assert_eq!(env.setup(&["--only", "agent"]).code, 0);
    let dst = repo.join(".agents/plugins/aigit-agent");
    assert_eq!(env.setup(&["--check"]).code, 0);
    assert!(!manifest(&env, repo).contains("plugin.json"));

    // 1. 删掉包内嵌套文件 assets/logo.svg：--check 报过期，setup 补回且不动用户文件。
    fs::remove_file(dst.join("assets/logo.svg")).unwrap();
    assert_check_outdated(&env, "missing assets/logo.svg");
    assert_eq!(env.setup(&[]).code, 0);
    assert!(dst.join("assets/logo.svg").is_file());
    assert_text(&dst.join("user-custom.json"), "keep\n");
    assert_eq!(env.setup(&["--check"]).code, 0);

    // 2. 删掉 hooks.json：--check 报未就绪，setup 补回且不认领预置 plugin.json。
    fs::remove_file(dst.join("hooks.json")).unwrap();
    assert_eq!(env.setup(&["--check"]).code, 1);
    assert_eq!(env.setup(&[]).code, 0);
    assert!(dst.join("hooks.json").is_file());
    assert!(!manifest(&env, repo).contains("plugin.json"));
    assert_eq!(env.setup(&["--check"]).code, 0);

    // 3. 手改包内 README.md：--check 报过期，setup 先备份再恢复，不删手改内容、不动额外文件。
    fs::write(dst.join("README.md"), "hand-edited\n").unwrap();
    assert_check_outdated(&env, "edited README.md");
    assert_eq!(env.setup(&[]).code, 0);
    let backups = collect_backup_paths(repo);
    assert_eq!(backups.len(), 1, "{backups:?}");
    assert_text(&backups[0], "hand-edited\n");
    assert_text(&dst.join("user-custom.json"), "keep\n");
    assert!(!manifest(&env, repo).contains("plugin.json"));
    assert_eq!(env.setup(&["--check"]).code, 0);
    assert_eq!(env.setup(&[]).json["changed"], false);
}

#[cfg(unix)]
#[test]
fn same_name_symlinks_for_package_files_are_detected_backed_up_and_not_deleted() {
    let env = env_with_agent("agy-pkg-symlinks");
    env.copy_host_package("agy");
    write_fake_agy(&env, false);
    assert_eq!(env.setup(&["--only", "agent"]).code, 0);

    let dst = env.repo.repo.join(".agents/plugins/aigit-agent");

    // 1. 无额外文件时，hooks.json 被换成指向“内容完全一致”外部文件的软链接：仍须检出并备份。
    let outside_hooks = env.repo.root.join("outside-hooks.json");
    let pkg_hooks = fs::read(dst.join("hooks.json")).unwrap();
    fs::write(&outside_hooks, &pkg_hooks).unwrap();
    fs::remove_file(dst.join("hooks.json")).unwrap();
    std::os::unix::fs::symlink(&outside_hooks, dst.join("hooks.json")).unwrap();

    let chk_same = assert_check_outdated(&env, "same-content symlink must fail --check");
    assert!(unclaimed_paths(&chk_same).contains(&(
        ".agents/plugins/aigit-agent/hooks.json".into(),
        "not_file".into()
    )));

    fs::write(dst.join("user-custom.json"), "keep\n").unwrap();
    let fix_same = env.setup(&[]);
    assert_eq!(fix_same.code, 0, "{} {}", fix_same.out, fix_same.err);
    assert!(is_regular(&dst.join("hooks.json")));
    assert_eq!(fs::read(&outside_hooks).unwrap(), pkg_hooks);
    let backups = collect_backup_paths(&env.repo.repo);
    assert!(
        backups
            .iter()
            .any(|p| p.ends_with("hooks.json") && is_symlink(p)),
        "symlink must be backed up, not deleted: {backups:?}"
    );
    assert_text(&dst.join("user-custom.json"), "keep\n");
    assert_eq!(env.setup(&["--check"]).code, 0);

    // 2. 包内文件 assets/logo.svg 被换成悬空软链接：仍须检出并备份，不误删。
    fs::remove_file(dst.join("assets/logo.svg")).unwrap();
    std::os::unix::fs::symlink(
        env.repo.root.join("missing.svg"),
        dst.join("assets/logo.svg"),
    )
    .unwrap();
    assert_check_outdated(&env, "broken symlink at assets/logo.svg");
    assert_eq!(env.setup(&[]).code, 0);
    assert!(is_regular(&dst.join("assets/logo.svg")));
    assert!(
        collect_backup_paths(&env.repo.repo)
            .iter()
            .any(|p| p.ends_with("assets/logo.svg") && is_symlink(p))
    );
    assert_eq!(env.setup(&["--check"]).code, 0);
}

#[cfg(unix)]
#[test]
fn broken_manifest_symlink_and_symlinked_package_subdir_are_detected_safely() {
    let env = env_with_agent("agy-pkg-subdir-symlink");
    let pkg = env.copy_host_package("agy");
    write_fake_agy(&env, false);
    assert_eq!(env.setup(&["--only", "agent"]).code, 0);
    let dst = env.repo.repo.join(".agents/plugins/aigit-agent");
    fs::write(dst.join("user-custom.json"), "keep\n").unwrap();

    // 1. 即使全局已装 agy，项目级 hooks.json 变成悬空软链接仍须检出并备份恢复。
    write_fake_agy(&env, true);
    fs::remove_file(dst.join("hooks.json")).unwrap();
    std::os::unix::fs::symlink(
        env.repo.root.join("gone-hooks.json"),
        dst.join("hooks.json"),
    )
    .unwrap();
    assert_check_outdated(&env, "broken hooks.json symlink with global agy");
    assert_eq!(env.setup(&[]).code, 0);
    assert!(is_regular(&dst.join("hooks.json")));
    assert_eq!(env.setup(&["--check"]).code, 0);

    // 2. 包内子目录 assets 被换成指向外部目录（含相同 logo.svg）的软链接：检出且停下不写不删。
    let outside_assets = env.repo.root.join("outside-assets");
    fs::create_dir_all(&outside_assets).unwrap();
    let pkg_logo = fs::read(pkg.join("assets/logo.svg")).unwrap();
    fs::write(outside_assets.join("logo.svg"), &pkg_logo).unwrap();
    fs::remove_dir_all(dst.join("assets")).unwrap();
    std::os::unix::fs::symlink(&outside_assets, dst.join("assets")).unwrap();

    assert_check_outdated(&env, "symlinked assets subdir");
    let fail_setup = env.setup(&[]);
    assert_ne!(fail_setup.code, 0, "setup must refuse symlinked subdir");
    assert!(fail_setup.out.contains("软链接"), "{}", fail_setup.out);
    assert_eq!(fs::read(outside_assets.join("logo.svg")).unwrap(), pkg_logo);

    let rm = env.setup(&["--remove"]);
    assert_eq!(rm.code, 0, "{} {}", rm.out, rm.err);
    assert!(is_symlink(&dst.join("assets")));
    assert_eq!(fs::read(outside_assets.join("logo.svg")).unwrap(), pkg_logo);
    assert_text(&dst.join("user-custom.json"), "keep\n");
    assert!(!dst.join("hooks.json").exists() && !dst.join("plugin.json").exists());
}

#[test]
fn multi_worktree_extra_files_and_per_dir_drift_are_handled_independently() {
    let env = env_with_agent("agy-multi-wt");
    env.copy_host_package("agy");
    write_fake_agy(&env, false);
    env.repo.init_aigit();

    let w1 = env.repo.root.join("w1");
    let conn = env.repo.aigit_raw(
        &env.repo.repo,
        &["connect", w1.to_str().unwrap()],
        &[],
        None,
    );
    assert_eq!(conn.code, 0, "{} {}", conn.out, conn.err);
    env.repo.write(
        &env.repo.repo,
        ".agents/plugins/aigit-agent/user-custom.json",
        "main-extra\n",
    );

    let r1 = env.setup(&["--only", "agent"]);
    assert_eq!(r1.code, 0, "{} {}", r1.out, r1.err);
    assert_eq!(step_status(&r1.json, "extra-hosts"), Some("done"));

    // 仅主目录有额外用户文件时，两个工作目录 --check 均通过，重跑均跳过。
    let chk = env.setup(&["--check"]);
    assert_eq!(chk.code, 0, "{}", chk.out);
    assert_eq!(agy_host(&chk.json)["ok"], true);
    let r2 = env.setup(&[]);
    assert_eq!(r2.code, 0);
    assert_eq!(r2.json["changed"], false, "{}", r2.out);
    assert_eq!(step_status(&r2.json, "extra-hosts"), Some("done"));

    // 只改 w1 的包内文件并保留 w1 额外文件：--check 仅报 w1 过期，重跑只修 w1、跳过主目录。
    let w1_dst = w1.join(".agents/plugins/aigit-agent");
    fs::write(w1_dst.join("w1-note.txt"), "keep-w1\n").unwrap();
    fs::write(w1_dst.join("hooks.json"), "{\"edited\":1}\n").unwrap();
    let chk_drift = env.setup(&["--check"]);
    assert_eq!(chk_drift.code, 1, "{}", chk_drift.out);
    let dirs = agy_host(&chk_drift.json)["dirs"].as_array().unwrap();
    assert_eq!(dirs[0]["ok"], true, "{dirs:?}");
    assert_eq!(dirs[1]["ok"], false, "{dirs:?}");

    let fix = env.setup(&[]);
    assert_eq!(fix.code, 0, "{} {}", fix.out, fix.err);
    let items = common::step(&fix.json, "extra-hosts")["extra_hosts"][0]["items"]
        .as_array()
        .unwrap();
    assert_eq!(items[0]["changed"], false, "{items:?}");
    assert_eq!(items[1]["changed"], true, "{items:?}");
    assert_text(&w1_dst.join("w1-note.txt"), "keep-w1\n");
    assert_text(
        &env.repo
            .repo
            .join(".agents/plugins/aigit-agent/user-custom.json"),
        "main-extra\n",
    );
    assert_eq!(env.setup(&["--check"]).code, 0);
}
