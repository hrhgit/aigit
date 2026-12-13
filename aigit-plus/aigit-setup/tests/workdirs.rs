//! 集成测试：新工作目录 `dir_connected` 自动接宿主 hook（含失败进 `aigit status` 警报不挡 connect）、
//! 已有目录重跑补装与 `--check` 检出、`info/exclude` 写入与撤销、宿主汇总与未配 `aigit-test.cmd` 提示。

mod common;

use aigit_plugin_kit::testing::wait_for_ok;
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

/// 等后台 `plugin run` 把 `setup` 的事件都送完（或显式补跑一次）。
fn wait_setup_events(env: &Env) {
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

/// 假 `claude`：记录 `<PWD>|<args>`，支持同时返回 project/user 项，以及按标志文件模拟失败。
fn write_fake_claude_with_fail_marker(env: &Env, log_path: &Path, fail_marker: &Path) {
    let script = format!(
        r#"#!/bin/sh
set -eu
echo "$PWD|$*" >> "{log}"
sub1="${{1:-}}"
sub2="${{2:-}}"
if [ "$sub1" = "plugin" ] && [ "$sub2" = "list" ]; then
  entries=""
  if [ -f ".claude/settings.json" ]; then
    entries=$(printf '{{"id":"aigit-agent@aigit","scope":"project","enabled":true,"projectPath":"%s"}}' "$PWD")
  fi
  if [ -f "${{CLAUDE_CONFIG_DIR:-$HOME/.claude}}/settings.json" ]; then
    user_entry='{{"id":"aigit-agent@aigit","scope":"user","enabled":true}}'
    if [ -n "$entries" ]; then
      entries="$entries,$user_entry"
    else
      entries="$user_entry"
    fi
  fi
  printf '[%s]\n' "$entries"
  exit 0
fi
if [ "$sub1" = "plugin" ] && [ "$sub2" = "install" ]; then
  if [ -f "{fail}" ]; then
    fail_dir="$(cat "{fail}")"
    if [ "$PWD" = "$fail_dir" ]; then
      echo "simulated claude failure in $PWD" >&2
      exit 1
    fi
  fi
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
        log = log_path.display(),
        fail = fail_marker.display(),
    );
    env.write_bin("claude", &script);
}

#[test]
fn connect_triggers_on_event_to_install_hooks_and_failures_alarm_without_blocking() {
    let env = Env::new("dir-connected-hook");
    env.copy_host_package("claude");
    env.copy_host_package("agy");
    let claude_log = env.repo.root.join("claude.log");
    let fail_marker = env.repo.root.join("fail-dir.txt");
    write_fake_claude_with_fail_marker(&env, &claude_log, &fail_marker);
    env.write_bin("agy", "#!/bin/sh\necho '[]'\n");

    // 1. 首次 setup：装上 agent、登记 setup on-event/status、写 info/exclude、装主仓库 hook。
    let r1 = env.setup(&["--only", "agent"]);
    assert_eq!(r1.code, 0, "{} {}", r1.out, r1.err);
    assert_eq!(step_status(&r1.json, "setup:on-event"), Some("done"));
    assert_eq!(step_status(&r1.json, "exclude"), Some("done"));
    assert_eq!(step_status(&r1.json, "host:claude"), Some("done"));
    assert_eq!(step_status(&r1.json, "host:agy"), Some("done"));
    let setup_st = env.setup(&["status"]);
    assert_eq!(setup_st.code, 0, "{} {}", setup_st.out, setup_st.err);
    assert_eq!(setup_st.json["installed"], true);
    assert_eq!(setup_st.json["alarms"].as_array().unwrap().len(), 0);

    // 2. `aigit connect` 建新工作目录 w1：后台自动触发 dir_connected -> on-event 装项目级 hook。
    let w1 = env.repo.root.join("w1");
    let c1 = env.repo.aigit_raw(
        &env.repo.repo,
        &["connect", w1.to_str().unwrap()],
        &[],
        None,
    );
    assert_eq!(c1.code, 0, "{} {}", c1.out, c1.err);
    wait_setup_events(&env);

    assert!(
        w1.join(".claude/settings.json").is_file(),
        "w1 should have project claude hook"
    );
    assert!(
        w1.join(".agents/plugins/aigit-agent/hooks.json").is_file(),
        "w1 should have project agy hook"
    );
    let logged = fs::read_to_string(&claude_log).unwrap();
    let w1_canon = fs::canonicalize(&w1).unwrap();
    assert!(
        logged
            .lines()
            .any(|l| l.starts_with(&format!("{}|plugin install ", w1_canon.display()))),
        "fake claude should have been called in w1:\n{logged}"
    );
    // `.claude/` 和 `.agents/` 已被 common info/exclude 忽略，git status 干净。
    assert_eq!(
        env.repo.git(&w1, &["status", "--porcelain"]),
        "",
        "w1 git status must not show untracked .claude/.agents"
    );
    let chk = env.setup(&["--check"]);
    assert_eq!(chk.code, 0, "{} {}", chk.out, chk.err);

    // 3. 模拟 w2 的 claude 安装失败：不得挡住 connect，且失败必须进 `aigit status` 的警报。
    let w2 = env.repo.root.join("w2");
    let c2 = env.repo.aigit_raw(
        &env.repo.repo,
        &["connect", w2.to_str().unwrap()],
        &[("AIGIT_NO_RUNNER", "1")],
        None,
    );
    assert_eq!(
        c2.code, 0,
        "hook failure must not block connect: {}",
        c2.out
    );
    let w2_canon = fs::canonicalize(&w2).unwrap();
    fs::write(&fail_marker, format!("{}\n", w2_canon.display())).unwrap();
    wait_setup_events(&env);

    let st_after_fail = env.repo.aigit(&w2, &["status"]);
    let setup_entry = st_after_fail["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "setup")
        .unwrap_or_else(|| panic!("missing setup plugin in aigit status: {st_after_fail}"));
    assert_eq!(setup_entry["ok"], true, "{setup_entry}");
    assert!(
        setup_entry["alarm_count"].as_u64().unwrap_or(0) >= 1,
        "failed dir_connected hook must surface in aigit status alarms: {setup_entry}"
    );

    // 4. 修好后重跑 setup，补装 w2 并清除警报。
    fs::remove_file(&fail_marker).unwrap();
    let repair = env.setup(&[]);
    assert_eq!(repair.code, 0, "{} {}", repair.out, repair.err);
    assert!(w2.join(".claude/settings.json").is_file());
    let setup_st_clean = env.setup(&["status"]);
    assert_eq!(
        setup_st_clean.json["alarms"].as_array().unwrap().len(),
        0,
        "alarm should clear after repair: {}",
        setup_st_clean.out
    );
    assert_eq!(env.setup(&["--check"]).code, 0);
}

#[test]
fn rerun_repairs_existing_workdirs_check_lists_missing_and_remove_cleans_all() {
    let env = Env::new("multi-dir-repair");
    env.copy_host_package("claude");
    env.copy_host_package("agy");
    let log = env.repo.root.join("claude.log");
    let fail = env.repo.root.join("no-fail.txt");
    write_fake_claude_with_fail_marker(&env, &log, &fail);
    env.write_bin("agy", "#!/bin/sh\necho '[]'\n");

    // 1. 先建中心和已有目录 w0，再跑 setup：setup 必须连已有目录 w0 一起装好。
    env.repo.init_aigit();
    let w0 = env.repo.root.join("w0");
    let c0 = env.repo.aigit_raw(
        &env.repo.repo,
        &["connect", w0.to_str().unwrap()],
        &[],
        None,
    );
    assert_eq!(c0.code, 0, "{} {}", c0.out, c0.err);
    let r1 = env.setup(&["--only", "agent"]);
    assert_eq!(r1.code, 0, "{} {}", r1.out, r1.err);
    assert_eq!(step_status(&r1.json, "host:claude"), Some("done"));
    assert_eq!(step_status(&r1.json, "host:claude:w0"), Some("done"));
    assert_eq!(step_status(&r1.json, "host:agy"), Some("done"));
    assert_eq!(step_status(&r1.json, "host:agy:w0"), Some("done"));

    // 2. 再建 w1（由 on-event 接好后），人为删掉 w0 和 w1 里的项目级 hook，测 --check 逐目录检出。
    let w1 = env.repo.root.join("w1");
    let c1 = env.repo.aigit_raw(
        &env.repo.repo,
        &["connect", w1.to_str().unwrap()],
        &[],
        None,
    );
    assert_eq!(c1.code, 0, "{} {}", c1.out, c1.err);
    wait_setup_events(&env);

    for w in [&w0, &w1] {
        fs::remove_dir_all(w.join(".claude")).unwrap();
        fs::remove_dir_all(w.join(".agents")).unwrap();
    }

    let chk_bad = env.setup(&["--check"]);
    assert_eq!(
        chk_bad.code, 1,
        "check must fail when w0/w1 missing hooks: {}",
        chk_bad.out
    );
    let claude = chk_bad.json["hosts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|h| h["name"] == "claude")
        .unwrap();
    assert_eq!(claude["ok"], false, "{claude}");
    assert_eq!(claude["dirs"].as_array().unwrap().len(), 3, "{claude}");
    assert_eq!(
        claude["missing_dirs"].as_array().unwrap().len(),
        2,
        "{claude}"
    );
    let agy = chk_bad.json["hosts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|h| h["name"] == "agy")
        .unwrap();
    assert_eq!(agy["ok"], false, "{agy}");
    assert_eq!(agy["missing_dirs"].as_array().unwrap().len(), 2, "{agy}");

    // 3. 重跑 setup：主仓库跳过，w0 和 w1 补装。
    let repair = env.setup(&[]);
    assert_eq!(repair.code, 0, "{} {}", repair.out, repair.err);
    assert_eq!(repair.json["changed"], true);
    assert_eq!(step_status(&repair.json, "host:claude"), Some("skip"));
    assert_eq!(step_status(&repair.json, "host:claude:w0"), Some("done"));
    assert_eq!(step_status(&repair.json, "host:claude:w1"), Some("done"));
    assert_eq!(step_status(&repair.json, "host:agy"), Some("skip"));
    assert_eq!(step_status(&repair.json, "host:agy:w0"), Some("done"));
    assert_eq!(step_status(&repair.json, "host:agy:w1"), Some("done"));

    // 4. 再重跑幂等无改动，--check 通过。
    let rerun = env.setup(&[]);
    assert_eq!(rerun.code, 0);
    assert_eq!(rerun.json["changed"], false);
    assert_eq!(env.setup(&["--check"]).code, 0);

    // 5. --remove 撤掉所有目录的项目级 hook、exclude 块和 setup 的 on-event 登记。
    let rm = env.setup(&["--remove"]);
    assert_eq!(rm.code, 0, "{} {}", rm.out, rm.err);
    for d in [&env.repo.repo, &w0, &w1] {
        assert!(!d.join(".claude/settings.json").exists(), "{}", d.display());
        assert!(
            !d.join(".agents/plugins/aigit-agent").exists(),
            "{}",
            d.display()
        );
    }
    assert_eq!(env.setup(&["status"]).json["installed"], false);
}

#[test]
fn exclude_writes_removes_own_block_and_respects_existing_or_tracked() {
    let env = Env::new("exclude-block");
    let exclude_file = env.repo.repo.join(".git/info/exclude");
    fs::write(&exclude_file, "# user custom\n*.tmp\n.claude/\n").unwrap();

    // 没有宿主：不写块，用户自己的行原样。
    let r0 = env.setup(&["--only", "agent"]);
    assert_eq!(r0.code, 0, "{} {}", r0.out, r0.err);
    assert_eq!(
        fs::read_to_string(&exclude_file).unwrap(),
        "# user custom\n*.tmp\n.claude/\n"
    );

    // 装上 agy：只写它的精确路径；`.claude/` 已由用户忽略，不重复写。
    env.copy_host_package("agy");
    env.write_bin("agy", "#!/bin/sh\necho '[]'\n");
    let r1 = env.setup(&["--only", "agent"]);
    assert_eq!(r1.code, 0, "{} {}", r1.out, r1.err);
    let content = fs::read_to_string(&exclude_file).unwrap();
    assert!(content.contains("*.tmp\n.claude/\n"), "{content}");
    assert!(
        content.contains("# aigit-setup start\n/.agents/plugins/aigit-agent/\n# aigit-setup end\n"),
        "{content}"
    );
    assert!(
        !content.contains("\n.agents/\n"),
        "must not ignore whole .agents/: {content}"
    );

    // `--remove` 只撤自己加的块，用户原来的行原样保留。
    let rm = env.setup(&["--remove"]);
    assert_eq!(rm.code, 0, "{} {}", rm.out, rm.err);
    let after = fs::read_to_string(&exclude_file).unwrap();
    assert_eq!(after, "# user custom\n*.tmp\n.claude/\n");
}

#[test]
fn host_summary_and_unconfigured_test_notice_in_setup_and_check() {
    let env = Env::new("summary-and-test-notice");
    env.copy_host_package("claude");
    env.copy_host_package("codex");
    let claude_log = env.repo.root.join("claude.log");
    let fail = env.repo.root.join("no-fail.txt");
    write_fake_claude_with_fail_marker(&env, &claude_log, &fail);
    env.write_bin(
        "codex",
        r#"#!/bin/sh
set -eu
if [ "${1:-}" = "plugin" ] && [ "${2:-}" = "list" ]; then
  if [ -f "$CODEX_HOME/installed.flag" ]; then
    printf '{"installed":[{"pluginId":"aigit-agent@aigit","name":"aigit-agent","enabled":true}]}\n'
  else
    printf '{"installed":[]}\n'
  fi
  exit 0
fi
if [ "${1:-}" = "plugin" ] && [ "${2:-}" = "marketplace" ]; then
  mkdir -p "$CODEX_HOME"; exit 0
fi
if [ "${1:-}" = "plugin" ] && [ "${2:-}" = "add" ]; then
  mkdir -p "$CODEX_HOME"; touch "$CODEX_HOME/installed.flag"
  printf '{"pluginId":"aigit-agent@aigit"}\n'; exit 0
fi
exit 1
"#,
    );

    // 1. 默认 local（含 agent 与 test），未配 aigit-test.cmd，本机有 claude+codex、无 agy+dsh。
    let r = env.setup_plain(&env.repo.repo, &[]);
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    assert!(r.out.contains("宿主汇总：已接上 claude"), "{}", r.out);
    assert!(r.out.contains("需 --global 才能接：codex"), "{}", r.out);
    assert!(r.out.contains("本机未找到：agy、dsh"), "{}", r.out);
    assert!(
        r.out.contains("落地后不会跑测试") && r.out.contains("aigit-test.cmd"),
        "missing unconfigured test notice:\n{}",
        r.out
    );

    // 2. --check 同样输出宿主汇总和未配测试提示，且仍然返回 0（仅提示，不算失败）。
    let chk = env.setup_plain(&env.repo.repo, &["--check"]);
    assert_eq!(chk.code, 0, "{} {}", chk.out, chk.err);
    assert!(chk.out.contains("宿主汇总：已接上 claude"), "{}", chk.out);
    assert!(chk.out.contains("需 --global 才能接：codex"), "{}", chk.out);
    assert!(chk.out.contains("本机未找到：agy、dsh"), "{}", chk.out);
    assert!(
        chk.out.contains("落地后不会跑测试") && chk.out.contains("aigit-test.cmd"),
        "{}",
        chk.out
    );

    // 3. 配好 aigit-test.cmd 后不再提示。
    env.repo.config("aigit-test.cmd", "true");
    let chk_cfg = env.setup_plain(&env.repo.repo, &["--check"]);
    assert_eq!(chk_cfg.code, 0, "{} {}", chk_cfg.out, chk_cfg.err);
    assert!(
        !chk_cfg.out.contains("落地后不会跑测试"),
        "configured test should not warn:\n{}",
        chk_cfg.out
    );

    // 4. --global 接上 codex 后，汇总如实说明 codex 需在 /hooks 手动信任。
    let rg = env.setup_plain(&env.repo.repo, &["--global"]);
    assert_eq!(rg.code, 0, "{} {}", rg.out, rg.err);
    assert!(rg.out.contains("已接上 claude、codex"), "{}", rg.out);
    assert!(rg.out.contains("/hooks"), "{}", rg.out);
    let chkg = env.setup_plain(&env.repo.repo, &["--check", "--global"]);
    assert_eq!(chkg.code, 0, "{} {}", chkg.out, chkg.err);
    assert!(chkg.out.contains("/hooks"), "{}", chkg.out);
}

#[test]
fn remove_cleans_empty_claude_stub_and_global_remove_cleans_project_hooks() {
    let env = Env::new("remove-cleanup");
    env.copy_host_package("claude");
    env.copy_host_package("agy");
    // 模拟真实 claude CLI：uninstall --scope project 留下 {"enabledPlugins": {}}。
    env.write_bin(
        "claude",
        r#"#!/bin/sh
set -eu
sub1="${1:-}"
sub2="${2:-}"
if [ "$sub1" = "plugin" ] && [ "$sub2" = "list" ]; then
  out=""
  if [ -f ".claude/settings.json" ] && grep -q 'aigit-agent@aigit' ".claude/settings.json"; then
    out="{\"id\":\"aigit-agent@aigit\",\"scope\":\"project\",\"enabled\":true,\"projectPath\":\"$PWD\"}"
  fi
  if [ -f "${CLAUDE_CONFIG_DIR:-$HOME/.claude}/settings.json" ]; then
    [ -n "$out" ] && out="$out,"
    out="$out{\"id\":\"aigit-agent@aigit\",\"scope\":\"user\",\"enabled\":true}"
  fi
  printf '[%s]\n' "$out"
  exit 0
fi
if [ "$sub1" = "plugin" ] && [ "$sub2" = "install" ]; then
  scope="user"; prev=""
  for a in "$@"; do [ "$prev" = "--scope" ] && scope="$a"; prev="$a"; done
  if [ "$scope" = "project" ]; then
    mkdir -p ".claude"
    printf '{"enabledPlugins":{"aigit-agent@aigit":true}}\n' > ".claude/settings.json"
  else
    mkdir -p "${CLAUDE_CONFIG_DIR:-$HOME/.claude}"
    printf '{"enabledPlugins":{"aigit-agent@aigit":true}}\n' > "${CLAUDE_CONFIG_DIR:-$HOME/.claude}/settings.json"
  fi
  printf '{"outcome":"ok"}\n'; exit 0
fi
if [ "$sub1" = "plugin" ] && [ "$sub2" = "uninstall" ]; then
  scope="user"; prev=""
  for a in "$@"; do [ "$prev" = "--scope" ] && scope="$a"; prev="$a"; done
  if [ "$scope" = "project" ]; then
    printf '{\n  "enabledPlugins": {}\n}\n' > ".claude/settings.json"
  else
    rm -f "${CLAUDE_CONFIG_DIR:-$HOME/.claude}/settings.json"
  fi
  printf '{"outcome":"ok"}\n'; exit 0
fi
exit 1
"#,
    );
    env.write_bin(
        "agy",
        r#"#!/bin/sh
set -eu
if [ "${1:-}" = "plugin" ] && [ "${2:-}" = "list" ]; then
  if [ -f "$HOME/.gemini/config/plugins/aigit-agent/plugin.json" ]; then
    printf '[{"name":"aigit-agent","enabled":true}]\n'
  else
    printf '[]\n'
  fi
  exit 0
fi
if [ "${1:-}" = "plugin" ] && [ "${2:-}" = "install" ]; then
  mkdir -p "$HOME/.gemini/config/plugins/aigit-agent"
  touch "$HOME/.gemini/config/plugins/aigit-agent/plugin.json" "$HOME/.gemini/config/plugins/aigit-agent/hooks.json"
  exit 0
fi
if [ "${1:-}" = "plugin" ] && [ "${2:-}" = "uninstall" ]; then
  rm -rf "$HOME/.gemini/config/plugins/aigit-agent"
  exit 0
fi
exit 1
"#,
    );

    // 1. 先按默认项目级装好，再补跑 --global，最后 --remove --global：项目级和全局都清干净，git status 空。
    assert_eq!(env.setup(&["--only", "agent"]).code, 0);
    assert_eq!(env.setup(&["--only", "agent", "--global"]).code, 0);
    let rm = env.setup(&["--remove", "--global"]);
    assert_eq!(rm.code, 0, "{} {}", rm.out, rm.err);
    assert!(!env.repo.repo.join(".claude").exists());
    assert!(!env.repo.repo.join(".agents").exists());
    assert_eq!(env.repo.git(&env.repo.repo, &["status", "--short"]), "");

    // 2. 如果用户自己在 .claude/settings.json 写过别的字段，只清 enabledPlugins，不误删文件。
    assert_eq!(env.setup(&["--only", "agent"]).code, 0);
    fs::write(
        env.repo.repo.join(".claude/settings.json"),
        r#"{"enabledPlugins":{"aigit-agent@aigit":true},"permissions":{"allow":["Read"]}}"#,
    )
    .unwrap();
    // 覆写 fake claude 让 uninstall 保留用户字段。
    env.write_bin(
        "claude",
        r#"#!/bin/sh
set -eu
if [ "${1:-}" = "plugin" ] && [ "${2:-}" = "list" ]; then
  printf '[{"id":"aigit-agent@aigit","scope":"project","enabled":true,"projectPath":"%s"}]\n' "$PWD"
  exit 0
fi
if [ "${1:-}" = "plugin" ] && [ "${2:-}" = "uninstall" ]; then
  printf '{"enabledPlugins":{},"permissions":{"allow":["Read"]}}\n' > ".claude/settings.json"
  printf '{"outcome":"ok"}\n'; exit 0
fi
exit 1
"#,
    );
    let rm2 = env.setup(&["--remove"]);
    assert_eq!(rm2.code, 0, "{} {}", rm2.out, rm2.err);
    let kept = fs::read_to_string(env.repo.repo.join(".claude/settings.json")).unwrap();
    assert!(kept.contains("permissions"), "user settings lost: {kept}");
}
