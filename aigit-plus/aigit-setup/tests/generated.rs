//! 集成测试：`aigit setup` 写/查/撤公共配置 `aigit.generated`（只撤自己加的、`--check` 查缺失、
//! `--global` 不写、`dir_connected` 自动补齐）。

mod common;

use aigit_plugin_kit::testing::wait_for_ok;
use common::Env;
use serde_json::Value;

fn step_status<'a>(json: &'a Value, id: &str) -> Option<&'a str> {
    json["steps"]
        .as_array()?
        .iter()
        .find(|s| s["id"].as_str() == Some(id))
        .and_then(|s| s["status"].as_str())
}

fn write_fake_claude(env: &Env) {
    env.write_bin(
        "claude",
        r#"#!/bin/sh
set -eu
sub1="${1:-}"
sub2="${2:-}"
if [ "$sub1" = "plugin" ] && [ "$sub2" = "list" ]; then
  entries=""
  if [ -f ".claude/settings.json" ]; then
    entries=$(printf '{"id":"aigit-agent@aigit","scope":"project","enabled":true,"projectPath":"%s"}' "$PWD")
  fi
  if [ -f "${CLAUDE_CONFIG_DIR:-$HOME/.claude}/settings.json" ]; then
    user_entry='{"id":"aigit-agent@aigit","scope":"user","enabled":true}'
    if [ -n "$entries" ]; then entries="$entries,$user_entry"; else entries="$user_entry"; fi
  fi
  printf '[%s]\n' "$entries"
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
  printf '{"outcome":"ok"}\n'
  exit 0
fi
if [ "$sub1" = "plugin" ] && [ "$sub2" = "uninstall" ]; then
  scope="user"; prev=""
  for a in "$@"; do [ "$prev" = "--scope" ] && scope="$a"; prev="$a"; done
  if [ "$scope" = "project" ]; then
    rm -f ".claude/settings.json"
  else
    rm -f "${CLAUDE_CONFIG_DIR:-$HOME/.claude}/settings.json"
  fi
  printf '{"outcome":"ok"}\n'
  exit 0
fi
exit 1
"#,
    );
}

fn write_fake_agy(env: &Env) {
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
}

fn assert_unowned_note(json: &Value, pat: &str) {
    let note = common::step(json, "generated")["note"]
        .as_str()
        .unwrap_or("");
    assert!(note.contains(pat) && note.contains("归属不明"), "{note}");
}

fn generated_values(env: &Env) -> Vec<String> {
    let r = env.repo.git_try(
        &env.repo.repo,
        &["config", "--local", "--get-all", "aigit.generated"],
    );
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

#[test]
fn setup_writes_generated_checks_missing_and_remove_preserves_user_entries() {
    let env = Env::new("gen-lifecycle");
    env.copy_host_package("claude");
    env.copy_host_package("agy");
    write_fake_claude(&env);
    write_fake_agy(&env);

    // 用户提前写了自定义生成物和与 claude 相同的条目。
    env.repo.git(
        &env.repo.repo,
        &[
            "config",
            "--local",
            "--add",
            "aigit.generated",
            "custom.gen",
        ],
    );
    env.repo.git(
        &env.repo.repo,
        &[
            "config",
            "--local",
            "--add",
            "aigit.generated",
            ".claude/settings.json",
        ],
    );

    // 1. 首次 setup：装项目级 claude 和 agy，补齐 .agents/plugins/aigit-agent/ 到 aigit.generated。
    let r1 = env.setup(&["--only", "agent"]);
    assert_eq!(r1.code, 0, "{} {}", r1.out, r1.err);
    assert_eq!(step_status(&r1.json, "generated"), Some("done"));
    assert_eq!(
        generated_values(&env),
        vec![
            "custom.gen",
            ".claude/settings.json",
            ".agents/plugins/aigit-agent/",
        ]
    );

    // 2. 重跑幂等无改动。
    let r2 = env.setup(&["--only", "agent"]);
    assert_eq!(r2.code, 0, "{} {}", r2.out, r2.err);
    assert_eq!(r2.json["changed"], false, "{}", r2.out);
    assert_eq!(step_status(&r2.json, "generated"), Some("skip"));

    // 3. --check 通过且报告 generated.ok == true。
    let chk_ok = env.setup(&["--check"]);
    assert_eq!(chk_ok.code, 0, "{} {}", chk_ok.out, chk_ok.err);
    assert_eq!(chk_ok.json["generated"]["ok"], true, "{}", chk_ok.out);

    // 4. 手动删掉 .agents/plugins/aigit-agent/ 后，--check 必须检出缺失并失败。
    env.repo.git(
        &env.repo.repo,
        &[
            "config",
            "--local",
            "--unset-all",
            "--fixed-value",
            "aigit.generated",
            ".agents/plugins/aigit-agent/",
        ],
    );
    let chk_bad = env.setup(&["--check"]);
    assert_eq!(chk_bad.code, 1, "check should fail: {}", chk_bad.out);
    assert_eq!(chk_bad.json["ok"], false);
    assert_eq!(chk_bad.json["generated"]["ok"], false);
    assert_eq!(
        chk_bad.json["generated"]["missing"],
        serde_json::json!([".agents/plugins/aigit-agent/"])
    );

    // 5. 重跑 setup 自动补回，--check 恢复通过。
    let repair = env.setup(&["--only", "agent"]);
    assert_eq!(repair.code, 0, "{} {}", repair.out, repair.err);
    assert_eq!(step_status(&repair.json, "generated"), Some("done"));
    assert_eq!(env.setup(&["--check"]).code, 0);

    // 6. --remove 只撤自己加过的 .agents/plugins/aigit-agent/，用户的两条原样保留，
    //    并说明 .claude/settings.json 归属不明、不撤。
    let rm = env.setup(&["--remove"]);
    assert_eq!(rm.code, 0, "{} {}", rm.out, rm.err);
    assert_eq!(step_status(&rm.json, "generated"), Some("done"));
    assert_unowned_note(&rm.json, ".claude/settings.json");
    assert_eq!(
        generated_values(&env),
        vec!["custom.gen", ".claude/settings.json"]
    );
    assert_ne!(
        env.repo
            .git_try(
                &env.repo.repo,
                &["config", "--local", "aigit-setup.generated"]
            )
            .code,
        0
    );
}

#[test]
fn global_setup_skips_generated_and_dir_connected_adds_new_host_generated() {
    // 1. --global 不装项目级 hook，不写 aigit.generated。
    let env_g = Env::new("gen-global");
    env_g.copy_host_package("claude");
    env_g.copy_host_package("agy");
    write_fake_claude(&env_g);
    write_fake_agy(&env_g);
    let rg = env_g.setup(&["--only", "agent", "--global"]);
    assert_eq!(rg.code, 0, "{} {}", rg.out, rg.err);
    assert!(
        generated_values(&env_g).is_empty(),
        "global setup should not write aigit.generated"
    );

    // 2. 初始只有 claude：只写 .claude/settings.json；后来装上 agy 再 connect 新目录，
    //    on-event 给新目录装项目级 agy hook 时一并把 .agents/plugins/aigit-agent/ 补进 aigit.generated。
    let env = Env::new("gen-on-event");
    env.copy_host_package("claude");
    env.copy_host_package("agy");
    write_fake_claude(&env);
    let r1 = env.setup(&["--only", "agent"]);
    assert_eq!(r1.code, 0, "{} {}", r1.out, r1.err);
    assert_eq!(generated_values(&env), vec![".claude/settings.json"]);

    write_fake_agy(&env);
    let w1 = env.repo.root.join("w1");
    let c1 = env.repo.aigit_raw(
        &env.repo.repo,
        &["connect", w1.to_str().unwrap()],
        &[],
        None,
    );
    assert_eq!(c1.code, 0, "{} {}", c1.out, c1.err);
    wait_setup_events(&env);

    assert!(w1.join(".agents/plugins/aigit-agent/hooks.json").is_file());
    assert_eq!(
        generated_values(&env),
        vec![".claude/settings.json", ".agents/plugins/aigit-agent/"]
    );
}

#[test]
fn half_written_installs_are_resumed_or_left_alone_by_provenance() {
    let env = Env::new("gen-half");
    env.copy_host_package("claude");
    env.copy_host_package("agy");
    write_fake_claude(&env);
    write_fake_agy(&env);
    // 新版在“先记下、再写公共配置”之间中断：只有记录，没有公共配置。
    env.repo.git(
        &env.repo.repo,
        &[
            "config",
            "--local",
            "--add",
            "aigit-setup.generated",
            ".claude/settings.json",
        ],
    );
    // 旧版在“先写公共配置、再记下”之间中断：只有公共配置，归属不明。
    env.repo.git(
        &env.repo.repo,
        &[
            "config",
            "--local",
            "--add",
            "aigit.generated",
            ".agents/plugins/aigit-agent/",
        ],
    );

    let r = env.setup(&["--only", "agent"]);
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    assert_eq!(
        generated_values(&env),
        vec![".agents/plugins/aigit-agent/", ".claude/settings.json"]
    );

    let dry = env.setup(&["--remove", "--dry-run"]);
    assert_eq!(dry.code, 0, "{} {}", dry.out, dry.err);
    let note = common::step(&dry.json, "generated")["note"]
        .as_str()
        .unwrap_or("")
        .to_string();
    assert!(note.contains(".agents/plugins/aigit-agent/"), "{note}");
    assert_eq!(
        generated_values(&env),
        vec![".agents/plugins/aigit-agent/", ".claude/settings.json"]
    );

    let rm = env.setup(&["--remove"]);
    assert_eq!(rm.code, 0, "{} {}", rm.out, rm.err);
    // 能证明是自己加的撤掉；归属不明的旧条目保留。
    assert_eq!(generated_values(&env), vec![".agents/plugins/aigit-agent/"]);
    // 插件目录是本次安装从零创建、清单记下的，照常撤掉。
    assert!(!env.repo.repo.join(".agents/plugins/aigit-agent").exists());
}
