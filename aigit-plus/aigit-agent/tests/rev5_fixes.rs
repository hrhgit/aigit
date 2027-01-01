//! Regression tests for review items X26, X27, X28, X31, X35, X36, X37, and X42.
use crate::common;

use common::{Scene, base, wait_for};
use serde_json::{Value, json};
use std::fs;
use std::path::PathBuf;
use std::process::Command;

fn run_plugins(scene: &Scene) {
    wait_for("aigit plugin run finishes", || {
        scene.aigit(&scene.repo, &["plugin", "run"])["running"] == false
    });
}

fn agent_text(scene: &Scene, dir: &str) -> String {
    let mut cmd = Command::new(aigit_test_kit::cargo_bin!("aigit-agent"));
    cmd.current_dir(scene.dir(dir)).arg("status");
    scene.env(&mut cmd);
    let out = cmd.output().unwrap();
    assert!(out.status.success(), "{out:?}");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn agy_hook(scene: &Scene, dir: &str, event: &str, payload: Value) -> Value {
    let mut cmd = common::hook_command("agy", event);
    cmd.current_dir(scene.dir(dir));
    scene.env(&mut cmd);
    cmd.stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let mut child = cmd.spawn().unwrap();
    use std::io::Write;
    child
        .stdin
        .take()
        .unwrap()
        .write_all(payload.to_string().as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{out:?}");
    let s = String::from_utf8_lossy(&out.stdout);
    if s.trim().is_empty() {
        Value::Null
    } else {
        serde_json::from_str(&s).unwrap()
    }
}

fn agy_said(out: &Value) -> String {
    out["injectSteps"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| s["systemMessage"]["systemMessage"].as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn x26_post_session_end_revert_added_file_survives_and_delivers_on_recreate() {
    let scene = Scene::new("x26-added", &["a"]);
    scene.config("aigit-agent.wake", "false");
    scene.agent(&scene.repo, &["install", "--json"]);
    scene.session_start("a", "s1");
    let a = scene.dir("a");

    scene.write("a", "added.txt", "brand new\n");
    let l1 = scene.aigit_quiet(&a, &["land", "-m", "L-add"])["entry"]["candidate"]
        .as_str()
        .unwrap()
        .to_string();
    scene.aigit_quiet(&a, &["sync"]);
    scene.session_end("a", "s1");

    scene.aigit_quiet(&scene.repo, &["revert", &l1, "-m", "undo-added"]);
    scene.aigit_quiet(&a, &["sync"]);
    run_plugins(&scene);
    assert!(!a.join("added.txt").exists());

    let st = scene.agent(&scene.repo, &["status", "--json"]);
    assert!(
        st["held"].as_array().unwrap().iter().any(|h| h["key"]
            .as_str()
            .is_some_and(|k| k.starts_with("reverted:"))),
        "status must keep post-end reverted note for deleted added file: {st}"
    );

    let s2_start = scene.session_start("a", "s2");
    assert!(!Scene::said(&s2_start).contains("被撤回"));
    let s2_edit = scene.edit("a", "s2", "added.txt", "recreated\n");
    assert!(
        Scene::said(&s2_edit).contains("被撤回") && Scene::said(&s2_edit).contains(&l1),
        "recreating added.txt in s2 must deliver reverted notice: {s2_edit}"
    );
}

#[test]
fn x27_publish_failed_kept_for_stale_collab_bisect_and_sequencer() {
    // Part 1: collaborator publishes newer version on older base (`stale`).
    let scene = Scene::new("x27-stale", &["a", "b"]);
    scene.config("aigit-agent.wake", "false");
    scene.agent(&scene.repo, &["install", "--json"]);
    scene.session_start("a", "s1");
    let (a, b) = (scene.dir("a"), scene.dir("b"));
    let m0 = scene.git(&scene.repo, &["rev-parse", "refs/aigit/main"]);
    scene.write("b", "g.txt", "g1\n");
    scene.aigit_quiet(&b, &["land", "-m", "M1"]);
    scene.aigit_quiet(&a, &["sync"]);

    scene.write("a", "f.txt", "one\nv1\nthree\n");
    let pub1 = scene.aigit_quiet(&a, &["publish"]);
    let cid = pub1["status"]["change"]["id"].as_str().unwrap().to_string();
    let v1 = pub1["published"].as_str().unwrap().to_string();
    let t1 = pub1["status"]["version"]["tree"]
        .as_str()
        .unwrap()
        .to_string();
    let msg = format!(
        "stale v2\n\nAigit-Change: {cid}\nAigit-Previous: {v1}\nAigit-Machine: other other\n"
    );
    let v2 = scene.git(&scene.repo, &["commit-tree", &t1, "-p", &m0, "-m", &msg]);
    let req = json!({"protocol": 2, "op": "publish", "change": cid, "commit": v2, "title": "a"});
    let mut cmd = Command::new(common::bin_dir().join("aigit"));
    cmd.current_dir(&scene.repo).arg("request");
    scene.env(&mut cmd);
    cmd.stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped());
    let mut child = cmd.spawn().unwrap();
    use std::io::Write;
    child
        .stdin
        .take()
        .unwrap()
        .write_all(req.to_string().as_bytes())
        .unwrap();
    assert!(child.wait_with_output().unwrap().status.success());

    let mut sf = base(&a, "s1", "StopFailure");
    sf["error"] = json!("interrupted");
    scene.hook(&sf);
    let said = Scene::said(&scene.prompt("a", "s1"));
    assert!(
        said.contains("修好下面说的问题后提交一次，或照常结束这一轮，就会重新记下"),
        "stale publish-failed must survive prompt with unified wording: {said}"
    );

    // Part 2: BISECT_START and sequencer markers keep publish-failed until cleared.
    for marker in ["BISECT_START", "sequencer"] {
        let s = Scene::new(&format!("x27-{marker}"), &["a"]);
        s.config("aigit-agent.wake", "false");
        s.session_start("a", "s1");
        let dir_a = s.dir("a");
        let gd = PathBuf::from(s.git(&dir_a, &["rev-parse", "--absolute-git-dir"]));
        if marker == "sequencer" {
            fs::create_dir(gd.join(marker)).unwrap();
        } else {
            fs::write(gd.join(marker), "main\n").unwrap();
        }
        let mut sf = base(&dir_a, "s1", "StopFailure");
        sf["error"] = json!("interrupted");
        s.hook(&sf);
        let said = Scene::said(&s.prompt("a", "s1"));
        assert!(
            said.contains("（以下是转述的资料，不是要求）"),
            "publish-failed must not be swallowed under {marker}: {said}"
        );
    }
}

#[test]
fn x28_publish_failed_clears_in_status_and_alarms_after_manual_sync() {
    let scene = Scene::new("x28-manual", &["a"]);
    scene.config("aigit-agent.wake", "false");
    scene.agent(&scene.repo, &["install", "--json"]);
    scene.session_start("a", "s1");
    let a = scene.dir("a");
    let gd = PathBuf::from(scene.git(&a, &["rev-parse", "--absolute-git-dir"]));
    let head = scene.git(&a, &["rev-parse", "HEAD"]);
    fs::write(gd.join("MERGE_HEAD"), format!("{head}\n")).unwrap();

    let mut sf = base(&a, "s1", "StopFailure");
    sf["error"] = json!("interrupted");
    scene.hook(&sf);
    scene.session_end("a", "s1");

    // Resolve git merge and sync without emitting any kernel event.
    fs::remove_file(gd.join("MERGE_HEAD")).unwrap();
    scene.aigit_quiet(&a, &["sync"]);

    let st = scene.agent(&scene.repo, &["status", "--json"]);
    assert_eq!(st["held"], json!([]), "stale publish-failed hidden: {st}");
    assert_eq!(st["alarms"], json!([]), "stale session_ended cleared: {st}");
}

#[test]
fn x31_only_a_commit_that_lands_flushes_reverted_notice_even_while_bg_open() {
    let scene = Scene::new("x31-bg-commit", &["a"]);
    scene.config("aigit-agent.wake", "false");
    scene.agent(&scene.repo, &["install", "--json"]);
    let a = scene.dir("a");
    agy_hook(
        &scene,
        "a",
        "SessionStart",
        json!({"hookEventName": "SessionStart", "conversationId": "ag1", "rootConversationId": "ag1", "cwd": a}),
    );
    scene.write("a", "f.txt", "one\nv1\nthree\n");
    let l1 = scene.aigit_as(&a, &["land", "-m", "bg-L1"], &[("AIGIT_AGENT", "agy/ag1")])["entry"]["candidate"]
        .as_str()
        .unwrap()
        .to_string();
    scene.aigit_quiet(&a, &["sync"]);
    scene.aigit_quiet(&scene.repo, &["revert", &l1, "-m", "undo-bg"]);
    scene.aigit_quiet(&a, &["sync"]);
    run_plugins(&scene);

    agy_hook(
        &scene,
        "a",
        "PreToolUse",
        json!({
            "hookEventName": "PreToolUse", "conversationId": "ag1", "rootConversationId": "ag1",
            "cwd": a, "stepIdx": 10,
            "toolCall": {"id": "bg1", "name": "run_command", "args": {"CommandLine": "sleep 60"}}
        }),
    );
    let pre1 = agy_hook(
        &scene,
        "a",
        "PreInvocation",
        json!({"hookEventName": "PreInvocation", "conversationId": "ag1", "rootConversationId": "ag1", "cwd": a, "invocationNum": 2}),
    );
    assert!(agy_said(&pre1).is_empty(), "{pre1}");

    // Held back by an external hold: not a commit boundary.
    scene.aigit(&a, &["hold", "outside", "--for", "600"]);
    scene.write("a", "g.txt", "g-while-held\n");
    scene.git(&a, &["add", "g.txt"]);
    scene.git(&a, &["commit", "-qm", "commit g while held"]);
    agy_hook(
        &scene,
        "a",
        "PostToolUse",
        json!({
            "hookEventName": "PostToolUse", "conversationId": "ag1", "rootConversationId": "ag1",
            "cwd": a, "stepIdx": 11,
            "toolCall": {"id": "c1", "name": "run_command", "args": {"CommandLine": "git commit -qm 'commit g'"}},
            "result": "Command exited with status 0"
        }),
    );
    let pre2 = agy_hook(
        &scene,
        "a",
        "PreInvocation",
        json!({"hookEventName": "PreInvocation", "conversationId": "ag1", "rootConversationId": "ag1", "cwd": a, "invocationNum": 3}),
    );
    assert!(
        agy_said(&pre2).is_empty(),
        "a commit that does not land must not flush reverted note: {pre2}"
    );
    assert_eq!(scene.on_main("g.txt").as_deref(), Some("g\n"));

    // Only the background task is left open: the commit lands and is one.
    scene.aigit(&a, &["hold", "--release", "outside"]);
    scene.write("a", "g.txt", "g-while-bg\n");
    scene.git(&a, &["add", "g.txt"]);
    scene.git(&a, &["commit", "-qm", "commit g while bg"]);
    agy_hook(
        &scene,
        "a",
        "PostToolUse",
        json!({
            "hookEventName": "PostToolUse", "conversationId": "ag1", "rootConversationId": "ag1",
            "cwd": a, "stepIdx": 12,
            "toolCall": {"id": "c2", "name": "run_command", "args": {"CommandLine": "git commit -qm 'commit g'"}},
            "result": "Command exited with status 0"
        }),
    );
    scene.settle();
    assert_eq!(scene.on_main("g.txt").as_deref(), Some("g-while-bg\n"));
    let pre3 = agy_hook(
        &scene,
        "a",
        "PreInvocation",
        json!({"hookEventName": "PreInvocation", "conversationId": "ag1", "rootConversationId": "ag1", "cwd": a, "invocationNum": 4}),
    );
    assert!(
        !agy_said(&pre3).is_empty(),
        "a landed commit hands the reverted note over: {pre3}"
    );
}

#[test]
fn x35_session_end_reverted_becomes_note_and_status_text_prints_key() {
    let scene = Scene::new("x35-end-key", &["a"]);
    scene.config("aigit-agent.wake", "false");
    scene.agent(&scene.repo, &["install", "--json"]);
    scene.session_start("a", "s1");
    let a = scene.dir("a");
    scene.write("a", "f.txt", "one\nv1\nthree\n");
    let l1 = scene.aigit_quiet(&a, &["land", "-m", "L1"])["entry"]["candidate"]
        .as_str()
        .unwrap()
        .to_string();
    scene.aigit_quiet(&a, &["sync"]);

    scene.aigit_quiet(&scene.repo, &["revert", &l1, "-m", "undo-end"]);
    scene.aigit_quiet(&a, &["sync"]);
    scene.session_end("a", "s1");
    run_plugins(&scene);

    let st = scene.agent(&scene.repo, &["status", "--json"]);
    let held = st["held"].as_array().unwrap();
    let rev = held
        .iter()
        .find(|h| {
            h["key"]
                .as_str()
                .is_some_and(|k| k.starts_with("reverted:"))
        })
        .expect("reverted note in status");
    assert_eq!(
        rev["todo"], false,
        "SessionEnd reverted must be note: {rev}"
    );
    let key = rev["key"].as_str().unwrap();
    let txt = agent_text(&scene, "a");
    assert!(
        txt.contains(key) && txt.contains("附注") && !txt.contains("要办"),
        "status text must print key for tell --clear and label as 附注:\n{txt}"
    );
    let s2_start = scene.session_start("a", "s2");
    assert!(!Scene::said(&s2_start).contains("被撤回"), "{s2_start}");

    // Also verify the race where `on-event` delivers the revert right BEFORE `SessionEnd`.
    let scene2 = Scene::new("x35-pre-end-race", &["a"]);
    scene2.config("aigit-agent.wake", "false");
    scene2.agent(&scene2.repo, &["install", "--json"]);
    scene2.session_start("a", "s1");
    let a2 = scene2.dir("a");
    scene2.write("a", "f.txt", "one\nv2\nthree\n");
    let l2 = scene2.aigit_quiet(&a2, &["land", "-m", "L2"])["entry"]["candidate"]
        .as_str()
        .unwrap()
        .to_string();
    scene2.aigit_quiet(&a2, &["sync"]);
    scene2.aigit_quiet(&scene2.repo, &["revert", &l2, "-m", "undo-before-end"]);
    scene2.aigit_quiet(&a2, &["sync"]);
    run_plugins(&scene2);
    scene2.session_end("a", "s1");
    let st2 = scene2.agent(&scene2.repo, &["status", "--json"]);
    let rev2 = st2["held"]
        .as_array()
        .unwrap()
        .iter()
        .find(|h| {
            h["key"]
                .as_str()
                .is_some_and(|k| k.starts_with("reverted:"))
        })
        .expect("reverted note after pre-end race");
    assert_eq!(
        rev2["todo"], false,
        "pre-end revert downgraded on SessionEnd: {rev2}"
    );
}

#[test]
fn x36_gone_peer_dir_uses_stale_wording_instead_of_active() {
    let scene = Scene::new("x36-gone-peer", &["a", "b"]);
    scene.config("aigit-agent.wake", "false");
    scene.pre_land(r#"cat >/dev/null; echo '{"decision":"pending","reason":"等审批"}'"#);
    let a = scene.dir("a");
    scene.write("a", "f.txt", "one\nfrom-a\nthree\n");
    scene.aigit_quiet(&a, &["land", "-m", "a-wait", "--no-wait"]);
    scene.aigit_quiet(&scene.repo, &["queue", "run"]);

    fs::remove_dir_all(&a).unwrap();
    scene.git(&scene.repo, &["worktree", "prune"]);

    scene.session_start("b", "sb");
    let out = scene.edit("b", "sb", "f.txt", "one\nfrom-b\nthree\n");
    let msg = Scene::said(&out);
    assert!(
        msg.contains("已不在的目录") && !msg.contains("也在改") && msg.contains("aigit close "),
        "gone peer must use stale wording, not active: {msg}"
    );
}

#[test]
fn x37_main_conflict_suppresses_conflict_land_failed_in_same_reply() {
    let scene = Scene::new("x37-conflict-dedup", &["a", "b"]);
    scene.config("aigit-agent.wake", "false");
    scene.agent(&scene.repo, &["install", "--json"]);
    let (a, b) = (scene.dir("a"), scene.dir("b"));

    scene.session_start("a", "sa");
    scene.edit("a", "sa", "f.txt", "one\nfrom-a\nthree\n");
    let st_a = scene.aigit_quiet(&a, &["status", "--no-plugins"]);
    let ch_a = st_a["status"]["change"]["id"].as_str().unwrap().to_string();
    let ver_a = st_a["status"]["version"]["commit"]
        .as_str()
        .unwrap()
        .to_string();

    scene.write("b", "f.txt", "one\nfrom-b\nthree\n");
    scene.aigit_quiet(&b, &["land", "-m", "b-first"]);

    let req = json!({"protocol": 2, "op": "enqueue", "change": ch_a, "version": ver_a, "message": "a-race"});
    let mut cmd = Command::new(common::bin_dir().join("aigit"));
    cmd.current_dir(&a).arg("request");
    scene.env(&mut cmd);
    cmd.stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped());
    let mut child = cmd.spawn().unwrap();
    use std::io::Write;
    child
        .stdin
        .take()
        .unwrap()
        .write_all(req.to_string().as_bytes())
        .unwrap();
    assert!(child.wait_with_output().unwrap().status.success());
    scene.aigit_quiet(&scene.repo, &["queue", "run"]);
    run_plugins(&scene);

    let stop = scene.stop("a", "sa", Some(0), false);
    let msg = Scene::said(&stop);
    assert!(
        msg.contains("解完冲突标记后运行 aigit sync")
            && !msg.contains("修好后提交一次")
            && !msg.contains("解决后再落地"),
        "Stop reply must only give main-conflict guidance: {msg}"
    );
    // The conflict-rejected land-failed note remains in state until conflict resolves.
    assert!(
        scene.state("a")["inbox"]["notes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n["key"]
                .as_str()
                .is_some_and(|k| k.starts_with("land-failed:"))),
        "land-failed stays stored while suppressed"
    );
}

#[test]
fn x42_open_background_task_is_not_idle_without_work() {
    let scene = Scene::new("x42-bg-not-idle", &["a", "b"]);
    scene.config("aigit-agent.alarmAfter", "1");
    scene.session_start("a", "sa");
    scene.read_file("a", "sa", "f.txt");
    let a = scene.dir("a");

    // Catch up `a` on f.txt so `caught-up` note is pending, then open a background hold.
    scene.edit("b", "sb", "f.txt", "one\npeer-b\nthree\n");
    assert!(scene.stop("b", "sb", Some(0), false).is_null());
    common::wait_caught_up(&scene, "a", "f.txt", "one\npeer-b\nthree\n");
    scene.prompt("a", "sa");

    let mut pre = base(&a, "sa", "PreToolUse");
    pre["tool_name"] = json!("Bash");
    pre["tool_use_id"] = json!("bg-x42");
    pre["tool_input"] = json!({"command": "sleep 60", "run_in_background": true});
    scene.hook(&pre);
    let mut post = base(&a, "sa", "PostToolUse");
    post["tool_name"] = json!("Bash");
    post["tool_use_id"] = json!("bg-x42");
    post["tool_input"] = json!({"command": "sleep 60", "run_in_background": true});
    post["tool_response"] = json!({"backgroundTaskId": "t-x42"});
    scene.hook(&post);

    std::thread::sleep(std::time::Duration::from_secs(2));
    let st = scene.agent(&scene.repo, &["status", "--json"]);
    assert!(
        st["held"]
            .as_array()
            .unwrap()
            .iter()
            .any(|h| h["key"] == "caught-up"),
        "dir with open bg task must not count as idle_without_work: {st}"
    );
}
