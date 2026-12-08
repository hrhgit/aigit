//! Subagents are agents of their own (docs/plus/agent/README.md, "送话"):
//! a word belongs to the agent that changed its files; that agent or one
//! above it hears it. A subagent that ends with todos unsaid is kept going
//! once if the host can, else its todos go to its superior; its notes are
//! dropped.

mod common;

use common::{Scene, Sub};
use serde_json::Value;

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
    let mut all = vec!["tell"];
    all.extend_from_slice(args);
    let out = scene.agent(&scene.dir("a"), &all);
    assert_eq!(out["ok"], true, "{out}");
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

/// `sub` changed g.txt, then f.txt (so g.txt is not the last call's).
fn worked(scene: &Scene, sub: Sub) {
    scene.sub_edit("a", "s1", sub, "g.txt", &format!("{}\n", sub.id));
    scene.sub_edit("a", "s1", sub, "f.txt", &format!("{}\n", sub.id));
}

fn held(scene: &Scene) -> Vec<Value> {
    scene.agent_status("a")["held"].as_array().unwrap().clone()
}

#[test]
fn a_subagents_word_is_not_told_to_another_agent() {
    let scene = Scene::new("sub-own", &["a"]);
    scene.session_start("a", "s1");
    worked(&scene, ONE);
    tell(&scene, NOTE);
    assert_eq!(held(&scene)[0]["owner"], "one");
    // Another subagent, or one below it, changing the file: not told.
    assert!(Scene::said(&scene.sub_edit("a", "s1", TWO, "g.txt", "two\n")).is_empty());
    assert!(Scene::said(&scene.sub_edit("a", "s1", CHILD, "g.txt", "c\n")).is_empty());
    // The subagent itself is.
    let said = Scene::said(&scene.sub_edit("a", "s1", ONE, "g.txt", "one again\n"));
    assert_eq!(said, "（aigit 转交）aigit-x：注意 g");
}

#[test]
fn an_agent_above_hears_when_it_changes_the_file() {
    let scene = Scene::new("sub-above", &["a"]);
    worked(&scene, CHILD);
    // `child` is seen under `one`; `one` is seen under the main agent.
    scene.sub_read("a", "s1", ONE, "f.txt");
    tell(&scene, NOTE);
    assert_eq!(held(&scene)[0]["owner"], "child");
    let said = Scene::said(&scene.sub_edit("a", "s1", ONE, "g.txt", "one\n"));
    assert_eq!(said, "（aigit 转交）aigit-x：注意 g");
    // The main agent is above everyone.
    tell(
        &scene,
        &["--key", "m", "--path", "g.txt", "--text", "aigit-x：又一条"],
    );
    worked(&scene, CHILD);
    let said = Scene::said(&scene.edit("a", "s1", "g.txt", "main\n"));
    assert!(said.contains("又一条"), "{said}");
}

#[test]
fn a_subagent_ending_with_an_unsaid_todo_is_kept_going_once() {
    let scene = Scene::new("sub-end", &["a"]);
    worked(&scene, ONE);
    tell(&scene, TODO);
    // The main agent's turn end is not its time.
    assert!(scene.stop("a", "s1", None, false).is_null());
    let answer = scene.sub_stop("a", "s1", ONE, false);
    assert_eq!(answer["decision"], "block", "{answer}");
    assert_eq!(Scene::said(&answer), "aigit 转交：aigit-x：要办 g");
    assert!(scene.sub_stop("a", "s1", ONE, true).is_null());
    assert!(held(&scene).is_empty());
}

#[test]
fn a_subagent_already_kept_going_hands_todos_up_and_drops_notes() {
    let scene = Scene::new("sub-up", &["a"]);
    scene.sub_read("a", "s1", ONE, "f.txt");
    worked(&scene, CHILD);
    tell(&scene, TODO);
    tell(
        &scene,
        &["--key", "n", "--path", "f.txt", "--text", "aigit-x：注意 f"],
    );
    assert_eq!(held(&scene).len(), 2);
    assert!(scene.sub_stop("a", "s1", CHILD, true).is_null());
    let left = held(&scene);
    assert_eq!(left.len(), 1, "{left:?}");
    assert_eq!(left[0]["key"], "t");
    assert_eq!(left[0]["owner"], "one", "its superior");
    // The superior ends: kept going for it.
    let said = Scene::said(&scene.sub_stop("a", "s1", ONE, false));
    assert_eq!(said, "aigit 转交：aigit-x：要办 g");
}

#[test]
fn todos_of_a_subagent_above_which_nothing_is_known_go_to_the_main_agent() {
    let scene = Scene::new("sub-main", &["a"]);
    worked(&scene, ONE);
    tell(&scene, TODO);
    assert!(scene.sub_stop("a", "s1", ONE, true).is_null());
    assert_eq!(held(&scene)[0]["owner"], "");
    let said = Scene::said(&scene.stop("a", "s1", None, false));
    assert_eq!(said, "aigit 转交：aigit-x：要办 g");
}

#[test]
fn a_settled_main_turn_end_ends_every_subagent() {
    let scene = Scene::new("sub-settled", &["a"]);
    worked(&scene, TWO);
    tell(&scene, TODO);
    // Background work still running: the subagent may still be at work.
    assert!(scene.stop("a", "s1", None, false).is_null());
    let answer = scene.stop("a", "s1", Some(0), false);
    assert_eq!(answer["decision"], "block", "{answer}");
    assert!(Scene::said(&answer).contains("aigit-x：要办 g"), "{answer}");
}
