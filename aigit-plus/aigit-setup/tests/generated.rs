//! 集成测试：`aigit setup` 不再向公共配置 `aigit.generated` 自动写入宿主路径
//! （改由各工作目录 `aigit-generated.json` 清单交给 `aigit-disk` 识别），
//! 也不再自动迁移或清除旧版遗留的 `aigit-setup.generated`（改成只报告并原样保全）；
//! 普通用户的 `aigit.generated` 不误删也不当作旧状态；
//! 覆盖纯自定义项、用户宿主路径、旧版遗留与半装、无宿主、`--only` 跳过 `agent`、`--global`、`dir_connected`、卸载与 `--check`。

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

fn assert_unowned_host_note(text: &str, pat: &str) {
    assert!(
        text.contains(pat) && text.contains("已原样保留") && text.contains("aigit-disk"),
        "missing preserved host note for {pat}: {text}"
    );
}

fn assert_legacy_preserved_note(text: &str, pat: &str) {
    assert!(
        text.contains("aigit-setup.generated")
            && text.contains(pat)
            && text.contains("不再自动迁移或清除")
            && text.contains("已原样保留"),
        "missing legacy preservation note for {pat}: {text}"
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
fn plain_user_aigit_generated_is_preserved_and_never_treated_as_legacy() {
    let env = Env::new("gen-plain-user");
    env.copy_host_package("claude");
    env.copy_host_package("agy");
    write_fake_claude(&env);
    write_fake_agy(&env);

    for pat in ["custom.gen", "target/"] {
        env.repo.git(
            &env.repo.repo,
            &["config", "--local", "--add", "aigit.generated", pat],
        );
    }

    let dry = env.setup(&["--only", "agent", "--dry-run"]);
    assert_eq!(dry.code, 0, "{} {}", dry.out, dry.err);
    assert_eq!(step_status(&dry.json, "generated"), None);

    let r1 = env.setup(&["--only", "agent"]);
    assert_eq!(r1.code, 0, "{} {}", r1.out, r1.err);
    assert_eq!(step_status(&r1.json, "generated"), None);
    assert_eq!(generated_values(&env), vec!["custom.gen", "target/"]);
    assert!(managed_values(&env).is_empty());

    let chk = env.setup(&["--check"]);
    assert_eq!(chk.code, 0, "{} {}", chk.out, chk.err);
    assert_eq!(chk.json["generated"]["ok"], true, "{}", chk.out);
    assert_eq!(chk.json["generated"]["legacy_managed"], json!([]));
    assert_eq!(chk.json["generated"]["unowned"], json!([]));
    assert!(chk.json["problems"].as_array().unwrap().is_empty());
    assert!(chk.json["notices"].is_null() || chk.json["notices"].as_array().unwrap().is_empty());

    let rm = env.setup(&["--remove"]);
    assert_eq!(rm.code, 0, "{} {}", rm.out, rm.err);
    assert_eq!(step_status(&rm.json, "generated"), None);
    assert_eq!(generated_values(&env), vec!["custom.gen", "target/"]);
}

#[test]
fn user_aigit_generated_with_host_path_is_preserved_and_not_legacy_error() {
    let env = Env::new("gen-lifecycle");
    env.copy_host_package("claude");
    env.copy_host_package("agy");
    write_fake_claude(&env);
    write_fake_agy(&env);

    // 用户提前写了自定义生成物和与 claude 相同的条目（无 aigit-setup.generated）。
    for pat in ["custom.gen", ".claude/settings.json"] {
        env.repo.git(
            &env.repo.repo,
            &["config", "--local", "--add", "aigit.generated", pat],
        );
    }

    // 1. --dry-run：不改配置，不计划写入或删除 aigit.generated，对宿主路径给非阻塞提示。
    let dry = env.setup(&["--only", "agent", "--dry-run"]);
    assert_eq!(dry.code, 0, "{} {}", dry.out, dry.err);
    assert_eq!(step_status(&dry.json, "generated"), Some("skip"));
    let dry_note = common::step(&dry.json, "generated")["note"]
        .as_str()
        .unwrap_or("");
    assert_unowned_host_note(dry_note, ".claude/settings.json");
    assert!(!dry_note.contains("custom.gen"), "{dry_note}");
    assert_eq!(
        generated_values(&env),
        vec!["custom.gen", ".claude/settings.json"]
    );

    // 2. 首次 setup：装项目级 claude 和 agy 并记进生成物清单，绝不再往 aigit.generated 添加 agy。
    let r1 = env.setup(&["--only", "agent"]);
    assert_eq!(r1.code, 0, "{} {}", r1.out, r1.err);
    assert_eq!(step_status(&r1.json, "generated"), Some("skip"));
    assert_unowned_host_note(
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

    // 3. 重跑幂等无改动。
    let r2 = env.setup(&["--only", "agent"]);
    assert_eq!(r2.code, 0, "{} {}", r2.out, r2.err);
    assert_eq!(r2.json["changed"], false, "{}", r2.out);
    assert_eq!(step_status(&r2.json, "generated"), Some("skip"));

    // 4. --check 通过（不当作旧状态报错），保持固定 JSON 字段，在 unowned 和 notices 中提示。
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
            .is_some_and(|s| s.contains(".claude/settings.json") && s.contains("aigit-disk"))),
        "{}",
        chk.out
    );

    // 5. --remove --dry-run 与实跑：用户两条原样保留，纯生成物文件照常删干净。
    let rm_dry = env.setup(&["--remove", "--dry-run"]);
    assert_eq!(rm_dry.code, 0, "{} {}", rm_dry.out, rm_dry.err);
    assert_eq!(step_status(&rm_dry.json, "generated"), Some("skip"));
    assert_unowned_host_note(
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
fn legacy_setup_generated_is_only_reported_and_preserved_across_setup_remove_and_check() {
    let env = Env::new("gen-legacy-preserve");
    env.copy_host_package("claude");
    env.copy_host_package("agy");
    write_fake_claude(&env);
    write_fake_agy(&env);
    let want_generated = vec![
        ".claude/settings.json".to_string(),
        ".agents/plugins/aigit-agent/".to_string(),
        "custom.gen".to_string(),
    ];
    for pat in &want_generated {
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

    // 1. --check 报告旧版遗留配置（ok: false），明示不再自动迁移或清除、已保留原配置。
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
        chk_plain.out.contains("旧配置")
            && chk_plain.out.contains("不自动迁移或清除")
            && !chk_plain.out.contains("运行 aigit setup 撤回"),
        "{}",
        chk_plain.out
    );

    // 2. --dry-run 只报告并跳过（不计划删除），原配置不变。
    let dry = env.setup(&["--only", "agent", "--dry-run"]);
    assert_eq!(dry.code, 0, "{} {}", dry.out, dry.err);
    assert_eq!(step_status(&dry.json, "generated"), Some("skip"));
    let dry_note = common::step(&dry.json, "generated")["note"]
        .as_str()
        .unwrap_or("");
    assert_legacy_preserved_note(dry_note, ".claude/settings.json");
    assert_unowned_host_note(dry_note, ".agents/plugins/aigit-agent/");
    assert!(!dry_note.contains("custom.gen"), "{dry_note}");
    assert_eq!(generated_values(&env), want_generated);
    assert_eq!(managed_values(&env), vec![".claude/settings.json"]);

    // 3. setup 与重跑只报告并保全：绝不删 aigit-setup.generated 也不删 aigit.generated。
    let run = env.setup(&["--only", "agent"]);
    assert_eq!(run.code, 0, "{} {}", run.out, run.err);
    assert_eq!(step_status(&run.json, "generated"), Some("skip"));
    assert_eq!(generated_values(&env), want_generated);
    assert_eq!(managed_values(&env), vec![".claude/settings.json"]);

    let rerun = env.setup(&["--only", "agent"]);
    assert_eq!(rerun.json["changed"], false, "{}", rerun.out);
    assert_eq!(generated_values(&env), want_generated);
    assert_eq!(managed_values(&env), vec![".claude/settings.json"]);

    // 4. --check 仍报旧版遗留配置，直到用户手动清理。
    let chk_still = env.setup(&["--check"]);
    assert_eq!(chk_still.code, 1, "{}", chk_still.out);
    assert_eq!(chk_still.json["generated"]["ok"], false);
    assert_eq!(
        chk_still.json["generated"]["legacy_managed"],
        json!([".claude/settings.json"])
    );

    // 5. --remove --dry-run 与 --remove 也只报告并保全，清掉 aigit-setup.role/plugins 时仍留住旧键。
    let rm_dry = env.setup(&["--remove", "--dry-run"]);
    assert_eq!(rm_dry.code, 0, "{} {}", rm_dry.out, rm_dry.err);
    assert_eq!(step_status(&rm_dry.json, "generated"), Some("skip"));
    let rm = env.setup(&["--remove"]);
    assert_eq!(rm.code, 0, "{} {}", rm.out, rm.err);
    assert_eq!(step_status(&rm.json, "generated"), Some("skip"));
    assert_eq!(generated_values(&env), want_generated);
    assert_eq!(managed_values(&env), vec![".claude/settings.json"]);

    // 6. 用户手动清掉旧键后重新安装，--check 通过且所有 aigit.generated 原样保留。
    env.repo.git(
        &env.repo.repo,
        &["config", "--local", "--unset-all", "aigit-setup.generated"],
    );
    assert_eq!(env.setup(&["--only", "agent"]).code, 0);
    let chk_after = env.setup(&["--check"]);
    assert_eq!(chk_after.code, 0, "{} {}", chk_after.out, chk_after.err);
    assert_eq!(chk_after.json["generated"]["ok"], true);
    assert_eq!(chk_after.json["generated"]["legacy_managed"], json!([]));
    assert_eq!(generated_values(&env), want_generated);
}

#[test]
fn half_written_legacy_setup_generated_is_preserved_without_writing_generated() {
    // 只有 aigit-setup.generated、没有 aigit.generated 的半装现场：只报告并保全，不写也不删。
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

    let run = half.setup(&["--only", "agent"]);
    assert_eq!(run.code, 0, "{} {}", run.out, run.err);
    assert_eq!(step_status(&run.json, "generated"), Some("skip"));
    assert_legacy_preserved_note(
        common::step(&run.json, "generated")["note"]
            .as_str()
            .unwrap_or(""),
        ".claude/settings.json",
    );
    assert!(generated_values(&half).is_empty());
    assert_eq!(managed_values(&half), vec![".claude/settings.json"]);
    assert_eq!(half.setup(&["--check"]).code, 1);

    let rm = half.setup(&["--remove"]);
    assert_eq!(rm.code, 0, "{} {}", rm.out, rm.err);
    assert_eq!(managed_values(&half), vec![".claude/settings.json"]);
    assert!(generated_values(&half).is_empty());
}

#[test]
fn no_host_skip_agent_and_global_preserve_legacy_and_user_generated() {
    // 1. 无宿主：干净仓库不写 aigit.generated；若留有旧版 aigit-setup.generated，只报告并保全。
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
    let r_agent = no_host.setup(&["--only", "agent"]);
    assert_eq!(r_agent.code, 0, "{} {}", r_agent.out, r_agent.err);
    assert_eq!(step_status(&r_agent.json, "generated"), Some("skip"));
    assert_eq!(generated_values(&no_host), vec![".claude/settings.json"]);
    assert_eq!(managed_values(&no_host), vec![".claude/settings.json"]);

    // 切到不含 agent 的插件清单时仍只报告并保全。
    let r_bigfile = no_host.setup(&["--only", "bigfile"]);
    assert_eq!(r_bigfile.code, 0, "{} {}", r_bigfile.out, r_bigfile.err);
    assert_eq!(step_status(&r_bigfile.json, "generated"), Some("skip"));
    assert_eq!(generated_values(&no_host), vec![".claude/settings.json"]);
    assert_eq!(managed_values(&no_host), vec![".claude/settings.json"]);
    assert_eq!(no_host.setup(&["--check"]).code, 1);

    // 2. --global：不写 aigit.generated，也不删既有配置。
    let env_g = Env::new("gen-global");
    env_g.copy_host_package("claude");
    env_g.copy_host_package("agy");
    write_fake_claude(&env_g);
    write_fake_agy(&env_g);
    env_g.repo.git(
        &env_g.repo.repo,
        &[
            "config",
            "--local",
            "--add",
            "aigit.generated",
            "custom.gen",
        ],
    );
    assert_eq!(env_g.setup(&["--only", "agent", "--global"]).code, 0);
    assert_eq!(generated_values(&env_g), vec!["custom.gen"]);
}

#[test]
fn dir_connected_uses_manifest_and_preserves_legacy_and_user_generated() {
    // 新装 agy 时只记新工作目录的生成物清单、不往 aigit.generated 添宿主路径，
    // 且绝不自动清除既有 aigit-setup.generated 或 aigit.generated。
    let env = Env::new("gen-on-event");
    env.copy_host_package("claude");
    env.copy_host_package("agy");
    write_fake_claude(&env);
    assert_eq!(env.setup(&["--only", "agent"]).code, 0);
    assert!(generated_values(&env).is_empty());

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
    assert_eq!(
        generated_values(&env),
        vec!["custom.gen", ".claude/settings.json"]
    );
    assert_eq!(managed_values(&env), vec![".claude/settings.json"]);
}
