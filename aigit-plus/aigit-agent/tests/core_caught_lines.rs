//! Main caught up into a work directory (docs/plus/agent/delivery.md,
//! `caught-up`): only what is not the agent's own is told, with
//! where in the file main changed it; not when the agent's own command
//! changes files; also when the agent reads the file again.

use crate::common;

use common::{Scene, wait_caught_up};

#[test]
fn own_command_after_main_came_in_does_not_tell_mains_files() {
    let scene = Scene::new("lines-cmd", &["a", "b"]);
    scene.session_start("b", "sb");
    scene.edit("b", "sb", "src/lib.rs", "pub fn x() { 2; }\n");
    scene.edit("a", "sa", "g.txt", "from a\n");
    assert!(scene.stop("a", "sa", Some(0), false).is_null());
    wait_caught_up(&scene, "b", "g.txt", "from a\n");
    // The start of a turn sees main came in; a command of its own (like
    // `cargo fmt`) then changes src/lib.rs only.
    assert!(Scene::said(&scene.prompt("b", "sb")).is_empty());
    scene.write("b", "src/lib.rs", "pub fn x() {\n    2;\n}\n");
    let said = Scene::said(&scene.bash("b", "sb", "cargo fmt"));
    assert!(said.is_empty(), "{said}");
    let target = common::tell(
        &scene,
        "b",
        &[
            "--key",
            "writer",
            "--to-responsible",
            "--path",
            "src/lib.rs",
            "--text",
            "writer",
        ],
    );
    assert_eq!(target["to"], serde_json::json!(["sb"]));
    // A command that changes nothing says nothing either.
    let said = Scene::said(&scene.bash("b", "sb", "cargo check"));
    assert!(said.is_empty(), "{said}");
}

#[test]
fn own_landing_changed_further_and_brought_back_is_not_told() {
    let scene = Scene::new("lines-own", &["a", "b"]);
    // Main stays out of a until b lands: a's landing comes back together
    // with b's, after a changed the same lines again.
    scene.config("aigit.follow", "false");
    scene.session_start("a", "sa");
    scene.read_file("a", "sa", "g.txt");
    scene.edit("a", "sa", "f.txt", "one-a\ntwo\nthree\n");
    assert!(scene.stop("a", "sa", Some(0), false).is_null());
    scene.settle();
    assert_eq!(scene.on_main("f.txt").unwrap(), "one-a\ntwo\nthree\n");
    scene.edit("a", "sa", "f.txt", "one-a2\ntwo\nthree\n");
    scene.config("aigit.follow", "true");
    scene.edit("b", "sb", "g.txt", "from b\n");
    assert!(scene.stop("b", "sb", Some(0), false).is_null());
    wait_caught_up(&scene, "a", "g.txt", "from b\n");
    assert!(Scene::said(&scene.prompt("a", "sa")).is_empty());
    let held = &scene.agent_status("a")["held"];
    assert_eq!(held[0]["paths"], serde_json::json!(["g.txt"]), "{held}");
    let said = Scene::said(&scene.edit("a", "sa", "f.txt", "one-a3\ntwo\nthree\n"));
    assert!(said.is_empty(), "{said}");
}

const DOC: &str = "# A\na1\na2\n\n## B\nb1\nb2\n\n## C\nc1\nc2\n";

#[test]
fn another_change_in_the_same_file_is_told_with_its_lines_and_heading() {
    let scene = Scene::new("lines-where", &["a", "b"]);
    scene.session_start("a", "sa");
    scene.edit("a", "sa", "doc.md", DOC);
    assert!(scene.stop("a", "sa", Some(0), false).is_null());
    wait_caught_up(&scene, "b", "doc.md", DOC);
    scene.config("aigit.follow", "false");
    let mine = DOC.replace("a2", "a2 by a");
    scene.edit("a", "sa", "doc.md", &mine);
    assert!(scene.stop("a", "sa", Some(0), false).is_null());
    scene.settle();
    scene.edit("b", "sb", "doc.md", &DOC.replace("c1", "c1 by b"));
    scene.config("aigit.follow", "true");
    assert!(scene.stop("b", "sb", Some(0), false).is_null());
    let both = mine.replace("c1", "c1 by b");
    wait_caught_up(&scene, "a", "doc.md", &both);
    assert!(Scene::said(&scene.prompt("a", "sa")).is_empty());
    let said = Scene::said(&scene.edit("a", "sa", "doc.md", &format!("{both}end\n")));
    assert!(
        said.contains("`doc.md`（第 10 行，在「C」下） 刚被主干的新内容改过"),
        "{said}"
    );
}

#[test]
fn reading_a_file_main_changed_clears_it_silently_while_direct_edit_tells_where() {
    let scene = Scene::new("lines-read", &["a", "b"]);
    scene.session_start("b", "sb");
    // b reads f.txt and g.txt before a's landing arrives.
    assert!(Scene::said(&scene.read_file("b", "sb", "f.txt")).is_empty());
    assert!(Scene::said(&scene.read_file("b", "sb", "g.txt")).is_empty());
    scene.edit("a", "sa", "f.txt", "one\ntwo\nthree\nfour\nfive\n");
    scene.edit("a", "sa", "g.txt", "g\nmore\n");
    assert!(scene.stop("a", "sa", Some(0), false).is_null());
    wait_caught_up(&scene, "b", "f.txt", "one\ntwo\nthree\nfour\nfive\n");
    wait_caught_up(&scene, "b", "g.txt", "g\nmore\n");
    // Re-reading f.txt silently clears it: neither read nor subsequent edit warns.
    assert!(Scene::said(&scene.read_file("b", "sb", "f.txt")).is_empty());
    assert!(Scene::said(&scene.edit("b", "sb", "f.txt", "x\n")).is_empty());
    // Editing g.txt without re-reading warns with exact changed lines.
    let said = Scene::said(&scene.edit("b", "sb", "g.txt", "g\nmore\nb\n"));
    assert!(
        said.contains(
            "`g.txt`（第 2 行） 刚被主干的新内容改过，请重新读一下，再核对你这次的修改。"
        ),
        "{said}"
    );
}

#[test]
fn first_read_after_catch_up_does_not_warn_on_edit() {
    let scene = Scene::new("lines-first-after", &["a", "b"]);
    let b_dir = scene.dir("b");
    scene.session_start("b", "sb");

    // Main changes f.txt and g.txt before b ever reads them.
    let body_f: String = (1..=20).map(|i| format!("f-line-{i}\n")).collect();
    let body_g: String = (1..=20).map(|i| format!("g-line-{i}\n")).collect();
    scene.edit("a", "sa", "f.txt", &body_f);
    scene.edit("a", "sa", "g.txt", &body_g);
    assert!(scene.stop("a", "sa", Some(0), false).is_null());
    wait_caught_up(&scene, "b", "f.txt", &body_f);
    wait_caught_up(&scene, "b", "g.txt", &body_g);

    // Whole read after catch-up, then edit -> no caught-up note.
    let source = Scene::said(&scene.read_file("b", "sb", "f.txt"));
    assert!(
        source.contains("主干同步了提交") && !source.contains("重新读"),
        "{source}"
    );
    let said_f = Scene::said(&scene.edit("b", "sb", "f.txt", &format!("{body_f}end\n")));
    assert!(
        said_f.is_empty(),
        "first whole read after catch-up must not warn: {said_f}"
    );

    // Partial read after catch-up, then edit -> no caught-up note.
    let partial = common::post_tool(
        &b_dir,
        "sb",
        "Read",
        serde_json::json!({"file_path": b_dir.join("g.txt"), "offset": 1, "limit": 10}),
    );
    assert!(Scene::said(&scene.hook(&partial)).is_empty());
    let said_g = Scene::said(&scene.edit("b", "sb", "g.txt", &format!("{body_g}end\n")));
    assert!(
        said_g.is_empty(),
        "first partial read after catch-up must not warn: {said_g}"
    );
}

fn agy_hook(scene: &Scene, name: &str, payload: serde_json::Value) -> String {
    let out = scene.host_hook("agy", name, &payload);
    assert!(out.status.success(), "{out:?}");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn agy_post(
    scene: &Scene,
    b_dir: &std::path::Path,
    id: &str,
    tool: &str,
    args: serde_json::Value,
    result: &str,
) {
    agy_hook(
        scene,
        "PostToolUse",
        serde_json::json!({
            "hookEventName": "PostToolUse",
            "conversationId": "cb",
            "cwd": b_dir,
            "toolCall": {"id": id, "name": tool, "args": args},
            "result": result
        }),
    );
}

#[test]
fn partial_read_excludes_read_lines_and_keeps_only_unread_hunks() {
    let scene = Scene::new("lines-partial-hunks", &["a", "b"]);
    let b_dir = scene.dir("b");
    let orig: String = (1..=20).map(|i| format!("line {i}\n")).collect();
    scene.edit("a", "sa", "f.txt", &orig);
    scene.edit("a", "sa", "g.txt", &orig);
    assert!(scene.stop("a", "sa", Some(0), false).is_null());
    wait_caught_up(&scene, "b", "f.txt", &orig);
    wait_caught_up(&scene, "b", "g.txt", &orig);

    agy_hook(
        &scene,
        "SessionStart",
        serde_json::json!({"hookEventName": "SessionStart", "conversationId": "cb", "cwd": b_dir}),
    );
    for file in ["f.txt", "g.txt"] {
        agy_post(
            &scene,
            &b_dir,
            &format!("r-{file}"),
            "read_file",
            serde_json::json!({"Path": b_dir.join(file)}),
            "Showing lines 1-20 of 20\n",
        );
    }

    // a changes line 2 and line 18 in f.txt, and only line 10 in g.txt.
    let f_new = orig
        .replace("line 2\n", "line 2 from a\n")
        .replace("line 18\n", "line 18 from a\n");
    let g_new = orig.replace("line 10\n", "line 10 from a\n");
    scene.edit("a", "sa", "f.txt", &f_new);
    scene.edit("a", "sa", "g.txt", &g_new);
    assert!(scene.stop("a", "sa", Some(0), false).is_null());
    wait_caught_up(&scene, "b", "f.txt", &f_new);
    wait_caught_up(&scene, "b", "g.txt", &g_new);

    // Partial read of g.txt lines 1-15 covers line 10 -> clears g.txt completely.
    agy_post(
        &scene,
        &b_dir,
        "rp-g",
        "read_file",
        serde_json::json!({"Path": b_dir.join("g.txt"), "StartLine": 1, "EndLine": 15}),
        "Showing lines 1-15 of 20\n",
    );
    // Partial read of f.txt lines 1-5 covers line 2, leaves line 18 unread.
    agy_post(
        &scene,
        &b_dir,
        "rp-f",
        "read_file",
        serde_json::json!({"Path": b_dir.join("f.txt"), "StartLine": 1, "EndLine": 5}),
        "Showing lines 1-5 of 20\n",
    );

    scene.write("b", "g.txt", &format!("{g_new}b-edit\n"));
    agy_post(
        &scene,
        &b_dir,
        "eg",
        "edit_file",
        serde_json::json!({"Path": b_dir.join("g.txt")}),
        "Edited",
    );
    let pre_g = agy_hook(
        &scene,
        "PreInvocation",
        serde_json::json!({"hookEventName": "PreInvocation", "conversationId": "cb", "cwd": b_dir}),
    );
    assert!(
        !pre_g.contains("刚被主干的新内容改过"),
        "partial read covering changed line 10 must clear g.txt: {pre_g}"
    );

    scene.write("b", "f.txt", &format!("{f_new}b-edit\n"));
    agy_post(
        &scene,
        &b_dir,
        "ef",
        "edit_file",
        serde_json::json!({"Path": b_dir.join("f.txt")}),
        "Edited",
    );
    let pre_f = agy_hook(
        &scene,
        "PreInvocation",
        serde_json::json!({"hookEventName": "PreInvocation", "conversationId": "cb", "cwd": b_dir}),
    );
    assert!(
        pre_f.contains("`f.txt`（第 18 行） 刚被主干的新内容改过") && !pre_f.contains("第 2 行"),
        "partial read 1-5 must leave only unread line 18: {pre_f}"
    );
}

#[test]
fn own_landing_after_unrelated_catch_up_excludes_own_lines_and_names_only_peer() {
    let scene = Scene::new("lines-own-rebased", &["a", "b"]);
    let orig: String = (1..=10).map(|i| format!("line {i}\n")).collect();
    scene.edit("a", "sa", "f.txt", &orig);
    assert!(scene.stop("a", "sa", Some(0), false).is_null());
    wait_caught_up(&scene, "b", "f.txt", &orig);

    // a reads f.txt and edits line 1 -> records V1 based on M0.
    scene.session_start("a", "sa");
    assert!(Scene::said(&scene.read_file("a", "sa", "f.txt")).is_empty());
    let mine = orig.replace("line 1\n", "line 1 by a\n");
    scene.edit("a", "sa", "f.txt", &mine);

    // Unrelated commit M1 from b catches up into a -> advances caught_told to (M0, M1)
    // while a's recorded version V1 is still based on M0.
    scene.edit("b", "sb", "g.txt", "unrelated M1\n");
    assert!(scene.stop("b", "sb", Some(0), false).is_null());
    wait_caught_up(&scene, "a", "g.txt", "unrelated M1\n");
    assert!(Scene::said(&scene.prompt("a", "sa")).is_empty());
    let source = Scene::said(&scene.read_file("a", "sa", "g.txt"));
    assert!(
        source.contains("`g.txt`") && !source.contains("`f.txt`"),
        "{source}"
    );

    // Now a's already-recorded V1 (based on M0) lands via queue enqueue as M2
    // (exactly as `timing::land` enqueues without clearing `caught_up_from`),
    // and b lands line 9 of f.txt (M3); both return together when follow is on.
    scene.config("aigit.follow", "false");
    let repo_a = scene.state("a")["repo"].clone();
    let ch_a = repo_a["change"].as_str().unwrap();
    let v1_a = repo_a["version"].as_str().unwrap();
    let req = serde_json::json!({
        "protocol": 2,
        "op": "enqueue",
        "change": ch_a,
        "version": v1_a,
        "message": "a line 1",
    });
    let mut cmd = std::process::Command::new(common::bin_dir().join("aigit"));
    cmd.arg("-C")
        .arg(scene.dir("a"))
        .arg("request")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    scene.env(&mut cmd);
    let mut child = cmd.spawn().unwrap();
    use std::io::Write;
    child
        .stdin
        .take()
        .unwrap()
        .write_all(req.to_string().as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{out:?}");
    scene.settle();
    let peer = mine.replace("line 9\n", "line 9 by b\n");
    scene.edit(
        "b",
        "sb",
        "f.txt",
        &orig.replace("line 9\n", "line 9 by b\n"),
    );
    // The earlier landing is already in b's baseline. Normal automatic landing
    // can therefore merge these disjoint edits even with follow disabled.
    let stop = Scene::said(&scene.stop("b", "sb", Some(0), false));
    assert!(!stop.contains("aigit sync"), "{stop}");
    scene.settle();
    assert_eq!(scene.on_main("f.txt").as_deref(), Some(peer.as_str()));
    scene.config("aigit.follow", "true");
    wait_caught_up(&scene, "a", "f.txt", &peer);

    assert!(Scene::said(&scene.prompt("a", "sa")).is_empty());
    let said = Scene::said(&scene.edit("a", "sa", "f.txt", &format!("{peer}end\n")));
    assert!(
        said.contains("`f.txt`（第 9 行） 刚被主干的新内容改过") && !said.contains("第 1 行"),
        "own landed line 1 must be excluded even when recorded predates caught_told: {said}"
    );
}

fn assert_partial_read_keeps_write_blocked(
    scene: &Scene,
    offset: usize,
    limit: usize,
    total: usize,
    expected_line: &str,
) {
    let f_path = scene.dir("a").join("f.txt");
    let partial = serde_json::json!({
        "hook_event_name": "PostToolUse", "session_id": "sa", "cwd": scene.dir("a"),
        "tool_name": "Read",
        "tool_input": {"file_path": f_path, "offset": offset, "limit": limit},
        "tool_response": {"file": {"startLine": offset, "numLines": limit, "totalLines": total}},
    });
    assert!(scene.hook_raw(&partial).status.success());
    let pre_write = serde_json::json!({
        "hook_event_name": "PreToolUse", "session_id": "sa", "cwd": scene.dir("a"),
        "tool_name": "Write",
        "tool_input": {"file_path": f_path, "content": "overwrite\n"},
    });
    let reply: serde_json::Value =
        serde_json::from_slice(&scene.hook_raw(&pre_write).stdout).unwrap();
    assert_eq!(
        reply["hookSpecificOutput"]["permissionDecision"], "deny",
        "{reply}"
    );
    let reason = reply["hookSpecificOutput"]["permissionDecisionReason"]
        .as_str()
        .unwrap();
    assert!(reason.contains(expected_line), "{reply}");
}

/// V07: Cross-refresh hunk preservation AND within/cross-refresh line-shift tracking
/// keep `BeforeTool Write` whole-file guard active after partial reads.
#[test]
fn v07_cross_refresh_and_line_shift_keep_whole_file_write_blocked() {
    let lines: String = (1..=20).map(|i| format!("line-{i}\n")).collect();

    // Part A: Two separate hook refreshes (line 2 then line 18); partial read 15..=20
    // must keep line 2 unread and deny whole-file Write.
    let scene = Scene::new("v07-cross-refresh", &["a", "b", "c"]);
    scene.edit("b", "sb", "f.txt", &lines);
    assert!(scene.stop("b", "sb", Some(0), false).is_null());
    wait_caught_up(&scene, "a", "f.txt", &lines);
    wait_caught_up(&scene, "c", "f.txt", &lines);
    scene.session_start("a", "sa");
    assert!(Scene::said(&scene.read_file("a", "sa", "f.txt")).is_empty());

    let step1 = lines.replace("line-2\n", "peer-b-line2\n");
    scene.edit("b", "sb", "f.txt", &step1);
    assert!(scene.stop("b", "sb", Some(0), false).is_null());
    wait_caught_up(&scene, "a", "f.txt", &step1);
    scene.prompt("a", "sa");

    wait_caught_up(&scene, "c", "f.txt", &step1);
    let step2 = step1.replace("line-18\n", "peer-c-line18\n");
    scene.edit("c", "sc", "f.txt", &step2);
    assert!(scene.stop("c", "sc", Some(0), false).is_null());
    wait_caught_up(&scene, "a", "f.txt", &step2);
    scene.prompt("a", "sa");
    assert_partial_read_keeps_write_blocked(&scene, 15, 6, 20, "第 2 行");

    // Part B: Step 1 edits line 18, Step 2 inserts 5 lines at top -> shifted to line 23;
    // partial read 1..=20 must NOT clear shifted line 23.
    let s2 = Scene::new("v07-line-shift", &["a", "b", "c"]);
    s2.edit("b", "sb", "f.txt", &lines);
    assert!(s2.stop("b", "sb", Some(0), false).is_null());
    wait_caught_up(&s2, "a", "f.txt", &lines);
    wait_caught_up(&s2, "c", "f.txt", &lines);
    s2.session_start("a", "sa");
    assert!(Scene::said(&s2.read_file("a", "sa", "f.txt")).is_empty());

    let m1 = lines.replace("line-18\n", "from-b-18\n");
    s2.edit("b", "sb", "f.txt", &m1);
    assert!(s2.stop("b", "sb", Some(0), false).is_null());
    wait_caught_up(&s2, "a", "f.txt", &m1);
    wait_caught_up(&s2, "c", "f.txt", &m1);

    let m2 = format!("ins1\nins2\nins3\nins4\nins5\n{m1}");
    s2.edit("c", "sc", "f.txt", &m2);
    assert!(s2.stop("c", "sc", Some(0), false).is_null());
    wait_caught_up(&s2, "a", "f.txt", &m2);
    s2.prompt("a", "sa");
    assert_partial_read_keeps_write_blocked(&s2, 1, 20, 25, "第 23 行");
}
