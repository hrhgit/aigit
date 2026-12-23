//! Main caught up into a work directory (docs/plus/agent/delivery.md,
//! `caught-up`): a note hung on the files whose content in the
//! directory changed, not on its own work coming back from main; said when
//! the agent changes one of them or reads it again, once.

use crate::common;

use common::{Scene, wait_caught_up, wait_dir_caught_up, wait_for_ok};

const TOLD: &str = "`g.txt`（第 1 行） 刚被主干的新内容改过，请重新读一下，再核对你这次的修改。";

#[test]
fn own_landing_brought_back_is_not_told() {
    let scene = Scene::new("caught-own", &["a"]);
    scene.session_start("a", "sa");
    scene.edit("a", "sa", "src/lib.rs", "pub fn x() { 1; }\n");
    assert!(scene.stop("a", "sa", Some(0), false).is_null());
    assert_eq!(scene.on_main("src/lib.rs").unwrap(), "pub fn x() { 1; }\n");
    wait_dir_caught_up(&scene, "a");
    assert!(Scene::said(&scene.prompt("a", "sa")).is_empty());
    assert!(
        scene.state("a")["repo"]["caught_told"].is_array(),
        "it was looked at"
    );
    let said = Scene::said(&scene.edit("a", "sa", "src/lib.rs", "pub fn x() { 11; }\n"));
    assert!(said.is_empty(), "{said}");
}

#[test]
fn another_landing_brought_in_is_said_when_its_file_is_changed() {
    let scene = Scene::new("caught-other", &["a", "b"]);
    scene.session_start("b", "sb");
    // b read g.txt before a's landing arrived; b also has work in another file.
    scene.read_file("b", "sb", "g.txt");
    // b has work of its own in another file, not landed: changing f.txt
    // below lands that older version, and g.txt must still not count as a
    // conflict with main (docs/core/merge.md, "基础").
    scene.edit("b", "sb", "src/lib.rs", "pub fn x() { 2; }\n");
    scene.edit("a", "sa", "g.txt", "from a\n");
    assert!(scene.stop("a", "sa", Some(0), false).is_null());
    wait_caught_up(&scene, "b", "g.txt", "from a\n");
    // Not at the start of a turn, not at a change elsewhere.
    assert!(Scene::said(&scene.prompt("b", "sb")).is_empty());
    let said = Scene::said(&scene.edit("b", "sb", "f.txt", "b\n"));
    assert!(said.is_empty(), "{said}");
    let held = &scene.agent_status("b")["held"];
    assert_eq!(held[0]["paths"], serde_json::json!(["g.txt"]), "{held}");
    // Changing it: said in that result, once.
    let said = Scene::said(&scene.edit("b", "sb", "g.txt", "from a\nand b\n"));
    assert!(said.starts_with("（aigit 附注）"), "{said}");
    assert!(said.contains(TOLD), "{said}");
    let said = Scene::said(&scene.edit("b", "sb", "g.txt", "from a\nand b again\n"));
    assert!(said.is_empty(), "{said}");
    // A note never comes at the end of a turn.
    assert!(scene.stop("b", "sb", None, false).is_null());
}

#[test]
fn own_and_another_landing_brought_in_together_name_only_the_other() {
    let scene = Scene::new("caught-both", &["a", "b"]);
    scene.session_start("b", "sb");
    scene.read_file("b", "sb", "g.txt");
    scene.edit("b", "sb", "src/lib.rs", "pub fn x() { 3; }\n");
    assert!(scene.stop("b", "sb", Some(0), false).is_null());
    scene.settle();
    assert_eq!(scene.on_main("src/lib.rs").unwrap(), "pub fn x() { 3; }\n");
    scene.edit("a", "sa", "g.txt", "from a\n");
    assert!(scene.stop("a", "sa", Some(0), false).is_null());
    // No hook in b in between: both come in as one stretch.
    wait_caught_up(&scene, "b", "g.txt", "from a\n");
    scene.prompt("b", "sb");
    let held = &scene.agent_status("b")["held"];
    assert_eq!(held.as_array().unwrap().len(), 1, "{held}");
    assert_eq!(held[0]["paths"], serde_json::json!(["g.txt"]), "{held}");
    let said = Scene::said(&scene.edit("b", "sb", "g.txt", "from a\nb\n"));
    assert!(said.contains(TOLD), "{said}");
}

#[test]
fn a_file_read_again_after_main_came_in_clears_note_silently() {
    let scene = Scene::new("caught-read", &["a", "b"]);
    scene.session_start("b", "sb");
    // Agent reads g.txt BEFORE main's new content lands.
    assert!(Scene::said(&scene.read_file("b", "sb", "g.txt")).is_empty());
    scene.edit("a", "sa", "g.txt", "from a\n");
    assert!(scene.stop("a", "sa", Some(0), false).is_null());
    wait_caught_up(&scene, "b", "g.txt", "from a\n");
    // Reading it again sees the newest content and silently clears the caught-up note.
    let said = Scene::said(&scene.read_file("b", "sb", "g.txt"));
    assert!(
        said.is_empty(),
        "read must clear caught-up silently: {said}"
    );
    assert_eq!(scene.agent_status("b")["held"], serde_json::json!([]));
    // Editing after re-reading says nothing either.
    let said = Scene::said(&scene.edit("b", "sb", "g.txt", "from a\nread first\n"));
    assert!(said.is_empty(), "{said}");
    assert_eq!(scene.agent_status("b")["held"], serde_json::json!([]));
}

#[test]
fn first_read_after_main_landed_before_work_is_not_told() {
    // 建目录 → 主干落地改 f、g → agent 才第一次读 → 不该有这条（无论有无 SessionStart）。
    let scene = Scene::new("caught-preexisting", &["a", "b", "c"]);
    scene.edit("a", "sa", "f.txt", "one\ntwo-from-a\nthree\n");
    scene.edit("a", "sa", "g.txt", "g-from-a\n");
    assert!(scene.stop("a", "sa", Some(0), false).is_null());
    wait_caught_up(&scene, "b", "f.txt", "one\ntwo-from-a\nthree\n");
    wait_caught_up(&scene, "c", "g.txt", "g-from-a\n");

    // b starts a session after main already caught up, then reads & edits f.txt.
    scene.session_start("b", "sb");
    let said = Scene::said(&scene.read_file("b", "sb", "f.txt"));
    assert!(said.is_empty(), "{said}");
    let said = Scene::said(&scene.edit("b", "sb", "f.txt", "one\ntwo-from-a\nthree-b\n"));
    assert!(said.is_empty(), "{said}");

    // c never ran SessionStart: its very first hook is reading g.txt, then editing g.txt.
    let said = Scene::said(&scene.read_file("c", "sc", "g.txt"));
    assert!(said.is_empty(), "{said}");
    let said = Scene::said(&scene.edit("c", "sc", "g.txt", "g-from-a\nc\n"));
    assert!(said.is_empty(), "{said}");
}

#[test]
fn read_after_m1_then_unrelated_m2_does_not_falsely_report_first_file() {
    let scene = Scene::new("caught-later-unrelated", &["a", "b"]);
    // M1 changes f.txt and merges into b BEFORE b ever reads f.txt.
    scene.edit("a", "sa", "f.txt", "one\nm1\nthree\n");
    assert!(scene.stop("a", "sa", Some(0), false).is_null());
    wait_caught_up(&scene, "b", "f.txt", "one\nm1\nthree\n");

    // b's first read of f.txt (without SessionStart or on-event) sees M1.
    assert!(Scene::said(&scene.read_file("b", "sb", "f.txt")).is_empty());

    // M2 changes unrelated g.txt and merges into b.
    scene.edit("a", "sa", "g.txt", "m2\n");
    assert!(scene.stop("a", "sa", Some(0), false).is_null());
    wait_caught_up(&scene, "b", "g.txt", "m2\n");

    // f.txt has NOT changed since b read it at M1: neither reading nor editing it warns.
    assert!(Scene::said(&scene.read_file("b", "sb", "f.txt")).is_empty());
    assert!(Scene::said(&scene.edit("b", "sb", "f.txt", "one\nm1\nthree-b\n")).is_empty());
}

#[test]
fn several_files_brought_in_are_told_at_the_first_change_of_each() {
    let scene = Scene::new("caught-many", &["a", "b"]);
    scene.session_start("b", "sb");
    scene.read_file("b", "sb", "g.txt");
    scene.read_file("b", "sb", "src/lib.rs");
    scene.edit("a", "sa", "g.txt", "new g\n");
    scene.edit("a", "sa", "src/lib.rs", "pub fn x() { 3; }\n");
    assert!(scene.stop("a", "sa", Some(0), false).is_null());
    wait_caught_up(&scene, "b", "g.txt", "new g\n");
    wait_caught_up(&scene, "b", "src/lib.rs", "pub fn x() { 3; }\n");
    let said = Scene::said(&scene.edit("b", "sb", "g.txt", "new g\nb\n"));
    assert!(said.contains(TOLD), "{said}");
    assert!(!said.contains("src/lib.rs"), "{said}");
    assert!(Scene::said(&scene.edit("b", "sb", "g.txt", "new g\nb2\n")).is_empty());
    let said = Scene::said(&scene.edit("b", "sb", "src/lib.rs", "pub fn x() { 4; }\n"));
    assert!(
        said.contains(
            "`src/lib.rs`（第 1 行） 刚被主干的新内容改过，请重新读一下，再核对你这次的修改。"
        ),
        "{said}"
    );
    assert!(!said.contains("g.txt"), "{said}");
    assert!(Scene::said(&scene.edit("b", "sb", "src/lib.rs", "pub fn x() { 5; }\n")).is_empty());
}

#[test]
fn reading_one_of_several_brought_in_files_clears_only_that_file() {
    let scene = Scene::new("caught-many-read", &["a", "b"]);
    scene.session_start("b", "sb");
    scene.read_file("b", "sb", "g.txt");
    scene.read_file("b", "sb", "src/lib.rs");
    scene.edit("a", "sa", "g.txt", "new g\n");
    scene.edit("a", "sa", "src/lib.rs", "pub fn x() { 3; }\n");
    assert!(scene.stop("a", "sa", Some(0), false).is_null());
    wait_caught_up(&scene, "b", "g.txt", "new g\n");
    wait_caught_up(&scene, "b", "src/lib.rs", "pub fn x() { 3; }\n");
    scene.prompt("b", "sb");
    // Reading g.txt silently clears only g.txt; src/lib.rs remains held.
    let said = Scene::said(&scene.read_file("b", "sb", "g.txt"));
    assert!(said.is_empty(), "read must clear silently: {said}");
    // g.txt was cleared when read: editing it says nothing.
    assert!(Scene::said(&scene.edit("b", "sb", "g.txt", "new g\nb\n")).is_empty());
    // src/lib.rs was not read: editing it names only src/lib.rs.
    let said = Scene::said(&scene.edit("b", "sb", "src/lib.rs", "pub fn x() { 4; }\n"));
    assert!(
        said.contains(
            "`src/lib.rs`（第 1 行） 刚被主干的新内容改过，请重新读一下，再核对你这次的修改。"
        ),
        "{said}"
    );
    assert!(!said.contains("g.txt"), "{said}");
    assert_eq!(scene.agent_status("b")["held"], serde_json::json!([]));
}

#[test]
fn due_file_from_silent_host_names_only_that_file() {
    let scene = Scene::new("caught-due", &["a", "b"]);
    let dir = scene.dir("b");
    for path in ["f.txt", "g.txt", "src/lib.rs"] {
        let read = serde_json::json!({"cwd":dir,"conversationId":"cb","hookEventName":"PostToolUse","error":"","result":"ok","toolCall":{"id":path,"name":"read_file","args":{"Path":dir.join(path)}}});
        assert!(
            scene
                .host_hook("agy", "PostToolUse", &read)
                .status
                .success()
        );
    }
    scene.edit("a", "sa", "f.txt", "new f\n");
    scene.edit("a", "sa", "g.txt", "new g\n");
    scene.edit("a", "sa", "src/lib.rs", "pub fn x() { 3; }\n");
    assert!(scene.stop("a", "sa", Some(0), false).is_null());
    wait_caught_up(&scene, "b", "g.txt", "new g\n");
    wait_caught_up(&scene, "b", "src/lib.rs", "pub fn x() { 3; }\n");
    // On a host that cannot reply after a tool (agy), editing g.txt queues it
    // as due; the next PreInvocation names only g.txt, leaving f.txt and
    // src/lib.rs held for later.
    let dir = scene.dir("b");
    let path = scene.write("b", "g.txt", "new g\nb\n");
    let base = serde_json::json!({"cwd": dir, "conversationId": "cb", "workspacePaths": [dir]});
    let mut post = base.clone();
    post["hookEventName"] = serde_json::json!("PostToolUse");
    post["toolCall"] =
        serde_json::json!({"id": "t1", "name": "write_file", "args": {"Path": path}});
    let out = scene.host_hook("agy", "PostToolUse", &post);
    assert!(out.status.success(), "{out:?}");
    let mut pre = base.clone();
    pre["hookEventName"] = serde_json::json!("PreInvocation");
    let out = scene.host_hook("agy", "PreInvocation", &pre);
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.contains("`g.txt`（第 1 行） 刚被主干的新内容改过"),
        "{text}"
    );
    assert!(!text.contains("f.txt"), "{text}");
    assert!(!text.contains("src/lib.rs"), "{text}");
    // Untouched files remain held and are named when later changed.
    let later = scene.write("b", "src/lib.rs", "pub fn x() { 4; }\n");
    post["toolCall"] = serde_json::json!({"id":"t2","name":"write_file","args":{"Path":later}});
    assert!(
        scene
            .host_hook("agy", "PostToolUse", &post)
            .status
            .success()
    );
    let next = scene.host_hook("agy", "PreInvocation", &pre);
    let said = String::from_utf8_lossy(&next.stdout);
    assert!(
        said.contains("`src/lib.rs`（第 1 行） 刚被主干的新内容改过"),
        "{said}"
    );
    assert!(!said.contains("f.txt"), "{said}");
    assert!(!said.contains("g.txt"), "{said}");
}

#[test]
fn stirred_read_updates_head_so_later_shell_does_not_falsely_trigger_commit_signal() {
    let scene = Scene::new("stirred-head", &["a", "b"]);
    scene.agent(&scene.repo, &["install", "--json"]);
    let b = scene.dir("b");
    scene.session_start("b", "sb");

    // b has an unlanded clean local commit (created with a dirty sibling file so
    // the commit itself did not land, then synced cleanly before main advances).
    scene.edit("b", "sb", "f.txt", "b local change\n");
    scene.git(&b, &["commit", "-qam", "b wip"]);
    scene.write("b", "tmp.txt", "wip\n");
    scene.bash("b", "sb", "git commit -am 'b wip'");
    std::fs::remove_file(b.join("tmp.txt")).unwrap();
    let entries_before = scene.queue().len();

    // a lands g.txt; b catches up with main, advancing b's HEAD and stirring b.
    scene.edit("a", "sa", "g.txt", "from a\n");
    assert!(scene.stop("a", "sa", Some(0), false).is_null());
    wait_caught_up(&scene, "b", "g.txt", "from a\n");
    scene.drain_plugins();
    wait_for_ok("b stirred", || {
        let st = scene.state("b");
        if st["inbox"]["stirred"].is_u64() {
            Ok(())
        } else {
            Err(format!("state={st}"))
        }
    });

    let head_after_catch_up = scene.git(&b, &["rev-parse", "HEAD"]);
    // A read-only tool refreshes b because of `stirred`; it must update `state.repo.head`.
    scene.read("b", "sb");
    assert_eq!(
        scene.state("b")["repo"]["head"].as_str(),
        Some(head_after_catch_up.as_str()),
        "stirred read must observe the caught-up HEAD"
    );

    // An innocuous shell command afterwards must NOT mistake the caught-up HEAD
    // for a fresh commit and land b's WIP change.
    let entries_after_a = scene.queue().len();
    assert!(entries_after_a > entries_before);
    scene.bash("b", "sb", "ls");
    assert_eq!(
        scene.queue().len(),
        entries_after_a,
        "ls after stirred read must not trigger commit landing: {:?}",
        scene.queue()
    );
}

#[test]
fn ended_or_finished_idle_dir_does_not_show_caught_up_in_status() {
    let scene = Scene::new("caught-ended-status", &["a", "b"]);
    scene.agent(&scene.repo, &["install", "--json"]);
    scene.session_start("b", "sb");
    scene.read_file("b", "sb", "g.txt");
    // b finishes its turn with no open change -> idle.
    assert!(scene.stop("b", "sb", Some(0), false).is_null());
    assert!(scene.agent_status("b")["idle"].is_u64());

    // a lands g.txt; b catches up and `on-event` runs while b is idle with no active change.
    scene.edit("a", "sa", "g.txt", "from a\n");
    assert!(scene.stop("a", "sa", Some(0), false).is_null());
    wait_caught_up(&scene, "b", "g.txt", "from a\n");
    scene.drain_plugins();

    // While b stays finished/idle with no active change, status shows no caught-up note.
    assert_eq!(scene.agent_status("b")["held"], serde_json::json!([]));

    // If the same session resumes a new turn, editing g.txt without re-reading still warns.
    assert!(Scene::said(&scene.prompt("b", "sb")).is_empty());
    let said = Scene::said(&scene.edit("b", "sb", "g.txt", "from a\nb edit\n"));
    assert!(said.contains(TOLD), "{said}");
}

fn agy_call_text(scene: &Scene, hook: &str, payload: serde_json::Value) -> String {
    let out = scene.host_hook("agy", hook, &payload);
    assert!(out.status.success(), "{out:?}");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn agy_read_file_covering_whole_file_with_line_range_clears_caught_up_across_sync() {
    let scene = Scene::new("caught-agy-range-full", &["a", "b"]);
    let b_dir = scene.dir("b");
    let g_path = b_dir.join("g.txt");

    agy_call_text(
        &scene,
        "SessionStart",
        serde_json::json!({"hookEventName": "SessionStart", "conversationId": "cb", "cwd": b_dir}),
    );
    agy_call_text(
        &scene,
        "PostToolUse",
        serde_json::json!({
            "hookEventName": "PostToolUse",
            "conversationId": "cb",
            "cwd": b_dir,
            "toolCall": {"id": "r0", "name": "read_file", "args": {"Path": g_path}},
            "result": "Showing lines 1-1 of 1\n1: initial\n"
        }),
    );

    scene.edit("a", "sa", "g.txt", "line1-from-a\nline2-from-a\n");
    assert!(scene.stop("a", "sa", Some(0), false).is_null());
    wait_caught_up(&scene, "b", "g.txt", "line1-from-a\nline2-from-a\n");

    agy_call_text(
        &scene,
        "PostToolUse",
        serde_json::json!({
            "hookEventName": "PostToolUse",
            "conversationId": "cb",
            "cwd": b_dir,
            "toolCall": {
                "id": "r1",
                "name": "read_file",
                "args": {"Path": g_path, "StartLine": 1, "EndLine": 100}
            },
            "result": "Showing lines 1-2 of 2\n1: line1-from-a\n2: line2-from-a\n"
        }),
    );

    scene.aigit(&b_dir, &["sync"]);
    scene.write("b", "g.txt", "line1-from-a\nline2-from-b\n");
    agy_call_text(
        &scene,
        "PostToolUse",
        serde_json::json!({
            "hookEventName": "PostToolUse",
            "conversationId": "cb",
            "cwd": b_dir,
            "toolCall": {"id": "e1", "name": "edit_file", "args": {"Path": g_path}},
            "result": "Edited"
        }),
    );
    let pre_out = agy_call_text(
        &scene,
        "PreInvocation",
        serde_json::json!({"hookEventName": "PreInvocation", "conversationId": "cb", "cwd": b_dir}),
    );
    assert!(!pre_out.contains("请重新读"), "{pre_out}");
}

#[test]
fn agy_byte_truncated_partial_read_does_not_clear_caught_up() {
    let scene = Scene::new("caught-agy-partial-bytes", &["a", "b"]);
    let b_dir = scene.dir("b");
    let f_path = b_dir.join("f.txt");

    agy_call_text(
        &scene,
        "SessionStart",
        serde_json::json!({"hookEventName": "SessionStart", "conversationId": "cb", "cwd": b_dir}),
    );
    scene.edit("a", "sa", "f.txt", "big-from-a\n");
    assert!(scene.stop("a", "sa", Some(0), false).is_null());
    wait_caught_up(&scene, "b", "f.txt", "big-from-a\n");

    agy_call_text(
        &scene,
        "PostToolUse",
        serde_json::json!({
            "hookEventName": "PostToolUse",
            "conversationId": "cb",
            "cwd": b_dir,
            "toolCall": {"id": "rf0", "name": "read_file", "args": {"Path": f_path}},
            "result": "Showing lines 1-1 of 1\n1: big-from-a\n"
        }),
    );
    scene.edit("a", "sa", "f.txt", "big-from-a-v2\n");
    assert!(scene.stop("a", "sa", Some(0), false).is_null());
    wait_caught_up(&scene, "b", "f.txt", "big-from-a-v2\n");

    agy_call_text(
        &scene,
        "PostToolUse",
        serde_json::json!({
            "hookEventName": "PostToolUse",
            "conversationId": "cb",
            "cwd": b_dir,
            "toolCall": {"id": "rf1", "name": "read_file", "args": {"Path": f_path}},
            "result": "Partial read (showing lines 1-1 of 500, truncated at 46080 bytes)\n1: big-from-a-v2\n"
        }),
    );
    scene.write("b", "f.txt", "big-from-b\n");
    agy_call_text(
        &scene,
        "PostToolUse",
        serde_json::json!({
            "hookEventName": "PostToolUse",
            "conversationId": "cb",
            "cwd": b_dir,
            "toolCall": {"id": "ef1", "name": "edit_file", "args": {"Path": f_path}},
            "result": "Edited"
        }),
    );
    let pre_out = agy_call_text(
        &scene,
        "PreInvocation",
        serde_json::json!({"hookEventName": "PreInvocation", "conversationId": "cb", "cwd": b_dir}),
    );
    assert!(pre_out.contains("请重新读"), "{pre_out}");
}

#[test]
fn three_consecutive_landings_to_same_file_yield_single_caught_up_on_touch() {
    let scene = Scene::new("caught-three-merge", &["a", "b"]);
    scene.session_start("b", "sb");
    // `b` reads g.txt before any of `a`'s landings arrive.
    assert!(Scene::said(&scene.read_file("b", "sb", "g.txt")).is_empty());

    // `a` lands three consecutive edits to g.txt; `b` catches up and works on
    // unrelated files in between without touching g.txt.
    for (i, body) in [
        "g\nlanding 1\n",
        "g\nlanding 1\nlanding 2\n",
        "g\nlanding 1\nlanding 2\nlanding 3\n",
    ]
    .into_iter()
    .enumerate()
    {
        scene.edit("a", "sa", "g.txt", body);
        assert!(scene.stop("a", "sa", Some(0), false).is_null());
        wait_caught_up(&scene, "b", "g.txt", body);
        let unrelated = Scene::said(&scene.edit("b", "sb", "f.txt", &format!("b step {i}\n")));
        assert!(
            unrelated.is_empty(),
            "touching unrelated file must not deliver g.txt caught-up: {unrelated}"
        );
        let held = scene.agent_status("b")["held"].clone();
        let caught: Vec<_> = held
            .as_array()
            .unwrap()
            .iter()
            .filter(|w| w["key"] == "caught-up")
            .collect();
        assert_eq!(
            caught.len(),
            1,
            "must keep exactly one merged caught-up note after landing {}: {held}",
            i + 1
        );
        assert_eq!(caught[0]["paths"], serde_json::json!(["g.txt"]), "{held}");
    }

    // Touching g.txt emits exactly ONE caught-up note, then clears it.
    let said = Scene::said(&scene.edit(
        "b",
        "sb",
        "g.txt",
        "g\nlanding 1\nlanding 2\nlanding 3\nb\n",
    ));
    assert_eq!(
        said.matches("刚被主干的新内容改过").count(),
        1,
        "must receive exactly one caught-up note after three landings: {said}"
    );
    assert!(
        Scene::said(&scene.edit(
            "b",
            "sb",
            "g.txt",
            "g\nlanding 1\nlanding 2\nlanding 3\nb2\n",
        ))
        .is_empty()
    );
}
