//! Where notes are said (docs/plus/agent/delivery.md): in the result of a call
//! that reads or changes one of their files, or at the recipient's turn end.

use crate::common;

use common::{Scene, tell as tell_dir, undelivered};
use serde_json::{Value, json};

fn tell(scene: &Scene, args: &[&str]) -> Value {
    tell_dir(scene, "a", args)
}

const NOTE: &[&str] = &[
    "--key",
    "n",
    "--path",
    "g.txt",
    "--to",
    "s1",
    "--text",
    "aigit-x：注意 g",
];
const TODO: &[&str] = &[
    "--key",
    "t",
    "--todo",
    "--path",
    "g.txt",
    "--to",
    "s1",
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
fn late_note_waits_for_the_next_related_edit() {
    let scene = Scene::new("late", &["a"]);
    scene.edit("a", "s1", "g.txt", "g2\n");
    tell(&scene, NOTE);
    assert!(Scene::said(&scene.read("a", "s1")).is_empty());
    assert_eq!(
        Scene::said(&scene.edit("a", "s1", "g.txt", "g3\n")),
        "（aigit 转交）aigit-x：注意 g"
    );
}

#[test]
fn late_notes_do_not_interrupt_the_next_turn() {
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
        &[
            "--key",
            "m",
            "--path",
            "g.txt",
            "--to",
            "s1",
            "--text",
            "aigit-x：又一条",
        ],
    );
    assert!(Scene::said(&scene.prompt("a", "s1")).is_empty());
    assert!(Scene::said(&scene.read("a", "s1")).is_empty());
}

#[test]
fn addressed_note_and_todo_share_one_handover_at_turn_end() {
    let scene = Scene::new("untouched", &["a"]);
    tell(&scene, NOTE);
    tell(&scene, TODO);
    assert!(Scene::said(&scene.edit("a", "s1", "f.txt", "f\n")).is_empty());
    let answer = scene.stop("a", "s1", None, false);
    assert_eq!(answer["decision"], "block", "{answer}");
    assert_eq!(
        Scene::said(&answer),
        "aigit 转交：aigit-x：要办 g\n（aigit 转交）aigit-x：注意 g"
    );
    assert!(scene.stop("a", "s1", None, true).is_null());
    // Neither is repeated at the next stop or related edit.
    scene.prompt("a", "s1");
    assert!(scene.stop("a", "s1", None, false).is_null());
    scene.settle();
    let held = scene.agent_status("a")["held"].clone();
    assert!(held.as_array().unwrap().is_empty(), "{held}");
    let said = Scene::said(&scene.edit("a", "s1", "g.txt", "g2\n"));
    assert!(said.is_empty(), "{said}");
}

#[test]
fn only_the_addressee_can_collect_a_note_at_stop() {
    let scene = Scene::new("addressed-stop", &["a"]);
    scene.session_start("a", "other");
    tell(&scene, NOTE);
    tell(
        &scene,
        &[
            "--key", "shared", "--shared", "--path", "f.txt", "--text", "shared",
        ],
    );
    assert!(scene.stop("a", "other", None, false).is_null());
    scene.session_start("a", "s1");
    assert!(scene.stop("a", "s1", None, true).is_null());
    assert_eq!(
        Scene::said(&scene.stop("a", "s1", None, false)),
        "（aigit 转交）aigit-x：注意 g"
    );
    assert_eq!(
        Scene::said(&scene.read_file("a", "s1", "f.txt")),
        "（aigit 转交）shared"
    );
}

#[test]
fn next_tool_only_accepts_the_busy_owner_and_settles_once() {
    let scene = Scene::new("next-tool", &["a"]);
    scene.prompt("a", "s1");
    let offer = |host: &str, id: &str, key: &str| {
        scene.agent(
            &scene.dir("a"),
            &[
                "tell",
                "--key",
                key,
                "--todo",
                "--to",
                id,
                "--next-tool",
                host,
                "--text",
                "补充要求",
            ],
        )
    };
    assert_eq!(offer("codex", "s1", "wrong-host")["error"], "not_active");
    assert_eq!(
        offer("claude", "s2", "wrong-session")["error"],
        "not_active"
    );
    assert_eq!(offer("claude", "s1", "first")["waiting"], true);
    assert_eq!(
        Scene::said(&scene.bash("a", "s1", "pwd")),
        "aigit 转交：补充要求"
    );
    assert_eq!(offer("claude", "s1", "first")["waiting"], false);
    assert!(scene.bash("a", "s1", "pwd").is_null());
    assert_eq!(offer("claude", "s1", "last")["waiting"], true);
    assert_eq!(
        Scene::said(&scene.stop("a", "s1", None, false)),
        "aigit 转交：补充要求"
    );
    assert!(scene.stop("a", "s1", None, true).is_null());
    assert_eq!(offer("claude", "s1", "idle")["error"], "not_active");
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
    tell(
        &scene,
        &[
            "--key",
            "t",
            "--todo",
            "--to",
            "s1",
            "--text",
            "aigit-x：要办",
        ],
    );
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
    tell(
        &scene,
        &[
            "--to",
            "c1",
            "--key",
            "n",
            "--path",
            "g.txt",
            "--text",
            "aigit-x：注意 g",
        ],
    );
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
/// and does not match sibling prefixes like `src2/`.
#[test]
fn directory_prefix_path_delivers_on_descendant_file_only() {
    let scene = Scene::new("dir-prefix", &["a"]);
    scene.session_start("a", "s1");
    tell(
        &scene,
        &[
            "--key",
            "dir-note",
            "--path",
            "src",
            "--to",
            "s1",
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

    // A later note needs a fresh access too.
    tell(
        &scene,
        &[
            "--key",
            "dir-late",
            "--path",
            "src",
            "--to",
            "s1",
            "--text",
            "aigit-test：晚一步的 src 提醒",
        ],
    );
    assert!(Scene::said(&scene.read("a", "s1")).is_empty());
    let late = Scene::said(&scene.read_file("a", "s1", "src/lib.rs"));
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
            "--to",
            "s1",
            "--text",
            "aigit-bigfile：注意 g.txt",
        ],
    );

    scene.write("a", "g.txt", "changed by shell\n");
    let said = Scene::said(&scene.bash("a", "s1", "echo 'changed by shell' > g.txt"));
    assert!(said.contains("注意 g.txt"), "{said:?}");
    let st = scene.state("a");
    assert!(st["session"].get("writers").is_none(), "{st}");

    tell(
        &scene,
        &[
            "--key",
            "writer-g",
            "--to-responsible",
            "--path",
            "g.txt",
            "--text",
            "writer check on g.txt",
        ],
    );
    let held = undelivered(&scene, "a");
    let item = held
        .iter()
        .find(|h| h["key"] == "writer-g")
        .expect("writer-g held");
    assert_eq!(item["to"]["ids"], json!(["s1"]), "{held:?}");
    assert!(item.get("owner").is_none(), "{held:?}");

    let first_version = scene.version("a");
    assert_eq!(
        Scene::said(&scene.stop("a", "s1", Some(0), false)),
        "（aigit 转交）writer check on g.txt"
    );
    let queue = scene.queue();
    assert_eq!(queue.len(), 1);
    assert_eq!(queue[0]["version"], first_version);
    assert_eq!(scene.on_main("g.txt").unwrap(), "changed by shell\n");
}
