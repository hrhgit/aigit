//! Per-agent `caught-up`/`seen`/`last_files`, `caught-up` ancestor check,
//! partial/unconfirmed reads, and premise lazy-wait & stale-reset rules
//! (S-04, S-12, S-13, M-08, M-09, M-19).

mod common;

use aigit_agent::contract::Host;
use aigit_agent::hosts::agy::Agy;
use aigit_agent::hosts::claude::Claude;
use aigit_agent::hosts::codex::Codex;
use aigit_agent::hosts::dsh::Dsh;
use common::{Scene, Sub, post_tool, wait_for};
use serde_json::json;
use std::path::PathBuf;

/// Wait until `dir` has caught up to `main` and `file` there equals `text`.
fn wait_caught_up(scene: &Scene, dir: &str, file: &str, text: &str) {
    wait_for("main brought in", || {
        scene.status(dir)["caught_up_from"].is_string()
            && std::fs::read_to_string(scene.dir(dir).join(file))
                .ok()
                .as_deref()
                == Some(text)
    });
}

/// S-04: `caught_up` must verify `merge-base --is-ancestor` for `eff_start`
/// even when `eff_start == start`; otherwise a stale `state.repo.recorded` from
/// an earlier main causes `merge-tree` false conflicts and silently drops notes.
#[test]
fn s04_caught_up_verifies_is_ancestor_even_when_eff_start_equals_start() {
    let scene = Scene::new("s04-ancestor", &["a", "b"]);
    scene.session_start("b", "sb");
    // 1. `b` records V1 on M0 by editing `f.txt`.
    scene.edit("b", "sb", "f.txt", "b edited f\n");

    // 2. `a` lands `g.txt = "a1\n"` (M1); `b` catches up, refreshes (`caught_told = (M0, M1)`),
    //    and reads `g.txt` without publishing any new version (so `state.repo.recorded` stays V1 on M0).
    scene.edit("a", "sa", "g.txt", "a1\n");
    assert!(scene.stop("a", "sa", Some(0), false).is_null());
    wait_caught_up(&scene, "b", "g.txt", "a1\n");
    assert!(Scene::said(&scene.prompt("b", "sb")).is_empty());
    assert!(Scene::said(&scene.read_file("b", "sb", "g.txt")).is_empty());

    // 3. `a` lands `g.txt = "a2\n"` (M2); `b` catches up (start = M1, eff_start = M1,
    //    base = M2, recorded = V1 on M0). Editing `g.txt` directly must warn.
    scene.edit("a", "sa", "g.txt", "a2\n");
    assert!(scene.stop("a", "sa", Some(0), false).is_null());
    wait_caught_up(&scene, "b", "g.txt", "a2\n");
    let reply = scene.edit("b", "sb", "g.txt", "b stale overwrite\n");
    let said = Scene::said(&reply);
    assert!(
        said.contains("`g.txt`") && said.contains("刚被主干的新内容改过"),
        "S-04: caught-up must not be dropped when recorded predates eff_start: {reply}"
    );
}

/// S-13: `caught-up` and `seen` are tracked per `(agent, path)`:
/// (a) a subagent stopping does not drop main's `caught-up`;
/// (b) a subagent reading `f.txt` does not clear main's `caught-up`, and main
///     reading `g.txt` does not clear the subagent's `caught-up`;
/// (c) on agy, a secondary catch-up preserves queued `due` files.
#[test]
fn s13_caught_up_is_isolated_per_agent_and_preserves_due_on_secondary_catch_up() {
    // Part (a) & (b): Claude main + subagent S1 in worktree `b`.
    let scene = Scene::new("s13-per-agent", &["a", "b"]);
    let s1 = Sub {
        id: "s1",
        parent: None,
    };
    scene.session_start("b", "sb");
    scene.read_file("b", "sb", "f.txt");
    scene.sub_read("b", "sb", s1, "g.txt");
    scene.sub_edit("b", "sb", s1, "src/lib.rs", "pub fn s1() {}\n");

    // `a` lands changes to both `f.txt` and `g.txt`; `b` catches up.
    scene.edit("a", "sa", "f.txt", "main f1\n");
    scene.edit("a", "sa", "g.txt", "main g1\n");
    assert!(scene.stop("a", "sa", Some(0), false).is_null());
    wait_caught_up(&scene, "b", "f.txt", "main f1\n");
    wait_caught_up(&scene, "b", "g.txt", "main g1\n");

    // Trigger refresh via prompt.
    assert!(Scene::said(&scene.prompt("b", "sb")).is_empty());

    // (b1) Main reading `g.txt` must NOT clear S1's `caught-up` on `g.txt`.
    assert!(Scene::said(&scene.read_file("b", "sb", "g.txt")).is_empty());
    // (b2) S1 reading `f.txt` must NOT clear Main's `caught-up` on `f.txt`.
    assert!(Scene::said(&scene.sub_read("b", "sb", s1, "f.txt")).is_empty());

    // S1 editing `g.txt` without S1 re-reading must still warn S1.
    let s1_reply = scene.sub_edit("b", "sb", s1, "g.txt", "s1 overwrite g\n");
    let s1_said = Scene::said(&s1_reply);
    assert!(
        s1_said.contains("`g.txt`") && s1_said.contains("刚被主干的新内容改过"),
        "S-13(b1): main reading g.txt must not clear S1's caught-up: {s1_reply}"
    );

    // (a) S1 stops (`SubagentStop`): must drop S1's notes only, NOT Main's `caught-up` on `f.txt`.
    assert!(scene.sub_stop("b", "sb", s1, false).is_null());
    let main_reply = scene.edit("b", "sb", "f.txt", "main overwrite f\n");
    let main_said = Scene::said(&main_reply);
    assert!(
        main_said.contains("`f.txt`") && main_said.contains("刚被主干的新内容改过"),
        "S-13(a/b2): S1 reading f.txt or stopping must not wipe main's caught-up: {main_reply}"
    );

    // Part (c): agy secondary catch-up preserves queued `due` on `g.txt`.
    let scene_agy = Scene::new("s13-agy-due", &["a", "b"]);
    let dir_b = scene_agy.dir("b");
    let agy_post = |id: &str, name: &str, args: serde_json::Value| {
        let payload = json!({
            "hookEventName": "PostToolUse",
            "conversationId": "conv-b",
            "rootConversationId": "conv-b",
            "cwd": dir_b,
            "workspacePaths": [dir_b],
            "toolCall": {"id": id, "name": name, "args": args}
        });
        assert!(
            scene_agy
                .host_hook("agy", "PostToolUse", &payload)
                .status
                .success()
        );
    };
    agy_post("r1", "read_file", json!({"Path": dir_b.join("g.txt")}));
    agy_post("r2", "read_file", json!({"Path": dir_b.join("f.txt")}));

    // First catch-up changes `g.txt`.
    scene_agy.edit("a", "sa", "g.txt", "main g1\n");
    assert!(scene_agy.stop("a", "sa", Some(0), false).is_null());
    wait_caught_up(&scene_agy, "b", "g.txt", "main g1\n");

    // Step 1 on agy edits `g.txt` (PostToolUse cannot carry Context -> queues `g.txt` in `due`).
    scene_agy.write("b", "g.txt", "b edited g\n");
    agy_post("e1", "edit_file", json!({"Path": dir_b.join("g.txt")}));
    // Step 2 edits unrelated `x.txt` (parallel tool call before PreInvocation).
    scene_agy.write("b", "x.txt", "unrelated\n");
    agy_post("e2", "edit_file", json!({"Path": dir_b.join("x.txt")}));

    // Second catch-up changes `f.txt` before PreInvocation!
    scene_agy.edit("a", "sa", "f.txt", "main f2\n");
    assert!(scene_agy.stop("a", "sa", Some(0), false).is_null());
    wait_caught_up(&scene_agy, "b", "f.txt", "main f2\n");
    // Refresh sees the second catch-up via another edit on `x.txt`.
    scene_agy.write("b", "x.txt", "unrelated 2\n");
    agy_post("e3", "edit_file", json!({"Path": dir_b.join("x.txt")}));

    // PreInvocation must STILL deliver the queued `due` warning for `g.txt`!
    let pre = json!({
        "hookEventName": "PreInvocation",
        "conversationId": "conv-b",
        "rootConversationId": "conv-b",
        "cwd": dir_b,
        "workspacePaths": [dir_b],
        "invocationNum": 1
    });
    let out = scene_agy.host_hook("agy", "PreInvocation", &pre);
    assert!(out.status.success(), "{out:?}");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("`g.txt`") && stdout.contains("刚被主干的新内容改过"),
        "S-13(c): secondary catch-up must preserve queued `due` on g.txt: {stdout}"
    );
}

/// M-19: `last_files` is per agent so an interleaved subagent read does not
/// erase main's `last_files` before a one-step-late `tell` arrives.
#[test]
fn m19_last_files_is_per_agent_so_subagent_read_does_not_wipe_main_one_step_late() {
    let scene = Scene::new("m19-last-files", &["a"]);
    scene.session_start("a", "sa");
    // 1. Main edits `f.txt`.
    scene.edit("a", "sa", "f.txt", "main edit f\n");
    // 2. Subagent S1 runs a read-only call on `g.txt` (empty `step.files` for S1).
    scene.sub_read(
        "a",
        "sa",
        Sub {
            id: "s1",
            parent: None,
        },
        "g.txt",
    );
    // 3. `tell` arrives for `f.txt` (one step late for Main).
    let told = scene.agent(
        &scene.dir("a"),
        &[
            "tell",
            "--key",
            "late-f",
            "--path",
            "f.txt",
            "--text",
            "aigit-x：f.txt 刚改完有说明",
        ],
    );
    assert_eq!(told["ok"], true, "{told}");
    // 4. Main's next step (reading `g.txt`) must still receive the one-step-late note!
    let reply = scene.read_file("a", "sa", "g.txt");
    let said = Scene::said(&reply);
    assert!(
        said.contains("f.txt 刚改完有说明"),
        "M-19: subagent read must not wipe main's last_files for one-step-late delivery: {reply}"
    );
}

/// S-12: partial-range reads across all 4 hosts are excluded from `Tool::reads`
/// (while remaining in `Tool::looks`), and Codex `read_file` with `tool.ok == None`
/// (plain-string error) does not silently clear `caught-up`.
#[test]
fn s12_partial_reads_and_codex_unknown_ok_reads_do_not_clear_caught_up() {
    // 1. Host adapter checks across all 4 hosts.
    let claude_partial = Claude
        .parse(
            Some("PostToolUse"),
            &json!({
                "hook_event_name": "PostToolUse",
                "tool_name": "Read",
                "tool_input": {"file_path": "f.txt", "offset": 10, "limit": 20},
                "tool_response": {"type": "text"}
            }),
        )
        .unwrap()
        .unwrap()
        .tool
        .unwrap();
    assert!(
        claude_partial.reads.is_empty(),
        "Claude partial Read must not be in reads"
    );
    assert_eq!(claude_partial.looks, vec![PathBuf::from("f.txt")]);

    let claude_pages = Claude
        .parse(
            Some("PostToolUse"),
            &json!({
                "hook_event_name": "PostToolUse",
                "tool_name": "Read",
                "tool_input": {"file_path": "doc.pdf", "pages": "1-3"},
                "tool_response": {"type": "text"}
            }),
        )
        .unwrap()
        .unwrap()
        .tool
        .unwrap();
    assert!(
        claude_pages.reads.is_empty(),
        "Claude pages Read must not be in reads"
    );
    assert_eq!(claude_pages.looks, vec![PathBuf::from("doc.pdf")]);

    let agy_partial = Agy
        .parse(
            Some("PostToolUse"),
            &json!({
                "hookEventName": "PostToolUse",
                "toolCall": {
                    "id": "t1",
                    "name": "read_file",
                    "args": {"Path": "f.txt", "StartLine": 1, "EndLine": 20}
                }
            }),
        )
        .unwrap()
        .unwrap()
        .tool
        .unwrap();
    assert!(
        agy_partial.reads.is_empty(),
        "agy StartLine/EndLine must not be in reads"
    );
    assert_eq!(agy_partial.looks, vec![PathBuf::from("f.txt")]);

    let agy_byte_offset = Agy
        .parse(
            Some("PostToolUse"),
            &json!({
                "hookEventName": "PostToolUse",
                "toolCall": {
                    "id": "t2",
                    "name": "read_file",
                    "args": {"Path": "f.txt", "ByteOffset": 4096}
                }
            }),
        )
        .unwrap()
        .unwrap()
        .tool
        .unwrap();
    assert!(
        agy_byte_offset.reads.is_empty(),
        "agy ByteOffset must not be in reads"
    );
    assert_eq!(agy_byte_offset.looks, vec![PathBuf::from("f.txt")]);

    let codex_partial = Codex
        .parse(
            Some("PostToolUse"),
            &json!({
                "hook_event_name": "PostToolUse",
                "tool_name": "read_file",
                "tool_input": {"file_path": "f.txt", "offset": 1, "limit": 50},
                "tool_response": {"success": true}
            }),
        )
        .unwrap()
        .unwrap()
        .tool
        .unwrap();
    assert!(
        codex_partial.reads.is_empty(),
        "Codex offset/limit must not be in reads"
    );
    assert_eq!(codex_partial.looks, vec![PathBuf::from("f.txt")]);

    let dsh_partial_read = Dsh
        .parse(
            Some("after-tool"),
            &json!({
                "hook": "after-tool",
                "tool_name": "read",
                "tool_input": {"file_path": "f.txt", "offset": 5, "limit": 10},
                "tool_result": {"is_error": false}
            }),
        )
        .unwrap()
        .unwrap()
        .tool
        .unwrap();
    assert!(
        dsh_partial_read.reads.is_empty(),
        "dsh read offset/limit must not be in reads"
    );
    assert_eq!(dsh_partial_read.looks, vec![PathBuf::from("f.txt")]);

    let dsh_view_range = Dsh
        .parse(
            Some("after-tool"),
            &json!({
                "hook": "after-tool",
                "tool_name": "str_replace_editor",
                "tool_input": {"command": "view", "path": "f.txt", "view_range": [1, 10]},
                "tool_result": {"is_error": false}
            }),
        )
        .unwrap()
        .unwrap()
        .tool
        .unwrap();
    assert!(
        dsh_view_range.reads.is_empty(),
        "dsh view_range must not be in reads"
    );
    assert_eq!(dsh_view_range.looks, vec![PathBuf::from("f.txt")]);

    // 2. End-to-end: partial Read and Codex failed read (`tool.ok == None`)
    //    must NOT silently clear `caught-up`.
    let scene = Scene::new("s12-e2e", &["a", "b"]);
    scene.session_start("b", "sb");
    scene.read_file("b", "sb", "g.txt");
    scene.edit("a", "sa", "g.txt", "line1\nline2-changed\n");
    assert!(scene.stop("a", "sa", Some(0), false).is_null());
    wait_caught_up(&scene, "b", "g.txt", "line1\nline2-changed\n");

    // Claude partial Read (only line 1) must NOT clear caught-up.
    let partial = post_tool(
        &scene.dir("b"),
        "sb",
        "Read",
        json!({"file_path": scene.dir("b").join("g.txt"), "offset": 1, "limit": 1}),
    );
    assert!(Scene::said(&scene.hook(&partial)).is_empty());

    // Codex read_file returning plain-string error (`tool.ok == None`) must NOT clear caught-up.
    let codex_err = json!({
        "session_id": "sb",
        "cwd": scene.dir("b"),
        "hook_event_name": "PostToolUse",
        "tool_name": "read_file",
        "tool_input": {"file_path": scene.dir("b").join("g.txt")},
        "tool_response": "Error: permission denied"
    });
    assert!(
        scene
            .host_hook("codex", "PostToolUse", &codex_err)
            .status
            .success()
    );

    // Editing `g.txt` afterwards must STILL warn!
    let reply = scene.edit("b", "sb", "g.txt", "overwrite without full read\n");
    let said = Scene::said(&reply);
    assert!(
        said.contains("`g.txt`") && said.contains("刚被主干的新内容改过"),
        "S-12: partial Read and Codex plain-string error read must not clear caught-up: {reply}"
    );
}

/// M-08: lazy `Wait` config loading must happen AFTER `due_tree` is updated
/// inside `deliver::say_read`, so a same-second follow-up edit waits for
/// `confirmWait` instead of immediately delivering with `MAYBE_STALE`.
#[test]
fn m08_lazy_confirm_wait_loads_after_due_tree_update_in_same_second() {
    let scene = Scene::new("m08-lazy-wait", &["a"]);
    scene.config("aigit-agent.confirmWait", "60");
    scene.session_start("a", "sa");
    // Step 1: edit `f.txt` -> V1 (tree T1).
    scene.edit("a", "sa", "f.txt", "v1\n");
    let v1 = scene.status("a")["status"]["version"]["commit"]
        .as_str()
        .unwrap()
        .to_string();
    // Teller hangs todo on `f.txt` and `g.txt` for V1 -> `f.txt` in `last_files`
    // sets `due = ["f.txt"]` and `due_tree = T1`.
    let told = scene.agent(
        &scene.dir("a"),
        &[
            "tell",
            "--key",
            "check-v1",
            "--todo",
            "--version",
            &v1,
            "--path",
            "f.txt",
            "--path",
            "g.txt",
            "--text",
            "aigit-x：v1 需要核对",
        ],
    );
    assert_eq!(told["ok"], true, "{told}");

    // Step 2 (same second): edit `g.txt` -> V2 (tree T2 != T1).
    // Must load `confirmWait = 60` and WAIT (not emit immediately with MAYBE_STALE).
    let reply = scene.edit("a", "sa", "g.txt", "v2\n");
    let said = Scene::said(&reply);
    assert!(
        said.is_empty(),
        "M-08: word must wait for confirmWait after due_tree updates to T2, got: {said}"
    );
    let st = scene.agent_status("a");
    let held = st["held"].as_array().unwrap();
    assert_eq!(held.len(), 1, "{st}");
    assert_eq!(held[0]["key"], "check-v1", "{st}");
    assert_eq!(held[0]["reason"], "unconfirmed", "{st}");
}

/// M-09: when a word's premise became stale (`stale_since` set) and the agent
/// reverts files back to the word's `version_tree`, `stale_since` is cleared
/// and the word is delivered cleanly without `MAYBE_STALE`.
#[test]
fn m09_reverting_files_clears_stale_since_and_drops_maybe_stale() {
    let scene = Scene::new("m09-stale-reset", &["a"]);
    scene.config("aigit-agent.confirmWait", "60");
    scene.session_start("a", "sa");
    // Step 1: edit `f.txt` to `"v1\n"` -> V1 (T1).
    scene.edit("a", "sa", "f.txt", "v1\n");
    let v1 = scene.status("a")["status"]["version"]["commit"]
        .as_str()
        .unwrap()
        .to_string();
    // Clear `last_files` so `tell` does not set `due_tree = T1`.
    scene.read_file("a", "sa", "g.txt");
    let told = scene.agent(
        &scene.dir("a"),
        &[
            "tell",
            "--key",
            "v1-note",
            "--version",
            &v1,
            "--path",
            "f.txt",
            "--text",
            "aigit-x：v1 附注",
        ],
    );
    assert_eq!(told["ok"], true, "{told}");

    // Step 2: edit `f.txt` to `"v2\n"` (T2 != T1) -> enters unconfirmed wait, sets `stale_since`.
    let reply_v2 = scene.edit("a", "sa", "f.txt", "v2\n");
    assert!(
        Scene::said(&reply_v2).is_empty(),
        "should wait while behind: {reply_v2}"
    );
    assert!(
        scene.state("a")["inbox"]["words"][0]["premise"]["stale_since"].is_u64(),
        "stale_since must be recorded when held behind"
    );

    // Step 3: revert `f.txt` back to `"v1\n"` (tree matches T1 again!).
    // Must deliver immediately WITHOUT `可能已经过时`!
    let reply_back = scene.edit("a", "sa", "f.txt", "v1\n");
    let said = Scene::said(&reply_back);
    assert!(
        said.contains("v1 附注"),
        "M-09: reverting to premise tree must deliver word immediately: {reply_back}"
    );
    assert!(
        !said.contains("可能已经过时"),
        "M-09: reverted premise must not carry MAYBE_STALE suffix: {said}"
    );
}
