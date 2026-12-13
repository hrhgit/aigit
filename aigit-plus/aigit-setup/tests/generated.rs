//! 集成测试：新版 `aigit setup` 不再向公共配置 `aigit.generated` 自动写入宿主路径
//! （改由各工作目录 `aigit-generated.json` 清单交给新版 `aigit-disk` 识别），
//! 仅撤回 `aigit-setup.generated` 可证明由本程序写入的旧条目，保留用户显式登记与归属不明项并提示风险；
//! 覆盖无宿主、用户显式登记、旧版半装、`--global`、`dir_connected`、重跑、卸载与 `--check` 一致性。

mod common;

use aigit_plugin_kit::testing::wait_for_ok;
use common::{Env, manifest_path};
use serde_json::{Value, json};
use std::fs;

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

fn assert_unowned_risk_note(text: &str, pat: &str) {
    assert!(
        text.contains(pat) && text.contains("归属不明") && text.contains("旧版 aigit-disk"),
        "missing risk warning for {pat}: {text}"
    );
}

fn local_config_all(env: &Env, key: &str) -> Vec<String> {
    let r = env
        .repo
        .git_try(&env.repo.repo, &["config", "--local", "--get-all", key]);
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

fn generated_values(env: &Env) -> Vec<String> {
    local_config_all(env, "aigit.generated")
}

fn managed_values(env: &Env) -> Vec<String> {
    local_config_all(env, "aigit-setup.generated")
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
fn new_setup_stops_writing_aigit_generated_preserves_user_entries_and_warns_unowned() {
    let env = Env::new("gen-lifecycle");
    env.copy_host_package("claude");
    env.copy_host_package("agy");
    write_fake_claude(&env);
    write_fake_agy(&env);

    // 用户提前写了自定义生成物和与 claude 相同的条目（未记入 aigit-setup.generated）。
    for pat in ["custom.gen", ".claude/settings.json"] {
        env.repo.git(
            &env.repo.repo,
            &["config", "--local", "--add", "aigit.generated", pat],
        );
    }

    // 1. --dry-run：不改配置，不计划写入 aigit.generated，对归属不明的宿主条目给出风险提示。
    let dry = env.setup(&["--only", "agent", "--dry-run"]);
    assert_eq!(dry.code, 0, "{} {}", dry.out, dry.err);
    assert_eq!(step_status(&dry.json, "generated"), Some("skip"));
    let dry_note = common::step(&dry.json, "generated")["note"]
        .as_str()
        .unwrap_or("");
    assert_unowned_risk_note(dry_note, ".claude/settings.json");
    assert!(!dry_note.contains("custom.gen"), "{dry_note}");
    assert_eq!(
        generated_values(&env),
        vec!["custom.gen", ".claude/settings.json"]
    );

    // 2. 首次 setup：装项目级 claude 和 agy 并记进生成物清单，绝不再往 aigit.generated 添加 agy。
    let r1 = env.setup(&["--only", "agent"]);
    assert_eq!(r1.code, 0, "{} {}", r1.out, r1.err);
    assert_eq!(step_status(&r1.json, "generated"), Some("skip"));
    assert_unowned_risk_note(
        common::step(&r1.json, "generated")["note"]
            .as_str()
            .unwrap_or(""),
        ".claude/settings.json",
    );
    assert_eq!(
        generated_values(&env),
        vec!["custom.gen", ".claude/settings.json"]
    );
    assert!(managed_values(&env).is_empty());
    let manifest = fs::read_to_string(manifest_path(&env, &env.repo.repo)).unwrap();
    assert!(
        manifest.contains(".claude/settings.json") && manifest.contains("aigit-agent/hooks.json")
    );

    // 3. 重跑幂等无改动，仍带相同风险提示。
    let r2 = env.setup(&["--only", "agent"]);
    assert_eq!(r2.code, 0, "{} {}", r2.out, r2.err);
    assert_eq!(r2.json["changed"], false, "{}", r2.out);
    assert_eq!(step_status(&r2.json, "generated"), Some("skip"));

    // 4. --check 通过且保持旧 JSON 字段兼容（ok/expected/missing），同时在 unowned 和 notices 提示风险。
    let chk = env.setup(&["--check"]);
    assert_eq!(chk.code, 0, "{} {}", chk.out, chk.err);
    assert_eq!(chk.json["generated"]["ok"], true, "{}", chk.out);
    assert_eq!(chk.json["generated"]["expected"], json!([]));
    assert_eq!(chk.json["generated"]["missing"], json!([]));
    assert_eq!(chk.json["generated"]["legacy_managed"], json!([]));
    assert_eq!(
        chk.json["generated"]["unowned"],
        json!([".claude/settings.json"])
    );
    let notices = chk.json["notices"].as_array().unwrap();
    assert!(
        notices.iter().any(|n| n
            .as_str()
            .is_some_and(|s| s.contains(".claude/settings.json") && s.contains("旧版 aigit-disk"))),
        "{}",
        chk.out
    );

    // 5. --remove --dry-run 与实跑：用户两条原样保留并给出同样风险提示，纯生成物文件照常删干净。
    let rm_dry = env.setup(&["--remove", "--dry-run"]);
    assert_eq!(rm_dry.code, 0, "{} {}", rm_dry.out, rm_dry.err);
    assert_eq!(step_status(&rm_dry.json, "generated"), Some("skip"));
    assert_unowned_risk_note(
        common::step(&rm_dry.json, "generated")["note"]
            .as_str()
            .unwrap_or(""),
        ".claude/settings.json",
    );
    let rm = env.setup(&["--remove"]);
    assert_eq!(rm.code, 0, "{} {}", rm.out, rm.err);
    assert_eq!(step_status(&rm.json, "generated"), Some("skip"));
    assert_eq!(
        generated_values(&env),
        vec!["custom.gen", ".claude/settings.json"]
    );
    assert!(!env.repo.repo.join(".agents/plugins/aigit-agent").exists());
}

#[test]
fn legacy_managed_and_half_written_installs_withdraw_proven_only_and_check_agrees() {
    let env = Env::new("gen-legacy-half");
    env.copy_host_package("claude");
    env.copy_host_package("agy");
    write_fake_claude(&env);
    write_fake_agy(&env);
    // 混合遗留状态：
    // - .claude/settings.json 有 aigit-setup.generated 证明是旧版 setup 写入；
    // - .agents/plugins/aigit-agent/ 只有 aigit.generated（旧版中途停下或用户手写），归属不明；
    // - custom.gen 是用户自定义生成物。
    for pat in [
        ".claude/settings.json",
        ".agents/plugins/aigit-agent/",
        "custom.gen",
    ] {
        env.repo.git(
            &env.repo.repo,
            &["config", "--local", "--add", "aigit.generated", pat],
        );
    }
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

    // 1. 升级前 --check 报待清理，且同时在 notices 提示归属不明项的风险。
    let chk_before = env.setup(&["--check"]);
    assert_eq!(chk_before.code, 1, "{}", chk_before.out);
    assert_eq!(chk_before.json["generated"]["ok"], false);
    assert_eq!(
        chk_before.json["generated"]["legacy_managed"],
        json!([".claude/settings.json"])
    );
    assert_eq!(
        chk_before.json["generated"]["unowned"],
        json!([".agents/plugins/aigit-agent/"])
    );
    let chk_plain = env.setup_plain(&env.repo.repo, &["--check"]);
    assert!(
        chk_plain.out.contains("待清理") && chk_plain.out.contains("撤回旧条目"),
        "{}",
        chk_plain.out
    );

    // 2. --dry-run 计划撤回可证明项、提示归属不明项，且不改配置。
    let dry = env.setup(&["--only", "agent", "--dry-run"]);
    assert_eq!(dry.code, 0, "{} {}", dry.out, dry.err);
    assert_eq!(step_status(&dry.json, "generated"), Some("planned"));
    assert_unowned_risk_note(
        common::step(&dry.json, "generated")["note"]
            .as_str()
            .unwrap_or(""),
        ".agents/plugins/aigit-agent/",
    );
    assert_eq!(
        generated_values(&env),
        vec![
            ".claude/settings.json",
            ".agents/plugins/aigit-agent/",
            "custom.gen"
        ]
    );

    // 3. setup 只撤可证明写入的 .claude/settings.json 并清 aigit-setup.generated，保留其余两项。
    let run = env.setup(&["--only", "agent"]);
    assert_eq!(run.code, 0, "{} {}", run.out, run.err);
    assert_eq!(step_status(&run.json, "generated"), Some("done"));
    assert_eq!(
        generated_values(&env),
        vec![".agents/plugins/aigit-agent/", "custom.gen"]
    );
    assert!(managed_values(&env).is_empty());

    // 4. 重跑无改动，--check 通过且仍提示归属不明的 .agents/plugins/aigit-agent/。
    let rerun = env.setup(&["--only", "agent"]);
    assert_eq!(rerun.json["changed"], false, "{}", rerun.out);
    let chk_after = env.setup(&["--check"]);
    assert_eq!(chk_after.code, 0, "{} {}", chk_after.out, chk_after.err);
    assert_eq!(chk_after.json["generated"]["ok"], true);
    assert_eq!(chk_after.json["generated"]["legacy_managed"], json!([]));
    assert_eq!(
        chk_after.json["generated"]["unowned"],
        json!([".agents/plugins/aigit-agent/"])
    );
}

#[test]
fn prev_baseline_half_written_clears_managed_without_writing_generated() {
    // 前基线半装（只有 aigit-setup.generated，没有 aigit.generated）应清掉旧记录且不写入公共配置。
    let half = Env::new("gen-prev-half");
    half.copy_host_package("claude");
    write_fake_claude(&half);
    half.repo.git(
        &half.repo.repo,
        &[
            "config",
            "--local",
            "--add",
            "aigit-setup.generated",
            ".claude/settings.json",
        ],
    );
    assert_eq!(half.setup(&["--check"]).json["generated"]["ok"], false);
    let fixed = half.setup(&["--only", "agent"]);
    assert_eq!(fixed.code, 0, "{} {}", fixed.out, fixed.err);
    assert_eq!(step_status(&fixed.json, "generated"), Some("done"));
    assert!(generated_values(&half).is_empty());
    assert!(managed_values(&half).is_empty());
    assert_eq!(half.setup(&["--check"]).code, 0);
}

#[test]
fn no_host_and_global_stay_consistent_and_withdraw_legacy_managed() {
    // 1. 无宿主：干净仓库不写 aigit.generated；若留有旧版 aigit-setup.generated 也会在 setup 时撤回。
    let no_host = Env::new("gen-no-host");
    assert_eq!(no_host.setup(&["--only", "agent"]).code, 0);
    assert!(generated_values(&no_host).is_empty());
    let chk_clean = no_host.setup(&["--check"]);
    assert_eq!(chk_clean.code, 0, "{} {}", chk_clean.out, chk_clean.err);
    assert_eq!(chk_clean.json["generated"]["ok"], true);

    no_host.repo.git(
        &no_host.repo.repo,
        &[
            "config",
            "--local",
            "--add",
            "aigit.generated",
            ".claude/settings.json",
        ],
    );
    no_host.repo.git(
        &no_host.repo.repo,
        &[
            "config",
            "--local",
            "--add",
            "aigit-setup.generated",
            ".claude/settings.json",
        ],
    );
    assert_eq!(no_host.setup(&["--check"]).code, 1);
    assert_eq!(no_host.setup(&["--only", "agent"]).code, 0);
    assert!(generated_values(&no_host).is_empty());
    assert!(managed_values(&no_host).is_empty());
    assert_eq!(no_host.setup(&["--check"]).code, 0);

    // 2. --global：不写 aigit.generated。
    let env_g = Env::new("gen-global");
    env_g.copy_host_package("claude");
    env_g.copy_host_package("agy");
    write_fake_claude(&env_g);
    write_fake_agy(&env_g);
    assert_eq!(env_g.setup(&["--only", "agent", "--global"]).code, 0);
    assert!(generated_values(&env_g).is_empty());
}

#[test]
fn dir_connected_uses_manifest_and_withdraws_proven_legacy_generated() {
    // 新装 agy 时只记新工作目录的生成物清单、不往 aigit.generated 添宿主路径，
    // 并顺手撤回旧版可证明条目、保留用户自定义项。
    let env = Env::new("gen-on-event");
    env.copy_host_package("claude");
    env.copy_host_package("agy");
    write_fake_claude(&env);
    assert_eq!(env.setup(&["--only", "agent"]).code, 0);
    assert!(generated_values(&env).is_empty());

    // 模拟升级前残留的可证明旧条目 + 用户自定义项，再新装 agy 并 connect w1。
    for (key, pat) in [
        ("aigit.generated", "custom.gen"),
        ("aigit.generated", ".claude/settings.json"),
        ("aigit-setup.generated", ".claude/settings.json"),
    ] {
        env.repo
            .git(&env.repo.repo, &["config", "--local", "--add", key, pat]);
    }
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
    let w1_manifest = fs::read_to_string(manifest_path(&env, &w1)).unwrap();
    assert!(
        w1_manifest.contains(".claude/settings.json")
            && w1_manifest.contains("aigit-agent/hooks.json"),
        "{w1_manifest}"
    );
    assert_eq!(generated_values(&env), vec!["custom.gen"]);
    assert!(managed_values(&env).is_empty());
}
