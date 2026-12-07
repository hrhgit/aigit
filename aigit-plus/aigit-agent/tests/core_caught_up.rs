//! Main brought into a work directory (docs/plus/agent/README.md, "主干会
//! 并进正在干活的目录"): the agent is told only of files whose content in
//! the directory changed, not of its own work coming back from main.

mod common;

use common::{Scene, wait_for};

/// Wait until main has been brought into `dir` and `file` there reads `text`.
fn brought(scene: &Scene, dir: &str, file: &str, text: &str) {
    wait_for("main brought in", || {
        scene.status(dir)["caught_up_from"].is_string()
            && std::fs::read_to_string(scene.dir(dir).join(file))
                .ok()
                .as_deref()
                == Some(text)
    });
}

#[test]
fn own_landing_brought_back_is_not_told() {
    let scene = Scene::new("caught-own", &["a"]);
    scene.session_start("a", "sa");
    scene.edit("a", "sa", "src/lib.rs", "pub fn x() { 1; }\n");
    assert!(scene.stop("a", "sa", Some(0), false).is_null());
    assert_eq!(scene.on_main("src/lib.rs").unwrap(), "pub fn x() { 1; }\n");
    wait_for("main brought back into a", || {
        scene.status("a")["caught_up_from"].is_string()
    });
    let said = Scene::said(&scene.prompt("a", "sa"));
    assert!(!said.contains("主干刚并进"), "{said}");
    assert!(
        scene.state("a")["caught_told"].is_array(),
        "it was looked at"
    );
    assert!(Scene::said(&scene.pre_edit("a", "sa", "f.txt")).is_empty());
}

#[test]
fn another_landing_brought_in_names_only_its_file() {
    let scene = Scene::new("caught-other", &["a", "b"]);
    scene.session_start("b", "sb");
    // b has work of its own in another file, not landed.
    scene.edit("b", "sb", "src/lib.rs", "pub fn x() { 2; }\n");
    scene.edit("a", "sa", "g.txt", "from a\n");
    assert!(scene.stop("a", "sa", Some(0), false).is_null());
    brought(&scene, "b", "g.txt", "from a\n");
    let said = Scene::said(&scene.prompt("b", "sb"));
    assert!(said.contains("主干刚并进你的目录，`g.txt` 变了"), "{said}");
    assert!(!said.contains("src/lib.rs"), "{said}");
}

#[test]
fn own_and_another_landing_brought_in_together_name_only_the_other() {
    let scene = Scene::new("caught-both", &["a", "b"]);
    scene.session_start("b", "sb");
    scene.edit("b", "sb", "src/lib.rs", "pub fn x() { 3; }\n");
    assert!(scene.stop("b", "sb", Some(0), false).is_null());
    assert_eq!(scene.on_main("src/lib.rs").unwrap(), "pub fn x() { 3; }\n");
    scene.edit("a", "sa", "g.txt", "from a\n");
    assert!(scene.stop("a", "sa", Some(0), false).is_null());
    // No hook in b in between: both come in as one stretch.
    brought(&scene, "b", "g.txt", "from a\n");
    let said = Scene::said(&scene.prompt("b", "sb"));
    assert!(said.contains("主干刚并进你的目录，`g.txt` 变了"), "{said}");
    assert!(!said.contains("src/lib.rs"), "{said}");
}
