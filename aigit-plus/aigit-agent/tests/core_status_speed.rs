//! `aigit-agent status` speed: stays well within `aigit.pluginStatusTimeout`
//! (default 2s) and does not scale linearly with the number of work directories
//! (`docs/plus/agent/README.md`).

mod common;

use common::{Scene, bin_dir, wait_for};
use serde_json::Value;
use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn run_agent_status(
    scene: &Scene,
    cwd: &Path,
    in_plugin_status: bool,
    trace_dir: Option<&Path>,
) -> (Value, Duration) {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_aigit-agent"));
    cmd.args(["status", "--json"])
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    scene.env(&mut cmd);
    cmd.env("AIGIT_DIR", scene.data());
    cmd.env("AIGIT_EXE", bin_dir().join("aigit"));
    if in_plugin_status {
        cmd.env("AIGIT_IN_PLUGIN_STATUS", "1");
    } else {
        cmd.env_remove("AIGIT_IN_PLUGIN_STATUS");
    }
    if let Some(trace) = trace_dir {
        fs::create_dir_all(trace).unwrap();
        cmd.env("GIT_TRACE2_EVENT", trace);
    }
    let started = Instant::now();
    let out = cmd.output().expect("run aigit-agent status");
    let elapsed = started.elapsed();
    assert!(
        out.status.success(),
        "status failed: stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let val: Value = serde_json::from_slice(&out.stdout).expect("status JSON");
    assert_eq!(val["ok"], true, "{val}");
    (val, elapsed)
}

fn git_commands(trace_dir: &Path) -> Vec<String> {
    let mut gits = Vec::new();
    for entry in fs::read_dir(trace_dir).unwrap().flatten() {
        for line in fs::read_to_string(entry.path()).unwrap_or_default().lines() {
            let Ok(event) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            if event["event"] != "start" {
                continue;
            }
            let Some(argv) = event["argv"].as_array() else {
                continue;
            };
            let mut words = argv.iter().skip(1).filter_map(Value::as_str);
            while let Some(word) = words.next() {
                if word == "-C" || word == "-c" {
                    words.next();
                } else if !word.starts_with('-') {
                    gits.push(word.to_string());
                    break;
                }
            }
        }
    }
    gits.sort();
    gits
}

#[test]
fn plugin_status_stays_fast_and_constant_work_across_15_stirred_workdirs() {
    let names: Vec<String> = (0..15).map(|i| format!("w{i}")).collect();
    let mut refs: Vec<&str> = names.iter().map(String::as_str).collect();
    refs.push("lander");
    let scene = Scene::new("status-15", &refs);
    scene.agent(&scene.repo, &["install", "--json"]);

    for (i, name) in names.iter().enumerate() {
        let sess = format!("s{i}");
        scene.session_start(name, &sess);
        scene.edit(name, &sess, &format!("file_{i}.txt"), &format!("val {i}\n"));
        scene.read_file(name, &sess, "f.txt");
    }

    // Advance main via `lander` so every workdir catches up and is marked `stirred`.
    scene.edit("lander", "sl", "g.txt", "landed from lander\n");
    assert!(scene.stop("lander", "sl", Some(0), false).is_null());
    wait_for("all 15 workdirs caught up", || {
        names.iter().all(|name| {
            fs::read_to_string(scene.dir(name).join("g.txt"))
                .ok()
                .as_deref()
                == Some("landed from lander\n")
        })
    });
    scene.aigit(&scene.repo, &["plugin", "run"]);
    wait_for("all 15 workdirs stirred", || {
        names
            .iter()
            .all(|name| scene.state(name)["inbox"]["stirred"].is_u64())
    });

    // Under `AIGIT_IN_PLUGIN_STATUS=1` (as invoked by `aigit status`), `aigit-agent
    // status --json` must not spawn per-directory `aigit status` or `git diff` work.
    let trace = scene.root.join("trace-plugin-status");
    let (val, elapsed) = run_agent_status(&scene, &scene.dir("w0"), true, Some(&trace));
    assert!(val["dirs"].as_array().unwrap().len() >= 15, "{val}");
    let gits = git_commands(&trace);
    assert!(
        gits.len() <= 1 && gits.iter().all(|g| g == "config"),
        "plugin status with 15 stirred workdirs must run O(1) git commands, got {gits:?}"
    );
    assert!(
        elapsed < Duration::from_secs(1),
        "plugin status with 15 stirred workdirs took {elapsed:?} (limit 1s)"
    );
}

#[test]
fn agent_status_caches_wrote_diffs_across_calls() {
    let scene = Scene::new("status-cache", &["a", "b", "c"]);
    for (name, file) in [("a", "a.txt"), ("b", "b.txt"), ("c", "c.txt")] {
        scene.edit(name, name, file, &format!("content {name}\n"));
    }

    // First call populates the immutable `(base, commit)` diff cache.
    let t1 = scene.root.join("trace-cold");
    let (first, _) = run_agent_status(&scene, &scene.dir("a"), false, Some(&t1));
    let gits_cold = git_commands(&t1);
    assert!(
        gits_cold.iter().filter(|g| g.as_str() == "diff").count() == 3,
        "cold status should diff 3 active changes: {gits_cold:?}"
    );

    // Second call with unchanged versions must reuse the cache (zero `git diff`).
    let t2 = scene.root.join("trace-warm");
    let (second, elapsed_warm) = run_agent_status(&scene, &scene.dir("a"), false, Some(&t2));
    assert_eq!(first["dirs"], second["dirs"]);
    let gits_warm = git_commands(&t2);
    assert!(
        !gits_warm.iter().any(|g| g == "diff"),
        "warm status should reuse wrote cache with zero git diff, got {gits_warm:?}"
    );
    assert!(
        elapsed_warm < Duration::from_secs(1),
        "warm status took {elapsed_warm:?}"
    );
}
