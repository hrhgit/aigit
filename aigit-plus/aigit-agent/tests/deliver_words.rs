//! Word delivery, single completion predicate `Word::finished()`, pure premise
//! staleness checks, dynamically computed alarms (no `inbox.alarms`), and
//! `is_idle_without_work` skipping new `caught-up` notes on idle directories.

use crate::common;

use common::{Scene, WAIT_LIMIT, post_tool, wait_center_idle, wait_for_ok};
use serde_json::{Value, json};
use std::fs;

#[test]
fn multifile_todo_finishes_once_delivered_in_full_across_all_readers() {
    let scene = Scene::new("todo-finished-once", &["a"]);
    scene.config("aigit-agent.alarmAfter", "0");
    scene.session_start("a", "s1");
    let head = scene.git(&scene.repo, &["rev-parse", "refs/aigit/main"]);

    let tell = scene.agent(
        &scene.dir("a"),
        &[
            "tell",
            "--todo",
            "--key",
            "t1",
            "--main",
            &head,
            "--path",
            "f.txt",
            "--path",
            "g.txt",
            "--to",
            "s1",
            "--text",
            "fix both files",
        ],
    );
    assert_eq!(tell["ok"], true, "{tell}");
    assert_eq!(tell["waiting"], true);

    // Editing f.txt delivers the full todo text -> todo is immediately finished.
    let ans = scene.edit("a", "s1", "f.txt", "edited f\n");
    assert!(Scene::said(&ans).contains("fix both files"), "{ans}");

    // Editing g.txt does NOT repeat the full-text todo.
    assert!(Scene::said(&scene.edit("a", "s1", "g.txt", "edited g\n")).is_empty());

    // Stop succeeds (does not block), status shows empty `held` and NO `waiting` alarm.
    assert!(scene.stop("a", "s1", Some(0), false).is_null());
    scene.settle();
    let st = scene.agent_status("a");
    assert!(st["held"].as_array().unwrap().is_empty(), "held={st}");
    assert!(
        !st["alarms"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["kind"] == "waiting"),
        "already-said multi-file todo must not trigger waiting alarm: {st}"
    );

    // Re-confirming via `tell --main` reports `waiting: false`.
    let new_head = scene.git(&scene.repo, &["rev-parse", "refs/aigit/main"]);
    let confirm = scene.agent(
        &scene.dir("a"),
        &["tell", "--key", "t1", "--main", &new_head],
    );
    assert_eq!(confirm["waiting"], false, "{confirm}");
}

#[test]
fn multi_path_note_finishes_after_any_attached_path_is_touched() {
    let scene = Scene::new("note-completion", &["a"]);
    scene.session_start("a", "s1");
    let tell = scene.agent(
        &scene.dir("a"),
        &[
            "tell",
            "--key",
            "n1",
            "--path",
            "f.txt",
            "--path",
            "g.txt",
            "--to",
            "s1",
            "--text",
            "note both",
        ],
    );
    assert_eq!(tell["waiting"], true);

    // Touching f.txt returns the whole note and completes its file group.
    assert!(Scene::said(&scene.edit("a", "s1", "f.txt", "f1\n")).contains("note both"));
    assert!(
        scene.agent_status("a")["held"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    // Another file in that group does not repeat the message.
    assert!(Scene::said(&scene.edit("a", "s1", "g.txt", "g1\n")).is_empty());
}

#[test]
fn say_visitor_appends_maybe_stale_under_pure_premise_without_stale_since() {
    let scene = Scene::new("visitor-maybe-stale", &["a", "b"]);
    scene.config("aigit-agent.confirmWait", "0");
    scene.session_start("a", "sa");
    scene.session_start("b", "sb");
    let old_head = scene.git(&scene.repo, &["rev-parse", "refs/aigit/main"]);

    let t = scene.agent(
        &scene.dir("b"),
        &[
            "tell",
            "--key",
            "n1",
            "--main",
            &old_head,
            "--path",
            "f.txt",
            "--to",
            "sa",
            "--text",
            "check note",
        ],
    );
    assert_eq!(t["ok"], true, "{t}");

    // Advance main via `a` on g.txt.
    scene.edit("a", "sa", "g.txt", "advance main\n");
    assert!(scene.stop("a", "sa", Some(0), false).is_null());
    scene.settle();

    // `a` visits `b/f.txt`: say_visitor must include MAYBE_STALE suffix and persist no `stale_since`.
    let b_f = scene.write("b", "f.txt", "visitor touched\n");
    let ans = scene.hook(&post_tool(
        &scene.dir("a"),
        "sa",
        "Edit",
        json!({"file_path": b_f}),
    ));
    let said = Scene::said(&ans);
    assert!(said.contains("check note"), "{said}");
    assert!(
        said.contains("可能已经过时"),
        "say_visitor must attach MAYBE_STALE under pure premise check: {said}"
    );
    let raw_b = scene.state("b");
    assert!(
        raw_b["inbox"]["notes"][0]["premise"]
            .get("stale_since")
            .is_none(),
        "stale_since must never be persisted: {raw_b}"
    );
}

#[test]
fn alarms_are_computed_dynamically_with_no_inbox_alarms_persisted() {
    let scene = Scene::new("computed-alarms", &["a", "b"]);
    // Keep background spread from fast-forwarding `b` before `b` edits `f.txt`.
    scene.config("aigit.follow", "false");
    scene.session_start("a", "sa");
    scene.session_start("b", "sb");

    // Create a main conflict on f.txt in `b`.
    scene.edit("a", "sa", "f.txt", "one\ntwo-a\nthree\n");
    assert!(scene.stop("a", "sa", Some(0), false).is_null());
    scene.settle();
    wait_center_idle(&scene.data(), &[], WAIT_LIMIT);
    scene.edit("b", "sb", "f.txt", "one\ntwo-b\nthree\n");
    wait_for_ok("b conflict with main computed", || {
        let st = scene.status("b");
        if st["status"]["conflicts"]
            .as_array()
            .is_some_and(|cs| cs.iter().any(|c| c["with"].is_null()))
        {
            Ok(())
        } else {
            Err(format!("status={st}"))
        }
    });

    // Three blocked landing moments trigger computed `conflict` alarm from `repo.main_conflict.count`.
    let b1 = scene.stop("b", "sb", Some(0), false);
    assert_eq!(b1["decision"], "block", "{b1}");
    assert!(scene.stop("b", "sb", Some(0), true).is_null());
    assert!(scene.stop("b", "sb", Some(0), true).is_null());

    let raw = scene.state("b");
    assert!(
        raw["inbox"].get("alarms").is_none(),
        "inbox.alarms must not exist in persisted state: {raw}"
    );
    let st = scene.agent_status("b");
    assert!(
        st["alarms"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["kind"] == "conflict"),
        "conflict alarm must be computed dynamically from repo.main_conflict: {st}"
    );
}

#[test]
fn caught_up_skip_and_status_hide_agree_via_is_idle_without_work() {
    let scene = Scene::new("caught-up-idle-unified", &["a", "b"]);
    scene.agent(&scene.repo, &["install", "--json"]);
    scene.session_start("a", "sa");
    scene.read_file("a", "sa", "f.txt");
    scene.edit("a", "sa", "g.txt", "a edit g\n");

    // Land `a`'s change normally so `a` goes idle with no unlanded work.
    assert!(scene.stop("a", "sa", Some(0), false).is_null());
    scene.settle();
    assert_eq!(scene.state("a")["session"]["idle"]["state"], "idle");

    // `b` edits `f.txt` and lands -> `a` auto-catches up while idle.
    scene.edit("b", "sb", "f.txt", "b updated f\n");
    assert!(scene.stop("b", "sb", Some(0), false).is_null());
    common::wait_caught_up(&scene, "a", "f.txt", "b updated f\n");

    // Trigger refresh while `a` is idle: caught_up skips writing note AND status shows none.
    scene.agent(
        &scene.dir("a"),
        &[
            "tell", "--todo", "--key", "ping", "--to", "s1", "--text", "ping",
        ],
    );
    let words = scene.state("a")["inbox"]["notes"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert!(
        !words.iter().any(|w| w["key"] == "caught-up"),
        "idle directory without work must skip writing caught-up note: {words:?}"
    );
    let st = scene.agent_status("a");
    assert!(
        !st["held"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|w| w["key"] == "caught-up"),
        "status must agree with caught_up and show no caught-up: {st}"
    );
    let _ = Value::Null;
}

#[test]
fn codex_short_turn_idle_with_unlanded_work_raises_unlanded_alarm() {
    let scene = Scene::new("l10-unlanded", &["a"]);
    scene.config("aigit-agent.alarmAfter", "0");
    let dir_a = scene.dir("a");

    let edit_path = scene.write("a", "f.txt", "codex short edit\n");
    let post = json!({
        "hook_event_name": "PostToolUse",
        "session_id": "codex-1",
        "cwd": dir_a,
        "tool_name": "Edit",
        "tool_input": {"file_path": edit_path},
        "tool_response": {"ok": true}
    });
    assert!(
        scene
            .host_hook("codex", "PostToolUse", &post)
            .status
            .success()
    );

    let stop = json!({
        "hook_event_name": "Stop",
        "session_id": "codex-1",
        "cwd": dir_a,
        "stop_hook_active": false
    });
    assert!(scene.host_hook("codex", "Stop", &stop).status.success());
    scene.settle();
    // Stop landed the earlier edit and marked idle; a new unlanded version published
    // while idle must raise the computed `unlanded` alarm.
    scene.write("a", "f.txt", "codex unlanded while idle\n");
    let pub_out = scene.aigit(&dir_a, &["publish"]);
    assert_eq!(pub_out["ok"], true, "{pub_out}");

    let st = scene.agent_status("a");
    assert!(
        st["alarms"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["kind"] == "unlanded"),
        "long-idle workdir with unlanded changes must surface unlanded alarm: {st}"
    );
}

#[test]
fn main_checkout_warning_caps_listed_paths_at_eight_and_queues_on_agy() {
    let scene = Scene::new("main-warn-cap8", &["a"]);
    let a = scene.dir("a");
    let mut paths = Vec::new();
    for i in 1..=10 {
        let p = scene.repo.join(format!("m{i:02}.txt"));
        fs::write(&p, format!("dirty {i}\n")).unwrap();
        paths.push(p);
    }

    // Codex `apply_patch` writing 10 files into main checkout: lists 8 paths + `等 10 个`.
    scene.host_reply("codex", &common::base(&a, "s1", "SessionStart"));
    let patch: String = paths
        .iter()
        .map(|p| format!("*** Update File: {}\n@@\n+x\n", p.display()))
        .collect::<Vec<_>>()
        .join("");
    let codex_post = json!({
        "hook_event_name": "PostToolUse",
        "session_id": "s1",
        "cwd": a,
        "tool_name": "apply_patch",
        "tool_input": {"input": format!("*** Begin Patch\n{patch}*** End Patch\n")},
        "tool_response": {"ok": true}
    });
    let out = scene.host_hook("codex", "PostToolUse", &codex_post);
    assert!(out.status.success(), "{out:?}");
    let reply: Value = serde_json::from_slice(&out.stdout).unwrap_or(Value::Null);
    let said = Scene::said(&reply);
    assert!(
        said.contains("`m01.txt`") && said.contains("`m08.txt`") && !said.contains("`m09.txt`"),
        "must list at most 8 paths: {said}"
    );
    assert!(
        said.contains("等 10 个"),
        "must say 等 10 个 for 10 paths: {said}"
    );

    // agy silent PostToolUse queues the warning into inbox and delivers at PreInvocation.
    common::wake::agy_session_start(&scene, "a", "c-agy-main");
    let agy_post = json!({
        "hookEventName": "PostToolUse",
        "conversationId": "c-agy-main",
        "rootConversationId": "c-agy-main",
        "cwd": a,
        "toolCall": {"id": "t1", "name": "edit_file", "args": {"Path": paths[0]}},
        "result": "ok",
        "error": ""
    });
    let out = scene.host_hook("agy", "PostToolUse", &agy_post);
    assert!(out.status.success(), "{out:?}");
    let pre = scene.host_hook(
        "agy",
        "PreInvocation",
        &json!({
            "hookEventName": "PreInvocation",
            "conversationId": "c-agy-main",
            "rootConversationId": "c-agy-main",
            "cwd": a,
            "invocationNum": 2
        }),
    );
    assert!(pre.status.success(), "{pre:?}");
    let pre_txt = String::from_utf8_lossy(&pre.stdout);
    assert!(
        pre_txt.contains("改到了主检出") && pre_txt.contains("`m01.txt`"),
        "agy must deliver queued main-checkout warning at PreInvocation: {pre_txt}"
    );
}
