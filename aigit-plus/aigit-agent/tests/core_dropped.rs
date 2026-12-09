//! Main put back with git while a directory had taken in what was dropped
//! (docs/plus/agent/README.md, "主干被 git 退回"): the session there is
//! left a note on the dropped files, not given a todo.

mod common;

use common::{Scene, wait_for};

#[test]
fn a_directory_that_took_in_what_was_dropped_is_left_a_note() {
    let scene = Scene::new("dropped", &["a", "b"]);
    scene.agent(&scene.repo, &["install", "--json"]);
    let before = scene.git(&scene.repo, &["rev-parse", "HEAD"]);
    scene.session_start("b", "sb");
    scene.edit("a", "sa", "g.txt", "from a\n");
    assert!(scene.stop("a", "sa", Some(0), false).is_null());
    wait_for("main caught up into b", || {
        std::fs::read_to_string(scene.dir("b").join("g.txt"))
            .ok()
            .as_deref()
            == Some("from a\n")
    });
    // b goes on with work of its own, on a main that has a's landing.
    scene.edit("b", "sb", "src/lib.rs", "pub fn x() { 2; }\n");
    scene.read("b", "sb");
    scene.settle();
    scene.git(&scene.repo, &["reset", "-q", "--hard", &before]);
    scene.aigit(&scene.repo, &["ls"]);
    scene.aigit(&scene.repo, &["plugin", "run"]);
    wait_for("b told", || {
        let held = scene.agent_status("b")["held"].clone();
        held.as_array()
            .into_iter()
            .flatten()
            .any(|p| p["text"].as_str().unwrap_or("").contains("被退掉的内容"))
    });
    // Not said until the agent changes a file it is about.
    assert!(Scene::said(&scene.read("b", "sb")).is_empty());
    let said = Scene::said(&scene.edit(
        "b",
        "sb",
        "g.txt",
        "from a
and b
",
    ));
    assert!(
        said.contains("（aigit 附注）主干被人用 git 退回去了"),
        "{said}"
    );
    assert!(said.contains("`g.txt`"), "{said}");
    assert!(said.contains("git revert --no-edit"), "{said}");
    assert!(!said.contains("aigit："), "a note, not a todo: {said}");
}
