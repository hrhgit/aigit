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
    scene.settle();
    wait_for("b conflict computed", || {
        scene.status("b")["status"]["conflicts"]
            .as_array()
            .is_some_and(|cs| cs.iter().any(|c| c["with"].is_null()))
    });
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
        "a note, not a todo: {said}"
    );
    no_kernel_words(&said);
    // The one that started first is not told, even when it writes the file.
    let said = Scene::said(&scene.edit("a", "sa", "f.txt", "one\ntwo-a2\nthree\n"));
    assert!(!said.contains("另一个工作目录"), "{said}");
    // Said once.
    let said = Scene::said(&scene.edit("b", "sb", "f.txt", "one\ntwo-b2\nthree\n"));
    assert!(!said.contains("另一个工作目录"), "{said}");
    // A note: the end of the turn does not keep it going for this.
    assert!(scene.stop("b", "sb", None, false).is_null());
}

#[test]
fn conflict_with_main_is_handed_over_at_turn_end_counts_and_alarms() {
    let scene = conflicted();
    // Nothing is refused or said before a tool runs.
    assert!(scene.pre_edit("b", "sb", "f.txt").is_null());
    // Reading, or changing another file, does not say it.
    assert!(Scene::said(&scene.read("b", "sb")).is_empty());
    assert!(Scene::said(&scene.edit("b", "sb", "g.txt", "g-b\n")).is_empty());
    let entries = scene.queue().len();
    // Landing moment 1: the turn ends. No landing; the conflict, never
    // said, keeps the turn going.
    let answer = scene.stop("b", "sb", Some(0), false);
    assert_eq!(answer["decision"], "block", "{answer}");
    let said = Scene::said(&answer);
    assert!(
        said.starts_with("aigit：主干有新内容，和你改的 `f.txt` 冲突"),
        "{said}"
    );
    assert!(said.contains("git merge aigit/main"), "{said}");
    no_kernel_words(&said);
    assert_eq!(scene.queue().len(), entries, "not asked to land");
    assert!(alarm_kinds(&scene, "b").is_empty());
    // Said: changing the file does not say it again.
    assert!(Scene::said(&scene.edit("b", "sb", "f.txt", "one\ntwo-b2\nthree\n")).is_empty());
    // Landing moments 2 and 3 (the second turn end was itself kept going;
    // the third is a verified check hitting TurnEnd with unknown settled).
    assert!(scene.stop("b", "sb", Some(0), true).is_null());
    assert!(alarm_kinds(&scene, "b").is_empty());
    assert!(Scene::said(&scene.bash("b", "sb", "cargo test")).is_empty());
    assert!(scene.stop("b", "sb", None, true).is_null());
    let status = scene.agent_status("b");
    assert_eq!(status["blocked"], 3, "{status}");
    assert_eq!(status["main_conflict"]["count"], 3, "{status}");
    assert_eq!(alarm_kinds(&scene, "b"), ["conflict"]);
    assert_eq!(scene.queue().len(), entries, "never asked to land");
    // Still there at the end of the next turn: kept going once more with a
    // reminder, not alarmed twice.
    let answer = scene.stop("b", "sb", Some(0), false);
    assert_eq!(answer["decision"], "block", "{answer}");
    assert!(Scene::said(&answer).contains("还和主干冲突"), "{answer}");
    assert_eq!(alarm_kinds(&scene, "b"), ["conflict"]);
    // Solved with git: merge main, fix, commit.
    let b = scene.dir("b");
    scene.git(&b, &["commit", "-qam", "b's work"]);
    let mut merge_cmd = std::process::Command::new("git");
    scene.env(&mut merge_cmd);
    let merge = merge_cmd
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
    assert_eq!(scene.agent_status("b")["held"], serde_json::json!([]));
    scene.settle();
    assert_eq!(scene.on_main("f.txt").unwrap(), "one\ntwo-a-and-b\nthree\n");
    let status = scene.agent_status("b");
    assert!(status["main_conflict"].is_null());
    assert_eq!(status["blocked"], 4, "the count of the directory stays");
}

#[test]
fn a_conflict_file_changed_is_told_there_once_per_file() {
    let scene = conflicted();
    let said = Scene::said(&scene.edit("b", "sb", "f.txt", "one\ntwo-b2\nthree\n"));
    assert!(
        said.starts_with("aigit：主干有新内容，和你改的 `f.txt` 冲突"),
        "{said}"
    );
    assert!(Scene::said(&scene.edit("b", "sb", "f.txt", "one\ntwo-b3\nthree\n")).is_empty());
    // Still there at the end of the turn: kept going once with a reminder,
    // not the first words again.
    let said = Scene::said(&scene.stop("b", "sb", None, false));
    assert!(
        said.starts_with("aigit：你改的 `f.txt` 还和主干冲突"),
        "{said}"
    );
    assert!(scene.stop("b", "sb", None, true).is_null());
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
    // Edit another doc file in the same place (moving to `src/lib.rs` would
    // trigger a `new_place` landing moment now that `Landing::Blocked` keeps
    // `state.batch`).
    let said = Scene::said(&scene.edit("b", "sb", "h.txt", "h-b\n"));
    assert!(said.is_empty(), "not on these files: {said}");
    let status = scene.agent_status("b");
    assert_eq!(status["main_conflict"]["count"], 0, "{status}");
    assert_eq!(
        status["main_conflict"]["paths"],
        serde_json::json!(["f.txt", "g.txt"])
    );
    // Said anew, at each file the first time it is changed.
    let said = Scene::said(&scene.edit("b", "sb", "g.txt", "g-b2\n"));
    assert!(said.contains("`f.txt`、`g.txt` 冲突"), "{said}");
    assert!(Scene::said(&scene.edit("b", "sb", "g.txt", "g-b3\n")).is_empty());
    let said = Scene::said(&scene.edit("b", "sb", "f.txt", "one\ntwo-b4\nthree\n"));
    assert!(said.contains("`f.txt`、`g.txt` 冲突"), "{said}");
    assert!(Scene::said(&scene.edit("b", "sb", "f.txt", "one\ntwo-b5\nthree\n")).is_empty());
}

#[test]
fn events_mark_the_directory_so_the_next_hook_looks() {
    let scene = Scene::new("on-event", &["a", "b"]);
    let installed = scene.agent(&scene.repo, &["install", "--json"]);
    assert_eq!(installed["changed"], true, "{installed}");
    assert_eq!(
        scene.agent(&scene.repo, &["install", "--json"])["changed"],
        false
    );
    scene.session_start("b", "sb");
    scene.read_file("b", "sb", "g.txt");
    scene.edit("a", "sa", "g.txt", "new g\n");
    assert!(scene.stop("a", "sa", Some(0), false).is_null());
    wait_for("main brought into b", || {
        scene.status("b")["caught_up_from"].is_string()
    });
    scene.aigit(&scene.repo, &["plugin", "run"]);
    wait_for("b marked", || scene.state("b")["inbox"]["stirred"].is_u64());
    // A tool that writes nothing: the mark makes the hook look.
    assert!(Scene::said(&scene.read("b", "sb")).is_empty());
    assert!(scene.state("b")["inbox"]["stirred"].is_null());
    let held = &scene.agent_status("b")["held"];
    assert_eq!(held[0]["paths"], serde_json::json!(["g.txt"]), "{held}");
    let removed = scene.agent(&scene.repo, &["uninstall", "--json"]);
    assert_eq!(removed["changed"], true, "{removed}");
    let mut left_cmd = std::process::Command::new("git");
    scene.env(&mut left_cmd);
    let left = left_cmd
        .arg("-C")
        .arg(&scene.repo)
        .args(["config", "--get-all", "aigit.onEvent"])
        .output()
        .unwrap();
    assert!(left.stdout.is_empty());
}

#[test]
fn blocked_landing_keeps_batch_so_later_signals_and_conflict_alarm_keep_working() {
    let scene = conflicted();
    scene.config("aigit-agent.idleSteps", "2");
    // Refresh b's view so it observes the conflict with main.
    scene.prompt("b", "sb");
    assert_eq!(
        scene.agent_status("b")["main_conflict"]["paths"],
        serde_json::json!(["f.txt"])
    );
    assert_eq!(
        scene.state("b")["landing"]["batch"],
        serde_json::json!(["f.txt"])
    );

    // First idle landing is blocked by conflict with main; batch must stay intact.
    scene.read("b", "sb");
    scene.read("b", "sb");
    assert_eq!(scene.agent_status("b")["main_conflict"]["count"], 1);
    assert_eq!(
        scene.state("b")["landing"]["batch"],
        serde_json::json!(["f.txt"]),
        "Landing::Blocked must not clear state.landing.batch"
    );

    // Subsequent idle signals keep firing because state.landing.batch is still non-empty,
    // incrementing the conflict counter up to the alarm threshold (3).
    scene.read("b", "sb");
    scene.read("b", "sb");
    assert_eq!(scene.agent_status("b")["main_conflict"]["count"], 2);
    assert!(alarm_kinds(&scene, "b").is_empty());

    // Moving to a new place (doc -> code) also triggers Signal 4 (`new_place`)
    // because `state.landing.batch` was kept, reaching the alarm threshold (3).
    scene.edit("b", "sb", "src/lib.rs", "pub fn x() { 99; }\n");
    assert_eq!(scene.agent_status("b")["main_conflict"]["count"], 3);
    assert_eq!(alarm_kinds(&scene, "b"), ["conflict"]);
    assert_eq!(
        scene.state("b")["landing"]["batch"],
        serde_json::json!(["f.txt", "src/lib.rs"])
    );
}

#[test]
fn idle_signal_refreshes_main_conflict_even_without_prior_turn_start() {
    let scene = conflicted();
    scene.config("aigit-agent.idleSteps", "2");
    // No `prompt()` and no `on-event` installed: the 2nd read fetches `look`
    // lazily right before evaluating Signal 5 (`idle`) and must refresh
    // `main_conflict` so landing is blocked instead of enqueued.
    let entries_before = scene.queue().len();
    scene.read("b", "sb");
    scene.read("b", "sb");
    assert_eq!(scene.agent_status("b")["main_conflict"]["count"], 1);
    assert_eq!(scene.queue().len(), entries_before);
}
