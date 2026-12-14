//! 多工作目录规模与性能回归测试：
//! - 每个阶段内，同一家宿主对所有目录一致的查询（程序探测、插件包、全局配置/列表）只做一次；
//! - `--check` 与幂等重跑 `setup` 不起任何写子进程，未改动的目录不起写子进程；
//! - 逐目录检查并发执行且严格保持输出顺序（JSON 与文本）；
//! - 含 `settings.local.json` 的目录必须单查复核，不被缓存误判；
//! - 默认级覆盖 N=10，全量级（`AIGIT_TEST_LONG=1`）覆盖 N=80 基准与加速验收。

mod common;

use aigit_plugin_kit::testing::{expensive, wait_for_ok};
use common::{Env, copy_tree};
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

fn count_lines(path: &Path) -> usize {
    fs::read_to_string(path)
        .map(|s| s.lines().filter(|l| !l.trim().is_empty()).count())
        .unwrap_or(0)
}

fn read_lines(path: &Path) -> Vec<String> {
    fs::read_to_string(path)
        .map(|s| {
            s.lines()
                .filter(|l| !l.trim().is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn clear_logs(paths: &[&Path]) {
    for p in paths {
        let _ = fs::remove_file(p);
    }
}

/// 检查只查一次。幂等安装的预演和执行分别查一次，两个阶段都只读。
fn check_claude_lists(log: &Path, expected: usize) {
    let calls = read_lines(log);
    assert_eq!(calls.len(), expected, "{calls:?}");
    assert!(
        calls
            .iter()
            .all(|line| line.ends_with("|plugin list --json")),
        "{calls:?}"
    );
}

/// 在底座入口记下各批请求，保留适配器登记路径和实际执行程序的一致性校验。
fn log_host_batches(env: &Env) -> PathBuf {
    env.repo.link_bin(env.real_bin("aigit-agent"), "real-agent");
    env.remove_bin("aigit-agent");
    env.write_bin(
        "aigit-agent",
        r#"#!/bin/sh
set -eu
real="$HOME/bin/real-agent"
if [ "$*" = "host setup" ]; then
  request=$(cat)
  printf '%s\n' "$request" >> "$HOME/batches.log"
  printf '%s' "$request" | "$real" "$@"
else
  exec "$real" "$@"
fi
"#,
    );
    env.repo.root.join("batches.log")
}

/// 未登记的 Codex 和 DSH 对所有工作树共用一次全局预演，原生 CLI 零调用。
fn check_global_probe(env: &Env, batches: &Path, dirs: &[PathBuf]) {
    let calls: Vec<Value> = read_lines(batches)
        .iter()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|req| {
            req["hosts"]
                .as_array()
                .unwrap()
                .iter()
                .any(|id| id == "codex" || id == "dsh")
        })
        .collect();
    assert_eq!(calls.len(), 1, "{calls:?}");
    let call = &calls[0];
    assert_eq!(call["hosts"], serde_json::json!(["codex", "dsh"]));
    assert_eq!(call["scope"], "global");
    assert_eq!(call["op"], "plan");
    assert_eq!(call["dirs"], serde_json::json!(dirs));
    assert_eq!(
        call["candidates"],
        serde_json::json!({
            "codex": env.repo.bin_dir.join("aigit-agent-codex"),
            "dsh": env.repo.bin_dir.join("aigit-agent-dsh")
        })
    );
    assert!(!env.repo.root.join("codex.log").exists());
    assert_eq!(count_lines(&env.repo.root.join("dsh.log")), 0);
    assert_eq!(
        fs::read_dir(env.repo.root.join(".codex")).unwrap().count(),
        0
    );
}

/// `claude` 维护 `$CLAUDE_CONFIG_DIR/plugins/installed_plugins.list`，
/// 并在 `plugin list --json` 里一次返回所有已登记项目；`agy`、`dsh` 各自记日志。
fn write_realistic_fake_hosts(env: &Env, claude_log: &Path, agy_log: &Path, dsh_log: &Path) {
    let claude = format!(
        r#"#!/bin/sh
set -eu
echo "$PWD|$*" >> "{log}"
cfg="${{CLAUDE_CONFIG_DIR:-$HOME/.claude}}"
reg="$cfg/plugins/installed_plugins.list"
sub1="${{1:-}}"
sub2="${{2:-}}"
if [ "$sub1" = "plugin" ] && [ "$sub2" = "list" ]; then
  enabled="false"
  if [ -f ".claude/settings.json" ] && grep -q 'aigit-agent@aigit' ".claude/settings.json"; then
    enabled="true"
  fi
  if [ -f ".claude/settings.local.json" ] && grep -q 'false' ".claude/settings.local.json"; then
    enabled="false"
  fi
  entries=""
  if [ -f "$reg" ]; then
    while IFS= read -r p; do
      [ -z "$p" ] && continue
      item=$(printf '{{"id":"aigit-agent@aigit","scope":"project","enabled":%s,"projectPath":"%s"}}' "$enabled" "$p")
      if [ -n "$entries" ]; then entries="$entries,$item"; else entries="$item"; fi
    done < "$reg"
  fi
  printf '[%s]\n' "$entries"
  exit 0
fi
if [ "$sub1" = "plugin" ] && [ "$sub2" = "install" ]; then
  mkdir -p ".claude" "$cfg/plugins"
  printf '{{"enabledPlugins":{{"aigit-agent@aigit":true}}}}\n' > ".claude/settings.json"
  if [ ! -f "$reg" ] || ! grep -Fqx "$PWD" "$reg"; then
    printf '%s\n' "$PWD" >> "$reg"
  fi
  printf '{{"command":"install","outcome":"ok","scope":"project"}}\n'
  exit 0
fi
exit 1
"#,
        log = claude_log.display()
    );
    env.write_bin("claude", &claude);
    env.write_bin(
        "agy",
        &format!(
            "#!/bin/sh\nset -eu\necho \"$PWD|$*\" >> \"{}\"\nprintf '[]\\n'\n",
            agy_log.display()
        ),
    );
    env.write_bin(
        "dsh",
        &format!(
            "#!/bin/sh\nset -eu\necho \"$PWD|$*\" >> \"{}\"\nexit 0\n",
            dsh_log.display()
        ),
    );
}

/// 写只检查当前 `$PWD` 的单目录假 `claude`（最坏回退场景，可选每调用延迟毫秒）。
fn write_per_dir_fake_claude(env: &Env, claude_log: &Path, delay_ms: u64) {
    let sleep_cmd = if delay_ms > 0 {
        format!("sleep {:.3}", delay_ms as f64 / 1000.0)
    } else {
        ":".to_string()
    };
    let script = format!(
        r#"#!/bin/sh
set -eu
{sleep}
echo "$PWD|$*" >> "{log}"
sub1="${{1:-}}"
sub2="${{2:-}}"
if [ "$sub1" = "plugin" ] && [ "$sub2" = "list" ]; then
  if [ -f ".claude/settings.local.json" ] && grep -q 'false' ".claude/settings.local.json"; then
    printf '[{{"id":"aigit-agent@aigit","scope":"project","enabled":false,"projectPath":"%s"}}]\n' "$PWD"
  elif [ -f ".claude/settings.json" ]; then
    printf '[{{"id":"aigit-agent@aigit","scope":"project","enabled":true,"projectPath":"%s"}}]\n' "$PWD"
  else
    printf '[]\n'
  fi
  exit 0
fi
if [ "$sub1" = "plugin" ] && [ "$sub2" = "install" ]; then
  mkdir -p ".claude"
  printf '{{"enabledPlugins":{{"aigit-agent@aigit":true}}}}\n' > ".claude/settings.json"
  printf '{{"outcome":"ok"}}\n'
  exit 0
fi
exit 1
"#,
        sleep = sleep_cmd,
        log = claude_log.display(),
    );
    env.write_bin("claude", &script);
}

/// 等后台 `plugin run` 把 `setup` 订阅的 `dir_connected` 事件全部送完，避免残留后台任务干扰后续计数。
fn settle_setup_events(env: &Env) {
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
    env.repo.settle();
}

/// 创建 N 个就绪的工作目录（含主仓库），并准备好全局宿主目录与项目级 hook。
fn prepare_n_ready_workdirs(env: &Env, n: usize, register_in_claude_list: bool) -> Vec<PathBuf> {
    env.copy_host_package("claude");
    env.copy_host_package("agy");
    env.fake_codex();
    env.copy_host_package("dsh");

    // 创建全局配置目录，模拟真实开发机上各宿主都曾初始化过（触发全局只读探测）。
    fs::create_dir_all(env.repo.root.join(".claude/plugins")).unwrap();
    fs::create_dir_all(env.repo.root.join(".gemini/config/plugins")).unwrap();
    fs::create_dir_all(env.repo.root.join(".codex")).unwrap();
    fs::create_dir_all(env.repo.root.join(".dsh/profiles/headless")).unwrap();
    fs::create_dir_all(env.repo.root.join(".dsh/profiles/web")).unwrap();

    let r0 = env.setup(&[]);
    assert_eq!(r0.code, 0, "initial setup failed: {} {}", r0.out, r0.err);

    let reg = env.repo.root.join(".claude/plugins/installed_plugins.list");
    let agy_pkg = env.repo.repo.join(".agents/plugins/aigit-agent");
    let mut dirs = vec![env.repo.repo.clone()];
    let mut reg_lines = String::new();
    for i in 1..n {
        let wt = env.repo.root.join(format!("wt-{i:03}"));
        let c = env.repo.aigit_raw(
            &env.repo.repo,
            &["connect", wt.to_str().unwrap()],
            &[("AIGIT_NO_RUNNER", "1")],
            None,
        );
        assert_eq!(
            c.code,
            0,
            "connect {} failed: {} {}",
            wt.display(),
            c.out,
            c.err
        );
        fs::create_dir_all(wt.join(".claude")).unwrap();
        fs::write(
            wt.join(".claude/settings.json"),
            r#"{"enabledPlugins":{"aigit-agent@aigit":true}}"#,
        )
        .unwrap();
        if register_in_claude_list {
            let canon = fs::canonicalize(&wt).unwrap();
            reg_lines.push_str(&format!("{}\n", canon.display()));
        }
        copy_tree(&agy_pkg, &wt.join(".agents/plugins/aigit-agent"));
        dirs.push(wt);
    }
    if register_in_claude_list && !reg_lines.is_empty() {
        let mut existing = fs::read_to_string(&reg).unwrap_or_default();
        existing.push_str(&reg_lines);
        fs::write(&reg, existing).unwrap();
    }
    settle_setup_events(env);
    dirs
}

fn dir_list(host_json: &Value) -> Vec<String> {
    host_json["dirs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["dir"].as_str().unwrap().to_string())
        .collect()
}

fn find_host<'a>(json: &'a Value, name: &str) -> &'a Value {
    json["hosts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|h| h["name"] == name)
        .unwrap_or_else(|| panic!("missing host {name}: {json}"))
}

#[test]
fn multi_workdir_check_and_rerun_deduplicate_host_probes_and_preserve_order() {
    let env = Env::new("scale-10-realistic");
    let claude_log = env.repo.root.join("claude.log");
    let agy_log = env.repo.root.join("agy.log");
    let batches = log_host_batches(&env);
    let dsh_log = env.repo.root.join("dsh.log");
    write_realistic_fake_hosts(&env, &claude_log, &agy_log, &dsh_log);

    let dirs = prepare_n_ready_workdirs(&env, 10, true);
    let logs = [
        claude_log.as_path(),
        agy_log.as_path(),
        batches.as_path(),
        dsh_log.as_path(),
    ];

    // 1. `--check`：每家宿主全局查询只跑 1 次，0 写子进程，顺序严格匹配 dirs。
    clear_logs(&logs);
    let chk = env.setup(&["--check"]);
    assert_eq!(chk.code, 0, "{} {}", chk.out, chk.err);
    assert_eq!(chk.json["ok"], true);
    check_claude_lists(&claude_log, 1);
    assert_eq!(count_lines(&agy_log), 1, "{:?}", read_lines(&agy_log));
    check_global_probe(&env, &batches, &dirs);
    assert_eq!(count_lines(&dsh_log), 0, "{:?}", read_lines(&dsh_log));

    let expected_dirs: Vec<String> = dirs.iter().map(|d| d.display().to_string()).collect();
    assert_eq!(chk.json["hosts"].as_array().unwrap().len(), 4);
    for id in ["claude", "agy", "codex", "dsh"] {
        let host = find_host(&chk.json, id);
        assert_eq!(dir_list(host), expected_dirs);
        assert_eq!(host["external"], true, "{host}");
        assert_eq!(host["ok"], true, "{host}");
        let project = matches!(id, "claude" | "agy");
        assert_eq!(host["supports_project"], project, "{host}");
        assert_eq!(host["installed"], project, "{host}");
        if project {
            assert_eq!(host["active_scopes"], serde_json::json!(["project"]));
        } else {
            assert!(host.get("active_scopes").is_none(), "{host}");
        }
    }
    assert_eq!(
        chk.json["host_summary"]["connected"],
        serde_json::json!(["agy", "claude"])
    );
    assert_eq!(
        chk.json["host_summary"]["needs_global"],
        serde_json::json!(["codex", "dsh"])
    );

    // 2. 幂等重跑 `aigit setup`：Claude 与 agy 的预演和执行各查 1 次，0 写子进程，changed == false。
    clear_logs(&logs);
    let rerun = env.setup(&[]);
    assert_eq!(rerun.code, 0, "{} {}", rerun.out, rerun.err);
    assert_eq!(rerun.json["changed"], false);
    check_claude_lists(&claude_log, 2);
    assert_eq!(count_lines(&agy_log), 2, "{:?}", read_lines(&agy_log));
    check_global_probe(&env, &batches, &dirs);
    assert_eq!(count_lines(&dsh_log), 0);

    // 3. 删掉 2 个目录的 hook：`--check` 仍只查 1 次并精准列出 2 个缺失目录；
    //    重跑 `setup` 只对那 2 个目录调 `claude plugin install`，其余 8 个目录不起写子进程。
    for idx in [3, 7] {
        fs::remove_dir_all(dirs[idx].join(".claude")).unwrap();
        fs::remove_dir_all(dirs[idx].join(".agents")).unwrap();
    }
    clear_logs(&logs);
    let chk_bad = env.setup(&["--check"]);
    assert_eq!(chk_bad.code, 1, "{}", chk_bad.out);
    check_global_probe(&env, &batches, &dirs);
    check_claude_lists(&claude_log, 1);
    assert_eq!(count_lines(&agy_log), 1, "{:?}", read_lines(&agy_log));
    let expected_missing = vec![dirs[3].display().to_string(), dirs[7].display().to_string()];
    assert_eq!(
        find_host(&chk_bad.json, "claude")["missing_dirs"],
        serde_json::json!(expected_missing)
    );
    assert_eq!(
        find_host(&chk_bad.json, "agy")["missing_dirs"],
        serde_json::json!(expected_missing)
    );

    clear_logs(&logs);
    let repair = env.setup(&[]);
    assert_eq!(repair.code, 0, "{} {}", repair.out, repair.err);
    assert_eq!(repair.json["changed"], true);
    check_global_probe(&env, &batches, &dirs);
    let claude_calls = read_lines(&claude_log);
    let install_calls: Vec<&String> = claude_calls
        .iter()
        .filter(|l| l.contains("|plugin install "))
        .collect();
    assert_eq!(
        install_calls.len(),
        2,
        "only the 2 missing dirs may spawn claude install: {claude_calls:?}"
    );
    assert_eq!(
        repair.json["host_summary"]["connected"],
        serde_json::json!(["agy", "claude"]),
        "host_summary must refresh touched dirs: {}",
        repair.out
    );
}

#[test]
fn per_dir_claude_fallback_and_local_override_stay_accurate() {
    let env = Env::new("scale-10-per-dir");
    let claude_log = env.repo.root.join("claude.log");
    let agy_log = env.repo.root.join("agy.log");
    let batches = log_host_batches(&env);
    let dsh_log = env.repo.root.join("dsh.log");
    write_realistic_fake_hosts(&env, &claude_log, &agy_log, &dsh_log);

    // 换成只检查 $PWD 的单目录假 claude。
    write_per_dir_fake_claude(&env, &claude_log, 0);
    let dirs = prepare_n_ready_workdirs(&env, 10, false);

    // 1. 单目录假 claude：10 个目录查 10 次（不再是改前的 20 次），agy/codex 各 1 次，顺序一致。
    clear_logs(&[&claude_log, &agy_log, &batches]);
    let chk = env.setup(&["--check"]);
    assert_eq!(chk.code, 0, "{} {}", chk.out, chk.err);
    assert_eq!(
        count_lines(&claude_log),
        10,
        "{:?}",
        read_lines(&claude_log)
    );
    assert_eq!(count_lines(&agy_log), 1);
    check_global_probe(&env, &batches, &dirs);
    let expected_dirs: Vec<String> = dirs.iter().map(|d| d.display().to_string()).collect();
    assert_eq!(dir_list(find_host(&chk.json, "claude")), expected_dirs);

    // 2. 在 realistic 模式下，若某个目录有 `.claude/settings.local.json` 禁用插件，
    //    必须对该目录单查复核，绝不能被首次全局列表缓存误判为已启用。
    write_realistic_fake_hosts(&env, &claude_log, &agy_log, &dsh_log);
    let reg = env.repo.root.join(".claude/plugins/installed_plugins.list");
    let mut all_reg = String::new();
    for d in &dirs {
        all_reg.push_str(&format!("{}\n", fs::canonicalize(d).unwrap().display()));
    }
    fs::write(&reg, all_reg).unwrap();
    fs::write(
        dirs[4].join(".claude/settings.local.json"),
        r#"{"enabledPlugins":{"aigit-agent@aigit":false}}"#,
    )
    .unwrap();

    clear_logs(&[&claude_log, &batches]);
    let chk_override = env.setup(&["--check"]);
    check_global_probe(&env, &batches, &dirs);
    assert_eq!(
        chk_override.code, 1,
        "local override disabling plugin must fail check: {}",
        chk_override.out
    );
    assert_eq!(
        find_host(&chk_override.json, "claude")["missing_dirs"],
        serde_json::json!([dirs[4].display().to_string()])
    );
    assert_eq!(
        count_lines(&claude_log),
        2,
        "1 global probe + 1 targeted recheck for dir with settings.local.json: {:?}",
        read_lines(&claude_log)
    );
}

#[test]
fn eighty_workdirs_check_and_rerun_scale() {
    if !expensive() {
        return;
    }
    let env = Env::new("scale-80-realistic");
    let claude_log = env.repo.root.join("claude.log");
    let agy_log = env.repo.root.join("agy.log");
    let batches = log_host_batches(&env);
    let dsh_log = env.repo.root.join("dsh.log");
    write_realistic_fake_hosts(&env, &claude_log, &agy_log, &dsh_log);

    let dirs = prepare_n_ready_workdirs(&env, 80, true);
    let logs = [
        claude_log.as_path(),
        agy_log.as_path(),
        batches.as_path(),
        dsh_log.as_path(),
    ];

    clear_logs(&logs);
    let t0 = Instant::now();
    let chk = env.setup(&["--check"]);
    let check_ms = t0.elapsed().as_millis();
    assert_eq!(chk.code, 0, "{} {}", chk.out, chk.err);
    check_claude_lists(&claude_log, 1);
    assert_eq!(count_lines(&agy_log), 1);
    check_global_probe(&env, &batches, &dirs);
    assert_eq!(count_lines(&dsh_log), 0);
    let expected_dirs: Vec<String> = dirs.iter().map(|d| d.display().to_string()).collect();
    assert_eq!(dir_list(find_host(&chk.json, "claude")), expected_dirs);
    assert_eq!(dir_list(find_host(&chk.json, "agy")), expected_dirs);

    clear_logs(&logs);
    let t1 = Instant::now();
    let rerun = env.setup(&[]);
    let rerun_ms = t1.elapsed().as_millis();
    assert_eq!(rerun.code, 0, "{} {}", rerun.out, rerun.err);
    assert_eq!(rerun.json["changed"], false);
    check_claude_lists(&claude_log, 2);
    assert_eq!(count_lines(&agy_log), 2);
    check_global_probe(&env, &batches, &dirs);
    assert_eq!(count_lines(&dsh_log), 0);

    eprintln!("[scale-80-realistic] --check={check_ms}ms rerun={rerun_ms}ms");
}

#[test]
fn eighty_workdirs_per_dir_claude_fallback_runs_in_parallel() {
    if !expensive() {
        return;
    }
    let env = Env::new("scale-80-per-dir");
    let claude_log = env.repo.root.join("claude.log");
    let agy_log = env.repo.root.join("agy.log");
    let batches = log_host_batches(&env);
    let dsh_log = env.repo.root.join("dsh.log");
    write_realistic_fake_hosts(&env, &claude_log, &agy_log, &dsh_log);
    write_per_dir_fake_claude(&env, &claude_log, 20);

    let dirs = prepare_n_ready_workdirs(&env, 80, false);
    clear_logs(&[&claude_log, &agy_log, &batches]);

    let t0 = Instant::now();
    let chk = env.setup(&["--check"]);
    let check_ms = t0.elapsed().as_millis();
    assert_eq!(chk.code, 0, "{} {}", chk.out, chk.err);
    assert_eq!(count_lines(&claude_log), 80);
    assert_eq!(count_lines(&agy_log), 1);
    check_global_probe(&env, &batches, &dirs);
    let expected_dirs: Vec<String> = dirs.iter().map(|d| d.display().to_string()).collect();
    assert_eq!(dir_list(find_host(&chk.json, "claude")), expected_dirs);

    eprintln!("[scale-80-per-dir 20ms/call] --check={check_ms}ms (serial baseline >= 3200ms)");
    // 改前串行 160 次 × 20ms >= 3200ms；改后 8 线程并发 80 次理论上 ~200-400ms，留足负载余量判 < 2500ms。
    assert!(
        check_ms < 2500,
        "parallel 80-dir check took too long ({check_ms}ms)"
    );
}
