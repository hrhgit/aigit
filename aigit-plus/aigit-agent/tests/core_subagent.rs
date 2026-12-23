//! Parent and sibling metadata do not route notes. Explicit addresses are
//! stored on each note, and shared notes track each reader separately.

use crate::common;

use common::{Scene, Sub, base, post_tool, tell as tell_dir, undelivered};
use serde_json::json;

const ONE: Sub = Sub {
    id: "one",
    parent: None,
};
const TWO: Sub = Sub {
    id: "two",
    parent: None,
};
const CHILD: Sub = Sub {
    id: "child",
    parent: Some("one"),
};

fn tell(scene: &Scene, args: &[&str]) {
    tell_dir(scene, "a", args);
}

const NOTE: &[&str] = &[
    "--key",
    "n",
    "--to",
    "one",
    "--path",
    "g.txt",
    "--text",
    "aigit-x：注意 g",
];

/// `sub` changed g.txt, then f.txt (so g.txt is not the last call's).
fn worked(scene: &Scene, sub: Sub) {
    scene.sub_edit("a", "s1", sub, "g.txt", &format!("{}\n", sub.id));
    scene.sub_edit("a", "s1", sub, "f.txt", &format!("{}\n", sub.id));
}

#[test]
fn an_explicitly_addressed_note_is_not_sent_to_other_agents() {
    let scene = Scene::new("sub-own", &["a"]);
    scene.session_start("a", "s1");
    worked(&scene, ONE);
    tell(&scene, NOTE);
    assert_eq!(undelivered(&scene, "a")[0]["to"]["ids"], json!(["one"]));
    // Other addresses do not receive the note, regardless of parentage.
    assert!(Scene::said(&scene.sub_edit("a", "s1", TWO, "g.txt", "two\n")).is_empty());
    assert!(Scene::said(&scene.sub_edit("a", "s1", CHILD, "g.txt", "c\n")).is_empty());
    // The subagent itself is.
    let said = Scene::said(&scene.sub_edit("a", "s1", ONE, "g.txt", "one again\n"));
    assert_eq!(said, "（aigit 转交）aigit-x：注意 g");
}

#[test]
fn an_explicit_address_is_not_changed_by_parentage() {
    let scene = Scene::new("sub-above", &["a"]);
    worked(&scene, CHILD);
    // The note is addressed to `one`, even though `child` wrote the file.
    scene.sub_read("a", "s1", ONE, "f.txt");
    tell(&scene, NOTE);
    assert_eq!(undelivered(&scene, "a")[0]["to"]["ids"], json!(["one"]));
    let said = Scene::said(&scene.sub_edit("a", "s1", ONE, "g.txt", "one\n"));
    assert_eq!(said, "（aigit 转交）aigit-x：注意 g");
    // Each reader can see a shared note once.
    tell(
        &scene,
        &[
            "--shared",
            "--key",
            "m",
            "--path",
            "g.txt",
            "--text",
            "aigit-x：又一条",
        ],
    );
    let said = Scene::said(&scene.sub_edit("a", "s1", CHILD, "g.txt", "child\n"));
    assert!(said.contains("又一条"), "{said}");
    scene.sub_edit("a", "s1", CHILD, "f.txt", "child\n");
    assert!(Scene::said(&scene.sub_read("a", "s1", CHILD, "g.txt")).is_empty());
    let said = Scene::said(&scene.edit("a", "s1", "g.txt", "main\n"));
    assert!(said.contains("又一条"), "{said}");
    assert!(Scene::said(&scene.read_file("a", "s1", "g.txt")).is_empty());
}

#[test]
fn a_subagent_ending_with_an_unsaid_todo_is_kept_going_once() {
    let scene = Scene::new("sub-end", &["a"]);
    worked(&scene, ONE);
    tell(
        &scene,
        &[
            "--key",
            "t",
            "--to",
            "one",
            "--todo",
            "--path",
            "g.txt",
            "--text",
            "aigit-x：要办 g",
        ],
    );
    // The main agent's turn end is not its time.
    assert!(scene.stop("a", "s1", None, false).is_null());
    let answer = scene.sub_stop("a", "s1", ONE, false);
    assert_eq!(answer["decision"], "block", "{answer}");
    assert_eq!(Scene::said(&answer), "aigit 转交：aigit-x：要办 g");
    assert!(scene.sub_stop("a", "s1", ONE, true).is_null());
    assert!(undelivered(&scene, "a").is_empty());
}

#[test]
fn ending_a_subagent_does_not_drop_or_reassign_its_addressed_notes_and_todos() {
    let scene = Scene::new("sub-keep", &["a"]);
    scene.sub_read("a", "s1", ONE, "f.txt");
    worked(&scene, CHILD);
    tell(
        &scene,
        &[
            "--key",
            "t",
            "--to",
            "child",
            "--todo",
            "--path",
            "g.txt",
            "--text",
            "aigit-x：要办 g",
        ],
    );
    tell(
        &scene,
        &[
            "--key",
            "n",
            "--to",
            "child",
            "--path",
            "f.txt",
            "--text",
            "aigit-x：注意 f",
        ],
    );
    assert_eq!(undelivered(&scene, "a").len(), 2);
    assert!(scene.sub_stop("a", "s1", CHILD, true).is_null());
    let left = undelivered(&scene, "a");
    assert_eq!(left.len(), 2, "{left:?}");
    for item in &left {
        assert_eq!(item["to"]["ids"], json!(["child"]), "{left:?}");
    }
    // The superior does not receive or consume the ended child's note or todo.
    assert!(Scene::said(&scene.sub_read("a", "s1", ONE, "f.txt")).is_empty());
    assert!(scene.sub_stop("a", "s1", ONE, false).is_null());
    assert_eq!(undelivered(&scene, "a").len(), 2);
}

#[test]
fn codex_nested_subagent_keeps_addressed_todo_without_parent_handover() {
    let scene = Scene::new("codex-sub-keep", &["a"]);
    let dir = scene.dir("a");
    let send = |payload| scene.host_reply("codex", &payload);
    send(base(&dir, "s1", "SessionStart"));

    // Codex reports the child's own transcript on tools and the parent's on Stop.
    let transcript = |id: &str, parent: &str, depth: u32| {
        let path = scene.root.join(format!("{id}.jsonl"));
        let header = json!({"type": "session_meta", "payload": {
            "id": id, "source": {"subagent": {"thread_spawn": {
                "parent_thread_id": parent, "depth": depth
            }}}
        }});
        std::fs::write(&path, format!("{header}\n")).unwrap();
        path
    };
    let parent = transcript("one", "s1", 1);
    let child = transcript("child", "one", 2);
    let mut read = post_tool(
        &dir,
        "s1",
        "read_file",
        json!({"file_path": dir.join("f.txt")}),
    );
    read["agent_id"] = json!("one");
    read["transcript_path"] = json!(parent);
    send(read);
    for file in ["g.txt", "f.txt"] {
        let path = scene.write("a", file, "child edit\n");
        let mut edit = post_tool(&dir, "s1", "Edit", json!({"file_path": path}));
        edit["agent_id"] = json!("child");
        edit["transcript_path"] = json!(child);
        send(edit);
    }
    tell(
        &scene,
        &[
            "--key",
            "t",
            "--to",
            "child",
            "--todo",
            "--path",
            "g.txt",
            "--text",
            "aigit-x：要办 g",
        ],
    );
    assert_eq!(undelivered(&scene, "a")[0]["to"]["ids"], json!(["child"]));
    let mut stop = base(&dir, "s1", "SubagentStop");
    stop["agent_id"] = json!("child");
    stop["transcript_path"] = json!(parent);
    stop["agent_transcript_path"] = json!(child);
    stop["stop_hook_active"] = json!(true);
    assert!(send(stop).is_null());
    let left = undelivered(&scene, "a");
    assert_eq!(left.len(), 1);
    assert_eq!(left[0]["to"]["ids"], json!(["child"]), "{left:?}");

    let mut stop = base(&dir, "s1", "SubagentStop");
    stop["agent_id"] = json!("one");
    stop["agent_transcript_path"] = json!(parent);
    assert!(send(stop).is_null());
    assert_eq!(undelivered(&scene, "a")[0]["to"]["ids"], json!(["child"]));
}

#[test]
fn ending_a_lone_subagent_keeps_its_explicit_address_from_main() {
    let scene = Scene::new("sub-main-keep", &["a"]);
    worked(&scene, ONE);
    tell(
        &scene,
        &[
            "--key",
            "t",
            "--to",
            "one",
            "--todo",
            "--path",
            "g.txt",
            "--text",
            "aigit-x：要办 g",
        ],
    );
    assert!(scene.sub_stop("a", "s1", ONE, true).is_null());
    assert_eq!(undelivered(&scene, "a")[0]["to"]["ids"], json!(["one"]));
    assert!(scene.stop("a", "s1", None, false).is_null());
    assert_eq!(undelivered(&scene, "a")[0]["to"]["ids"], json!(["one"]));
}

#[test]
fn main_turn_end_does_not_take_over_a_subagents_explicit_todo() {
    let scene = Scene::new("sub-complete", &["a"]);
    worked(&scene, TWO);
    tell(
        &scene,
        &[
            "--key",
            "t",
            "--to",
            "two",
            "--todo",
            "--path",
            "g.txt",
            "--text",
            "aigit-x：要办 g",
        ],
    );
    // Main ending (with background unknown or 0) must never take over `two`'s todo.
    assert!(scene.stop("a", "s1", None, false).is_null());
    assert!(scene.stop("a", "s1", Some(0), false).is_null());
    assert_eq!(undelivered(&scene, "a")[0]["to"]["ids"], json!(["two"]));
    let answer = scene.sub_stop("a", "s1", TWO, false);
    assert_eq!(answer["decision"], "block", "{answer}");
    assert!(Scene::said(&answer).contains("aigit-x：要办 g"), "{answer}");
    assert!(scene.sub_stop("a", "s1", TWO, true).is_null());
    assert!(undelivered(&scene, "a").is_empty());
}

#[test]
fn last_writer_is_fixed_even_when_a_sibling_edits_next() {
    let scene = Scene::new("sub-last-files", &["a"]);
    scene.session_start("a", "sa");
    scene.edit("a", "sa", "f.txt", "main edit f\n");
    scene.sub_read(
        "a",
        "sa",
        Sub {
            id: "s1",
            parent: None,
        },
        "g.txt",
    );
    tell(
        &scene,
        &[
            "--key",
            "late-f",
            "--to-writers",
            "--path",
            "f.txt",
            "--text",
            "aigit-x：f.txt 刚改完有说明",
        ],
    );
    assert_eq!(undelivered(&scene, "a")[0]["to"]["ids"], json!(["sa"]));
    assert!(Scene::said(&scene.sub_read("a", "sa", ONE, "g.txt")).is_empty());
    assert!(Scene::said(&scene.sub_edit("a", "sa", ONE, "f.txt", "other\n")).is_empty());
    assert!(Scene::said(&scene.read_file("a", "sa", "g.txt")).is_empty());
    let said = Scene::said(&scene.read_file("a", "sa", "f.txt"));
    assert!(said.contains("f.txt 刚改完有说明"), "{said}");
}
