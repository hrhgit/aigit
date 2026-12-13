//! 黑盒集成测试：使用真实的 `aigit`、`aigit-setup`、`aigit-agent` 与独立宿主适配程序，
//! 覆盖仅支持全局、已支持项目级（单/双范围）及未返回可选字段的旧 v1 宿主包：
//! 1. `--check` / `--check --global` 的 `supports_project` 严格以适配器明确返回的 `scopes` 为准；
//! 2. 不支持请求范围时按已有约定明确拒绝，绝不隐式切换 `global`；
//! 3. `--global` 预演、安装、移除都给出影响范围提示，计划只读，且绝不凭空捏造路径。

mod common;

use aigit_plugin_kit::testing::{build_bin, link_bin, write_exec};
use common::{Env, SETUP_BIN, step};
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};

const ADAPTER_TEMPLATE: &str = r#"#!/bin/sh
set -eu
[ "${1:-}" = "setup" ] || exit 2
req=$(cat)
op=$(printf '%s' "$req" | sed 's/.*"op":"\([a-z_]*\)".*/\1/')
scope=$(printf '%s' "$req" | sed 's/.*"scope":"\([a-z]*\)".*/\1/')
dirs=$(printf '%s' "$req" | sed 's/.*"dirs":\[\([^]]*\)\].*/\1/')
id="@ID@"
log="@LOG@"
mkdir -p "$(dirname "$log")"
printf '%s|%s\n' "$op" "$scope" >> "$log"

if [ "$scope" = "project" ] && [ "@ALLOW_PROJECT@" != "true" ]; then
  printf '{"version":1,"id":"%s","ok":false,"message":"%s 仅支持 global 范围，请加 --global","items":[],"scopes":@SCOPES@,"wake":{"can_wake":false,"checks_idle":false}}\n' "$id" "$id"
  exit 1
fi
if [ "$scope" = "global" ] && [ "@ALLOW_GLOBAL@" != "true" ]; then
  printf '{"version":1,"id":"%s","ok":false,"message":"%s 仅支持 project 范围，不支持 --global","items":[],"scopes":@SCOPES@,"wake":{"can_wake":false,"checks_idle":false}}\n' "$id" "$id"
  exit 1
fi

global_cfg="@GLOBAL_CFG@"
if [ -f "$global_cfg" ]; then global_had=true; else global_had=false; fi
if [ "$scope" = "global" ] && [ "$op" = "install" ] && ! $global_had; then
  mkdir -p "$(dirname "$global_cfg")"
  printf '{"host":"%s","scope":"global"}\n' "$id" > "$global_cfg"
fi
if [ "$scope" = "global" ] && [ "$op" = "remove" ] && $global_had; then
  rm -f "$global_cfg"
fi

items=""
if [ -n "$dirs" ]; then
  list=$(printf '%s' "$dirs" | sed 's/^"//; s/"$//; s/","/\n/g')
  old_ifs=$IFS
  IFS='
'
  for d in $list; do
    if [ "$scope" = "global" ]; then
      had=$global_had
      case "$op" in
        plan) inst=$had; if $had; then ch=false; else ch=true; fi ;;
        install) inst=true; if $had; then ch=false; else ch=true; fi ;;
        check) inst=$had; ch=false ;;
        remove_plan) inst=$had; ch=$had ;;
        remove) inst=false; ch=$had ;;
      esac
    else
      m="$d/.$id-hook.json"
      if [ -f "$m" ]; then had=true; else had=false; fi
      case "$op" in
        plan) inst=$had; if $had; then ch=false; else ch=true; fi ;;
        install)
          inst=true
          if $had; then ch=false; else ch=true; printf '{"host":"%s","scope":"project"}\n' "$id" > "$m"; fi ;;
        check) inst=$had; ch=false ;;
        remove_plan) inst=$had; ch=$had ;;
        remove) inst=false; ch=$had; rm -f "$m" ;;
      esac
    fi
    item=$(printf '{"dir":"%s","installed":%s,"changed":%s,"message":""}' "$d" "$inst" "$ch")
    items="${items:+$items,}$item"
  done
  IFS=$old_ifs
fi

extra=""
if [ "@EMIT_AFFECTS@" = "true" ]; then
  if [ "$scope" = "global" ]; then
    extra=$(printf ',"affects":["%s"]' "$global_cfg")
  else
    extra=$(printf ',"affects":[".%s-hook.json"]' "$id")
  fi
fi

printf '{"version":1,"id":"%s","ok":true,"message":"%s %s ok","items":[%s],"scopes":@SCOPES@,"wake":{"can_wake":false,"checks_idle":false}%s}\n' "$id" "$op" "$scope" "$items" "$extra"
"#;

struct AdapterSpec<'a> {
    id: &'a str,
    allow_project: bool,
    allow_global: bool,
    emit_affects: bool,
}

struct AdapterFiles {
    global_cfg: PathBuf,
    log: PathBuf,
}

fn env_with_real_agent(name: &str) -> Env {
    let env = Env::empty(name);
    let agent = build_bin(Path::new(SETUP_BIN), "aigit-agent", "aigit-agent");
    link_bin(&env.repo.bin_dir, &agent, "aigit-agent");
    env.commit_init();
    env
}

fn install_adapter(env: &Env, spec: AdapterSpec<'_>) -> AdapterFiles {
    let scopes_json = match (spec.allow_project, spec.allow_global) {
        (true, true) => r#"["project","global"]"#,
        (true, false) => r#"["project"]"#,
        (false, true) => r#"["global"]"#,
        (false, false) => r#"[]"#,
    };
    let global_cfg = env
        .repo
        .root
        .join("isolated-global")
        .join(spec.id)
        .join("hooks.json");
    let log = env.repo.root.join("logs").join(format!("{}.log", spec.id));
    let program = env
        .repo
        .root
        .join("adapters")
        .join(format!("aigit-agent-{}", spec.id));
    let script = ADAPTER_TEMPLATE
        .replace("@ID@", spec.id)
        .replace("@LOG@", &log.display().to_string())
        .replace(
            "@ALLOW_PROJECT@",
            if spec.allow_project { "true" } else { "false" },
        )
        .replace(
            "@ALLOW_GLOBAL@",
            if spec.allow_global { "true" } else { "false" },
        )
        .replace("@SCOPES@", scopes_json)
        .replace("@GLOBAL_CFG@", &global_cfg.display().to_string())
        .replace(
            "@EMIT_AFFECTS@",
            if spec.emit_affects { "true" } else { "false" },
        );
    write_exec(&program, &script);
    env.repo.git(
        &env.repo.repo,
        &[
            "config",
            "--local",
            &format!("aigit-agent.host.{}.path", spec.id),
            program.to_str().unwrap(),
        ],
    );
    AdapterFiles { global_cfg, log }
}

fn read_log(path: &Path) -> Vec<String> {
    fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect()
}

fn find_host<'a>(json: &'a Value, id: &str) -> &'a Value {
    json["hosts"]
        .as_array()
        .and_then(|arr| {
            arr.iter()
                .find(|h| h["name"] == id && h["external"] == true)
        })
        .unwrap_or_else(|| panic!("missing external host {id} in {json}"))
}

fn assert_disclosed_before_done(out: &str, target: &str, expect_affect: &str) {
    let disclose_pos = out
        .find(&format!("即将修改用户全局配置（{target}）"))
        .unwrap_or_else(|| panic!("missing global disclosure for {target}:\n{out}"));
    let done_pos = out
        .find("[完成] extra-hosts")
        .unwrap_or_else(|| panic!("missing extra-hosts step:\n{out}"));
    assert!(disclose_pos < done_pos, "disclosure must precede execution");
    assert!(
        out.contains(&format!("影响：{expect_affect}")),
        "missing affects '{expect_affect}':\n{out}"
    );
}

#[test]
fn duplicate_registration_never_reports_a_selected_program() {
    let env = env_with_real_agent("extra-duplicate");
    let files = install_adapter(
        &env,
        AdapterSpec {
            id: "sample",
            allow_project: true,
            allow_global: false,
            emit_affects: false,
        },
    );
    env.repo.git(
        &env.repo.repo,
        &[
            "config",
            "--local",
            "--add",
            "aigit-agent.host.sample.path",
            "/never/run",
        ],
    );
    let report = env.setup(&["--check", "--host", "sample"]);
    assert_ne!(report.code, 0, "{}", report.out);
    let h = find_host(&report.json, "sample");
    assert_eq!(h["ok"], false);
    assert_eq!(h["program"], "");
    assert!(h["problem"].as_str().unwrap().contains("重复登记"));
    assert!(!files.log.exists());
}

#[test]
fn global_only_host_rejects_project_without_implicit_fallback() {
    let env = env_with_real_agent("scope-global-reject-proj");
    let g = install_adapter(
        &env,
        AdapterSpec {
            id: "only-global",
            allow_project: false,
            allow_global: true,
            emit_affects: true,
        },
    );

    let dry_proj = env.setup(&["--only", "agent", "--dry-run"]);
    assert_ne!(dry_proj.code, 0, "{}", dry_proj.out);
    assert_eq!(dry_proj.json["error"], "extra_host_failed");
    let run_proj = env.setup(&["--host", "only-global"]);
    assert_ne!(run_proj.code, 0, "{}", run_proj.out);
    assert_eq!(run_proj.json["error"], "extra_host_failed");
    let chk_proj = env.setup(&["--check", "--host", "only-global"]);
    assert_ne!(chk_proj.code, 0, "{}", chk_proj.out);
    let h_proj = find_host(&chk_proj.json, "only-global");
    assert_eq!(h_proj["ok"], false, "{h_proj}");
    assert_eq!(h_proj["supports_project"], false, "{h_proj}");
    assert!(
        !g.global_cfg.exists(),
        "project scope must not write global"
    );
    let calls = read_log(&g.log);
    assert!(!calls.is_empty());
    assert!(
        calls.iter().all(|l| l.ends_with("|project")),
        "must never implicitly switch to global: {calls:?}"
    );
}

#[test]
fn global_only_host_discloses_affects_and_reports_supports_project_false() {
    let env = env_with_real_agent("scope-global-only");
    let g = install_adapter(
        &env,
        AdapterSpec {
            id: "only-global",
            allow_project: false,
            allow_global: true,
            emit_affects: true,
        },
    );
    let cfg = g.global_cfg.display().to_string();

    // 预演只读并展示适配器声明路径。
    let dry = env.setup(&["--host", "only-global", "--global", "--dry-run"]);
    assert_eq!(dry.code, 0, "{} {}", dry.out, dry.err);
    let s = step(&dry.json, "extra-hosts");
    assert_eq!(s["status"], "planned", "{s}");
    assert_eq!(s["affects"], serde_json::json!([cfg]), "{s}");
    assert_eq!(s["extra_hosts"][0]["scopes"], serde_json::json!(["global"]));
    let dry_plain = env.setup_plain(
        &env.repo.repo,
        &["--host", "only-global", "--global", "--dry-run"],
    );
    assert_eq!(dry_plain.code, 0, "{} {}", dry_plain.out, dry_plain.err);
    assert!(
        dry_plain.out.contains(&format!("影响：{cfg}")),
        "{}",
        dry_plain.out
    );
    assert!(!g.global_cfg.exists(), "dry-run must be read-only");

    // 未装前 --check --global：supports_project=false，提示带 --global。
    let chk_before = env.setup(&["--check", "--global", "--host", "only-global"]);
    assert_ne!(chk_before.code, 0, "{}", chk_before.out);
    let hb = find_host(&chk_before.json, "only-global");
    assert_eq!(hb["supports_project"], false, "{hb}");
    assert!(
        hb["hint"]
            .as_str()
            .unwrap()
            .contains("--global --host only-global")
    );

    // 整套 --only agent --global 安装：执行前披露全局影响，执行后展示声明路径。
    let inst = env.setup_plain(&env.repo.repo, &["--only", "agent", "--global"]);
    assert_eq!(inst.code, 0, "{} {}", inst.out, inst.err);
    assert_disclosed_before_done(&inst.out, "only-global", &cfg);
    assert!(g.global_cfg.is_file());

    // 装好后 --check --global：明确报告 supports_project=false。
    let chk_g = env.setup(&["--check", "--global"]);
    assert_eq!(chk_g.code, 0, "{} {}", chk_g.out, chk_g.err);
    let hg = find_host(&chk_g.json, "only-global");
    assert_eq!(hg["installed"], true, "{hg}");
    assert_eq!(hg["scope"], "global", "{hg}");
    assert_eq!(hg["supports_project"], false, "{hg}");

    // --remove --global --dry-run 只读；整套 --remove --global 披露后移除。
    let rm_dry = env.setup_plain(
        &env.repo.repo,
        &["--remove", "--only", "agent", "--global", "--dry-run"],
    );
    assert_eq!(rm_dry.code, 0, "{} {}", rm_dry.out, rm_dry.err);
    assert!(
        rm_dry.out.contains(&format!("影响：{cfg}")),
        "{}",
        rm_dry.out
    );
    assert!(g.global_cfg.is_file(), "remove dry-run must be read-only");

    let rm = env.setup_plain(&env.repo.repo, &["--remove", "--only", "agent", "--global"]);
    assert_eq!(rm.code, 0, "{} {}", rm.out, rm.err);
    assert_disclosed_before_done(&rm.out, "only-global", &cfg);
    assert!(!g.global_cfg.exists());
}

#[test]
fn project_and_dual_scope_hosts_report_supports_project_from_adapter_scopes() {
    let env = env_with_real_agent("scope-project-and-dual");
    let proj = install_adapter(
        &env,
        AdapterSpec {
            id: "proj-only",
            allow_project: true,
            allow_global: false,
            emit_affects: true,
        },
    );
    let dual = install_adapter(
        &env,
        AdapterSpec {
            id: "dual-host",
            allow_project: true,
            allow_global: true,
            emit_affects: true,
        },
    );

    let dry = env.setup(&["--host", "proj-only", "--dry-run"]);
    assert_eq!(dry.code, 0, "{} {}", dry.out, dry.err);
    assert!(!env.repo.repo.join(".proj-only-hook.json").exists());
    let inst = env.setup_plain(&env.repo.repo, &["--host", "proj-only"]);
    assert_eq!(inst.code, 0, "{} {}", inst.out, inst.err);
    assert!(!inst.out.contains("即将修改用户全局配置"), "{}", inst.out);
    assert!(env.repo.repo.join(".proj-only-hook.json").is_file());
    let chk = env.setup(&["--check", "--host", "proj-only"]);
    assert_eq!(chk.code, 0, "{} {}", chk.out, chk.err);
    assert_eq!(find_host(&chk.json, "proj-only")["supports_project"], true);
    assert_ne!(env.setup(&["--host", "proj-only", "--global"]).code, 0);
    assert!(!proj.global_cfg.exists());

    // dual-host 声明支持 project+global：在 --check --global 下也必须报告 supports_project=true。
    assert_eq!(env.setup(&["--host", "dual-host", "--global"]).code, 0);
    assert!(dual.global_cfg.is_file());
    let chk_dual = env.setup(&["--check", "--global", "--host", "dual-host"]);
    assert_eq!(chk_dual.code, 0, "{} {}", chk_dual.out, chk_dual.err);
    let hd = find_host(&chk_dual.json, "dual-host");
    assert_eq!(hd["installed"], true, "{hd}");
    assert_eq!(hd["scope"], "global", "{hd}");
    assert_eq!(hd["supports_project"], true, "{hd}");

    assert_eq!(
        env.setup(&["--remove", "--host", "dual-host", "--global"])
            .code,
        0
    );
    assert!(!dual.global_cfg.exists());
    assert!(env.repo.repo.join(".proj-only-hook.json").is_file());
}

#[test]
fn legacy_v1_adapter_without_affects_discloses_scope_without_fabricating_paths() {
    let env = env_with_real_agent("scope-legacy-adapter");
    let legacy = install_adapter(
        &env,
        AdapterSpec {
            id: "legacy-g",
            allow_project: false,
            allow_global: true,
            emit_affects: false,
        },
    );
    let real_cfg = legacy.global_cfg.display().to_string();

    let dry = env.setup(&["--host", "legacy-g", "--global", "--dry-run"]);
    assert_eq!(dry.code, 0, "{} {}", dry.out, dry.err);
    let s = step(&dry.json, "extra-hosts");
    assert_eq!(s["status"], "planned", "{s}");
    assert!(s["extra_hosts"][0].get("affects").is_none(), "{s}");
    let affects: Vec<&str> = s["affects"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert!(!affects.is_empty(), "{s}");
    let joined = affects.join(" ");
    assert!(
        joined.contains("用户全局配置") && joined.contains("未声明具体路径"),
        "{joined}"
    );
    assert!(
        !joined.contains(&real_cfg) && !joined.contains('/') && !joined.contains('~'),
        "must not fabricate any path: {joined}"
    );
    assert!(!legacy.global_cfg.exists(), "dry-run must be read-only");

    let inst = env.setup_plain(&env.repo.repo, &["--host", "legacy-g", "--global"]);
    assert_eq!(inst.code, 0, "{} {}", inst.out, inst.err);
    assert_disclosed_before_done(
        &inst.out,
        "legacy-g",
        "用户全局配置（legacy-g 未声明具体路径）",
    );
    assert!(legacy.global_cfg.is_file());

    let chk = env.setup(&["--check", "--global", "--host", "legacy-g"]);
    assert_eq!(chk.code, 0, "{} {}", chk.out, chk.err);
    assert_eq!(find_host(&chk.json, "legacy-g")["supports_project"], false);

    let rm_dry = env.setup_plain(
        &env.repo.repo,
        &["--remove", "--host", "legacy-g", "--global", "--dry-run"],
    );
    assert_eq!(rm_dry.code, 0, "{} {}", rm_dry.out, rm_dry.err);
    assert!(rm_dry.out.contains("影响：用户全局配置"), "{}", rm_dry.out);
    assert!(
        legacy.global_cfg.is_file(),
        "remove dry-run must be read-only"
    );

    let rm = env.setup_plain(
        &env.repo.repo,
        &["--remove", "--host", "legacy-g", "--global"],
    );
    assert_eq!(rm.code, 0, "{} {}", rm.out, rm.err);
    assert_disclosed_before_done(
        &rm.out,
        "legacy-g",
        "用户全局配置（legacy-g 未声明具体路径）",
    );
    assert!(!legacy.global_cfg.exists());
}

#[test]
fn mixed_new_and_legacy_global_hosts_label_each_host_honestly() {
    let env = env_with_real_agent("scope-mixed-global");
    let g1 = install_adapter(
        &env,
        AdapterSpec {
            id: "g-new",
            allow_project: false,
            allow_global: true,
            emit_affects: true,
        },
    );
    let g2 = install_adapter(
        &env,
        AdapterSpec {
            id: "g-old",
            allow_project: false,
            allow_global: true,
            emit_affects: false,
        },
    );
    let g1_cfg = g1.global_cfg.display().to_string();

    let dry = env.setup(&["--only", "agent", "--global", "--dry-run"]);
    assert_eq!(dry.code, 0, "{} {}", dry.out, dry.err);
    let affects = step(&dry.json, "extra-hosts")["affects"].clone();
    assert_eq!(
        affects,
        serde_json::json!([
            format!("g-new：{g1_cfg}"),
            "g-old：用户全局配置（未声明具体路径）"
        ])
    );
    assert!(!g1.global_cfg.exists() && !g2.global_cfg.exists());

    let inst = env.setup_plain(&env.repo.repo, &["--only", "agent", "--global"]);
    assert_eq!(inst.code, 0, "{} {}", inst.out, inst.err);
    assert!(
        inst.out.contains("即将修改用户全局配置（g-new、g-old）"),
        "{}",
        inst.out
    );
    assert!(
        inst.out.contains(&format!("g-new：{g1_cfg}")),
        "{}",
        inst.out
    );
    assert!(
        inst.out.contains("g-old：用户全局配置（未声明具体路径）"),
        "{}",
        inst.out
    );
    assert!(g1.global_cfg.is_file() && g2.global_cfg.is_file());
}
