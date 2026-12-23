//! Where notes are said (docs/plus/agent/delivery.md): in the result of a call
//! that reads or changes one of their files; a step late when hung on files
//! the call just before changed; untouched todos at the end of the turn,
//! untouched notes never.

use crate::common;

use common::{Scene, tell as tell_dir, undelivered};
use serde_json::{Value, json};

fn tell(scene: &Scene, args: &[&str]) -> Value {
    tell_dir(scene, "a", args)
}

const NOTE: &[&str] = &["--key", "n", "--path", "g.txt", "--text", "aigit-x：注意 g"];
const TODO: &[&str] = &[
    "--key",
    "t",
    "--todo",
    "--path",
    "g.txt",
    "--text",
    "aigit-x：要办 g",
];

#[test]
fn a_word_is_said_when_one_of_its_files_is_read() {
    let scene = Scene::new("hung", &["a"]);
    scene.session_start("a", "s1");
    tell(&scene, NOTE);
    assert!(
        scene.pre_edit("a", "s1", "g.txt").is_null(),
        "nothing before a tool"
    );
    assert!(Scene::said(&scene.prompt("a", "s1")).is_empty());
    let said = Scene::said(&scene.read_file("a", "s1", "g.txt"));
    assert_eq!(said, "（aigit 转交）aigit-x：注意 g");
    assert!(Scene::said(&scene.edit("a", "s1", "f.txt", "f\n")).is_empty());
    assert!(Scene::said(&scene.bash("a", "s1", "ls")).is_empty());
    assert!(Scene::said(&scene.read_file("a", "s1", "g.txt")).is_empty());
    assert!(Scene::said(&scene.edit("a", "s1", "g.txt", "g2\n")).is_empty());
}

#[test]
fn a_word_is_said_when_one_of_its_files_is_changed() {
    let scene = Scene::new("changed", &["a"]);
    scene.session_start("a", "s1");
    tell(&scene, NOTE);
    assert!(scene.pre_edit("a", "s1", "g.txt").is_null());
    assert!(Scene::said(&scene.prompt("a", "s1")).is_empty());
    assert!(Scene::said(&scene.edit("a", "s1", "f.txt", "f\n")).is_empty());
    let said = Scene::said(&scene.edit("a", "s1", "g.txt", "g2\n"));
    assert_eq!(said, "（aigit 转交）aigit-x：注意 g");
    assert!(Scene::said(&scene.edit("a", "s1", "g.txt", "g3\n")).is_empty());
}

#[test]
fn a_word_on_files_the_last_call_changed_is_said_one_step_late() {
    let scene = Scene::new("late", &["a"]);
    scene.edit("a", "s1", "g.txt", "g2\n");
    tell(&scene, NOTE);
    // The next call, whatever it does.
    let said = Scene::said(&scene.read("a", "s1"));
    assert_eq!(said, "（aigit 转交）aigit-x：注意 g");
    assert!(Scene::said(&scene.edit("a", "s1", "g.txt", "g3\n")).is_empty());
}

#[test]
fn only_the_call_just_before_counts_for_a_step_late() {
    let scene = Scene::new("late-only", &["a"]);
    scene.edit("a", "s1", "g.txt", "g2\n");
    scene.edit("a", "s1", "f.txt", "f2\n");
    tell(&scene, NOTE);
    assert!(Scene::said(&scene.read("a", "s1")).is_empty());
    // A new turn starts afresh.
    scene.edit("a", "s1", "g.txt", "g3\n");
    assert!(scene.stop("a", "s1", None, false).is_null());
    scene.settle();
    tell(
        &scene,
        &["--key", "m", "--path", "g.txt", "--text", "aigit-x：又一条"],
    );
    assert!(Scene::said(&scene.prompt("a", "s1")).is_empty());
    assert!(Scene::said(&scene.read("a", "s1")).is_empty());
}

#[test]
fn an_untouched_todo_is_handed_over_at_turn_end_and_an_untouched_note_never() {
    let scene = Scene::new("untouched", &["a"]);
    tell(&scene, NOTE);
    tell(&scene, TODO);
    assert!(Scene::said(&scene.edit("a", "s1", "f.txt", "f\n")).is_empty());
    let answer = scene.stop("a", "s1", None, false);
    assert_eq!(answer["decision"], "block", "{answer}");
    assert_eq!(Scene::said(&answer), "aigit 转交：aigit-x：要办 g");
    assert!(scene.stop("a", "s1", None, true).is_null());
    // Handed over once; the note waits on, never at a turn end.
    scene.prompt("a", "s1");
    assert!(scene.stop("a", "s1", None, false).is_null());
    scene.settle();
    let held = scene.agent_status("a")["held"].clone();
    assert_eq!(held.as_array().unwrap().len(), 1, "{held}");
    assert_eq!(held[0]["key"], "n", "{held}");
    // Changing g.txt says the note only: the todo was said.
    let said = Scene::said(&scene.edit("a", "s1", "g.txt", "g2\n"));
    assert_eq!(said, "（aigit 转交）aigit-x：注意 g");
}

#[test]
fn a_todo_said_at_its_file_is_not_handed_over_again() {
    let scene = Scene::new("said-todo", &["a"]);
    tell(&scene, TODO);
    let said = Scene::said(&scene.edit("a", "s1", "g.txt", "g2\n"));
    assert_eq!(said, "aigit 转交：aigit-x：要办 g");
    assert!(scene.stop("a", "s1", None, false).is_null());
}

#[test]
fn a_turn_already_kept_going_hands_nothing_over() {
    let scene = Scene::new("continued", &["a"]);
    tell(&scene, &["--key", "t", "--todo", "--text", "aigit-x：要办"]);
    assert!(scene.stop("a", "s1", None, true).is_null());
    assert_eq!(scene.agent_status("a")["held"][0]["key"], "t");
    let said = Scene::said(&scene.stop("a", "s1", None, false));
    assert_eq!(said, "aigit 转交：aigit-x：要办");
}

/// Antigravity cannot answer after a tool: what that call would have said
/// comes before the next model call.
#[test]
fn a_host_that_cannot_answer_after_a_tool_says_it_before_the_next_model_call() {
    let scene = Scene::new("agy", &["a"]);
    tell(&scene, NOTE);
    let dir = scene.dir("a");
    let path = scene.write("a", "g.txt", "g2\n");
    let base = json!({"cwd": dir, "conversationId": "c1", "workspacePaths": [dir]});
    let mut post = base.clone();
    post["hookEventName"] = json!("PostToolUse");
    post["toolCall"] = json!({"id": "t1", "name": "write_file", "args": {"Path": path}});
    let out = scene.host_hook("agy", "PostToolUse", &post);
    assert!(out.status.success(), "{out:?}");
    assert!(
        !String::from_utf8_lossy(&out.stdout).contains("注意 g"),
        "{out:?}"
    );
    let mut pre = base.clone();
    pre["hookEventName"] = json!("PreInvocation");
    let out = scene.host_hook("agy", "PreInvocation", &pre);
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("（aigit 转交）aigit-x：注意 g"), "{text}");
    let out = scene.host_hook("agy", "PreInvocation", &pre);
    assert!(!String::from_utf8_lossy(&out.stdout).contains("注意 g"));
}

/// Review #19: a word hung on a directory prefix (e.g. `aigit-test` fallback
/// `--path src`) is delivered when a file inside that directory is changed,
/// including one step late, and does not match sibling prefixes like `src2/`.
#[test]
fn directory_prefix_path_delivers_on_descendant_file_and_one_step_late() {
    let scene = Scene::new("dir-prefix", &["a"]);
    scene.session_start("a", "s1");
    tell(
        &scene,
        &[
            "--key",
            "dir-note",
            "--path",
            "src",
            "--text",
            "aigit-test：src 目录回归",
        ],
    );
    // Sibling prefix `src2/x.rs` does not match `src`.
    assert!(Scene::said(&scene.edit("a", "s1", "src2/x.rs", "fn x() {}\n")).is_empty());
    // Editing `src/lib.rs` matches `src`.
    let said = Scene::said(&scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 1; }\n"));
    assert_eq!(said, "（aigit 转交）aigit-test：src 目录回归");
    // Told once: editing another file under `src/` does not repeat it.
    assert!(Scene::said(&scene.edit("a", "s1", "src/more.rs", "pub fn m() {}\n")).is_empty());

    // One-step-late delivery also matches directory prefix against `last_files`.
    tell(
        &scene,
        &[
            "--key",
            "dir-late",
            "--path",
            "src",
            "--text",
            "aigit-test：晚一步的 src 提醒",
        ],
    );
    let late = Scene::said(&scene.read("a", "s1"));
    assert_eq!(late, "（aigit 转交）aigit-test：晚一步的 src 提醒");
}

#[test]
fn first_shell_edit_on_new_change_preserves_step_files() {
    let scene = Scene::new("shell-first-edit", &["a"]);
    scene.session_start("a", "s1");
    tell(
        &scene,
        &[
            "--key",
            "note-g",
            "--path",
            "g.txt",
            "--text",
            "aigit-bigfile：注意 g.txt",
        ],
    );

    scene.write("a", "g.txt", "changed by shell\n");
    let said = Scene::said(&scene.bash("a", "s1", "echo 'changed by shell' > g.txt"));
    assert!(said.contains("注意 g.txt"), "{said:?}");
    let st = scene.state("a");
    assert!(st["session"].get("writers").is_none(), "{st}");
    assert_eq!(st["session"]["last_files"][""], json!(["g.txt"]), "{st}");

    tell(
        &scene,
        &[
            "--key",
            "accessor-g",
            "--path",
            "g.txt",
            "--text",
            "accessor check on g.txt",
        ],
    );
    let held = undelivered(&scene, "a");
    let item = held
        .iter()
        .find(|h| h["key"] == "accessor-g")
        .expect("accessor-g held");
    assert_eq!(item["to"]["mode"], "accessor", "{held:?}");
    assert!(item.get("owner").is_none(), "{held:?}");

    let first_version = scene.version("a");
    assert!(scene.stop("a", "s1", Some(0), false).is_null());
    let queue = scene.queue();
    assert_eq!(queue.len(), 1);
    assert_eq!(queue[0]["version"], first_version);
    assert_eq!(scene.on_main("g.txt").unwrap(), "changed by shell\n");
}
