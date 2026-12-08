//! Cross-directory `status` alarm attribution and current-directory-first
//! ordering (followups #101).

mod common;

use common::Scene;
use serde_json::Value;
use std::fs;
use std::process::Command;

/// Followups #101: top-level `alarms` returned by `aigit-agent status --json`
/// (and displayed by `aigit status`) label which directory each alarm belongs to
/// and list the current directory's alarms first, while keeping `dirs[i].alarms` clean.
#[test]
fn followups_101_status_top_level_alarms_label_directory_and_prioritize_current_dir() {
    let scene = Scene::new("f101-status-dir", &["a", "b"]);
    scene.agent(&scene.repo, &["install", "--json"]);
    scene.session_start("a", "sa");
    scene.session_start("b", "sb");

    // Leave `b` with unlanded work and end its session -> `session_ended` alarm in `b`.
    scene.edit("b", "sb", "g.txt", "unlanded in b\n");
    scene.session_end("b", "sb");

    // Query `aigit-agent status --json` from `a` with `AIGIT_IN_PLUGIN_STATUS=1`.
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_aigit-agent"));
    cmd.current_dir(scene.dir("a"))
        .args(["status", "--json"])
        .env("AIGIT_IN_PLUGIN_STATUS", "1");
    scene.env(&mut cmd);
    let out = cmd.output().unwrap();
    assert!(out.status.success(), "{out:?}");
    let val: Value = serde_json::from_slice(&out.stdout).unwrap();
    let top_alarms = val["alarms"].as_array().unwrap();
    assert_eq!(top_alarms.len(), 1, "{val}");
    let top_text = top_alarms[0]["text"].as_str().unwrap();
    assert!(
        top_text.contains("目录 b："),
        "#101: top-level alarm text must identify directory b: {top_text}"
    );

    // Per-directory `dirs` entry for `b` keeps clean text without duplicate prefix.
    let b_canon = fs::canonicalize(scene.dir("b")).unwrap();
    let b_dir = val["dirs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| {
            d["dir"]
                .as_str()
                .and_then(|p| fs::canonicalize(p).ok())
                .as_deref()
                == Some(b_canon.as_path())
        })
        .unwrap();
    assert!(
        !b_dir["alarms"][0]["text"]
            .as_str()
            .unwrap()
            .starts_with("目录 b："),
        "#101: dirs[i].alarms should stay clean without redundant prefix: {b_dir}"
    );

    // Running real `aigit status` text output in `a` clearly shows `目录 b：`.
    let mut aigit_st = Command::new(common::bin_dir().join("aigit"));
    aigit_st.arg("-C").arg(scene.dir("a")).arg("status");
    scene.env(&mut aigit_st);
    let st_out = aigit_st.output().unwrap();
    assert!(st_out.status.success(), "{st_out:?}");
    let st_text = String::from_utf8_lossy(&st_out.stdout);
    assert!(
        st_text.contains("目录 b："),
        "#101: `aigit status` in `a` must show `目录 b：` for `b`'s alarm:\n{st_text}"
    );

    // When `a` ALSO has an alarm, querying from `a` puts `a`'s alarm first!
    scene.edit("a", "sa", "f.txt", "unlanded in a\n");
    scene.session_end("a", "sa");
    let mut cmd2 = Command::new(env!("CARGO_BIN_EXE_aigit-agent"));
    cmd2.current_dir(scene.dir("a"))
        .args(["status", "--json"])
        .env("AIGIT_IN_PLUGIN_STATUS", "1");
    scene.env(&mut cmd2);
    let out2 = cmd2.output().unwrap();
    assert!(out2.status.success(), "{out2:?}");
    let val2: Value = serde_json::from_slice(&out2.stdout).unwrap();
    let alarms2 = val2["alarms"].as_array().unwrap();
    assert_eq!(alarms2.len(), 2, "{val2}");
    assert!(
        alarms2[0]["text"].as_str().unwrap().contains("目录 a："),
        "#101: current directory's alarm must appear first: {alarms2:?}"
    );
    assert!(
        alarms2[1]["text"].as_str().unwrap().contains("目录 b："),
        "#101: other directory's alarm follows: {alarms2:?}"
    );
}
