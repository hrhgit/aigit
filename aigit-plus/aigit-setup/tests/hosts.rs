//! 集成测试：假宿主程序（claude、agy、codex、dsh）、项目级 vs `--global`、
//! 宿主插件包定位（`../hosts/`）与 `--version --json` 版本一致性检查。

mod common;

use common::Env;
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
    let pkg = env.copy_host_package("claude");
    let log = env.repo.root.join("claude.log");
    write_fake_claude(&env, &log);

    // 1. 默认项目级安装：调用 --scope project，传 ../hosts/claude 绝对路径。
    let r1 = env.setup(&["--only", "agent"]);
    assert_eq!(r1.code, 0, "{} {}", r1.out, r1.err);
    assert_eq!(step_status(&r1.json, "host:claude"), Some("done"));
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
    assert_eq!(step_status(&r2.json, "host:claude"), Some("skip"));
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
    assert_eq!(step_status(&rm.json, "host:claude"), Some("done"));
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
    env.write_bin(
        "agy",
        &format!(
            "#!/bin/sh\necho \"$*\" >> \"{}\"\necho '[]'\n",
            log.display()
        ),
    );

    // 1. 默认项目级安装复制到 .agents/plugins/aigit-agent/，不调全局 agy plugin install。
    let r1 = env.setup(&["--only", "agent"]);
    assert_eq!(r1.code, 0, "{} {}", r1.out, r1.err);
    assert_eq!(step_status(&r1.json, "host:agy"), Some("done"));
    let dst = env.repo.repo.join(".agents/plugins/aigit-agent");
    assert!(dst.join("hooks.json").is_file());
    assert!(dst.join("plugin.json").is_file());
    assert!(
        !log.exists(),
        "project-level agy must not invoke global agy CLI"
    );

    // 2. 重跑跳过。
    let r2 = env.setup(&[]);
    assert_eq!(r2.code, 0);
    assert_eq!(r2.json["changed"], false);
    assert_eq!(step_status(&r2.json, "host:agy"), Some("skip"));

    // 3. 篡改仓库内 hooks.json：--check 识别版本漂移，重跑 setup 自动更新覆盖。
    fs::write(dst.join("hooks.json"), "{}").unwrap();
    let chk = env.setup(&["--check"]);
    assert_eq!(chk.code, 1, "drift should fail check: {}", chk.out);
    let r3 = env.setup(&[]);
    assert_eq!(r3.code, 0, "{} {}", r3.out, r3.err);
    assert_eq!(step_status(&r3.json, "host:agy"), Some("done"));
    assert_eq!(env.setup(&["--check"]).code, 0);

    // 4. --remove 删除项目级插件目录。
    let rm = env.setup(&["--remove"]);
    assert_eq!(rm.code, 0, "{} {}", rm.out, rm.err);
    assert!(!dst.exists());
}

#[test]
fn codex_and_dsh_require_global_and_disclose_files_before_modifying() {
    let env = Env::new("fake-codex-dsh");
    env.copy_host_package("codex");
    env.copy_host_package("dsh");
    let codex_log = env.repo.root.join("codex.log");
    let dsh_log = env.repo.root.join("dsh.log");

    env.write_bin(
        "codex",
        &format!(
            r#"#!/bin/sh
set -eu
echo "$*" >> "{log}"
if [ "${{1:-}}" = "plugin" ] && [ "${{2:-}}" = "list" ]; then
  if [ -f "$CODEX_HOME/installed.flag" ]; then
    printf '{{"installed":[{{"pluginId":"aigit-agent@aigit","name":"aigit-agent","enabled":true}}]}}\n'
  else
    printf '{{"installed":[]}}\n'
  fi
  exit 0
fi
if [ "${{1:-}}" = "plugin" ] && [ "${{2:-}}" = "marketplace" ]; then
  mkdir -p "$CODEX_HOME"
  exit 0
fi
if [ "${{1:-}}" = "plugin" ] && [ "${{2:-}}" = "add" ]; then
  mkdir -p "$CODEX_HOME"
  touch "$CODEX_HOME/installed.flag"
  printf '{{"pluginId":"aigit-agent@aigit"}}\n'
  exit 0
fi
if [ "${{1:-}}" = "plugin" ] && [ "${{2:-}}" = "remove" ]; then
  rm -f "$CODEX_HOME/installed.flag"
  printf '{{"pluginId":"aigit-agent@aigit"}}\n'
  exit 0
fi
exit 1
"#,
            log = codex_log.display()
        ),
    );
    env.write_bin(
        "dsh",
        &format!(
            r#"#!/bin/sh
set -eu
echo "$*" >> "{log}"
profile="$3"
action="$4"
dir="$DSH_HOME/profiles/$profile"
if [ "$action" = "add" ]; then
  mkdir -p "$dir"
  printf '{{"dsh":{{"profile":{{"bundles":["aigit-agent"]}}}}}}\n' > "$dir/package.json"
  exit 0
fi
if [ "$action" = "remove" ]; then
  printf '{{"dsh":{{"profile":{{"bundles":[]}}}}}}\n' > "$dir/package.json"
  exit 0
fi
exit 1
"#,
            log = dsh_log.display()
        ),
    );

    // 1. 不加 --global：不改全局，跳过并提示，--check 照常通过。
    let r_local = env.setup(&["--only", "agent"]);
    assert_eq!(r_local.code, 0, "{} {}", r_local.out, r_local.err);
    assert_eq!(step_status(&r_local.json, "host:codex"), Some("skip"));
    assert_eq!(step_status(&r_local.json, "host:dsh"), Some("skip"));
    assert!(!codex_log.exists(), "codex must not run without --global");
    assert!(!dsh_log.exists(), "dsh must not run without --global");
    assert_eq!(env.setup(&["--check"]).code, 0);

    // 2. 加 --global：先说出要改的全局文件，再执行安装。
    let r_global = env.setup_plain(&env.repo.repo, &["--only", "agent", "--global"]);
    assert_eq!(r_global.code, 0, "{} {}", r_global.out, r_global.err);
    assert!(
        r_global.out.contains("即将修改用户全局配置（codex）"),
        "missing codex global disclosure:\n{}",
        r_global.out
    );
    assert!(
        r_global.out.contains("即将修改用户全局配置（dsh）"),
        "missing dsh global disclosure:\n{}",
        r_global.out
    );
    assert!(
        fs::read_to_string(&codex_log)
            .unwrap()
            .contains("plugin add aigit-agent@aigit")
    );
    let dsh_calls = fs::read_to_string(&dsh_log).unwrap();
    assert!(dsh_calls.contains("--profile headless add"));
    assert!(dsh_calls.contains("--profile web add"));

    // 3. --check --global 通过，--remove --global 撤掉两者。
    let chk_g = env.setup(&["--check", "--global"]);
    assert_eq!(chk_g.code, 0, "{} {}", chk_g.out, chk_g.err);
    let rm_g = env.setup(&["--remove", "--global"]);
    assert_eq!(rm_g.code, 0, "{} {}", rm_g.out, rm_g.err);
    assert_eq!(step_status(&rm_g.json, "host:codex"), Some("done"));
    assert_eq!(step_status(&rm_g.json, "host:dsh"), Some("done"));
}

#[test]
fn missing_host_package_fails_cleanly_with_searched_paths() {
    let env = Env::new("missing-host-pkg");
    // 不复制 hosts/claude，测试找不到宿主包时的明确报错。
    let log = env.repo.root.join("claude.log");
    write_fake_claude(&env, &log);

    let fail = env.setup(&["--only", "agent"]);
    assert_eq!(
        fail.code, 1,
        "should fail when host package missing: {}",
        fail.out
    );
    assert_eq!(fail.json["failed_step"], "host:claude");
    assert_eq!(fail.json["error"], "host_package_not_found");
    assert!(
        fail.json["message"]
            .as_str()
            .unwrap()
            .contains("hosts/claude"),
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
fn setup_migrates_legacy_claude_marketplace_and_dsh_package_names() {
    let env = Env::new("legacy-host-migration");
    env.copy_host_package("claude");
    env.copy_host_package("dsh");
    let claude_log = env.repo.root.join("claude-mig.log");
    let dsh_log = env.repo.root.join("dsh-mig.log");

    // 预置旧版安装状态：Claude 装了 aigit-agent@aigit-local（含 known_marketplaces.json），
    // dsh 的 headless/web profile 装了 aigit-dsh。
    fs::create_dir_all(env.repo.repo.join(".claude")).unwrap();
    fs::write(
        env.repo.repo.join(".claude/settings.json"),
        r#"{"enabledPlugins":{"aigit-agent@aigit-local":true}}"#,
    )
    .unwrap();
    let claude_plugins = env.repo.root.join(".claude/plugins");
    fs::create_dir_all(&claude_plugins).unwrap();
    fs::write(
        claude_plugins.join("known_marketplaces.json"),
        r#"{"aigit-local":{"source":"directory"}}"#,
    )
    .unwrap();
    for profile in ["headless", "web"] {
        let dir = env.repo.root.join(".dsh/profiles").join(profile);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("package.json"),
            r#"{"dsh":{"profile":{"bundles":["aigit-dsh"]}}}"#,
        )
        .unwrap();
    }
    write_legacy_migration_fakes(&env, &claude_log, &dsh_log);

    // 1. --check 识别到旧名称，不视为就绪。
    assert_eq!(env.setup(&["--only", "agent", "--check"]).code, 1);

    // 2. 重跑 setup：迁移 Claude（先卸 aigit-agent@aigit-local、删旧市场、再装新包）。
    let r_proj = env.setup(&["--only", "agent"]);
    assert_eq!(r_proj.code, 0, "{} {}", r_proj.out, r_proj.err);
    let claude_calls = fs::read_to_string(&claude_log).unwrap();
    let idx_un = claude_calls
        .find("plugin uninstall aigit-agent@aigit-local --scope project")
        .expect("should uninstall legacy claude plugin");
    let idx_mkt = claude_calls
        .find("plugin marketplace remove aigit-local")
        .expect("should remove unused legacy marketplace");
    let idx_in = claude_calls
        .find("plugin install aigit-agent --marketplace")
        .expect("should install renamed claude plugin");
    assert!(idx_un < idx_mkt && idx_mkt < idx_in, "{claude_calls}");

    // 3. 跑 setup --global：迁移 dsh（先 remove aigit-dsh，再 add 新包）。
    let r_glob = env.setup(&["--only", "agent", "--global"]);
    assert_eq!(r_glob.code, 0, "{} {}", r_glob.out, r_glob.err);
    let dsh_calls = fs::read_to_string(&dsh_log).unwrap();
    let idx_dsh_rm = dsh_calls
        .find("plugin --profile headless remove aigit-dsh")
        .expect("should remove legacy aigit-dsh");
    let idx_dsh_add = dsh_calls
        .find("plugin --profile headless add")
        .expect("should add renamed aigit-agent");
    assert!(idx_dsh_rm < idx_dsh_add, "{dsh_calls}");

    // 4. 迁移后 --check（项目级与全局）均通过。
    let chk_proj = env.setup(&["--check"]);
    assert_eq!(chk_proj.code, 0, "{} {}", chk_proj.out, chk_proj.err);
    let chk_glob = env.setup(&["--check", "--global"]);
    assert_eq!(chk_glob.code, 0, "{} {}", chk_glob.out, chk_glob.err);
}

fn write_legacy_migration_fakes(env: &Env, claude_log: &Path, dsh_log: &Path) {
    env.write_bin(
        "claude",
        &format!(
            r#"#!/bin/sh
set -eu
echo "$*" >> "{log}"
sub1="${{1:-}}"
sub2="${{2:-}}"
if [ "$sub1" = "plugin" ] && [ "$sub2" = "list" ]; then
  entries=""
  if [ -f ".claude/settings.json" ] && grep -q 'aigit-agent@aigit-local' ".claude/settings.json"; then
    entries=$(printf '{{"id":"aigit-agent@aigit-local","scope":"project","enabled":true,"projectPath":"%s"}}' "$PWD")
  elif [ -f ".claude/settings.json" ] && grep -q 'aigit-agent@aigit' ".claude/settings.json"; then
    entries=$(printf '{{"id":"aigit-agent@aigit","scope":"project","enabled":true,"projectPath":"%s"}}' "$PWD")
  fi
  if [ -f "${{CLAUDE_CONFIG_DIR:-$HOME/.claude}}/settings.json" ]; then
    u='{{"id":"aigit-agent@aigit","scope":"user","enabled":true}}'
    entries="${{entries:+$entries,}}$u"
  fi
  printf '[%s]\n' "$entries"
  exit 0
fi
if [ "$sub1" = "plugin" ] && [ "$sub2" = "uninstall" ]; then
  rm -f ".claude/settings.json"
  printf '{{"outcome":"ok"}}\n'
  exit 0
fi
if [ "$sub1" = "plugin" ] && [ "$sub2" = "marketplace" ] && [ "${{3:-}}" = "remove" ]; then
  printf '{{}}\n' > "${{CLAUDE_CONFIG_DIR:-$HOME/.claude}}/plugins/known_marketplaces.json"
  exit 0
fi
if [ "$sub1" = "plugin" ] && [ "$sub2" = "install" ]; then
  scope="user"; prev=""
  for a in "$@"; do [ "$prev" = "--scope" ] && scope="$a"; prev="$a"; done
  if [ "$scope" = "project" ]; then
    mkdir -p ".claude"
    printf '{{"enabledPlugins":{{"aigit-agent@aigit":true}}}}\n' > ".claude/settings.json"
  else
    mkdir -p "${{CLAUDE_CONFIG_DIR:-$HOME/.claude}}"
    printf '{{"enabledPlugins":{{"aigit-agent@aigit":true}}}}\n' > "${{CLAUDE_CONFIG_DIR:-$HOME/.claude}}/settings.json"
  fi
  printf '{{"outcome":"ok"}}\n'
  exit 0
fi
exit 1
"#,
            log = claude_log.display()
        ),
    );
    env.write_bin(
        "dsh",
        &format!(
            r#"#!/bin/sh
set -eu
echo "$*" >> "{log}"
profile="$3"
action="$4"
dir="$DSH_HOME/profiles/$profile"
if [ "$action" = "remove" ]; then
  printf '{{"dsh":{{"profile":{{"bundles":[]}}}}}}\n' > "$dir/package.json"
  exit 0
fi
if [ "$action" = "add" ]; then
  printf '{{"dsh":{{"profile":{{"bundles":["aigit-agent"]}}}}}}\n' > "$dir/package.json"
  exit 0
fi
exit 1
"#,
            log = dsh_log.display()
        ),
    );
}
