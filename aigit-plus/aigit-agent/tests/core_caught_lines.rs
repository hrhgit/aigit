//! Main caught up into a work directory (docs/plus/agent/delivery.md,
//! `caught-up`): only what is not the agent's own is told, with
//! where in the file main changed it; not when the agent's own command
//! changes files; also when the agent reads the file again.

mod common;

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
    let state = scene.state("b");
    assert_eq!(
        state["session"]["last_files"][""],
        serde_json::json!(["src/lib.rs"]),
        "{state}"
    );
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
    assert!(Scene::said(&scene.read_file("b", "sb", "f.txt")).is_empty());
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

    // b reads both files whole before main's next changes arrive.
    let agy_hook = |name: &str, payload: serde_json::Value| {
        let out = scene.host_hook("agy", name, &payload);
        assert!(out.status.success(), "{out:?}");
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    agy_hook(
        "SessionStart",
        serde_json::json!({"hookEventName": "SessionStart", "conversationId": "cb", "cwd": b_dir}),
    );
    for file in ["f.txt", "g.txt"] {
        agy_hook(
            "PostToolUse",
            serde_json::json!({
                "hookEventName": "PostToolUse",
                "conversationId": "cb",
                "cwd": b_dir,
                "toolCall": {"id": format!("r-{file}"), "name": "read_file", "args": {"Path": b_dir.join(file)}},
                "result": "Showing lines 1-20 of 20\n"
            }),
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
    agy_hook(
        "PostToolUse",
        serde_json::json!({
            "hookEventName": "PostToolUse",
            "conversationId": "cb",
            "cwd": b_dir,
            "toolCall": {
                "id": "rp-g",
                "name": "read_file",
                "args": {"Path": b_dir.join("g.txt"), "StartLine": 1, "EndLine": 15}
            },
            "result": "Showing lines 1-15 of 20\n"
        }),
    );
    // Partial read of f.txt lines 1-5 covers line 2, leaves line 18 unread.
    agy_hook(
        "PostToolUse",
        serde_json::json!({
            "hookEventName": "PostToolUse",
            "conversationId": "cb",
            "cwd": b_dir,
            "toolCall": {
                "id": "rp-f",
                "name": "read_file",
                "args": {"Path": b_dir.join("f.txt"), "StartLine": 1, "EndLine": 5}
            },
            "result": "Showing lines 1-5 of 20\n"
        }),
    );

    // Editing g.txt produces no caught-up warning.
    scene.write("b", "g.txt", &format!("{g_new}b-edit\n"));
    agy_hook(
        "PostToolUse",
        serde_json::json!({
            "hookEventName": "PostToolUse",
            "conversationId": "cb",
            "cwd": b_dir,
            "toolCall": {"id": "eg", "name": "edit_file", "args": {"Path": b_dir.join("g.txt")}},
            "result": "Edited"
        }),
    );
    let pre_g = agy_hook(
        "PreInvocation",
        serde_json::json!({"hookEventName": "PreInvocation", "conversationId": "cb", "cwd": b_dir}),
    );
    assert!(
        !pre_g.contains("刚被主干的新内容改过"),
        "partial read covering changed line 10 must clear g.txt: {pre_g}"
    );

    // Editing f.txt warns ONLY about unread line 18 (not already-read line 2).
    scene.write("b", "f.txt", &format!("{f_new}b-edit\n"));
    agy_hook(
        "PostToolUse",
        serde_json::json!({
            "hookEventName": "PostToolUse",
            "conversationId": "cb",
            "cwd": b_dir,
            "toolCall": {"id": "ef", "name": "edit_file", "args": {"Path": b_dir.join("f.txt")}},
            "result": "Edited"
        }),
    );
    let pre_f = agy_hook(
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
    assert!(Scene::said(&scene.read_file("a", "sa", "g.txt")).is_empty());

    // Now a's already-recorded V1 (based on M0) lands via queue enqueue as M2
    // (exactly as `timing::land` enqueues without clearing `caught_up_from`),
    // and b lands line 9 of f.txt (M3); both return together when follow is on.
    scene.config("aigit.follow", "false");
    let repo_a = scene.state("a")["repo"].clone();
    let ch_a = repo_a["change"].as_str().unwrap();
    let v1_a = repo_a["version"].as_str().unwrap();
    let req = serde_json::json!({
        "op": "enqueue",
        "kind": "land",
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
    scene.config("aigit.follow", "true");
    assert!(scene.stop("b", "sb", Some(0), false).is_null());
    wait_caught_up(&scene, "a", "f.txt", &peer);

    assert!(Scene::said(&scene.prompt("a", "sa")).is_empty());
    let said = Scene::said(&scene.edit("a", "sa", "f.txt", &format!("{peer}end\n")));
    assert!(
        said.contains("`f.txt`（第 9 行） 刚被主干的新内容改过") && !said.contains("第 1 行"),
        "own landed line 1 must be excluded even when recorded predates caught_told: {said}"
    );
}
