//! Missing/deleted paths are dropped from plain notes before delivery and
//! before `status` lists `held` (agentfix16 #5).

use crate::common;

use common::{Scene, tell, wait_caught_up, wait_for};

#[test]
fn deleted_file_is_dropped_from_held_and_not_mentioned_on_other_file() {
    let scene = Scene::new("missing-path-caught-up", &["a", "b"]);
    scene.session_start("a", "sa");
    scene.read_file("a", "sa", "f.txt");
    scene.read_file("a", "sa", "g.txt");

    // 1. Main modifies `f.txt`, catches up into `a`, and `a` refreshes so
    //    `caught-up` hangs on `f.txt` (visible in `held`).
    scene.edit("b", "sb", "f.txt", "one\nfrom b\nthree\n");
    assert!(scene.stop("b", "sb", Some(0), false).is_null());
    wait_caught_up(&scene, "a", "f.txt", "one\nfrom b\nthree\n");
    // Touch an unrelated read so `a` computes and persists `caught-up` on f.txt.
    scene.prompt("a", "sa");
    let held_before = scene.agent_status("a")["held"].as_array().cloned().unwrap();
    assert!(
        held_before.iter().any(|w| {
            w["key"] == "caught-up"
                && w["paths"]
                    .as_array()
                    .is_some_and(|ps| ps.iter().any(|p| p == "f.txt"))
        }),
        "expected caught-up on f.txt before deletion: {held_before:?}"
    );

    // 2. Main deletes `f.txt`, lands, and catches up into `a`.
    std::fs::remove_file(scene.dir("b").join("f.txt")).unwrap();
    scene.bash("b", "sb", "rm f.txt");
    assert!(scene.stop("b", "sb", Some(0), false).is_null());
    scene.settle();
    wait_for("f.txt deleted in a", || {
        !scene.dir("a").join("f.txt").exists()
    });

    // 3. `status` `held` must no longer list `f.txt` (even before `a`'s next hook).
    let held_after = scene.agent_status("a")["held"].as_array().cloned().unwrap();
    assert!(
        !held_after.iter().any(|w| {
            w["paths"]
                .as_array()
                .is_some_and(|ps| ps.iter().any(|p| p == "f.txt"))
                || w["text"].as_str().is_some_and(|t| t.contains("f.txt"))
        }),
        "deleted f.txt must not remain in held: {held_after:?}"
    );

    // 4. Touching another file in `a` must not mention `f.txt` and must clear
    //    the note from persisted state too.
    let reply = scene.edit("a", "sa", "g.txt", "a touches g\n");
    let said = Scene::said(&reply);
    assert!(
        !said.contains("f.txt"),
        "touching g.txt must not mention deleted f.txt: {said}"
    );
    let held_final = scene.agent_status("a")["held"].as_array().cloned().unwrap();
    assert!(
        !held_final.iter().any(|w| w["key"] == "caught-up"),
        "empty caught-up note must be dropped: {held_final:?}"
    );
}

#[test]
fn partial_missing_paths_keep_existing_files_and_drop_deleted_ones() {
    let scene = Scene::new("missing-path-partial", &["a", "b"]);
    scene.session_start("a", "sa");
    scene.read_file("a", "sa", "f.txt");
    scene.read_file("a", "sa", "g.txt");

    // Main modifies both `f.txt` and `g.txt`, catches up into `a`.
    scene.edit("b", "sb", "f.txt", "one\nfrom b f\nthree\n");
    scene.edit("b", "sb", "g.txt", "from b g\n");
    assert!(scene.stop("b", "sb", Some(0), false).is_null());
    wait_caught_up(&scene, "a", "f.txt", "one\nfrom b f\nthree\n");
    wait_caught_up(&scene, "a", "g.txt", "from b g\n");
    scene.prompt("a", "sa");

    // Also hang an external `tell` plain note referencing a missing path
    // (like `aigit-test-gone` referencing a deleted test file).
    tell(
        &scene,
        "a",
        &[
            "--key",
            "note-two",
            "--path",
            "f.txt",
            "--path",
            "g.txt",
            "--to",
            "s1",
            "--text",
            "外部插件的附注",
        ],
    );

    // Delete `f.txt` locally (e.g. moved/removed).
    std::fs::remove_file(scene.dir("a").join("f.txt")).unwrap();

    // `status` `held` drops `f.txt` from core `caught-up` while keeping `g.txt`,
    // and preserves external `tell` paths intact.
    let held = scene.agent_status("a")["held"].as_array().cloned().unwrap();
    let cu = held
        .iter()
        .find(|w| w["key"] == "caught-up")
        .expect("g.txt still exists so caught-up must remain");
    assert_eq!(cu["paths"], serde_json::json!(["g.txt"]), "{cu}");
    assert!(
        !cu["text"].as_str().unwrap_or("").contains("f.txt"),
        "rebuilt caught-up text must omit missing f.txt: {cu}"
    );
    let told = held
        .iter()
        .find(|w| w["key"] == "note-two")
        .expect("external tell note must remain");
    assert_eq!(
        told["paths"],
        serde_json::json!(["f.txt", "g.txt"]),
        "external tell notes must keep caller-supplied paths: {told}"
    );

    // Only caught-up prunes deleted files. The sender's note lists its full group.
    let reply = scene.edit("a", "sa", "g.txt", "a edits g\n");
    let said = Scene::said(&reply);
    let mut lines = said.lines();
    let update = lines.next().expect("caught-up for g.txt");
    assert!(
        update.contains("g.txt") && !update.contains("f.txt"),
        "{said}"
    );
    assert_eq!(
        lines.next(),
        Some("（aigit 转交）外部插件的附注（涉及文件：`f.txt`、`g.txt`）"),
        "{said}"
    );
    assert_eq!(lines.next(), None, "{said}");
    let held_after = scene.agent_status("a")["held"].as_array().cloned().unwrap();
    assert!(
        !held_after
            .iter()
            .any(|w| w["key"] == "caught-up" || w["key"] == "note-two"),
        "both notes must be finished after g.txt is delivered: {held_after:?}"
    );
}
