//! Who is told about conflicts, and how (docs/plus/agent/README.md,
//! "冲突告诉谁", "一直不解决就报警").

mod common;

use common::{Scene, wait_for};

fn no_kernel_words(text: &str) {
    for word in ["改动", "版本", "队列"] {
        assert!(!text.contains(word), "{word} in {text}");
    }
}

/// `a` lands its f.txt; `b` changed the same line: `b` conflicts with main.
fn conflicted() -> Scene {
    let scene = Scene::new("main-conflict", &["a", "b"]);
    scene.edit("a", "sa", "f.txt", "one\ntwo-a\nthree\n");
    scene.edit("b", "sb", "f.txt", "one\ntwo-b\nthree\n");
    assert!(scene.stop("a", "sa", Some(0), false).is_null());
    assert_eq!(scene.on_main("f.txt").unwrap(), "one\ntwo-a\nthree\n");
    scene
}

fn alarm_kinds(scene: &Scene, dir: &str) -> Vec<String> {
    scene.agent_status(dir)["alarms"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["kind"].as_str().unwrap().to_string())
        .collect()
}

#[test]
fn only_the_later_change_hears_of_a_conflict_between_two_unlanded_ones() {
    let scene = Scene::new("peers", &["a", "b"]);
    scene.edit("a", "sa", "f.txt", "one\ntwo-a\nthree\n");
    let said = Scene::said(&scene.edit("b", "sb", "f.txt", "one\ntwo-b\nthree\n"));
    assert!(said.contains("另一个工作目录也在改 `f.txt`"), "{said}");
    assert!(
        said.starts_with("（aigit 附注）"),
        "a note, not an interrupt: {said}"
    );
    no_kernel_words(&said);
    // The one that started first is not told, even when it writes the file.
    let said = Scene::said(&scene.edit("a", "sa", "f.txt", "one\ntwo-a2\nthree\n"));
    assert!(!said.contains("另一个工作目录"), "{said}");
    // Said once.
    let said = Scene::said(&scene.edit("b", "sb", "f.txt", "one\ntwo-b2\nthree\n"));
    assert!(!said.contains("另一个工作目录"), "{said}");
    // Not an interrupt: the end of the turn does not keep it going for this.
    assert!(scene.stop("b", "sb", None, false).is_null());
}

#[test]
fn conflict_with_main_interrupts_blocks_landing_counts_and_alarms() {
    let scene = conflicted();
    let said = Scene::said(&scene.read("b", "sb"));
    // The read itself records nothing; the next write (in the same place,
    // so not a landing moment) sees the conflict.
    assert!(said.is_empty(), "{said}");
    let said = Scene::said(&scene.edit("b", "sb", "g.txt", "g-b\n"));
    assert!(
        said.starts_with("aigit：主干有新内容，和你改的 `f.txt` 冲突"),
        "{said}"
    );
    assert!(said.contains("git merge aigit/main"), "{said}");
    no_kernel_words(&said);
    let entries = scene.queue().len();
    // Landing moment 1: the turn ends. No landing; reminded.
    let answer = scene.stop("b", "sb", Some(0), false);
    assert_eq!(answer["decision"], "block", "{answer}");
    assert!(Scene::said(&answer).contains("还和主干冲突"), "{answer}");
    assert_eq!(scene.queue().len(), entries, "not asked to land");
    assert!(alarm_kinds(&scene, "b").is_empty());
    // Landing moments 2 and 3 (the second turn end was itself kept going).
    assert!(scene.stop("b", "sb", Some(0), true).is_null());
    assert!(alarm_kinds(&scene, "b").is_empty());
    scene.bash("b", "sb", "cargo test");
    let status = scene.agent_status("b");
    assert_eq!(status["blocked"], 3, "{status}");
    assert_eq!(status["main_conflict"]["count"], 3, "{status}");
    assert_eq!(alarm_kinds(&scene, "b"), ["conflict"]);
    assert_eq!(scene.queue().len(), entries, "never asked to land");
    // Still there at the next moment: reminded, not alarmed twice.
    scene.stop("b", "sb", Some(0), false);
    assert_eq!(alarm_kinds(&scene, "b"), ["conflict"]);
    // Solved with git: merge main, fix, commit.
    let b = scene.dir("b");
    scene.git(&b, &["commit", "-qam", "b's work"]);
    let merge = std::process::Command::new("git")
        .arg("-C")
        .arg(&b)
        .args(["merge", "-q", "aigit/main"])
        .output()
        .unwrap();
    assert!(!merge.status.success(), "the merge conflicts");
    scene.write("b", "f.txt", "one\ntwo-a-and-b\nthree\n");
    scene.git(&b, &["commit", "-qam", "merge main"]);
    scene.bash("b", "sb", "git commit -am 'merge main'");
    assert!(alarm_kinds(&scene, "b").is_empty(), "the alarm goes away");
    scene.settle();
    assert_eq!(scene.on_main("f.txt").unwrap(), "one\ntwo-a-and-b\nthree\n");
    let status = scene.agent_status("b");
    assert!(status["main_conflict"].is_null());
    assert_eq!(status["blocked"], 4, "the count of the directory stays");
}

#[test]
fn more_files_in_conflict_is_a_new_conflict_counted_from_the_start() {
    let scene = conflicted();
    scene.edit("b", "sb", "g.txt", "g-b\n");
    scene.stop("b", "sb", Some(0), false);
    scene.stop("b", "sb", Some(0), true);
    assert_eq!(scene.agent_status("b")["main_conflict"]["count"], 2);
    // `a` lands g.txt too: now two files.
    scene.edit("a", "sa", "g.txt", "g-a\n");
    assert!(scene.stop("a", "sa", Some(0), false).is_null());
    let said = Scene::said(&scene.edit("b", "sb", "src/lib.rs", "pub fn x() { 2; }\n"));
    assert!(said.contains("`f.txt`、`g.txt` 冲突"), "{said}");
    let status = scene.agent_status("b");
    assert_eq!(status["main_conflict"]["count"], 0, "{status}");
    assert_eq!(
        status["main_conflict"]["paths"],
        serde_json::json!(["f.txt", "g.txt"])
    );
}

#[test]
fn editing_a_file_in_conflict_with_main_is_refused_once() {
    let scene = conflicted();
    let answer = scene.pre_edit("b", "sb", "f.txt");
    let specific = &answer["hookSpecificOutput"];
    assert_eq!(specific["permissionDecision"], "deny", "{answer}");
    let reason = specific["permissionDecisionReason"].as_str().unwrap();
    assert!(reason.starts_with("aigit：`f.txt`"), "{reason}");
    assert!(
        reason.contains("这条只说一次，接着做你的事；再改一次就放行"),
        "{reason}"
    );
    no_kernel_words(reason);
    // The second time it goes through.
    let again = scene.pre_edit("b", "sb", "f.txt");
    assert_ne!(
        again["hookSpecificOutput"]["permissionDecision"], "deny",
        "{again}"
    );
    // Other files are not refused.
    let other = scene.pre_edit("b", "sb", "g.txt");
    assert_ne!(
        other["hookSpecificOutput"]["permissionDecision"], "deny",
        "{other}"
    );
}

#[test]
fn main_brought_into_the_directory_is_told_with_the_files() {
    let scene = Scene::new("caught-up", &["a", "b"]);
    scene.session_start("b", "sb");
    scene.edit("a", "sa", "g.txt", "new g\n");
    scene.edit("a", "sa", "src/lib.rs", "pub fn x() { 3; }\n");
    assert!(scene.stop("a", "sa", Some(0), false).is_null());
    wait_for("main brought into b", || {
        scene.status("b")["caught_up_from"].is_string()
    });
    let said = Scene::said(&scene.pre_edit("b", "sb", "f.txt"));
    assert!(said.contains("主干刚并进你的目录"), "{said}");
    assert!(
        said.contains("`g.txt`") && said.contains("`src/lib.rs`"),
        "{said}"
    );
    assert!(said.contains("改之前请重新读一下"), "{said}");
    // Once.
    assert!(!Scene::said(&scene.pre_edit("b", "sb", "f.txt")).contains("主干刚并进"));
}

#[test]
fn events_mark_the_directory_so_the_next_hook_looks() {
    let scene = Scene::new("on-event", &["a", "b"]);
    let installed = scene.agent(&scene.repo, &["install"]);
    assert_eq!(installed["changed"], true, "{installed}");
    assert_eq!(scene.agent(&scene.repo, &["install"])["changed"], false);
    scene.session_start("b", "sb");
    scene.edit("a", "sa", "g.txt", "new g\n");
    assert!(scene.stop("a", "sa", Some(0), false).is_null());
    wait_for("main brought into b", || {
        scene.status("b")["caught_up_from"].is_string()
    });
    scene.aigit(&scene.repo, &["plugin", "run"]);
    wait_for("b marked", || scene.state("b")["stirred"].is_u64());
    // A tool that writes nothing: the mark makes the hook look.
    let said = Scene::said(&scene.pre_read("b", "sb"));
    assert!(said.contains("`g.txt`"), "{said}");
    assert!(scene.state("b")["stirred"].is_null());
    let removed = scene.agent(&scene.repo, &["uninstall"]);
    assert_eq!(removed["changed"], true, "{removed}");
    let left = std::process::Command::new("git")
        .arg("-C")
        .arg(&scene.repo)
        .args(["config", "--get-all", "aigit.onEvent"])
        .output()
        .unwrap();
    assert!(left.stdout.is_empty());
}
