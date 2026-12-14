//! 集成测试：额外宿主（`aigit-agent.host.<id>.path` 登记的子插件）经 `aigit-agent host setup`
//! 一次批量接入、预演、检查与移除；`--host <id>` 只动这一家；部分失败、旧底座、不合协议的回答都不当成功。
//!
//! 底座用假程序：只接 `host setup`（按标志文件模拟各种回答，状态记在临时目录），其余子命令转给真 `aigit-agent`。

mod common;

use common::{Env, step, wait_setup_events};
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};

/// 假底座：每次 `host setup` 把请求记一行到 `base.log`。`base-mode` 文件可选
/// `old`（旧版不认子命令）、`garbage`（非协议输出）、`okbutfail`（ok 与退出码矛盾）、`wrongdirs`（目录对不上）；
/// `fail-<id>` 文件让那一家失败，内容是原因。
const FAKE_BASE: &str = r#"#!/bin/sh
set -eu
if [ "${1:-}" != "host" ] || [ "${2:-}" != "setup" ]; then
  exec "@REAL@" "$@"
fi
root="@ROOT@"
mode=$(cat "$root/base-mode" 2>/dev/null || true)
if [ "$mode" = "old" ]; then
  echo "error: unrecognized subcommand 'host'" >&2
  exit 2
fi
req=$(cat)
printf '%s\n' "$req" >> "$root/base.log"
if [ "$mode" = "garbage" ]; then echo "done"; exit 0; fi
op=$(printf '%s' "$req" | sed 's/.*"op":"\([a-z_]*\)".*/\1/')
dirs=$(printf '%s' "$req" | sed 's/.*"dirs":\[\([^]]*\)\].*/\1/')
want=$(printf '%s' "$req" | sed 's/.*"hosts":\[\([^]]*\)\].*/\1/' | tr -d '"' | tr ',' ' ')
if [ -z "$want" ]; then
  want=$(git config --local --get-regexp '^aigit-agent\.host\..*\.path$' | sed 's/^aigit-agent\.host\.\(.*\)\.path .*/\1/' | tr '\n' ' ')
fi
all_ok=true
out=""
for id in $want; do
  if [ -f "$root/fail-$id" ]; then
    all_ok=false
    entry=$(printf '{"id":"%s","ok":false,"message":"%s","items":[]}' "$id" "$(cat "$root/fail-$id")")
  else
    items=""
    list=$(printf '%s' "$dirs" | sed 's/^"//; s/"$//; s/","/\n/g')
    old_ifs=$IFS
    IFS='
'
    for d in $list; do
      key=$(printf '%s' "$d" | tr '/\\:' '___')
      m="$root/state/$id/$key"
      if [ -f "$m" ]; then had=true; else had=false; fi
      case "$op" in
        plan) inst=$had; if $had; then ch=false; else ch=true; fi ;;
        install) inst=true; ch=false
          if ! $had; then ch=true; mkdir -p "$root/state/$id"; : > "$m"; fi ;;
        check) inst=$had; ch=false ;;
        remove_plan) inst=$had; ch=$had ;;
        remove) inst=false; ch=$had; rm -f "$m" ;;
      esac
      if [ "$mode" = "wrongdirs" ]; then d="$d/x"; fi
      item=$(printf '{"dir":"%s","installed":%s,"changed":%s,"message":""}' "$d" "$inst" "$ch")
      items="${items:+$items,}$item"
    done
    IFS=$old_ifs
    entry=$(printf '{"id":"%s","ok":true,"message":"","items":[%s]}' "$id" "$items")
  fi
  out="${out:+$out,}$entry"
done
if [ "$mode" = "okbutfail" ]; then printf '{"version":1,"ok":true,"hosts":[%s]}\n' "$out"; exit 1; fi
if $all_ok; then printf '{"version":1,"ok":true,"hosts":[%s]}\n' "$out"; exit 0; fi
printf '{"version":1,"ok":false,"message":"有宿主失败","hosts":[%s]}\n' "$out"
exit 1
"#;

/// 建好仓库并换上假底座（真 `aigit-agent` 挪到 `real/` 下供转发）。
fn env_with_fake_base(name: &str) -> Env {
    let env = Env::new(name);
    let real_dir = env.repo.root.join("real");
    let real =
        aigit_plugin_kit::testing::link_bin(&real_dir, env.real_bin("aigit-agent"), "aigit-agent");
    let script = FAKE_BASE
        .replace("@REAL@", &real.display().to_string())
        .replace("@ROOT@", &env.repo.root.display().to_string());
    // bin/ 里的是指向构建产物的硬链接，先断开再写脚本，免得改坏真程序。
    env.remove_bin("aigit-agent");
    env.write_bin("aigit-agent", &script);
    env
}

fn register(env: &Env, id: &str) {
    let path = env
        .repo
        .root
        .join("adapters")
        .join(format!("aigit-agent-{id}"));
    env.repo.git(
        &env.repo.repo,
        &[
            "config",
            "--local",
            &format!("aigit-agent.host.{id}.path"),
            path.to_str().unwrap(),
        ],
    );
}

fn base_calls(env: &Env) -> Vec<Value> {
    let Ok(text) = fs::read_to_string(env.repo.root.join("base.log")) else {
        return Vec::new();
    };
    text.lines()
        .map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("bad request {l}: {e}")))
        .collect()
}

fn state_dir(env: &Env, id: &str) -> PathBuf {
    env.repo.root.join("state").join(id)
}

fn installed_count(env: &Env, id: &str) -> usize {
    fs::read_dir(state_dir(env, id)).map_or(0, |d| d.count())
}

fn set_flag(env: &Env, name: &str, text: &str) {
    fs::write(env.repo.root.join(name), text).unwrap();
}

fn clear_flag(env: &Env, name: &str) {
    let _ = fs::remove_file(env.repo.root.join(name));
}

fn ext<'a>(step: &'a Value, id: &str) -> &'a Value {
    step["extra_hosts"]
        .as_array()
        .and_then(|a| a.iter().find(|h| h["id"] == id))
        .unwrap_or_else(|| panic!("no extra host {id} in {step}"))
}

fn has_step(json: &Value, id: &str) -> bool {
    json["steps"]
        .as_array()
        .is_some_and(|a| a.iter().any(|s| s["id"] == id))
}

fn canon(p: &Path) -> String {
    fs::canonicalize(p).unwrap().display().to_string()
}

#[test]
fn no_registration_keeps_setup_unchanged_and_never_starts_base() {
    let env = env_with_fake_base("extra-none");
    let r1 = env.setup(&["--only", "agent"]);
    assert_eq!(r1.code, 0, "{} {}", r1.out, r1.err);
    assert!(!has_step(&r1.json, "extra-hosts"), "{}", r1.json);
    for args in [
        &["--dry-run"][..],
        &["--check"],
        &[],
        &["--remove", "--dry-run"],
    ] {
        let r = env.setup(args);
        assert_eq!(r.code, 0, "{args:?}: {} {}", r.out, r.err);
        assert!(!has_step(&r.json, "extra-hosts"), "{args:?}: {}", r.json);
        assert!(
            r.json["hosts"]
                .as_array()
                .is_none_or(|a| a.iter().all(|h| h.get("external").is_none())),
            "{}",
            r.json
        );
    }
    assert!(
        base_calls(&env).is_empty(),
        "base must not run without registration"
    );

    // 没登记的、内置同名的、写法不合法的 --host 都明确拒绝，不起底座。
    let missing = env.setup(&["--host", "demo"]);
    assert_ne!(missing.code, 0);
    assert_eq!(
        missing.json["error"], "host_not_registered",
        "{}",
        missing.json
    );
    assert!(
        missing.json["message"]
            .as_str()
            .unwrap()
            .contains("aigit-agent.host.demo.path")
    );
    let dsh = env.setup(&["--host", "dsh", "--remove"]);
    assert_ne!(dsh.code, 0);
    assert_eq!(dsh.json["error"], "host_not_registered", "{}", dsh.json);
    assert!(
        dsh.json["message"]
            .as_str()
            .unwrap()
            .contains("aigit-agent.host.dsh.path")
    );
    let bad = env.setup(&["--check", "--host", "Demo"]);
    assert_ne!(bad.code, 0);
    assert_eq!(bad.json["error"], "usage", "{}", bad.json);
    assert!(base_calls(&env).is_empty());
}

#[test]
fn one_command_dry_run_install_check_are_batched_and_idempotent() {
    let env = env_with_fake_base("extra-install");
    env.repo.init_aigit();
    let w1 = env.repo.connect("w1");
    register(&env, "demo");
    register(&env, "other");

    // 预演：一次只读调用，不改任何状态，计划里带每家每个目录。
    let dry = env.setup(&["--only", "agent", "--dry-run"]);
    assert_eq!(dry.code, 0, "{} {}", dry.out, dry.err);
    let s = step(&dry.json, "extra-hosts");
    assert_eq!(s["status"], "planned", "{s}");
    assert_eq!(ext(s, "demo")["items"].as_array().unwrap().len(), 2, "{s}");
    assert_eq!(installed_count(&env, "demo"), 0, "dry-run must not write");
    let calls = base_calls(&env);
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert_eq!(calls[0]["op"], "plan");
    assert_eq!(calls[0]["scope"], "project");
    assert_eq!(calls[0]["hosts"], serde_json::json!([]));
    let dirs: Vec<String> = calls[0]["dirs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| canon(Path::new(d.as_str().unwrap())))
        .collect();
    assert_eq!(dirs, vec![canon(&env.repo.repo), canon(&w1)]);

    // 一条命令接好：只一次 install 调用，两家两个目录都接上。
    let r1 = env.setup(&["--only", "agent"]);
    assert_eq!(r1.code, 0, "{} {}", r1.out, r1.err);
    let s = step(&r1.json, "extra-hosts");
    assert_eq!(s["status"], "done", "{s}");
    assert_eq!(s["changed"], true);
    assert_eq!(r1.json["changed"], true);
    assert_eq!(installed_count(&env, "demo"), 2);
    assert_eq!(installed_count(&env, "other"), 2);
    let calls = base_calls(&env);
    assert_eq!(calls.len(), 2, "{calls:?}");
    assert_eq!(calls[1]["op"], "install");
    let summary = &r1.json["host_summary"]["connected"];
    assert!(
        summary.as_array().unwrap().iter().any(|h| h == "demo"),
        "{summary}"
    );

    // 重跑幂等：仍只一次调用，什么都不改。
    let r2 = env.setup(&[]);
    assert_eq!(r2.code, 0, "{} {}", r2.out, r2.err);
    assert_eq!(r2.json["changed"], false, "{}", r2.json);
    assert_eq!(step(&r2.json, "extra-hosts")["changed"], false);
    assert_eq!(base_calls(&env).len(), 3);
    let plain = env.setup_plain(&env.repo.repo, &["--dry-run"]);
    assert!(
        plain.out.contains("extra-hosts") && plain.out.contains("demo：已接 2/2 个目录"),
        "{}",
        plain.out
    );
    let dry2 = env.setup(&["--dry-run"]);
    assert_eq!(
        step(&dry2.json, "extra-hosts")["status"],
        "skip",
        "{}",
        dry2.json
    );

    // 检查：每家是 hosts[] 里带 external 的一项。
    let chk = env.setup(&["--check"]);
    assert_eq!(chk.code, 0, "{} {}", chk.out, chk.err);
    let demo = chk.json["hosts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|h| h["name"] == "demo")
        .unwrap_or_else(|| panic!("{}", chk.json));
    assert_eq!(demo["external"], true);
    assert_eq!(demo["installed"], true);
    assert_eq!(demo["dirs"].as_array().unwrap().len(), 2);
    assert_eq!(base_calls(&env).last().unwrap()["op"], "check");

    // --global 时范围照传。
    let g = env.setup(&["--check", "--global", "--host", "demo"]);
    assert_eq!(
        base_calls(&env).last().unwrap()["scope"],
        "global",
        "{}",
        g.out
    );
}

#[test]
fn partial_failure_is_reported_others_kept_and_rerun_fixes_one_host() {
    let env = env_with_fake_base("extra-partial");
    register(&env, "demo");
    register(&env, "bad");
    set_flag(
        &env,
        "fail-bad",
        "adapter missing; reinstall aigit-agent-bad",
    );

    let r1 = env.setup(&["--only", "agent"]);
    assert_ne!(
        r1.code, 0,
        "partial failure must not be success: {}",
        r1.out
    );
    assert_eq!(r1.json["ok"], false);
    assert_eq!(r1.json["failed_step"], "extra-hosts");
    assert_eq!(r1.json["error"], "extra_host_failed");
    assert!(
        r1.json["message"]
            .as_str()
            .unwrap()
            .contains("reinstall aigit-agent-bad")
    );
    assert!(
        r1.json["hint"].as_str().unwrap().contains("--host bad"),
        "{}",
        r1.json
    );
    let s = step(&r1.json, "extra-hosts");
    assert_eq!(s["status"], "failed");
    assert_eq!(ext(s, "demo")["ok"], true);
    assert_eq!(ext(s, "bad")["ok"], false);
    assert_eq!(
        installed_count(&env, "demo"),
        1,
        "the healthy host is still installed"
    );
    // 内置部分照常完成（额外宿主在最后，失败不挡前面的步骤）。
    assert_eq!(step(&r1.json, "plugin:agent")["status"], "done");

    let chk = env.setup(&["--check"]);
    assert_ne!(chk.code, 0);
    assert!(
        chk.json["problems"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p.as_str().unwrap().contains("额外宿主 bad")),
        "{}",
        chk.json
    );

    // 修好后只重跑这一家：请求只带 bad，demo 不被再碰。
    clear_flag(&env, "fail-bad");
    let fix = env.setup(&["--host", "bad"]);
    assert_eq!(fix.code, 0, "{} {}", fix.out, fix.err);
    assert_eq!(
        fix.json["steps"].as_array().unwrap().len(),
        1,
        "{}",
        fix.json
    );
    assert_eq!(
        base_calls(&env).last().unwrap()["hosts"],
        serde_json::json!(["bad"])
    );
    assert_eq!(installed_count(&env, "bad"), 1);
    assert_eq!(env.setup(&["--check"]).code, 0);
}

#[test]
fn old_or_misbehaving_base_is_never_taken_as_success() {
    let env = env_with_fake_base("extra-old");
    register(&env, "demo");
    for (mode, code) in [
        ("old", "host_setup_unsupported"),
        ("garbage", "host_setup_unsupported"),
        ("okbutfail", "host_setup_protocol"),
    ] {
        set_flag(&env, "base-mode", mode);
        let r = env.setup(&["--only", "agent"]);
        assert_ne!(r.code, 0, "{mode}: {}", r.out);
        assert_eq!(r.json["failed_step"], "extra-hosts", "{mode}: {}", r.json);
        assert_eq!(r.json["error"], code, "{mode}: {}", r.json);
        let dry = env.setup(&["--dry-run"]);
        assert_ne!(dry.code, 0, "{mode}: {}", dry.out);
        assert_eq!(step(&dry.json, "extra-hosts")["status"], "blocked");
        let chk = env.setup(&["--check"]);
        assert_ne!(chk.code, 0, "{mode}: {}", chk.out);
    }
    set_flag(&env, "base-mode", "wrongdirs");
    let r = env.setup(&[]);
    assert_ne!(r.code, 0, "{}", r.out);
    assert_eq!(r.json["error"], "extra_host_failed");
    assert!(
        ext(step(&r.json, "extra-hosts"), "demo")["message"]
            .as_str()
            .unwrap()
            .contains("对不上")
    );
    clear_flag(&env, "base-mode");
    assert_eq!(env.setup(&[]).code, 0);
}

#[test]
fn host_remove_touches_only_that_host_and_full_remove_takes_all() {
    let env = env_with_fake_base("extra-remove");
    register(&env, "demo");
    register(&env, "other");
    let r1 = env.setup(&["--only", "agent"]);
    assert_eq!(r1.code, 0, "{} {}", r1.out, r1.err);
    let config_before = env
        .repo
        .git(&env.repo.repo, &["config", "--local", "--list"]);

    let dry = env.setup(&["--remove", "--host", "demo", "--dry-run"]);
    assert_eq!(dry.code, 0, "{} {}", dry.out, dry.err);
    assert_eq!(dry.json["mode"], "remove_dry_run");
    assert_eq!(step(&dry.json, "extra-hosts")["status"], "planned");
    assert_eq!(
        installed_count(&env, "demo"),
        1,
        "remove dry-run must not write"
    );

    let rm = env.setup(&["--remove", "--host", "demo"]);
    assert_eq!(rm.code, 0, "{} {}", rm.out, rm.err);
    assert_eq!(rm.json["steps"].as_array().unwrap().len(), 1, "{}", rm.json);
    assert_eq!(installed_count(&env, "demo"), 0);
    assert_eq!(installed_count(&env, "other"), 1, "other host untouched");
    let last = base_calls(&env).pop().unwrap();
    assert_eq!(last["op"], "remove");
    assert_eq!(last["hosts"], serde_json::json!(["demo"]));
    // 用户登记、仓库插件、中心都还在（配置一字不差）。
    let config_after = env
        .repo
        .git(&env.repo.repo, &["config", "--local", "--list"]);
    assert_eq!(config_before, config_after);
    assert!(env.repo.data_dir().is_dir());
    let again = env.setup(&["--remove", "--host", "demo"]);
    assert_eq!(again.json["changed"], false, "{}", again.json);

    // 整套 --remove 连同额外宿主一起撤，登记本身保留。
    let all = env.setup(&["--remove"]);
    assert_eq!(all.code, 0, "{} {}", all.out, all.err);
    assert_eq!(step(&all.json, "extra-hosts")["status"], "done");
    assert_eq!(installed_count(&env, "other"), 0);
    let kept = env.repo.git(
        &env.repo.repo,
        &["config", "--local", "aigit-agent.host.other.path"],
    );
    assert!(kept.ends_with("aigit-agent-other"), "{kept}");
}

#[test]
fn dir_connected_connects_new_dir_and_failure_alarms_until_rerun() {
    let env = env_with_fake_base("extra-connect");
    register(&env, "demo");
    let r1 = env.setup(&["--only", "agent"]);
    assert_eq!(r1.code, 0, "{} {}", r1.out, r1.err);

    let w1 = env.repo.connect("w1");
    wait_setup_events(&env);
    assert_eq!(
        installed_count(&env, "demo"),
        2,
        "new dir gets the extra host"
    );
    let last = base_calls(&env).pop().unwrap();
    assert_eq!(last["op"], "install");
    let dirs = last["dirs"].as_array().unwrap();
    assert_eq!(dirs.len(), 1, "only the new dir: {last}");
    assert_eq!(canon(Path::new(dirs[0].as_str().unwrap())), canon(&w1));

    set_flag(&env, "fail-demo", "adapter gone");
    let _w2 = env.repo.connect("w2");
    wait_setup_events(&env);
    let st = env.setup(&["status"]);
    let alarms = st.json["alarms"].as_array().unwrap();
    assert!(
        alarms
            .iter()
            .any(|a| a["host"] == "demo" && a["text"].as_str().unwrap().contains("adapter gone")),
        "{}",
        st.json
    );

    clear_flag(&env, "fail-demo");
    let global = env.setup(&["--global", "--host", "demo"]);
    assert_eq!(global.code, 0, "{}", global.out);
    let pending = env.setup(&["status"]);
    assert_eq!(pending.json["alarms"], st.json["alarms"]);
    let fix = env.setup(&[]);
    assert_eq!(fix.code, 0, "{} {}", fix.out, fix.err);
    assert_eq!(installed_count(&env, "demo"), 3);
    let st = env.setup(&["status"]);
    assert_eq!(
        st.json["alarms"].as_array().unwrap().len(),
        0,
        "{}",
        st.json
    );
}

fn canon_dirs(val: &Value, key: Option<&str>) -> Vec<String> {
    val.as_array()
        .unwrap()
        .iter()
        .map(|v| {
            let s = key.map_or_else(|| v.as_str(), |k| v[k].as_str()).unwrap();
            canon(Path::new(s))
        })
        .collect()
}

#[test]
fn worktree_invocation_covers_main_skips_deleted_and_keeps_bare() {
    let env = env_with_fake_base("extra-wt-dirs");
    env.repo.init_aigit();
    let (w1, w2) = (env.repo.connect("w1"), env.repo.connect("w2"));
    register(&env, "demo");

    // 主检出安装后删掉 w1，再从关联工作树 w2 跑 --check / --remove / 补装，始终覆盖主检出且跳过已删目录。
    assert_eq!(env.setup(&["--only", "agent"]).code, 0);
    assert_eq!(installed_count(&env, "demo"), 3);
    fs::remove_dir_all(&w1).unwrap();

    let want = vec![canon(&env.repo.repo), canon(&w2)];
    let chk_wt = env.setup_in(&w2, &["--check", "--host", "demo"]);
    assert_eq!(chk_wt.code, 0, "{} {}", chk_wt.out, chk_wt.err);
    assert_eq!(
        canon_dirs(&chk_wt.json["hosts"][0]["dirs"], Some("dir")),
        want
    );

    let rm_wt = env.setup_in(&w2, &["--remove", "--host", "demo"]);
    assert_eq!(rm_wt.code, 0, "{} {}", rm_wt.out, rm_wt.err);
    let rm_call = base_calls(&env).pop().unwrap();
    assert_eq!(canon_dirs(&rm_call["dirs"], None), want, "{rm_call}");
    let chk_main = env.setup(&["--check", "--host", "demo"]);
    assert_ne!(chk_main.code, 0, "main must be removed: {}", chk_main.out);
    assert_eq!(
        chk_main.json["hosts"][0]["missing_dirs"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(env.setup_in(&w2, &["--host", "demo"]).code, 0);
    assert_eq!(env.setup(&["--check", "--host", "demo"]).code, 0);

    // 纯裸仓无工作目录：预演跳过且不调用底座。
    let bare = env.repo.root.join("bare.git");
    let (repo_s, bare_s) = (env.repo.repo.to_str().unwrap(), bare.to_str().unwrap());
    env.repo
        .git(&env.repo.root, &["clone", "--bare", "-q", repo_s, bare_s]);
    env.repo.git(
        &bare,
        &[
            "config",
            "--local",
            "aigit-agent.host.demo.path",
            "/abs/demo",
        ],
    );
    let before = base_calls(&env).len();
    let bare_dry = env.setup_in(&bare, &["--dry-run", "--host", "demo"]);
    assert_eq!(bare_dry.code, 0, "{} {}", bare_dry.out, bare_dry.err);
    assert_eq!(step(&bare_dry.json, "extra-hosts")["status"], "skip");
    let bare_check = env.setup_in(&bare, &["--check", "--host", "demo"]);
    assert_eq!(bare_check.code, 0, "{}", bare_check.out);
    assert_eq!(bare_check.json["hosts"], serde_json::json!([]));
    assert_eq!(
        bare_check.json["host_summary"]["connected"],
        serde_json::json!([])
    );
    assert!(
        bare_check.json["notices"][0]
            .as_str()
            .unwrap()
            .contains("没有工作目录")
    );
    assert_eq!(base_calls(&env).len(), before);
    let global = env.setup_in(&bare, &["--check", "--global", "--host", "demo"]);
    assert_eq!(global.code, 0, "{}", global.out);
    let calls = base_calls(&env);
    assert_eq!(calls.len(), before + 1);
    assert_eq!(calls[before]["scope"], "global");
    assert_eq!(calls[before]["dirs"], serde_json::json!([]));
    assert_eq!(calls[before]["hosts"], serde_json::json!(["demo"]));
    let preview = env.setup_in(&bare, &["--dry-run", "--global", "--host", "demo"]);
    assert_eq!(preview.code, 0, "{}", preview.out);
    let preview_step = step(&preview.json, "extra-hosts");
    assert_eq!(preview_step["status"], "planned");
    assert!(
        preview_step["note"]
            .as_str()
            .unwrap()
            .contains("没有工作目录")
    );
    assert!(!preview.out.contains("0/0"));
}

#[test]
fn mixed_registrations_keep_global_only_out_of_project_batches() {
    let env = env_with_fake_base("extra-mixed-scopes");
    register(&env, "codex");
    register(&env, "demo");
    let installed = env.setup(&["--only", "agent"]);
    assert_eq!(installed.code, 0, "{}", installed.out);
    assert_eq!(
        installed.json["host_summary"]["needs_global"],
        serde_json::json!(["codex"])
    );
    let wt = env.repo.connect("new-worktree");
    wait_setup_events(&env);
    assert_eq!(installed_count(&env, "demo"), 2);
    let connected = base_calls(&env).pop().unwrap();
    assert_eq!(connected["dirs"], serde_json::json!([wt]));
    for args in [
        &["--dry-run"][..],
        &["--check"],
        &["--remove", "--dry-run"],
        &["--remove"],
    ] {
        let out = env.setup(args);
        assert_eq!(out.code, 0, "{args:?}: {}", out.out);
    }
    let calls = base_calls(&env);
    let mut project_ops = Vec::new();
    let mut probes = 0;
    for call in &calls {
        if call["scope"] == "global" {
            assert_eq!(call["hosts"], serde_json::json!(["codex"]));
            assert_eq!(call["op"], "check");
            probes += 1;
        } else {
            assert_eq!(call["hosts"], serde_json::json!(["demo"]));
            project_ops.push(call["op"].as_str().unwrap());
        }
    }
    assert_eq!(probes, 3, "{calls:?}");
    assert_eq!(
        project_ops,
        [
            "install",
            "install",
            "plan",
            "check",
            "remove_plan",
            "remove"
        ]
    );
    assert_eq!(installed_count(&env, "demo"), 0);
    assert_eq!(installed_count(&env, "codex"), 0);
}

#[test]
fn invalid_host_ids_never_suggest_impossible_host_command_and_dsh_is_external() {
    let env = env_with_fake_base("extra-bad-id-hints");
    register(&env, "Demo");
    register(&env, "dsh");
    set_flag(&env, "fail-Demo", "宿主名 Demo 无效");

    for (args, expect_cmd) in [
        (&["--only", "agent", "--dry-run"][..], "aigit setup"),
        (&["--only", "agent"][..], "aigit setup"),
        (&["--remove", "--dry-run"][..], "aigit setup --remove"),
    ] {
        let r = env.setup(args);
        assert_ne!(r.code, 0, "{args:?}: {}", r.out);
        let hint = r.json["hint"].as_str().unwrap();
        assert!(!hint.contains("--host"), "{args:?} bad hint: {hint}");
        assert!(hint.contains(expect_cmd), "{args:?} hint: {hint}");
    }
    let chk_bad = env.setup(&["--check"]);
    assert_ne!(chk_bad.code, 0, "{}", chk_bad.out);
    let hosts = chk_bad.json["hosts"].as_array().unwrap();
    let demo = hosts
        .iter()
        .find(|host| host["name"] == "Demo" && host["external"] == true)
        .unwrap();
    let hint = demo["hint"].as_str().unwrap();
    assert!(!hint.contains("--host"), "invalid id hint: {hint}");
    assert!(hint.contains("aigit setup"), "invalid id hint: {hint}");
    let dsh = hosts
        .iter()
        .find(|host| host["name"] == "dsh" && host["external"] == true)
        .unwrap_or_else(|| panic!("dsh must be reported as an external host: {}", chk_bad.json));
    assert_eq!(dsh["supports_project"], false, "{dsh}");
}
