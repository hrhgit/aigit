//! A whole-file write over main's new content the agent has not read, on all
//! four hosts: Claude Code, Codex, agy, and dsh. It goes through, its result
//! says what was dropped and whose it was, and what is still missing at the
//! end of the turn is handed over once more.

use crate::common;

use common::wake::{agy_hook, agy_stop};
use common::{Scene, Sub, base, kernel_holds, post_tool, wait_caught_up};
use serde_json::{Value, json};

fn hook_json(scene: &Scene, host: &str, hook: &str, payload: &Value) -> Value {
    let out = scene.host_hook(host, hook, payload);
    assert!(out.status.success(), "{host}/{hook}: {out:?}");
    let text = String::from_utf8_lossy(&out.stdout);
    if text.trim().is_empty() {
        Value::Null
    } else {
        serde_json::from_str(text.trim()).unwrap_or_else(|e| panic!("invalid JSON ({e}): {text}"))
    }
}

/// Main's lines a stale write drops: first over `one two three`, then over
/// the `stale` it left, where all three are main's.
const DROPPED: [&str; 2] = ["第 2 行", "第 1–3 行"];

/// b lands `text` as `f.txt` and it reaches a.
fn arrives(scene: &Scene, text: &str) {
    scene.edit("b", "sb", "f.txt", text);
    assert!(scene.stop("b", "sb", Some(0), false).is_null());
    wait_caught_up(scene, "a", "f.txt", text);
}

/// The landing on main that brought `f.txt` to what it is.
fn landing(scene: &Scene) -> String {
    scene.git(
        &scene.repo,
        &[
            "log",
            "-1",
            "--format=%h",
            "--abbrev=8",
            "aigit/main",
            "--",
            "f.txt",
        ],
    )
}

fn assert_plain(text: &str) {
    for forbidden in ["改动", "版本", "队列", "已拦下"] {
        assert!(!text.contains(forbidden), "{forbidden}: {text}");
    }
}

/// Said in the result of the write: where, which commit, which lines, whose.
fn assert_dropped(text: &str, id: &str, spot: &str, line: &str) {
    for part in [
        "你刚才整份写入 `f.txt`",
        spot,
        &format!("来自提交 {id}"),
        &format!("\n+{line}"),
        "有意改掉的不用处理",
        "提交标题“",
        "来源记录 claude/sb",
    ] {
        assert!(text.contains(part), "missing {part}: {text}");
    }
    assert!(!text.contains("刚被主干的新内容改过"), "{text}");
    assert_plain(text);
}

fn assert_asked_again(text: &str, id: &str, line: &str) {
    for part in [
        "你整份写入 `f.txt` 时盖掉的主干内容，现在还不在文件里",
        &format!("来自提交 {id}"),
        &format!("\n+{line}"),
        "有意改掉的不用处理",
        "不会再提",
    ] {
        assert!(text.contains(part), "missing {part}: {text}");
    }
    assert_plain(text);
}

/// Claude's `Write` of `file` in a: allowed before, then the words after it.
fn claude_write(scene: &Scene, file: &str, text: &str) -> String {
    let a = scene.dir("a");
    let mut pre = base(&a, "sa", "PreToolUse");
    pre["tool_name"] = json!("Write");
    pre["tool_use_id"] = json!("w1");
    pre["tool_input"] = json!({"file_path": a.join(file), "content": text});
    assert_eq!(scene.hook(&pre), Value::Null, "the write goes through");
    let path = scene.write("a", file, text);
    let input = json!({"file_path": path, "content": text});
    Scene::said(&scene.hook(&post_tool(&a, "sa", "Write", input)))
}

/// a has read `f.txt`, then main brings `one\nfrom b\nthree\n`.
fn unread(label: &str) -> Scene {
    let scene = Scene::new(label, &["a", "b"]);
    scene.session_start("a", "sa");
    scene.read_file("a", "sa", "f.txt");
    arrives(&scene, "one\nfrom b\nthree\n");
    scene
}

#[test]
fn claude_write_goes_through_and_its_result_says_what_was_dropped() {
    let scene = unread("wf-claude");
    let id = landing(&scene);
    let said = claude_write(&scene, "f.txt", "one\ntwo\nthree\nmine\n");
    assert!(said.starts_with("（aigit 附注）"), "{said}");
    assert_dropped(&said, &id, "第 2 行", "from b");
    assert!(!said.contains("+mine") && !said.contains("+one"), "{said}");
    let shown = scene.git(&scene.dir("a"), &["show", &format!("{id}:f.txt")]);
    assert_eq!(shown, "one\nfrom b\nthree", "the command given works");

    // Said once; a new file is nobody's.
    assert_eq!(
        claude_write(&scene, "f.txt", "one\ntwo\nthree\nmine 2\n"),
        ""
    );
    assert_eq!(claude_write(&scene, "brand_new.txt", "new\n"), "");
}

#[test]
fn still_missing_at_the_end_of_the_turn_is_handed_over_once() {
    let scene = unread("wf-again");
    let id = landing(&scene);
    claude_write(&scene, "f.txt", "one\ntwo\nthree\nmine\n");
    let asked = scene.stop("a", "sa", Some(0), false);
    assert_eq!(asked["decision"], "block", "{asked}");
    let text = asked["reason"].as_str().unwrap();
    assert!(text.starts_with("aigit："), "{text}");
    assert_asked_again(text, &id, "from b");
    assert!(text.contains(&format!("来自提交 {id}“")), "{text}");
    // Landing did not wait for it.
    scene.settle();
    assert_eq!(
        scene.on_main("f.txt").as_deref(),
        Some("one\ntwo\nthree\nmine\n")
    );

    // Dropped on purpose: neither this turn nor a later one asks again.
    assert!(scene.stop("a", "sa", Some(0), true).is_null());
    assert_eq!(Scene::said(&scene.prompt("a", "sa")), "");
    scene.edit("a", "sa", "f.txt", "one\ntwo\nthree\nmine 2\n");
    assert!(scene.stop("a", "sa", Some(0), false).is_null());
}

#[test]
fn put_back_before_the_end_of_the_turn_is_not_handed_over() {
    let scene = unread("wf-put-back");
    let said = claude_write(&scene, "f.txt", "one\ntwo\nthree\nmine\n");
    assert!(said.contains("+from b"), "{said}");
    // Moved and indented, still there.
    scene.edit("a", "sa", "f.txt", "one\nthree\nmine\n  from b\n");
    assert!(scene.stop("a", "sa", Some(0), false).is_null());
}

#[test]
fn only_what_is_still_missing_is_handed_over() {
    let scene = Scene::new("wf-partly", &["a", "b"]);
    scene.session_start("a", "sa");
    scene.read_file("a", "sa", "f.txt");
    arrives(&scene, "top b\none\nthree\nend b\n");
    let said = claude_write(&scene, "f.txt", "one\ntwo\nthree\nmine\n");
    for part in ["+top b", "-two", "+end b"] {
        assert!(said.contains(part), "missing {part}: {said}");
    }
    scene.edit("a", "sa", "f.txt", "top b\none\nthree\nmine\n");
    let text = Scene::said(&scene.stop("a", "sa", Some(0), false));
    assert!(text.contains("+end b"), "{text}");
    assert!(!text.contains("+top b") && !text.contains("-two"), "{text}");
}

#[test]
fn nothing_dropped_or_already_read_says_nothing() {
    let scene = unread("wf-silent");
    // The new content is in what it wrote.
    assert_eq!(
        claude_write(&scene, "f.txt", "one\nfrom b\nthree\nmine\n"),
        ""
    );
    assert!(scene.stop("a", "sa", Some(0), false).is_null());
    scene.settle();
    wait_caught_up(&scene, "b", "f.txt", "one\nfrom b\nthree\nmine\n");

    // Read first: replacing it is a decision, not an accident.
    arrives(&scene, "one\nfrom b again\nthree\nmine\n");
    scene.read_file("a", "sa", "f.txt");
    assert_eq!(claude_write(&scene, "f.txt", "all mine\n"), "");
    assert!(scene.stop("a", "sa", Some(0), false).is_null());
}

#[test]
fn several_landings_are_named_by_what_was_dropped() {
    let scene = Scene::new("wf-several", &["a", "b", "c"]);
    scene.session_start("a", "sa");
    scene.read_file("a", "sa", "f.txt");
    arrives(&scene, "from b\none\ntwo\nthree\n");
    let first = landing(&scene);
    wait_caught_up(&scene, "c", "f.txt", "from b\none\ntwo\nthree\n");
    let both = "from b\none\ntwo\nthree\nfrom c\n";
    scene.edit("c", "sc", "f.txt", both);
    assert!(scene.stop("c", "sc", Some(0), false).is_null());
    wait_caught_up(&scene, "a", "f.txt", both);
    let second = landing(&scene);

    let said = claude_write(&scene, "f.txt", "one\ntwo\nthree\nmine\n");
    assert!(
        said.contains(&format!("来自提交 {first}、{second}")),
        "{said}"
    );
    assert!(
        said.contains("claude/sb") && said.contains("claude/sc"),
        "{said}"
    );
    assert!(said.contains(&format!("\n提交 {second}：")), "{said}");

    // Only c's line is gone now: only c's landing is named.
    scene.edit("a", "sa", "f.txt", "from b\none\ntwo\nthree\nmine\n");
    let text = Scene::said(&scene.stop("a", "sa", Some(0), false));
    assert!(
        text.contains("+from c") && !text.contains("+from b"),
        "{text}"
    );
    assert!(text.contains(&second) && !text.contains(&first), "{text}");
}

#[test]
fn the_agent_that_wrote_it_is_the_one_told() {
    let scene = Scene::new("wf-child", &["a", "b"]);
    scene.session_start("a", "sa");
    let child = Sub {
        id: "child",
        parent: None,
    };
    scene.read_file("a", "sa", "f.txt");
    scene.sub_read("a", "sa", child, "f.txt");
    arrives(&scene, "one\nfrom b\nthree\n");
    let id = landing(&scene);
    let path = scene.write("a", "f.txt", "one\ntwo\nthree\nchild\n");
    let wrote = post_tool(&scene.dir("a"), "sa", "Write", json!({"file_path": path}));
    let said = Scene::said(&scene.hook(&scene.sent_by(wrote, child)));
    assert!(said.contains("+from b"), "{said}");
    // The main agent wrote nothing; the child's own end asks the child.
    assert!(scene.stop("a", "sa", Some(0), false).is_null());
    let asked = Scene::said(&scene.sub_stop("a", "sa", child, false));
    assert_asked_again(&asked, &id, "from b");
}

#[test]
fn reading_one_file_settles_a_group_note_but_keeps_the_other_file_unread() {
    let scene = Scene::new("group-note-guard", &["a", "b"]);
    scene.session_start("a", "sa");
    for file in ["f.txt", "g.txt"] {
        scene.read_file("a", "sa", file);
        scene.edit("b", "sb", file, "new contents\n");
    }
    assert!(scene.stop("b", "sb", Some(0), false).is_null());
    for file in ["f.txt", "g.txt"] {
        wait_caught_up(&scene, "a", file, "new contents\n");
    }
    common::tell(
        &scene,
        "a",
        &[
            "--key",
            "group",
            "--path",
            "f.txt",
            "--path",
            "g.txt",
            "--to",
            "sa",
            "--text",
            "both changed",
        ],
    );
    let text = Scene::said(&scene.read_file("a", "sa", "f.txt"));
    for part in ["both changed", "f.txt", "g.txt"] {
        assert!(text.contains(part), "{text}");
    }
    assert!(
        !common::undelivered(&scene, "a")
            .iter()
            .any(|note| note["key"] == "group")
    );

    // Receiving the group message did not show us the new contents of g.txt.
    let said = claude_write(&scene, "g.txt", "old g\n");
    assert!(
        said.contains("`g.txt`") && said.contains("+new contents"),
        "{said}"
    );
    assert_eq!(claude_write(&scene, "f.txt", "old f\n"), "");
}

fn codex(scene: &Scene, hook: &str, id: &str, name: &str, input: &Value) -> Value {
    let mut payload = json!({
        "hook_event_name": hook,
        "session_id": "codex-s1",
        "cwd": scene.dir("a"),
        "tool_name": name,
        "tool_use_id": id,
        "tool_input": input,
    });
    if hook == "PostToolUse" {
        payload["tool_response"] = json!({"success": true});
    }
    hook_json(scene, "codex", hook, &payload)
}

#[test]
fn codex_add_file_and_write_go_through_and_say_what_was_dropped() {
    let scene = Scene::new("wf-codex", &["a", "b"]);
    let a = scene.dir("a");
    hook_json(
        &scene,
        "codex",
        "SessionStart",
        &json!({"hook_event_name": "SessionStart", "session_id": "codex-s1", "cwd": a}),
    );
    let read = json!({"file_path": a.join("f.txt")});
    let add = json!({"patch": "*** Begin Patch\n*** Add File: f.txt\n+stale\n*** End Patch\n"});
    let write = json!({"file_path": a.join("f.txt"), "content": "stale\n"});
    for (turn, (name, input)) in [("apply_patch", add), ("Write", write)].iter().enumerate() {
        codex(&scene, "PostToolUse", "r", "read_file", &read);
        let line = format!("from b codex {turn}");
        arrives(&scene, &format!("one\n{line}\nthree\n"));
        let id = landing(&scene);
        assert_eq!(codex(&scene, "PreToolUse", "w", name, input), Value::Null);
        scene.write("a", "f.txt", "stale\n");
        let said = Scene::said(&codex(&scene, "PostToolUse", "w", name, input));
        assert!(!kernel_holds(&scene, "a"), "{name}");
        assert_dropped(&said, &id, DROPPED[turn], &line);
        let stop = json!({
            "hook_event_name": "Stop", "session_id": "codex-s1", "cwd": a,
            "stop_hook_active": false,
        });
        let asked = hook_json(&scene, "codex", "Stop", &stop);
        assert_eq!(asked["decision"], "block", "{asked}");
        assert_asked_again(asked["reason"].as_str().unwrap(), &id, &line);
        assert_eq!(hook_json(&scene, "codex", "Stop", &stop), Value::Null);
        scene.settle();
        wait_caught_up(&scene, "b", "f.txt", "stale\n");
    }
}

#[test]
fn agy_says_it_before_the_next_model_call_and_again_at_the_end() {
    let scene = Scene::new("wf-agy", &["a", "b"]);
    let a = scene.dir("a");
    let c = "conv-agy-wf";
    let call = |hook: &str, extra: Value| {
        let mut payload = json!({
            "hookEventName": hook, "conversationId": c, "rootConversationId": c, "cwd": a,
        });
        payload
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        agy_hook(&scene, hook, &payload)
    };
    call("SessionStart", json!({}));
    let tools = [
        (
            "write_to_file",
            json!({"TargetFile": a.join("f.txt"), "Overwrite": true, "CodeContent": "stale\n"}),
        ),
        (
            "write_file",
            json!({"Path": a.join("f.txt"), "Overwrite": true, "Content": "stale\n"}),
        ),
    ];
    for (turn, (name, args)) in tools.iter().enumerate() {
        let read = json!({"id": "r", "name": "read_file", "args": {"Path": a.join("f.txt")}});
        let shown = "Showing lines 1-3 of 3\n1: one\n2: two\n3: three\n";
        call(
            "PostToolUse",
            json!({"toolCall": read, "result": shown, "error": ""}),
        );
        let line = format!("from b agy {turn}");
        arrives(&scene, &format!("one\n{line}\nthree\n"));
        let id = landing(&scene);
        let tool = json!({"id": "w", "name": name, "args": args});
        let pre = call("PreToolUse", json!({"toolCall": tool}));
        assert_eq!(pre["decision"], "allow", "{pre}");
        scene.write("a", "f.txt", "stale\n");
        let post = call("PostToolUse", json!({"toolCall": tool, "error": ""}));
        assert!(!post.to_string().contains("f.txt"), "{post}");
        let next = call("PreInvocation", json!({"invocationNum": 2}));
        let said = next["injectSteps"][0]["systemMessage"]["systemMessage"]
            .as_str()
            .unwrap_or_else(|| panic!("{next}"));
        assert_dropped(said, &id, DROPPED[turn], &line);
        let asked = agy_stop(&scene, "a", c, true, false);
        assert_eq!(asked["decision"], "continue", "{asked}");
        assert_asked_again(asked["reason"].as_str().unwrap(), &id, &line);
        let done = agy_stop(&scene, "a", c, true, false);
        assert_ne!(done["decision"], "continue", "{done}");
        scene.settle();
        wait_caught_up(&scene, "b", "f.txt", "stale\n");
    }
}

#[test]
fn dsh_says_it_in_the_result_and_again_when_the_turn_stops() {
    let scene = Scene::new("wf-dsh", &["a", "b"]);
    let a = scene.dir("a");
    let call = |hook: &str, extra: Value| {
        let mut payload = json!({"hook": hook, "session_id": "dsh-s1", "cwd": a});
        payload
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        hook_json(&scene, "dsh", hook, &payload)
    };
    call("agent/created", json!({}));
    let tools = [
        (
            "write",
            json!({"file_path": a.join("f.txt"), "content": "stale\n"}),
        ),
        (
            "apply_patch",
            json!({"patch": "*** Begin Patch\n*** Add File: f.txt\n+stale\n*** End Patch\n"}),
        ),
    ];
    for (turn, (name, input)) in tools.iter().enumerate() {
        call(
            "tools/post-execute",
            json!({
                "tool_name": "read", "call_id": "r",
                "tool_input": {"file_path": a.join("f.txt")},
                "tool_result": {"is_error": false},
            }),
        );
        let line = format!("from b dsh {turn}");
        arrives(&scene, &format!("one\n{line}\nthree\n"));
        let id = landing(&scene);
        let tool = json!({"tool_name": name, "call_id": "w", "tool_input": input});
        assert_eq!(call("tools/pre-execute", tool.clone()), Value::Null);
        scene.write("a", "f.txt", "stale\n");
        let mut post = tool;
        post["tool_result"] = json!({"is_error": false});
        let said = call("tools/post-execute", post);
        assert!(!kernel_holds(&scene, "a"), "{name}");
        assert_eq!(said["action"], "context", "{said}");
        assert_dropped(said["text"].as_str().unwrap(), &id, DROPPED[turn], &line);
        if turn == 0 {
            let stop = |continued: bool| {
                json!({
                    "dsh_event": "agent/turn-stopping",
                    "continued": continued,
                    "stop_reason": "completed",
                    "has_background_work": false, "active_jobs": 0, "active_subagents": 0,
                })
            };
            let asked = call("agent/turn-stopping", stop(false));
            assert_eq!(asked["action"], "continue", "{asked}");
            assert_asked_again(asked["reason"].as_str().unwrap(), &id, &line);
            assert_eq!(call("agent/turn-stopping", stop(true)), Value::Null);
        } else {
            // A turn that just ended cannot be kept going: the next one starts with it.
            let end = json!({"dsh_event": "turn/end", "stop_reason": "completed"});
            assert_eq!(call("turn/end", end), Value::Null);
            let next = call("agent/pre-step", json!({"step": 1}));
            let text = next["text"].as_str().unwrap_or_else(|| panic!("{next}"));
            assert_asked_again(text, &id, &line);
        }
        scene.settle();
        wait_caught_up(&scene, "b", "f.txt", "stale\n");
    }
}
