//! 集成测试：假宿主程序（claude、agy、codex、dsh）、项目级 vs `--global`、
//! 宿主插件包定位（`../hosts/`）与 `--version --json` 版本一致性检查。

mod common;

use common::{Env, MERGING_CLAUDE, is_ignored, manifest_path, step};
use serde_json::Value;
use std::fs;
use std::path::Path;

fn step_status<'a>(json: &'a Value, id: &str) -> Option<&'a str> {
    json["steps"]
        .as_array()?
        .iter()
        .find(|s| s["id"].as_str() == Some(id))
        .and_then(|s| s["status"].as_str())
}

/// 写一个假的 `claude` 脚本：把收到的所有参数记到 `log_path`，并在对应目录写/删状态文件。
fn write_fake_claude(env: &Env, log_path: &Path) {
    let script = format!(
        r#"#!/bin/sh
set -eu
echo "$*" >> "{log}"
sub1="${{1:-}}"
sub2="${{2:-}}"
if [ "$sub1" = "plugin" ] && [ "$sub2" = "list" ]; then
  if [ -f ".claude/settings.json" ]; then
    printf '[{{"id":"aigit-agent@aigit","scope":"project","enabled":true,"projectPath":"%s"}}]\n' "$PWD"
  elif [ -f "${{CLAUDE_CONFIG_DIR:-$HOME/.claude}}/settings.json" ]; then
    printf '[{{"id":"aigit-agent@aigit","scope":"user","enabled":true}}]\n'
  else
    printf '[]\n'
  fi
  exit 0
fi
if [ "$sub1" = "plugin" ] && [ "$sub2" = "install" ]; then
  scope="user"
  prev=""
  for a in "$@"; do
    if [ "$prev" = "--scope" ]; then scope="$a"; fi
    prev="$a"
  done
  if [ "$scope" = "project" ]; then
    mkdir -p ".claude"
    printf '{{"enabledPlugins":{{"aigit-agent@aigit":true}}}}\n' > ".claude/settings.json"
  else
    mkdir -p "${{CLAUDE_CONFIG_DIR:-$HOME/.claude}}"
    printf '{{"enabledPlugins":{{"aigit-agent@aigit":true}}}}\n' > "${{CLAUDE_CONFIG_DIR:-$HOME/.claude}}/settings.json"
  fi
  printf '{{"command":"install","outcome":"ok","scope":"%s"}}\n' "$scope"
  exit 0
fi
if [ "$sub1" = "plugin" ] && [ "$sub2" = "uninstall" ]; then
  scope="user"
  prev=""
  for a in "$@"; do
    if [ "$prev" = "--scope" ]; then scope="$a"; fi
    prev="$a"
  done
  if [ "$scope" = "project" ]; then
    rm -f ".claude/settings.json"
  else
    rm -f "${{CLAUDE_CONFIG_DIR:-$HOME/.claude}}/settings.json"
  fi
  printf '{{"command":"uninstall","outcome":"ok","scope":"%s"}}\n' "$scope"
  exit 0
fi
exit 1
"#,
        log = log_path.display()
    );
    env.write_bin("claude", &script);
}

#[test]
fn fake_claude_project_scope_rerun_check_and_remove() {
    let env = Env::new("fake-claude");
    let pkg = env.repo.root.join(".claude/aigit-marketplace");
    let log = env.repo.root.join("claude.log");
    write_fake_claude(&env, &log);

    // 1. 默认项目级安装：调用 --scope project，传渲染后的市场绝对路径。
    let r1 = env.setup(&["--only", "agent"]);
    assert_eq!(r1.code, 0, "{} {}", r1.out, r1.err);
    assert_eq!(step_status(&r1.json, "extra-hosts"), Some("done"));
    let logged = fs::read_to_string(&log).unwrap();
    let expected_pkg = fs::canonicalize(&pkg).unwrap();
    assert!(
        logged.contains(&format!(
            "plugin install aigit-agent --marketplace {} --scope project",
            expected_pkg.display()
        )),
        "unexpected claude calls:\n{logged}"
    );
    assert!(!env.repo.root.join(".claude/settings.json").exists());

    // 2. 重跑跳过，不再调 install。
    let before_lines = logged.lines().count();
    let r2 = env.setup(&[]);
    assert_eq!(r2.code, 0, "{} {}", r2.out, r2.err);
    assert_eq!(r2.json["changed"], false);
    assert_eq!(step_status(&r2.json, "extra-hosts"), Some("done"));
    let after = fs::read_to_string(&log).unwrap();
    let extra: Vec<&str> = after.lines().skip(before_lines).collect();
    assert!(
        !extra.iter().any(|l| l.contains("plugin install")),
        "rerun should not call install again: {extra:?}"
    );

    // 3. --check 确认 claude 已在 project 作用域接入。
    let chk = env.setup(&["--check"]);
    assert_eq!(chk.code, 0, "{} {}", chk.out, chk.err);
    let claude = chk.json["hosts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|h| h["name"] == "claude")
        .unwrap();
    assert_eq!(claude["installed"], true);
    assert_eq!(claude["scope"], "project");
    assert_eq!(claude["ok"], true);

    // 4. --remove 撤掉项目级 hook。
    let rm = env.setup(&["--remove"]);
    assert_eq!(rm.code, 0, "{} {}", rm.out, rm.err);
    assert_eq!(step_status(&rm.json, "extra-hosts"), Some("done"));
    let final_log = fs::read_to_string(&log).unwrap();
    assert!(
        final_log.contains("plugin uninstall aigit-agent@aigit --scope project"),
        "missing uninstall call:\n{final_log}"
    );
}

#[test]
fn agy_project_copy_detects_drift_and_removes_cleanly() {
    let env = Env::new("fake-agy");
    env.copy_host_package("agy");
    let log = env.repo.root.join("agy.log");
    let fake_agy = r#"#!/bin/sh
set -eu
echo "$*" >> "@LOG@"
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
    env.write_bin(
        "agy",
        &fake_agy.replace("@LOG@", &log.display().to_string()),
    );

    // 1. 默认项目级安装复制到 .agents/plugins/aigit-agent/，不调全局 agy plugin install。
    let r1 = env.setup(&["--only", "agent"]);
    assert_eq!(r1.code, 0, "{} {}", r1.out, r1.err);
    assert_eq!(step_status(&r1.json, "extra-hosts"), Some("done"));
    let dst = env.repo.repo.join(".agents/plugins/aigit-agent");
    assert!(dst.join("hooks.json").is_file());
    assert!(dst.join("plugin.json").is_file());
    assert_agy_hook_paths(
        &dst.join("hooks.json"),
        &env.repo.bin_dir.join("aigit-agent-agy"),
    );
    assert!(
        !log.exists(),
        "project-level agy must not invoke global agy CLI"
    );

    // 2. 重跑幂等无改动。
    let r2 = env.setup(&[]);
    assert_eq!(r2.code, 0);
    assert_eq!(r2.json["changed"], false);
    assert_eq!(step_status(&r2.json, "extra-hosts"), Some("done"));

    // 3. 篡改仓库内 hooks.json：--check 识别版本漂移，重跑 setup 自动更新覆盖。
    fs::write(dst.join("hooks.json"), "{}").unwrap();
    let chk = env.setup(&["--check"]);
    assert_eq!(chk.code, 1, "drift should fail check: {}", chk.out);
    let r3 = env.setup(&[]);
    assert_eq!(r3.code, 0, "{} {}", r3.out, r3.err);
    assert_eq!(step_status(&r3.json, "extra-hosts"), Some("done"));
    assert_eq!(env.setup(&["--check"]).code, 0);

    // 4. `--global` uses the same registered absolute adapter path and leaves project files alone.
    let global = env.setup(&["--global", "--host", "agy"]);
    assert_eq!(global.code, 0, "{} {}", global.out, global.err);
    let global_dir = env.repo.root.join(".gemini/config/plugins/aigit-agent");
    assert_agy_hook_paths(
        &global_dir.join("hooks.json"),
        &env.repo.bin_dir.join("aigit-agent-agy"),
    );
    assert_eq!(
        fs::read_to_string(&log).unwrap().lines().count(),
        2,
        "global agy should list once and install once"
    );

    let rm_global = env.setup(&["--remove", "--global", "--host", "agy"]);
    assert_eq!(rm_global.code, 0, "{} {}", rm_global.out, rm_global.err);
    assert!(dst.join("hooks.json").is_file());
    assert!(!global_dir.exists());

    let global_again = env.setup(&["--global", "--host", "agy"]);
    assert_eq!(
        global_again.code, 0,
        "{} {}",
        global_again.out, global_again.err
    );
    let rm = env.setup(&["--remove", "--host", "agy"]);
    assert_eq!(rm.code, 0, "{} {}", rm.out, rm.err);
    assert!(!dst.exists());
    assert!(global_dir.join("hooks.json").is_file());
    assert_eq!(
        env.setup(&["--remove", "--global", "--host", "agy"]).code,
        0
    );
    assert!(!global_dir.exists());
}

fn assert_agy_hook_paths(hooks_file: &Path, adapter: &Path) {
    let hooks: Value = serde_json::from_slice(&fs::read(hooks_file).unwrap()).unwrap();
    let command = |event: &str| format!("'{}' hook {event}", adapter.display());
    for event in ["SessionStart", "PreInvocation", "Stop"] {
        assert_eq!(hooks["aigit"][event][0]["command"], command(event));
    }
    for event in ["PreToolUse", "PostToolUse"] {
        assert_eq!(
            hooks["aigit"][event][0]["hooks"][0]["command"],
            command(event)
        );
    }
}

#[test]
fn codex_requires_global_and_discloses_files_before_modifying() {
    let env = Env::new("fake-codex-global");
    let codex_log = env.fake_codex();
    let home = env.repo.root.join(".codex");

    // 1. 不加 --global：不改全局，跳过并提示，--check 照常通过。
    let r_local = env.setup(&["--only", "agent"]);
    assert_eq!(r_local.code, 0, "{} {}", r_local.out, r_local.err);
    let local = step(&r_local.json, "extra-hosts");
    assert_eq!(local["extra_hosts"][0]["id"], "codex", "{local}");
    assert_eq!(local["changed"], false);
    assert_eq!(local["extra_hosts"][0]["items"][0]["installed"], false);
    assert_eq!(
        r_local.json["host_summary"]["needs_global"],
        serde_json::json!(["codex"])
    );
    assert_eq!(r_local.json["host_summary"]["codex_needs_trust"], false);
    assert_eq!(env.setup(&["--check"]).code, 0);

    // 2. 全局预演列出适配器将改动的文件，连空的 CODEX_HOME 和仓库登记也不创建。
    let dry = env.setup(&["--only", "agent", "--global", "--dry-run"]);
    assert_eq!(dry.code, 0, "{} {}", dry.out, dry.err);
    let planned = step(&dry.json, "extra-hosts");
    assert_eq!(planned["status"], "planned", "{planned}");
    for path in [
        "config.toml",
        "aigit-marketplace",
        "plugins/cache/aigit/aigit-agent",
    ] {
        assert!(
            planned["affects"]
                .as_array()
                .unwrap()
                .contains(&serde_json::json!(home.join(path))),
            "{planned}"
        );
    }
    let key = "aigit-agent.host.codex.path";
    assert_eq!(
        env.repo
            .git_try(&env.repo.repo, &["config", "--local", "--get", key])
            .code,
        1
    );
    assert!(!home.exists());
    assert!(!codex_log.exists());

    // 3. 加 --global：先说出要改的全局文件，再执行安装。
    let r_global = env.setup_plain(&env.repo.repo, &["--only", "agent", "--global"]);
    assert_eq!(r_global.code, 0, "{} {}", r_global.out, r_global.err);
    assert!(
        r_global.out.contains("即将修改用户全局配置（codex）"),
        "missing codex global disclosure:\n{}",
        r_global.out
    );
    let program = env
        .repo
        .git(&env.repo.repo, &["config", "--local", "--get", key]);
    assert_eq!(
        Path::new(&program),
        env.repo.bin_dir.join("aigit-agent-codex")
    );
    let installed = format!(
        "plugin marketplace add {}/aigit-marketplace\nplugin add aigit-agent@aigit --json\n",
        home.display()
    );
    assert_eq!(fs::read_to_string(&codex_log).unwrap(), installed);

    // 4. 全局检查、重跑与卸载预演都不重复调用 CLI，实际卸载清理 Codex。
    let chk_g = env.setup(&["--check", "--global"]);
    assert_eq!(chk_g.code, 0, "{} {}", chk_g.out, chk_g.err);
    assert_eq!(chk_g.json["host_summary"]["codex_needs_trust"], true);
    let rerun = env.setup(&["--only", "agent", "--global"]);
    assert_eq!(rerun.code, 0, "{} {}", rerun.out, rerun.err);
    assert_eq!(step(&rerun.json, "extra-hosts")["changed"], false);
    let preview = env.setup(&["--remove", "--global", "--dry-run"]);
    assert_eq!(preview.code, 0, "{} {}", preview.out, preview.err);
    assert_eq!(step_status(&preview.json, "extra-hosts"), Some("planned"));
    assert_eq!(fs::read_to_string(&codex_log).unwrap(), installed);
    let rm_g = env.setup(&["--remove", "--global"]);
    assert_eq!(rm_g.code, 0, "{} {}", rm_g.out, rm_g.err);
    assert_eq!(step_status(&rm_g.json, "extra-hosts"), Some("done"));
    assert_eq!(
        step(&rm_g.json, "extra-hosts")["extra_hosts"][0]["id"],
        "codex"
    );
    assert_eq!(
        fs::read_to_string(codex_log).unwrap(),
        format!(
            "{installed}plugin remove aigit-agent@aigit --json\nplugin marketplace remove aigit\n"
        )
    );
    assert!(!home.join("aigit-marketplace").exists());
    assert!(!home.join("plugins/cache/aigit/aigit-agent").exists());
    assert_eq!(fs::read_to_string(home.join("config.toml")).unwrap(), "");
}

#[test]
fn missing_host_package_fails_cleanly_with_searched_paths() {
    let env = Env::new("missing-host-pkg");
    env.remove_bin("aigit-agent-claude");
    let log = env.repo.root.join("claude.log");
    write_fake_claude(&env, &log);

    let fail = env.setup(&["--only", "agent"]);
    assert_eq!(
        fail.code, 1,
        "should fail when host package missing: {}",
        fail.out
    );
    assert!(!log.exists());
    assert_eq!(fail.json["error"], "host_package_not_found");
    assert!(
        fail.json["message"]
            .as_str()
            .unwrap()
            .contains("aigit-agent-claude"),
        "message should show searched paths: {}",
        fail.json["message"]
    );
}

#[test]
fn check_reports_version_mismatch_via_version_json() {
    let env = Env::empty("ver-mismatch");
    env.commit_init();

    // 放一个支持 --version --json 但版本号与 aigit-setup 不同的假 aigit-bigfile。
    let write_fake_bigfile = |ver: &str| {
        env.write_bin(
            "aigit-bigfile",
            &format!(
                r#"#!/bin/sh
if [ "${{1:-}}" = "--version" ]; then
  printf '{{"ok":true,"name":"aigit-bigfile","version":"{ver}"}}\n'
  exit 0
fi
if [ "${{1:-}}" = "install" ]; then
  exec aigit plugin add bigfile --on-event --status --json
fi
if [ "${{1:-}}" = "uninstall" ]; then
  exec aigit plugin remove bigfile --on-event --status --json
fi
if [ "${{1:-}}" = "status" ]; then
  if git config --get-all aigit.onEvent 2>/dev/null | grep -qx bigfile; then
    printf '{{"ok":true,"installed":true,"alarms":[],"held":[]}}\n'
  else
    printf '{{"ok":true,"installed":false,"alarms":[],"held":[]}}\n'
  fi
  exit 0
fi
exit 1
"#
            ),
        );
    };

    write_fake_bigfile("9.9.9");
    let setup = env.setup(&["--only", "bigfile"]);
    assert_eq!(setup.code, 0, "{} {}", setup.out, setup.err);

    let chk_bad = env.setup(&["--check"]);
    assert_eq!(
        chk_bad.code, 1,
        "version mismatch should fail check: {}",
        chk_bad.out
    );
    assert_eq!(chk_bad.json["ok"], false);
    assert_eq!(chk_bad.json["versions"]["consistent"], false);
    assert_eq!(
        chk_bad.json["versions"]["mismatches"][0]["program"],
        "aigit-bigfile"
    );
    assert_eq!(
        chk_bad.json["versions"]["mismatches"][0]["version"],
        "9.9.9"
    );

    // 对齐版本后 --check 通过。
    write_fake_bigfile(env!("CARGO_PKG_VERSION"));
    let chk_ok = env.setup(&["--check"]);
    assert_eq!(chk_ok.code, 0, "{} {}", chk_ok.out, chk_ok.err);
    assert_eq!(chk_ok.json["versions"]["consistent"], true);
}

#[test]
fn claude_preexisting_settings_are_never_claimed_hidden_or_deleted() {
    let env = Env::new("claude-mixed");
    env.repo.init_aigit();
    env.copy_host_package("claude");
    env.write_bin("claude", MERGING_CLAUDE);
    let w1 = env.repo.root.join("w1");
    let c = env.repo.aigit_raw(
        &env.repo.repo,
        &["connect", w1.to_str().unwrap()],
        &[],
        None,
    );
    assert_eq!(c.code, 0, "{} {}", c.out, c.err);
    // 主检出里用户早就有自己的项目配置（未跟踪、git 看得见）。
    let user = "{\"permissions\":{\"allow\":[\"Bash(ls)\"]}}\n";
    env.repo
        .write(&env.repo.repo, ".claude/settings.json", user);

    let r = env.setup(&["--only", "agent"]);
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    let main_settings = env.repo.read(&env.repo.repo, ".claude/settings.json");
    assert!(main_settings.contains("permissions"), "{main_settings}");
    assert!(
        main_settings.contains("aigit-agent@aigit"),
        "{main_settings}"
    );
    let note = step(&r.json, "owned")["note"]
        .as_str()
        .unwrap_or("")
        .to_string();
    assert!(
        note.contains(".claude/settings.json（安装前就有或没有安装记录）"),
        "{note}"
    );
    assert!(
        !note.contains("Bash(ls)"),
        "must not print contents: {note}"
    );
    // 原来看得见的用户配置不被强行忽略（info/exclude 各目录共用，所以这一行整个不加，并说明）。
    assert!(!is_ignored(&env, &env.repo.repo, ".claude/settings.json"));
    let ex_note = step(&r.json, "exclude")["note"]
        .as_str()
        .unwrap_or("")
        .to_string();
    assert!(
        ex_note.contains("不加 /.claude/settings.json")
            && ex_note.contains(".claude/settings.json"),
        "{ex_note}"
    );
    // 安装前就有的不进清单；w1 里本次从零创建的进清单。
    let main_manifest = fs::read_to_string(manifest_path(&env, &env.repo.repo)).unwrap_or_default();
    assert!(
        !main_manifest.contains(".claude/settings.json"),
        "{main_manifest}"
    );
    let w1_manifest = fs::read_to_string(manifest_path(&env, &w1)).unwrap();
    assert!(
        w1_manifest.contains(".claude/settings.json"),
        "{w1_manifest}"
    );
    let chk = env.setup(&["--check"]);
    let unclaimed = chk.json["unclaimed"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert_eq!(unclaimed.len(), 1, "{}", chk.out);
    assert_eq!(unclaimed[0]["path"], ".claude/settings.json");
    assert_eq!(unclaimed[0]["why"], "unrecorded");
    assert_eq!(chk.json["exclude"]["ok"], true, "{}", chk.out);

    // 卸载：宿主只去掉自己的键，用户内容和文件都留着、仍然看得见；本次从零创建的空壳删掉。
    let rm = env.setup(&["--remove"]);
    assert_eq!(rm.code, 0, "{} {}", rm.out, rm.err);
    let after = env.repo.read(&env.repo.repo, ".claude/settings.json");
    assert!(
        after.contains("\"permissions\":{\"allow\":[\"Bash(ls)\"]}"),
        "{after}"
    );
    assert!(!after.contains("aigit-agent@aigit"), "{after}");
    assert!(!is_ignored(&env, &env.repo.repo, ".claude/settings.json"));
    assert!(
        !w1.join(".claude").exists(),
        "pure generated stub must be removed"
    );
    assert!(!manifest_path(&env, &w1).exists());
}

#[test]
fn first_setup_in_a_new_directory_installs_project_host_after_init() {
    let env = Env::new("host-new-repo");
    env.copy_host_package("agy");
    env.write_bin("agy", "#!/bin/sh\necho '[]'\n");
    let dir = env.repo.root.join("start here");
    fs::create_dir(&dir).unwrap();
    let hooks = dir.join(".agents/plugins/aigit-agent/hooks.json");
    let preview = env.setup_in(&dir, &["--only", "agent", "--dry-run"]);
    assert_eq!(preview.code, 0, "{}", preview.out);
    assert_eq!(step(&preview.json, "extra-hosts")["status"], "planned");
    assert!(!dir.join(".git").exists() && !hooks.exists());

    let setup = env.setup_in(&dir, &["--only", "agent"]);
    assert_eq!(setup.code, 0, "{} {}", setup.out, setup.err);
    let host = &step(&setup.json, "extra-hosts")["extra_hosts"][0];
    assert_eq!(host["id"], "agy");
    assert_eq!(host["items"].as_array().unwrap().len(), 1);
    assert_eq!(
        host["items"][0]["dir"],
        serde_json::json!(fs::canonicalize(&dir).unwrap())
    );
    assert_eq!(host["items"][0]["installed"], true);
    assert!(hooks.is_file());
    let check = env.setup_in(&dir, &["--check"]);
    assert_eq!(check.code, 0, "{}", check.out);
    assert_eq!(
        check.json["host_summary"]["connected"],
        serde_json::json!(["agy"])
    );
}

#[test]
fn agy_keeps_unknown_files_and_backs_up_edited_ones() {
    let env = Env::new("agy-unknown");
    env.copy_host_package("agy");
    env.write_bin("agy", "#!/bin/sh\necho '[]'\n");
    let r1 = env.setup(&["--only", "agent"]);
    assert_eq!(r1.code, 0, "{} {}", r1.out, r1.err);
    let dst = env.repo.repo.join(".agents/plugins/aigit-agent");
    let pkg_hooks = fs::read_to_string(dst.join("hooks.json")).unwrap();

    // 用户在插件目录里放了自己的文件，又改了 hooks.json。
    fs::write(dst.join("mine.md"), "mine\n").unwrap();
    fs::write(dst.join("hooks.json"), "{\"edited\":true}").unwrap();
    let r2 = env.setup(&[]);
    assert_eq!(r2.code, 0, "{} {}", r2.out, r2.err);
    let note = step(&r2.json, "extra-hosts")["note"]
        .as_str()
        .unwrap_or("")
        .to_string();
    assert!(note.contains("备份"), "{note}");
    assert_eq!(
        fs::read_to_string(dst.join("hooks.json")).unwrap(),
        pkg_hooks
    );
    assert_eq!(fs::read_to_string(dst.join("mine.md")).unwrap(), "mine\n");
    let backup_root = env.repo.repo.join(".git/aigit/setup/backup");
    let mut found = Vec::new();
    let mut stack = vec![backup_root];
    while let Some(d) = stack.pop() {
        for e in fs::read_dir(&d).into_iter().flatten().flatten() {
            if e.file_type().unwrap().is_dir() {
                stack.push(e.path());
            } else {
                found.push(fs::read_to_string(e.path()).unwrap());
            }
        }
    }
    assert_eq!(found, vec!["{\"edited\":true}".to_string()]);

    // 卸载只删插件包里的文件，用户的 mine.md 和目录留着，并继续被忽略。
    let rm = env.setup(&["--remove"]);
    assert_eq!(rm.code, 0, "{} {}", rm.out, rm.err);
    let note = step(&rm.json, "extra-hosts")["note"].as_str().unwrap();
    assert!(note.contains("agy：") && note.contains("mine.md"), "{note}");
    assert!(!dst.join("hooks.json").exists());
    assert!(!dst.join("plugin.json").exists());
    assert_eq!(fs::read_to_string(dst.join("mine.md")).unwrap(), "mine\n");
    assert!(is_ignored(
        &env,
        &env.repo.repo,
        ".agents/plugins/aigit-agent/mine.md"
    ));
}
