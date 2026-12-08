//! Cross-directory write attribution, session ownership, nested worktrees,
//! deferred one-shot notes, and main-checkout lookup caching
//! (S-01, S-05, M-16, M-24).

mod common;

use common::{Scene, post_tool};
use serde_json::{Value, json};
use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

fn gits_of_hook(scene: &Scene, trace_name: &str, hook_name: &str, payload: &Value) -> Vec<String> {
    let trace = scene.root.join(trace_name);
    fs::create_dir_all(&trace).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_aigit-agent"));
    cmd.args(["hook", "claude", hook_name])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    scene.env(&mut cmd);
    cmd.env("GIT_TRACE2_EVENT", &trace);
    let mut child = cmd.spawn().unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(payload.to_string().as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{out:?}");
    let mut gits = vec![];
    for file in fs::read_dir(&trace).unwrap() {
        for line in fs::read_to_string(file.unwrap().path()).unwrap().lines() {
            let Ok(event) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            if event["event"] != "start" {
                continue;
            }
            let argv = event["argv"].as_array().unwrap();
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

/// S-01: cross-directory Read/Grep stays on caller's `cwd`, and cross-directory
/// explicit write records a version in the target directory without hijacking
/// its session, idle state, held notes, or readlog.
#[test]
fn s01_cross_dir_read_and_write_do_not_hijack_target_session_or_readlog() {
    let scene = Scene::new("s01-cross-dir", &["a", "b"]);
    scene.session_start("a", "sa");
    scene.session_start("b", "sb");
    scene.read_file("b", "sb", "f.txt");
    let told = scene.agent(
        &scene.dir("b"),
        &[
            "tell",
            "--key",
            "keep-note",
            "--path",
            "f.txt",
            "--text",
            "aigit-x：留给 b 的附注",
        ],
    );
    assert_eq!(told["ok"], true, "{told}");
    let told_g = scene.agent(
        &scene.dir("b"),
        &[
            "tell",
            "--key",
            "note-g",
            "--path",
            "g.txt",
            "--text",
            "aigit-x：g.txt 附注",
        ],
    );
    assert_eq!(told_g["ok"], true, "{told_g}");
    assert!(scene.stop("b", "sb", Some(0), false).is_null());

    let before = scene.agent_status("b");
    assert_eq!(before["session"], "sb", "{before}");
    assert!(before["idle"].is_u64(), "{before}");
    assert_eq!(before["read"], json!(["f.txt"]), "{before}");
    assert_eq!(before["held"].as_array().unwrap().len(), 2, "{before}");

    // 1. Cross-dir Read & Grep from `a` into `b` must not touch `b` at all.
    let read_b = post_tool(
        &scene.dir("a"),
        "sa",
        "Read",
        json!({"file_path": scene.dir("b").join("g.txt")}),
    );
    assert!(Scene::said(&scene.hook(&read_b)).is_empty());
    let grep_b = post_tool(
        &scene.dir("a"),
        "sa",
        "Grep",
        json!({"pattern": "fn", "path": scene.dir("b").join("src")}),
    );
    assert!(Scene::said(&scene.hook(&grep_b)).is_empty());

    let after_read = scene.agent_status("b");
    assert_eq!(
        after_read["session"], "sb",
        "S-01 read hijack: {after_read}"
    );
    assert!(
        after_read["idle"].is_u64(),
        "S-01 read cleared idle: {after_read}"
    );
    assert_eq!(
        after_read["read"],
        json!(["f.txt"]),
        "S-01 readlog wiped: {after_read}"
    );
    assert_eq!(
        after_read["held"].as_array().unwrap().len(),
        2,
        "S-01 read destroyed held notes: {after_read}"
    );

    // 2. Cross-dir explicit Edit from `a` into `b`: records version in `b`,
    //    reports direct note on `g.txt` to visitor, and leaves `b`'s session,
    //    idle state, readlog, and held words intact.
    let path_g = scene.write("b", "g.txt", "visitor edit from a\n");
    let edit_b = post_tool(&scene.dir("a"), "sa", "Edit", json!({"file_path": path_g}));
    let reply = scene.hook(&edit_b);
    let said = Scene::said(&reply);
    assert!(
        said.contains("g.txt 附注"),
        "visitor write should hear word directly hung on g.txt: {reply}"
    );
    assert!(
        !said.contains("留给 b 的附注"),
        "visitor write must not hear unrelated words: {reply}"
    );

    let b_status = scene.status("b");
    assert!(b_status["status"]["version"].is_object(), "{b_status}");
    assert_eq!(
        b_status["status"]["version"]["who"]["agent"], "claude/sa",
        "visitor write should attribute version to visitor session: {b_status}"
    );

    let after_write = scene.agent_status("b");
    assert_eq!(
        after_write["session"], "sb",
        "S-01 write hijack: {after_write}"
    );
    assert!(
        after_write["idle"].is_u64(),
        "S-01 write cleared idle: {after_write}"
    );
    assert_eq!(
        after_write["read"],
        json!(["f.txt"]),
        "S-01 write wiped readlog: {after_write}"
    );
    assert_eq!(
        after_write["held"].as_array().unwrap().len(),
        2,
        "S-01 write must preserve b's held notes for sb: {after_write}"
    );
}

/// S-05: nested worktree under `<repo>/.claude/worktrees/agent-1` must warn
/// when writing to `<repo>/f.txt` (main checkout), and a sibling worktree writing
/// into that nested worktree must record there without a false main-checkout warning.
#[test]
fn s05_nested_worktree_warns_on_main_write_and_sibling_write_does_not_false_warn() {
    let scene = Scene::new("s05-nested-wt", &["b"]);
    let nested_rel = ".claude/worktrees/agent-1";
    let nested_dir = scene.repo.join(nested_rel);
    fs::create_dir_all(nested_dir.parent().unwrap()).unwrap();
    let connected = scene.aigit(&scene.repo, &["connect", nested_rel]);
    assert_eq!(connected["ok"], true, "{connected}");

    // 1. From nested worktree, writing a file in the main checkout (`scene.repo/f.txt`)
    //    must emit the main-checkout warning and not create state for main checkout.
    let main_file = scene.repo.join("f.txt");
    fs::write(&main_file, "nested wrote main\n").unwrap();
    let reply1 = scene.hook(&post_tool(
        &nested_dir,
        "s-nested",
        "Edit",
        json!({"file_path": main_file}),
    ));
    let said1 = Scene::said(&reply1);
    assert!(
        said1.contains("主检出") && said1.contains("`f.txt`"),
        "S-05(a): nested worktree writing main checkout must warn: {reply1}"
    );
    let repo_root = scene.git(&scene.repo, &["rev-parse", "--show-toplevel"]);
    let all_dirs = scene.agent(&scene.repo, &["status", "--json"]);
    assert!(
        !all_dirs["dirs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d["dir"] == repo_root.as_str()),
        "S-05(a): must not create state file for main checkout: {all_dirs}"
    );

    // 2. From sibling worktree `b`, writing a file in the nested worktree must
    //    record a version in the nested worktree and emit NO main-checkout warning.
    let nested_g = nested_dir.join("g.txt");
    fs::write(&nested_g, "from sibling b\n").unwrap();
    let reply2 = scene.hook(&post_tool(
        &scene.dir("b"),
        "sb",
        "Edit",
        json!({"file_path": nested_g}),
    ));
    let said2 = Scene::said(&reply2);
    assert!(
        !said2.contains("主检出"),
        "S-05(b): writing to nested worktree must not falsely warn about main checkout: {reply2}"
    );
    let nested_st = scene.aigit(&nested_dir, &["status"]);
    assert!(
        nested_st["status"]["version"].is_object(),
        "S-05(b): write should be recorded in nested worktree: {nested_st}"
    );

    // 3. From outside any aigit worktree (`scene.root`), writing into main checkout
    //    must still warn without creating state for main checkout.
    fs::write(&main_file, "outside wrote main\n").unwrap();
    let reply3 = scene.hook(&post_tool(
        &scene.root,
        "s-out",
        "Edit",
        json!({"file_path": main_file}),
    ));
    let said3 = Scene::said(&reply3);
    assert!(
        said3.contains("主检出") && said3.contains("`f.txt`"),
        "S-05(c): outside cwd writing main checkout must warn: {reply3}"
    );
}

/// M-16: on agy (cannot carry Context on PostToolUse), writing to main checkout
/// as the last step of a turn followed by `Stop` must clear the deferred note
/// instead of leaving a permanent zombie `main-checkout-write` word in `status`.
#[test]
fn m16_agy_main_checkout_warning_cleared_on_stop_without_zombie_word() {
    let scene = Scene::new("m16-deferred-notes", &["a"]);
    let dir_a = scene.dir("a");
    let main_file = scene.repo.join("f.txt");
    fs::write(&main_file, "agy wrote main\n").unwrap();

    let post = json!({
        "hookEventName": "PostToolUse",
        "conversationId": "conv-m16",
        "rootConversationId": "conv-m16",
        "cwd": dir_a,
        "workspacePaths": [dir_a],
        "toolCall": {"id": "t1", "name": "edit_file", "args": {"Path": main_file}}
    });
    assert!(
        scene
            .host_hook("agy", "PostToolUse", &post)
            .status
            .success()
    );

    // Stop immediately without a PreInvocation -> deferred note must be cleared.
    let stop = json!({
        "hookEventName": "Stop",
        "conversationId": "conv-m16",
        "rootConversationId": "conv-m16",
        "cwd": dir_a,
        "workspacePaths": [dir_a],
        "terminationReason": "NO_TOOL_CALL",
        "fullyIdle": true,
        "error": "",
        "continuationActive": false
    });
    assert!(scene.host_hook("agy", "Stop", &stop).status.success());

    let st = scene.agent_status("a");
    assert_eq!(
        st["held"],
        json!([]),
        "M-16: Stop must clear deferred main-checkout warning with no zombie word: {st}"
    );
    let pre = json!({
        "hookEventName": "PreInvocation",
        "conversationId": "conv-m16",
        "rootConversationId": "conv-m16",
        "cwd": dir_a,
        "workspacePaths": [dir_a],
        "invocationNum": 1
    });
    let out = scene.host_hook("agy", "PreInvocation", &pre);
    assert!(
        !String::from_utf8_lossy(&out.stdout).contains("主检出"),
        "M-16: deferred note must not leak into next turn: {}",
        String::from_utf8_lossy(&out.stdout)
    );
}

/// M-24: cross-dir Read and same-worktree subdir->sibling Edit must spawn zero
/// `git worktree` calls; an actual main-checkout write caches `main_checkout`
/// in `Place` and spawns `git worktree` at most once (not twice).
#[test]
fn m24_cross_dir_read_and_subdir_edit_skip_main_checkout_and_main_write_caches() {
    let scene = Scene::new("m24-main-cache", &["a"]);
    scene.session_start("a", "sa");

    // 1. Cross-dir Read pointing at main checkout: zero `git worktree` calls.
    let read_main = post_tool(
        &scene.dir("a"),
        "sa",
        "Read",
        json!({"file_path": scene.repo.join("f.txt")}),
    );
    let gits_read = gits_of_hook(&scene, "trace-m24-read", "PostToolUse", &read_main);
    assert!(
        !gits_read.iter().any(|g| g == "worktree"),
        "M-24: cross-dir Read must not call git worktree: {gits_read:?}"
    );

    // 2. From subdirectory `a/src`, editing `a/f.txt` (same worktree): zero `git worktree`.
    let sub_cwd = scene.dir("a").join("src");
    let edit_sibling = post_tool(
        &sub_cwd,
        "sa",
        "Edit",
        json!({"file_path": scene.write("a", "f.txt", "from subdir\n")}),
    );
    let gits_sub = gits_of_hook(&scene, "trace-m24-sub", "PostToolUse", &edit_sibling);
    assert!(
        !gits_sub.iter().any(|g| g == "worktree"),
        "M-24: subdir->sibling Edit in same worktree must not call git worktree: {gits_sub:?}"
    );

    // 3. Actual write from `a` into main checkout: `git worktree` runs at most once.
    let main_file = scene.repo.join("f.txt");
    fs::write(&main_file, "main edit once\n").unwrap();
    let edit_main = post_tool(
        &scene.dir("a"),
        "sa",
        "Edit",
        json!({"file_path": Path::new(&main_file)}),
    );
    let gits_main = gits_of_hook(&scene, "trace-m24-main", "PostToolUse", &edit_main);
    let wt_count = gits_main
        .iter()
        .filter(|g| g.as_str() == "worktree")
        .count();
    assert!(
        wt_count <= 1,
        "M-24: main-checkout write must cache main_checkout (at most 1 worktree call), got {wt_count}: {gits_main:?}"
    );
}
