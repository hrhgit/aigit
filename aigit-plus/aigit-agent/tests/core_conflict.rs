//! Who is told about conflicts, and how (docs/plus/agent/landing.md,
//! "冲突告诉谁", and docs/plus/agent/delivery.md).

use crate::common;

use aigit_plugin_kit::aigit::MERGE_MAIN;
use common::{Scene, alarm_kinds, tell, undelivered, wait_for};
use serde_json::json;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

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

struct CountingWakeListener {
    port: u16,
    wakes: Arc<AtomicUsize>,
    stop: Arc<AtomicUsize>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl CountingWakeListener {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let wakes = Arc::new(AtomicUsize::new(0));
        let wakes_bg = Arc::clone(&wakes);
        let stop = Arc::new(AtomicUsize::new(0));
        let stop_bg = Arc::clone(&stop);
        let handle = std::thread::spawn(move || {
            while stop_bg.load(Ordering::Relaxed) == 0 {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        stream.set_nonblocking(false).unwrap();
                        let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
                        let mut buf = [0u8; 4096];
                        let _ = stream.read(&mut buf);
                        wakes_bg.fetch_add(1, Ordering::SeqCst);
                        let _ = stream.write_all(b"{\"ok\":true}\n");
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    Err(_) => break,
                }
            }
        });
        Self {
            port,
            wakes,
            stop,
            handle: Some(handle),
        }
    }

    fn finish(mut self) -> usize {
        self.stop.store(1, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
        self.wakes.load(Ordering::SeqCst)
    }
}

#[test]
fn only_the_later_change_hears_of_a_conflict_between_two_unlanded_ones() {
    let scene = Scene::new("peers", &["a", "b"]);
    scene.edit("a", "sa", "f.txt", "one\ntwo-a\nthree\n");
    let said = Scene::said(&scene.edit("b", "sb", "f.txt", "one\ntwo-b\nthree\n"));
    assert!(said.contains("目录 a 也在改 `f.txt`"), "{said}");
    assert!(
        said.starts_with("（aigit 附注）"),
        "a note, not a todo: {said}"
    );
    no_kernel_words(&said);
    // The one that started first is not told, even when it writes the file.
    let said = Scene::said(&scene.edit("a", "sa", "f.txt", "one\ntwo-a2\nthree\n"));
    assert!(!said.contains("也在改"), "{said}");
    // Said once.
    let said = Scene::said(&scene.edit("b", "sb", "f.txt", "one\ntwo-b2\nthree\n"));
    assert!(!said.contains("也在改"), "{said}");
    // A note: the end of the turn does not keep it going for this.
    assert!(scene.stop("b", "sb", None, false).is_null());
}

#[test]
fn peer_overlap_growing_over_three_steps_tells_only_each_new_file_once() {
    let scene = Scene::new("peers-grow", &["a", "b"]);

    // Step 1: both change f.txt -> b hears only f.txt.
    scene.edit("a", "sa", "f.txt", "one\ntwo-a\nthree\n");
    let said1 = Scene::said(&scene.edit("b", "sb", "f.txt", "one\ntwo-b\nthree\n"));
    assert!(said1.contains("目录 a 也在改 `f.txt`"), "{said1}");

    // Step 2: a also changes g.txt; when b changes g.txt, b hears ONLY g.txt (not f.txt again).
    scene.edit("a", "sa", "g.txt", "g-a\n");
    let said2 = Scene::said(&scene.edit("b", "sb", "g.txt", "g-b\n"));
    assert!(
        said2.contains("目录 a 也在改 `g.txt`") && !said2.contains("`f.txt`"),
        "step 2 must mention only the new overlap g.txt: {said2}"
    );

    // Re-editing already-told f.txt stays silent.
    let repeat_f = Scene::said(&scene.edit("b", "sb", "f.txt", "one\ntwo-b2\nthree\n"));
    assert!(
        !repeat_f.contains("也在改"),
        "already-told f.txt must stay silent: {repeat_f}"
    );

    // Step 3: a also changes h.txt (same area so a stays unlanded); when b changes h.txt,
    // b hears ONLY h.txt (not f.txt or g.txt again).
    scene.edit("a", "sa", "h.txt", "h-a\n");
    let said3 = Scene::said(&scene.edit("b", "sb", "h.txt", "h-b\n"));
    assert!(
        said3.contains("目录 a 也在改 `h.txt`")
            && !said3.contains("`f.txt`")
            && !said3.contains("`g.txt`"),
        "step 3 must mention only the new overlap h.txt: {said3}"
    );

    // When a lands, the peer note is withdrawn as before.
    assert!(scene.stop("a", "sa", Some(0), false).is_null());
    scene.settle();
    let _ = scene.edit("b", "sb", "other.txt", "other\n");
    let words = scene.state("b")["inbox"]["notes"].clone();
    assert!(
        !words
            .as_array()
            .into_iter()
            .flatten()
            .any(|w| w["key"].as_str().is_some_and(|k| k.starts_with("peer:"))),
        "peer note must withdraw once peer lands: {words}"
    );
}

#[test]
fn conflict_with_main_is_handed_over_at_turn_end_counts_and_alarms() {
    let scene = conflicted();
    // Nothing is refused or said before a tool runs.
    assert!(scene.pre_edit("b", "sb", "f.txt").is_null());
    // Reading or editing an unrelated file does not deliver the conflict.
    assert!(Scene::said(&scene.read_file("b", "sb", "g.txt")).is_empty());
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
    assert!(said.contains(MERGE_MAIN), "{said}");
    no_kernel_words(&said);
    assert_eq!(scene.queue().len(), entries, "not asked to land");
    assert!(alarm_kinds(&scene, "b").is_empty());
    // Said: changing the file does not say it again.
    assert!(Scene::said(&scene.edit("b", "sb", "f.txt", "one\ntwo-b2\nthree\n")).is_empty());
    // Landing moments 2 and 3 (the second turn end was itself kept going;
    // the third is a passing check landing immediately).
    assert!(scene.stop("b", "sb", Some(0), true).is_null());
    assert!(alarm_kinds(&scene, "b").is_empty());
    assert!(Scene::said(&scene.checked_bash("b", "sb", "cargo test")).is_empty());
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
    scene.settle();
    // Edit another file unrelated to the conflict.
    let said = Scene::said(&scene.edit("b", "sb", "h.txt", "h-b\n"));
    assert!(said.is_empty(), "not on these files: {said}");
    let status = scene.agent_status("b");
    assert_eq!(status["main_conflict"]["count"], 0, "{status}");
    assert_eq!(
        status["main_conflict"]["paths"],
        serde_json::json!(["f.txt", "g.txt"])
    );
    // Said anew once in full (a todo finishes once delivered in full); subsequent
    // edits on either file do not repeat the full-text todo before turn end.
    let said = Scene::said(&scene.edit("b", "sb", "g.txt", "g-b2\n"));
    assert!(said.contains("`f.txt`、`g.txt` 冲突"), "{said}");
    assert!(Scene::said(&scene.edit("b", "sb", "g.txt", "g-b3\n")).is_empty());
    assert!(Scene::said(&scene.edit("b", "sb", "f.txt", "one\ntwo-b4\nthree\n")).is_empty());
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
    common::wait_caught_up(&scene, "b", "g.txt", "new g\n");
    scene.drain_plugins();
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
fn continued_turn_end_does_not_queue_conflict_again_or_wake_on_sibling_land() {
    let scene = Scene::new("conflict-no-loop", &["a", "b"]);
    scene.agent(&scene.repo, &["install", "--json"]);
    let listener = CountingWakeListener::start();
    let dir_a = scene.dir("a");
    let wake_obj = json!({"port": listener.port, "token": "tok-loop"});

    let dsh_start = json!({
        "hook": "agent/created",
        "dsh_event": "agent/created",
        "session_id": "sa-dsh",
        "cwd": dir_a,
        "source": "startup",
        "aigit_wake": wake_obj
    });
    assert!(
        scene
            .host_hook("dsh", "agent/created", &dsh_start)
            .status
            .success()
    );

    scene.write("a", "f.txt", "one\ntwo-a\nthree\n");
    let dsh_edit = json!({
        "hook": "tools/post-execute",
        "dsh_event": "tools/post-execute",
        "session_id": "sa-dsh",
        "cwd": dir_a,
        "aigit_wake": wake_obj,
        "tool_name": "edit",
        "tool_input": {"file_path": dir_a.join("f.txt")},
        "tool_result": {"is_error": false}
    });
    assert!(
        scene
            .host_hook("dsh", "tools/post-execute", &dsh_edit)
            .status
            .success()
    );

    scene.edit("b", "sb", "f.txt", "one\ntwo-b\nthree\n");
    assert!(scene.stop("b", "sb", Some(0), false).is_null());
    scene.settle();
    scene.drain_plugins();

    let dsh_stop = |continued: bool| {
        json!({
            "hook": "agent/turn-stopping",
            "dsh_event": "agent/turn-stopping",
            "session_id": "sa-dsh",
            "cwd": dir_a,
            "aigit_wake": wake_obj,
            "stop_reason": "completed",
            "active_jobs": 0,
            "active_subagents": 0,
            "continued": continued
        })
    };
    let out1 = scene.host_hook("dsh", "agent/turn-stopping", &dsh_stop(false));
    assert!(out1.status.success() && String::from_utf8_lossy(&out1.stdout).contains("continue"));

    let out2 = scene.host_hook("dsh", "agent/turn-stopping", &dsh_stop(true));
    assert!(out2.status.success() && String::from_utf8_lossy(&out2.stdout).trim().is_empty());
    assert!(
        !undelivered(&scene, "a")
            .iter()
            .any(|h| h["key"] == "main-conflict-again")
    );

    scene.edit("b", "sb", "g.txt", "unrelated b\n");
    assert!(scene.stop("b", "sb", Some(0), false).is_null());
    scene.settle();
    scene.drain_plugins();
    assert_eq!(listener.finish(), 0);

    tell(
        &scene,
        "a",
        &[
            "--key",
            "skipped-todo",
            "--todo",
            "--to",
            "sa-dsh",
            "--text",
            "aigit-x：跳过的待办",
        ],
    );
    assert!(
        scene
            .host_hook("dsh", "agent/turn-stopping", &dsh_stop(true))
            .status
            .success()
    );
    assert!(scene.agent_status("a")["idle"].is_null());
}

/// 核实 `aigit merge` 在有未提交修改时可用（插件零散第二轮第二节前置验证）：
/// 1. 目录里有未提交的冲突修改和其他未提交文件；
/// 2. 主干改了同几行；
/// 3. `aigit merge` 留下冲突标记，其余未提交修改都还在；
/// 4. 解完冲突后 `aigit sync` 收尾，`aigit status` 不再报 `merging`。
#[test]
fn aigit_merge_preserves_uncommitted_changes_and_sync_clears_merging() {
    let scene = Scene::new("aigit-merge-uncommitted", &["a", "b"]);
    let a = scene.dir("a");
    let b = scene.dir("b");

    // 1. b 目录里有未提交的修改：冲突文件 f.txt、未冲突的已跟踪文件 other.txt、未跟踪文件 note.txt。
    scene.write("a", "f.txt", "one\ntwo-from-main\nthree\n");
    scene.write("b", "f.txt", "one\ntwo-uncommitted\nthree\n");
    scene.write("b", "other.txt", "keep-this-uncommitted\n");
    scene.write("b", "note.txt", "keep-this-untracked\n");

    // 2. a 落地，主干改了 f.txt 同一行。
    scene.aigit(&a, &["publish"]);
    let land = scene.aigit(&a, &["land"]);
    assert_eq!(land["entry"]["state"], "landed", "{land}");
    scene.settle();

    // 3. b 直接运行 `aigit merge`（不先 git commit）：留下冲突标记，其余未提交修改都还在。
    let merged = scene.aigit(&b, &["merge"]);
    assert_eq!(merged["ok"], true, "{merged}");
    let conflict_body = std::fs::read_to_string(b.join("f.txt")).unwrap();
    assert!(
        conflict_body.contains("<<<<<<<")
            && conflict_body.contains("two-uncommitted")
            && conflict_body.contains("two-from-main")
            && conflict_body.contains(">>>>>>>"),
        "aigit merge 应留下冲突标记：{conflict_body}"
    );
    assert_eq!(
        std::fs::read_to_string(b.join("other.txt")).unwrap(),
        "keep-this-uncommitted\n"
    );
    assert_eq!(
        std::fs::read_to_string(b.join("note.txt")).unwrap(),
        "keep-this-untracked\n"
    );
    let st_merging = scene.status("b");
    assert!(
        !st_merging["merging"].is_null(),
        "冲突未解时应报 merging：{st_merging}"
    );
    assert_eq!(st_merging["unresolved"], json!(["f.txt"]), "{st_merging}");

    // 4. 解完冲突后运行 `aigit sync` 收尾，`aigit status` 不再报 `merging`，其余未提交修改仍完好。
    scene.write("b", "f.txt", "one\ntwo-resolved\nthree\n");
    let synced = scene.aigit(&b, &["sync"]);
    assert_eq!(synced["ok"], true, "{synced}");
    let st_done = scene.status("b");
    assert!(
        st_done["merging"].is_null(),
        "sync 收尾后不再报 merging：{st_done}"
    );
    assert_eq!(st_done["unresolved"], json!([]), "{st_done}");
    assert_eq!(st_done["behind"], false, "{st_done}");
    assert_eq!(
        std::fs::read_to_string(b.join("f.txt")).unwrap(),
        "one\ntwo-resolved\nthree\n"
    );
    assert_eq!(
        std::fs::read_to_string(b.join("other.txt")).unwrap(),
        "keep-this-uncommitted\n"
    );
    assert_eq!(
        std::fs::read_to_string(b.join("note.txt")).unwrap(),
        "keep-this-untracked\n"
    );
}
