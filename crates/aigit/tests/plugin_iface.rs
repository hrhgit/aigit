//! Plugin interface chain: `aigit plugin add|remove`, parallel `aigit status`
//! plugin alarm aggregation, timeouts, error reporting, and recursion guard.
mod common;
use common::*;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

fn quiet_lab(name: &str) -> Lab {
    let mut lab = Lab::new(name);
    lab.env
        .push(("AIGIT_NO_RUNNER".to_string(), "1".to_string()));
    lab
}

fn config_all(lab: &Lab, key: &str) -> Vec<String> {
    let (code, out) = lab.git_code(&lab.repo(), &["config", "--local", "--get-all", key]);
    if code != 0 {
        return vec![];
    }
    out.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect()
}

fn plugin_row<'a>(status: &'a Value, name: &str) -> &'a Value {
    status["plugins"]
        .as_array()
        .expect("plugins array")
        .iter()
        .find(|p| p["name"] == name)
        .unwrap_or_else(|| panic!("missing plugin {name} in {status}"))
}

#[test]
fn plugin_add_and_remove_are_idempotent_with_fixed_json() {
    let lab = quiet_lab("plugin-add-remove");
    let repo = lab.repo();

    // Missing point flag is rejected with usage error.
    let bad = lab.run(&repo, &["plugin", "add", "alpha"], &[], None);
    assert_ne!(bad.code, 0, "{}", bad.out);
    assert_eq!(bad.json["ok"], false, "{}", bad.out);
    assert_eq!(bad.json["error"], "usage", "{}", bad.out);

    // Invalid plugin name is rejected.
    let bad = lab.run(
        &repo,
        &["plugin", "add", "bad/name", "--on-event"],
        &[],
        None,
    );
    assert_ne!(bad.code, 0, "{}", bad.out);
    assert_eq!(bad.json["error"], "usage", "{}", bad.out);

    // Add to on-event is idempotent.
    let r1 = lab.ok(&repo, &["plugin", "add", "alpha", "--on-event"]);
    assert_eq!(r1["ok"], true, "{r1}");
    assert_eq!(r1["name"], "alpha", "{r1}");
    assert_eq!(r1["installed"], true, "{r1}");
    assert_eq!(r1["changed"], true, "{r1}");
    assert_eq!(r1["points"], json!(["on-event"]), "{r1}");
    assert_eq!(config_all(&lab, "aigit.onEvent"), ["alpha"]);
    assert!(config_all(&lab, "aigit.preLand").is_empty());

    let r2 = lab.ok(&repo, &["plugin", "add", "alpha", "--on-event"]);
    assert_eq!(r2["ok"], true, "{r2}");
    assert_eq!(r2["installed"], true, "{r2}");
    assert_eq!(r2["changed"], false, "{r2}");
    assert_eq!(config_all(&lab, "aigit.onEvent"), ["alpha"]);

    // Add to pre-land, then both (second call is a no-op).
    let r3 = lab.ok(&repo, &["plugin", "add", "alpha", "--pre-land"]);
    assert_eq!(r3["installed"], true, "{r3}");
    assert_eq!(r3["changed"], true, "{r3}");
    assert_eq!(r3["points"], json!(["pre-land"]), "{r3}");
    assert_eq!(config_all(&lab, "aigit.preLand"), ["alpha"]);

    let r4 = lab.ok(
        &repo,
        &["plugin", "add", "alpha", "--on-event", "--pre-land"],
    );
    assert_eq!(r4["changed"], false, "{r4}");

    // Dotted names do not collide with regex wildcard when removing.
    lab.ok(&repo, &["plugin", "add", "v1.2", "--on-event"]);
    lab.ok(&repo, &["plugin", "add", "v1x2", "--on-event"]);
    let rm_dot = lab.ok(&repo, &["plugin", "remove", "v1.2", "--on-event"]);
    assert_eq!(rm_dot["installed"], false, "{rm_dot}");
    assert_eq!(rm_dot["changed"], true, "{rm_dot}");
    assert_eq!(config_all(&lab, "aigit.onEvent"), ["alpha", "v1x2"]);

    // Remove from one point leaves the other point intact.
    let rm_one = lab.ok(&repo, &["plugin", "remove", "alpha", "--on-event"]);
    assert_eq!(rm_one["ok"], true, "{rm_one}");
    assert_eq!(rm_one["installed"], false, "{rm_one}");
    assert_eq!(rm_one["changed"], true, "{rm_one}");
    assert_eq!(config_all(&lab, "aigit.onEvent"), ["v1x2"]);
    assert_eq!(config_all(&lab, "aigit.preLand"), ["alpha"]);

    // Remove without point flags clears all remaining points; repeating does not error.
    let rm_all = lab.ok(&repo, &["plugin", "remove", "alpha"]);
    assert_eq!(rm_all["installed"], false, "{rm_all}");
    assert_eq!(rm_all["changed"], true, "{rm_all}");
    assert!(config_all(&lab, "aigit.preLand").is_empty());

    let rm_again = lab.ok(&repo, &["plugin", "remove", "alpha"]);
    assert_eq!(rm_again["ok"], true, "{rm_again}");
    assert_eq!(rm_again["installed"], false, "{rm_again}");
    assert_eq!(rm_again["changed"], false, "{rm_again}");

    let rm_never = lab.ok(&repo, &["plugin", "remove", "never"]);
    assert_eq!(rm_never["ok"], true, "{rm_never}");
    assert_eq!(rm_never["installed"], false, "{rm_never}");
    assert_eq!(rm_never["changed"], false, "{rm_never}");
}

#[test]
fn status_aggregates_alarm_missing_timeout_and_bad_json_plugins() {
    let lab = quiet_lab("status-aggregate");
    let repo = lab.repo();
    let dir = lab.connect("a");
    lab.git(&repo, &["config", "aigit.pluginStatusTimeout", "1"]);

    // 1. Plugin with alarms and held messages (registered on both points -> queried once).
    lab.plugin(
        "alarmed",
        r#"
if [ "$1" = "status" ]; then
  printf '%s\n' '{"ok":true,"alarms":[{"kind":"failing","text":"主干测试失败","since":100},{"kind":"stale","text":"需要处理","since":200}],"held":[{"dir":"/tmp/a","key":"k","todo":true,"paths":["f.txt"],"text":"请修","reason":"waiting","since":150}]}'
  exit 0
fi
exit 0
"#,
    );
    // 2. Timeout plugin.
    lab.plugin(
        "slow",
        r#"
if [ "$1" = "status" ]; then
  sleep 15
  printf '%s\n' '{"ok":true,"alarms":[],"held":[]}'
  exit 0
fi
exit 0
"#,
    );
    // 3. Non-JSON plugin.
    lab.plugin(
        "garbled",
        r#"
if [ "$1" = "status" ]; then
  echo "not json at all"
  exit 0
fi
exit 0
"#,
    );
    // 4. Missing plugin (`ghost`) is registered without any executable on PATH.

    lab.ok(&repo, &["plugin", "add", "slow", "--pre-land", "--status"]);
    lab.ok(
        &repo,
        &[
            "plugin",
            "add",
            "alarmed",
            "--pre-land",
            "--on-event",
            "--status",
        ],
    );
    lab.ok(&repo, &["plugin", "add", "ghost", "--on-event", "--status"]);
    lab.ok(
        &repo,
        &["plugin", "add", "garbled", "--on-event", "--status"],
    );

    let st = lab.ok(&dir, &["status"]);
    let plugins = st["plugins"].as_array().expect("plugins array");
    let names: Vec<&str> = plugins
        .iter()
        .map(|p| p["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["slow", "alarmed", "ghost", "garbled"], "{st}");

    let alarmed = plugin_row(&st, "alarmed");
    assert_eq!(alarmed["ok"], true, "{alarmed}");
    assert!(alarmed["error"].is_null(), "{alarmed}");
    assert_eq!(alarmed["alarm_count"], 2, "{alarmed}");
    assert_eq!(alarmed["alarms"].as_array().unwrap().len(), 2, "{alarmed}");
    assert_eq!(alarmed["alarms"][0]["kind"], "failing", "{alarmed}");
    assert_eq!(alarmed["held_count"], 1, "{alarmed}");
    assert_eq!(alarmed["held"].as_array().unwrap().len(), 1, "{alarmed}");

    let ghost = plugin_row(&st, "ghost");
    assert_eq!(ghost["ok"], false, "{ghost}");
    assert!(
        ghost["error"].as_str().unwrap().contains("aigit-ghost"),
        "{ghost}"
    );
    assert_eq!(ghost["alarm_count"], 0, "{ghost}");
    assert_eq!(ghost["alarms"], json!([]), "{ghost}");
    assert_eq!(ghost["held_count"], 0, "{ghost}");
    assert_eq!(ghost["held"], json!([]), "{ghost}");

    let slow = plugin_row(&st, "slow");
    assert_eq!(slow["ok"], false, "{slow}");
    assert!(slow["error"].as_str().unwrap().contains("1 秒"), "{slow}");

    let garbled = plugin_row(&st, "garbled");
    assert_eq!(garbled["ok"], false, "{garbled}");
    assert!(
        garbled["error"].as_str().unwrap().contains("JSON"),
        "{garbled}"
    );

    // Human-readable output says the alarms themselves (the first line of
    // each, up to three a plugin), and the plugins that failed, at the end.
    let text = lab.text(&dir, &["status"]);
    assert!(text.contains("警报：\n"), "{text}");
    assert!(text.contains("  aigit-alarmed：主干测试失败\n"), "{text}");
    assert!(text.contains("  aigit-alarmed：需要处理"), "{text}");
    assert!(text.contains("aigit-ghost"), "{text}");
    assert!(text.contains("aigit-slow"), "{text}");
    assert!(text.contains("aigit-garbled"), "{text}");

    // `--no-plugins` skips plugin queries completely and finishes fast.
    let started = Instant::now();
    let fast = lab.ok(&dir, &["status", "--no-plugins"]);
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "skip took too long: {:?}",
        started.elapsed()
    );
    assert_eq!(fast["plugins"], json!([]), "{fast}");

    // When all registered plugins are healthy with zero alarms, human text stays quiet.
    for name in ["slow", "alarmed", "ghost", "garbled"] {
        lab.ok(&repo, &["plugin", "remove", name]);
    }
    lab.plugin(
        "quiet",
        r#"
if [ "$1" = "status" ]; then
  printf '%s\n' '{"ok":true,"alarms":[],"held":[]}'
  exit 0
fi
exit 0
"#,
    );
    lab.ok(&repo, &["plugin", "add", "quiet", "--on-event", "--status"]);
    let quiet_json = lab.ok(&dir, &["status"]);
    let q = plugin_row(&quiet_json, "quiet");
    assert_eq!(q["ok"], true, "{q}");
    assert_eq!(q["alarm_count"], 0, "{q}");
    assert_eq!(q["held_count"], 0, "{q}");
    let quiet_text = lab.text(&dir, &["status"]);
    assert!(!quiet_text.contains("警报："), "{quiet_text}");
    assert!(!quiet_text.contains("没能查插件"), "{quiet_text}");
}

#[test]
fn status_runs_plugins_in_parallel_and_measures_overhead() {
    let lab = quiet_lab("status-parallel-overhead");
    let repo = lab.repo();
    let dir = lab.connect("a");
    lab.git(&repo, &["config", "aigit.pluginStatusTimeout", "1"]);

    // Baseline: status with no plugins registered.
    let t0 = Instant::now();
    let base = lab.ok(&dir, &["status"]);
    let base_elapsed = t0.elapsed();
    assert_eq!(base["plugins"], json!([]));

    // Three fast plugins: measure overhead of parallel invocation.
    for name in ["fast1", "fast2", "fast3"] {
        lab.plugin(
            name,
            r#"
if [ "$1" = "status" ]; then
  printf '%s\n' '{"ok":true,"alarms":[],"held":[]}'
  exit 0
fi
exit 0
"#,
        );
        lab.ok(&repo, &["plugin", "add", name, "--on-event", "--status"]);
    }
    let t1 = Instant::now();
    let fast_st = lab.ok(&dir, &["status"]);
    let fast_elapsed = t1.elapsed();
    assert_eq!(fast_st["plugins"].as_array().unwrap().len(), 3);
    for name in ["fast1", "fast2", "fast3"] {
        assert_eq!(plugin_row(&fast_st, name)["ok"], true);
    }

    // Add three slow plugins (each sleeps 10s, timeout is 1s): because all plugins run
    // concurrently, total time is bounded by ~1 timeout window rather than 3x sequential.
    for name in ["slow1", "slow2", "slow3"] {
        lab.plugin(
            name,
            r#"
if [ "$1" = "status" ]; then
  sleep 10
  exit 0
fi
exit 0
"#,
        );
        lab.ok(&repo, &["plugin", "add", name, "--on-event", "--status"]);
    }
    let t2 = Instant::now();
    let mixed = lab.ok(&dir, &["status"]);
    let mixed_elapsed = t2.elapsed();
    eprintln!(
        "status overhead: baseline={:?}, 3-fast={:?}, 3-fast+3-timeout(1s)={:?}",
        base_elapsed, fast_elapsed, mixed_elapsed
    );
    assert!(
        mixed_elapsed < Duration::from_millis(2600),
        "3 concurrent 1s-timeout plugins should finish near 1s, took {:?}",
        mixed_elapsed
    );
    for name in ["fast1", "fast2", "fast3"] {
        assert_eq!(plugin_row(&mixed, name)["ok"], true, "{mixed}");
    }
    for name in ["slow1", "slow2", "slow3"] {
        assert_eq!(plugin_row(&mixed, name)["ok"], false, "{mixed}");
    }
}

#[test]
fn status_guards_against_recursive_plugin_status_calls() {
    let lab = quiet_lab("status-recursion");
    let repo = lab.repo();
    let dir = lab.connect("a");
    lab.git(&repo, &["config", "aigit.pluginStatusTimeout", "5"]);

    // Plugin whose `status --json` itself runs `$AIGIT_EXE status --json`.
    lab.plugin(
        "selfie",
        r#"
if [ "$1" = "status" ]; then
  "$AIGIT_EXE" status --json >/dev/null || exit 3
  printf '%s\n' '{"ok":true,"alarms":[],"held":[]}'
  exit 0
fi
exit 0
"#,
    );
    lab.ok(
        &repo,
        &["plugin", "add", "selfie", "--on-event", "--status"],
    );

    let started = Instant::now();
    let st = lab.ok(&dir, &["status"]);
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "recursive status guard should return promptly"
    );
    let selfie = plugin_row(&st, "selfie");
    assert_eq!(selfie["ok"], true, "{selfie}");
    assert_eq!(selfie["alarm_count"], 0, "{selfie}");
}

#[test]
fn default_plugin_status_timeout_tolerates_busy_startup_delay() {
    let lab = quiet_lab("status-default-timeout");
    let repo = lab.repo();
    let dir = lab.connect("a");

    // Simulate a millisecond plugin delayed 3s by OS process-spawn queueing on a busy machine
    // (exceeds the old 2s default, well within the 10s default).
    lab.plugin(
        "busy",
        r#"
if [ "$1" = "status" ]; then
  sleep 3
  printf '%s\n' '{"ok":true,"alarms":[],"held":[]}'
  exit 0
fi
exit 0
"#,
    );
    lab.ok(&repo, &["plugin", "add", "busy", "--status"]);

    let st = lab.ok(&dir, &["status"]);
    let busy = plugin_row(&st, "busy");
    assert_eq!(
        busy["ok"], true,
        "default timeout must not false-timeout on 3s startup delay: {busy}"
    );
    assert!(busy["error"].is_null(), "{busy}");

    // Explicit `aigit.pluginStatusTimeout` override still enforces a tighter limit.
    lab.git(&repo, &["config", "aigit.pluginStatusTimeout", "1"]);
    let tight = lab.ok(&dir, &["status"]);
    let busy_tight = plugin_row(&tight, "busy");
    assert_eq!(busy_tight["ok"], false, "{busy_tight}");
    assert!(
        busy_tight["error"].as_str().unwrap_or("").contains("1 秒"),
        "explicit 1s override must still time out: {busy_tight}"
    );
}
