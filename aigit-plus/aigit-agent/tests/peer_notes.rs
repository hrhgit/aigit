//! Accurate peer-conflict notes in `aigit-agent`:
//! - relay directories detected by direct ancestry and `git cherry` stay silent;
//! - ended or quiet (> `alarmAfter`) peer sessions report stale state + one `aigit close` action;
//! - multiple active peers on the same file combine into one sentence naming each directory;
//! - mixed active + stale peers combine into one sentence, and gone dirs fall back to change id.

use crate::common;

use common::Scene;
use serde_json::{Value, json};
use std::fs;
use std::io::Write;
use std::process::{Command, Stdio};

fn no_kernel_words(text: &str) {
    for word in ["改动", "版本", "队列"] {
        assert!(!text.contains(word), "{word} in {text}");
    }
}

fn short_id(id: &str) -> &str {
    &id[..8.min(id.len())]
}

#[test]
fn relay_directories_by_ancestor_and_git_cherry_stay_silent_unless_peer_has_new_work() {
    let scene = Scene::new("peer-relay", &["w1", "w2", "w3", "w4", "lander"]);
    let (w1, w2, w3, w4, lander) = (
        scene.dir("w1"),
        scene.dir("w2"),
        scene.dir("w3"),
        scene.dir("w4"),
        scene.dir("lander"),
    );

    // w1 commits C1 editing f.txt and publishes (remains open).
    scene.write("w1", "f.txt", "one\nw1-step1\nthree\n");
    scene.git(&w1, &["add", "-A"]);
    scene.git(&w1, &["commit", "-qm", "w1 step 1"]);
    let c1 = scene.git(&w1, &["rev-parse", "HEAD"]);
    scene.aigit_quiet(&w1, &["publish", "--title", "relay 1"]);

    // 1. Direct ancestor relay: w2 takes C1 directly (ff-only) and edits f.txt further.
    scene.git(&w2, &["merge", "--ff-only", &c1]);
    let said_w2 = Scene::said(&scene.edit("w2", "s2", "f.txt", "one\nw2-step2\nthree\n"));
    assert!(
        said_w2.is_empty(),
        "direct ancestor relay must stay silent: {said_w2}"
    );
    scene.git(&w2, &["add", "-A"]);
    scene.git(&w2, &["commit", "-qm", "w2 step 2"]);
    let c2 = scene.git(&w2, &["rev-parse", "HEAD"]);
    scene.aigit_quiet(&w2, &["publish", "--title", "relay 2"]);

    // 2. Multi-hop relay: w4 takes both C1 and C2 (via merge --ff-only onto C2) and edits f.txt.
    scene.git(&w4, &["merge", "--ff-only", &c2]);
    let said_w4 = Scene::said(&scene.edit("w4", "s4", "f.txt", "one\nw4-step3\nthree\n"));
    assert!(
        said_w4.is_empty(),
        "multi-hop relay over w1 & w2 must stay silent: {said_w4}"
    );

    // 3. Cross-base `git cherry` relay: close w2 & w4 so only w1 remains open,
    //    advance main with an unrelated commit, sync w3, cherry-pick C1 onto new main
    //    (new commit SHA, NOT an ancestor), then edit f.txt -> must stay silent.
    scene.aigit_quiet(&w2, &["close"]);
    scene.aigit_quiet(&w4, &["close"]);
    scene.write("lander", "other.txt", "advance main\n");
    let land = scene.aigit(&lander, &["land"]);
    assert_eq!(land["entry"]["state"], "landed", "{land}");
    scene.settle();
    scene.aigit_quiet(&w3, &["sync"]);
    scene.git(&w3, &["cherry-pick", &c1]);
    // Confirm C1 is not a direct ancestor of w3 HEAD (exercises `git cherry`).
    let mut anc_cmd = Command::new("git");
    anc_cmd
        .arg("-C")
        .arg(&w3)
        .args(["merge-base", "--is-ancestor", &c1, "HEAD"]);
    scene.env(&mut anc_cmd);
    assert!(!anc_cmd.status().unwrap().success());

    let said_w3 = Scene::said(&scene.edit("w3", "s3", "f.txt", "one\nw3-cherry\nthree\n"));
    assert!(
        said_w3.is_empty(),
        "git-cherry matched relay must stay silent: {said_w3}"
    );
    assert!(
        !scene.state("w3")["inbox"]["notes"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|w| w["key"].as_str().is_some_and(|k| k.starts_with("peer:"))),
        "contained peer must not hang peer:* note in held"
    );

    // 4. Negative check A: w1 adds an uncommitted edit and publishes -> w3 must now be warned.
    scene.write("w1", "w1_extra.txt", "uncommitted in w1\n");
    scene.aigit_quiet(&w1, &["publish"]);
    let said_w3_after = Scene::said(&scene.edit("w3", "s3", "f.txt", "one\nw3-cherry2\nthree\n"));
    assert!(
        said_w3_after.contains("目录 w1 也在改 `f.txt`"),
        "uncommitted peer work must trigger warning: {said_w3_after}"
    );
    no_kernel_words(&said_w3_after);

    // 5. Negative check B: w1 commits a second commit not cherry-picked into w3 ->
    //    when w3 touches another newly conflicting file g.txt, w3 is warned.
    scene.write("w1", "g.txt", "g-w1-new\n");
    scene.git(&w1, &["add", "-A"]);
    scene.git(&w1, &["commit", "-qm", "w1 second commit"]);
    scene.aigit_quiet(&w1, &["publish"]);
    let said_w3_g = Scene::said(&scene.edit("w3", "s3", "g.txt", "g-w3-new\n"));
    assert!(
        said_w3_g.contains("目录 w1 也在改 `g.txt`"),
        "unpicked second commit in peer must trigger warning: {said_w3_g}"
    );
    no_kernel_words(&said_w3_g);
}

#[test]
fn ended_and_quiet_peers_say_stale_status_and_single_close_command() {
    let scene = Scene::new("peer-stale", &["w1", "w2", "w3", "w4"]);

    // w1 edits f.txt then ends its session without landing.
    scene.session_start("w1", "s1");
    scene.edit("w1", "s1", "f.txt", "one\nw1\nthree\n");
    scene.session_end("w1", "s1");
    let ch1 = scene.status("w1")["status"]["change"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    // w2 edits f.txt -> hears ended message for w1, no "也在改", single `aigit close`.
    scene.session_start("w2", "s2");
    let said_ended = Scene::said(&scene.edit("w2", "s2", "f.txt", "one\nw2\nthree\n"));
    assert_eq!(said_ended.lines().count(), 1, "{said_ended}");
    assert!(said_ended.starts_with("（aigit 附注）"), "{said_ended}");
    assert!(said_ended.contains("目录 w1（会话已结束）"), "{said_ended}");
    assert!(
        said_ended.contains(&format!("`aigit close {}`", short_id(&ch1))),
        "{said_ended}"
    );
    assert!(!said_ended.contains("也在改"), "{said_ended}");
    assert!(!said_ended.contains("abandon"), "{said_ended}");
    no_kernel_words(&said_ended);

    // Close w2 so w4 only sees w1 (ended) + w3 (quiet past alarmAfter).
    scene.aigit_quiet(&scene.dir("w2"), &["close"]);

    // w3 edits f.txt, then we backdate w3's `last_hook` by 40 minutes (> 30m default alarmAfter).
    scene.session_start("w3", "s3");
    scene.edit("w3", "s3", "f.txt", "one\nw3\nthree\n");
    let ch3 = scene.status("w3")["status"]["change"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let w3_state_path = scene.state_file("w3");
    let mut st3: Value = serde_json::from_slice(&fs::read(&w3_state_path).unwrap()).unwrap();
    let last = st3["session"]["last_hook"].as_u64().unwrap();
    st3["session"]["last_hook"] = json!(last.saturating_sub(2400));
    fs::write(&w3_state_path, serde_json::to_vec(&st3).unwrap()).unwrap();

    // w4 edits f.txt -> ONE combined sentence naming both w1 (ended) and w3 (40 分钟没动).
    scene.session_start("w4", "s4");
    let said_both = Scene::said(&scene.edit("w4", "s4", "f.txt", "one\nw4\nthree\n"));
    assert_eq!(
        said_both.lines().count(),
        1,
        "two stale peers on same file must merge into one line: {said_both}"
    );
    assert!(said_both.contains("目录 w1（会话已结束）"), "{said_both}");
    assert!(said_both.contains("目录 w3（40 分钟没动）"), "{said_both}");
    assert!(
        said_both.contains(&format!("`aigit close {}`", short_id(&ch1)))
            && said_both.contains(&format!("`aigit close {}`", short_id(&ch3))),
        "{said_both}"
    );
    assert!(!said_both.contains("也在改"), "{said_both}");
    assert!(!said_both.contains("abandon"), "{said_both}");
    no_kernel_words(&said_both);
}

#[test]
fn multiple_active_parallel_peers_combine_into_one_sentence_naming_each_dir() {
    let scene = Scene::new("peer-multi-active", &["a", "b", "c"]);
    scene.session_start("a", "sa");
    scene.session_start("b", "sb");
    scene.session_start("c", "sc");

    scene.edit("a", "sa", "f.txt", "one\na-edit\nthree\n");
    scene.edit("b", "sb", "f.txt", "one\nb-edit\nthree\n");

    let said = Scene::said(&scene.edit("c", "sc", "f.txt", "one\nc-edit\nthree\n"));
    assert_eq!(
        said.lines().count(),
        1,
        "two active peers on same file must merge into one sentence: {said}"
    );
    assert_eq!(
        said,
        "（aigit 附注）目录 a、b 也在改 `f.txt`，它们还没进主干。尽量别动同一段；对方先进主干的话，你这边要合一次。"
    );
    no_kernel_words(&said);

    // Repeating edit on f.txt stays silent.
    let repeat = Scene::said(&scene.edit("c", "sc", "f.txt", "one\nc-edit2\nthree\n"));
    assert!(repeat.is_empty(), "must not repeat told file: {repeat}");
}

#[test]
fn mixed_active_and_ended_peers_merge_into_one_sentence() {
    let scene = Scene::new("peer-mixed", &["a", "b", "c"]);
    scene.session_start("a", "sa");
    scene.session_start("b", "sb");
    scene.session_start("c", "sc");

    scene.edit("a", "sa", "f.txt", "one\na-edit\nthree\n");
    scene.edit("b", "sb", "f.txt", "one\nb-edit\nthree\n");
    scene.session_end("b", "sb");
    let ch_b = scene.status("b")["status"]["change"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let said = Scene::said(&scene.edit("c", "sc", "f.txt", "one\nc-edit\nthree\n"));
    assert_eq!(said.lines().count(), 1, "{said}");
    assert!(said.contains("目录 a 也在改 `f.txt`"), "{said}");
    assert!(said.contains("目录 b（会话已结束）"), "{said}");
    assert!(
        said.contains(&format!("`aigit close {}`", short_id(&ch_b))),
        "{said}"
    );
    assert!(!said.contains("abandon"), "{said}");
    no_kernel_words(&said);
}

#[cfg(unix)]
#[test]
fn gone_peer_dir_falls_back_to_short_change_id() {
    use std::os::unix::fs::PermissionsExt;

    let scene = Scene::new("peer-gone-id", &["a"]);
    scene.session_start("a", "sa");
    let path = scene.write("a", "f.txt", "edited\n");

    let fake = scene.root.join("fake-aigit-gone-peer");
    fs::write(
        &fake,
        r#"#!/usr/bin/env python3
import json, sys
if sys.argv[1] == "publish":
    print(json.dumps({
        "ok": True,
        "published": "v1",
        "carried_version": "v1",
        "base": "m1",
        "main": "m1",
        "head": "h1",
        "status": {
            "change": {"id": "own-chg", "state": "open", "opened_seq": 10},
            "version": {"commit": "v1", "seq": 1, "tree": "t1", "base": "m1"},
            "conflicts": [{"with": "deadbeef12345678", "paths": ["f.txt"], "opened_seq": 2}]
        }
    }))
    sys.exit(0)
if sys.argv[1] == "request":
    for line in sys.stdin:
        print(json.dumps({
            "ok": True,
            "changes": [{
                "id": "deadbeef12345678",
                "ok": True,
                "opened_seq": 2,
                "latest": {"commit": "v0", "tree": "t0", "base": "m1", "head": "m1"},
                "dir": {"machine": "local", "path": "/gone/wt/old", "gone": True}
            }]
        }), flush=True)
    sys.exit(0)
sys.exit(1)
"#,
    )
    .unwrap();
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();

    let payload = common::post_tool(&scene.dir("a"), "sa", "Edit", json!({"file_path": path}));
    let mut cmd = Command::new(crate::common::claude_bin());
    cmd.args(["hook", "PostToolUse"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    scene.env(&mut cmd);
    cmd.env("AIGIT_EXE", &fake);
    let mut child = cmd.spawn().unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(payload.to_string().as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{out:?}");
    let reply: Value = serde_json::from_slice(&out.stdout).unwrap();
    let said = Scene::said(&reply);
    assert!(
        said.contains("已不在的目录（deadbeef，会话已结束）里还留着未进主干的修改")
            && said.contains("`f.txt`")
            && said.contains("aigit close deadbeef")
            && !said.contains("也在改"),
        "{said}"
    );
    assert!(!said.contains("/gone/wt/old"), "{said}");
    no_kernel_words(&said);
}
