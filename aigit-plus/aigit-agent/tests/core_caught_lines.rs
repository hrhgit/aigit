//! Main brought into a work directory (docs/plus/agent/README.md, "主干会
//! 并进正在干活的目录"): only what is not the agent's own is told, with
//! where in the file main changed it; not when the agent's own command
//! changes files; also when the agent reads the file again.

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
fn own_command_after_main_came_in_does_not_tell_mains_files() {
    let scene = Scene::new("lines-cmd", &["a", "b"]);
    scene.session_start("b", "sb");
    scene.edit("b", "sb", "src/lib.rs", "pub fn x() { 2; }\n");
    scene.edit("a", "sa", "g.txt", "from a\n");
    assert!(scene.stop("a", "sa", Some(0), false).is_null());
    brought(&scene, "b", "g.txt", "from a\n");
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
    brought(&scene, "a", "g.txt", "from b\n");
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
    brought(&scene, "b", "doc.md", DOC);
    scene.config("aigit.follow", "false");
    let mine = DOC.replace("a2", "a2 by a");
    scene.edit("a", "sa", "doc.md", &mine);
    assert!(scene.stop("a", "sa", Some(0), false).is_null());
    scene.edit("b", "sb", "doc.md", &DOC.replace("c1", "c1 by b"));
    scene.config("aigit.follow", "true");
    assert!(scene.stop("b", "sb", Some(0), false).is_null());
    let both = mine.replace("c1", "c1 by b");
    brought(&scene, "a", "doc.md", &both);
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
    brought(&scene, "b", "f.txt", "one\ntwo\nthree\nfour\nfive\n");
    brought(&scene, "b", "g.txt", "g\nmore\n");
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
