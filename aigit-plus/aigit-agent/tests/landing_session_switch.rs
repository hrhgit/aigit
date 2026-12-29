//! Host/session switches without edits must not mint duplicate versions,
//! resurrect manual cancellations, or re-run rejected landings, while real
//! edits (including edit-then-restore, direct writes, different bases,
//! different changes, and unlanded work) still follow the normal landing plan
//! (docs/plus/agent/landing.md).

use crate::common;

use common::{Scene, post_tool};
use serde_json::json;
use std::fs;

fn cancel_current(scene: &Scene, dir: &str) {
    let enq = scene.aigit_quiet(&scene.dir(dir), &["land", "--no-wait"]);
    let id = enq["entry"]["entry"]
        .as_i64()
        .expect("queued entry id")
        .to_string();
    let canceled = scene.aigit_quiet(&scene.repo, &["queue", "cancel", &id]);
    assert_eq!(canceled["state"], "canceled", "{canceled}");
    scene.settle();
}

#[test]
fn switch_without_edits_preserves_canceled_version_across_turn_end_and_readonly_shell() {
    let scene = Scene::new("rebind-cancel", &["a"]);
    scene.pre_land("cat > /dev/null; exit 0");
    scene.session_start("a", "s1");
    scene.edit("a", "s1", "f.txt", "do not land\n");
    let v1 = scene.version("a");
    assert_eq!(scene.status("a")["status"]["versions"], 1);

    cancel_current(&scene, "a");
    assert_eq!(scene.on_main("f.txt").as_deref(), Some("one\ntwo\nthree\n"));

    // Control: same session ending turn does not mint v2 or resurrect cancel.
    assert!(scene.stop("a", "s1", Some(0), false).is_null());
    scene.settle();
    assert_eq!(scene.status("a")["status"]["versions"], 1);
    assert_eq!(scene.queue().len(), 1);

    // Switch session with zero edits: read-only shell, passing check, and TurnEnd
    // must keep v1 (no duplicate version) and must not resurrect manual cancel.
    scene.session_end("a", "s1");
    scene.session_start("a", "s2");
    scene.bash("a", "s2", "git status");
    scene.checked_bash("a", "s2", "cargo test");
    assert!(scene.stop("a", "s2", Some(0), false).is_null());
    scene.settle();

    let st = scene.status("a");
    assert_eq!(st["status"]["versions"], 1, "{st}");
    assert_eq!(st["status"]["version"]["commit"], v1, "{st}");
    assert_eq!(st["status"]["version"]["who"]["agent"], "claude/s1", "{st}");
    assert_eq!(scene.queue().len(), 1, "{:?}", scene.queue());
    assert_eq!(scene.on_main("f.txt").as_deref(), Some("one\ntwo\nthree\n"));
}

#[test]
fn switch_without_edits_keeps_rejected_version_until_main_moves() {
    let scene = Scene::new("rebind-rejected", &["a", "b"]);
    let counter = scene.root.join("pre-land-count");
    let allow = scene.root.join("allow-land");
    scene.pre_land(&format!(
        "if [ -e '{}' ]; then cat > /dev/null; exit 0; fi\n\
         echo x >> '{}'; echo 'checks failed' >&2; exit 1",
        allow.display(),
        counter.display()
    ));

    scene.session_start("a", "s1");
    scene.edit("a", "s1", "f.txt", "broken\n");
    let v1 = scene.version("a");
    let stop1 = scene.stop("a", "s1", Some(0), false);
    assert_eq!(stop1["decision"], "block", "{stop1}");
    scene.settle();
    assert_eq!(scene.status("a")["status"]["versions"], 1);
    assert_eq!(scene.queue().len(), 1);
    assert_eq!(fs::read_to_string(&counter).unwrap().lines().count(), 1);

    // Switch to s2 with zero edits: TurnEnd must not mint v2 or re-run pre-land.
    scene.session_end("a", "s1");
    scene.session_start("a", "s2");
    let _ = scene.stop("a", "s2", Some(0), false);
    scene.settle();
    let st = scene.status("a");
    assert_eq!(st["status"]["versions"], 1, "{st}");
    assert_eq!(st["status"]["version"]["commit"], v1, "{st}");
    assert_eq!(scene.queue().len(), 1, "{:?}", scene.queue());
    assert_eq!(fs::read_to_string(&counter).unwrap().lines().count(), 1);
    assert!(
        scene.agent_status("a")["rejected"].is_object(),
        "active rejection must remain visible: {}",
        scene.agent_status("a")
    );

    // Positive control (Signal 6): once main advances, s2's TurnEnd re-enqueues and lands.
    fs::write(&allow, "").unwrap();
    scene.edit("b", "sb", "g.txt", "peer advance\n");
    assert!(scene.stop("b", "sb", Some(0), false).is_null());
    scene.settle();
    assert!(scene.stop("a", "s2", Some(0), false).is_null());
    scene.settle();
    assert_eq!(scene.on_main("f.txt").as_deref(), Some("broken\n"));
}

#[test]
fn real_edits_edit_then_restore_and_unlanded_work_still_land_after_switch() {
    // 1. Unlanded v1 (never canceled/rejected) lands immediately on switched session's TurnEnd.
    let s_unlanded = Scene::new("rebind-unlanded", &["a"]);
    s_unlanded.session_start("a", "s1");
    s_unlanded.edit("a", "s1", "f.txt", "unlanded work\n");
    let v1 = s_unlanded.version("a");
    s_unlanded.session_end("a", "s1");
    s_unlanded.session_start("a", "s2");
    assert!(s_unlanded.stop("a", "s2", Some(0), false).is_null());
    s_unlanded.settle();
    assert_eq!(
        s_unlanded.on_main("f.txt").as_deref(),
        Some("unlanded work\n")
    );
    let q = s_unlanded.queue();
    assert_eq!(q.len(), 1, "{q:?}");
    assert_eq!(q[0]["version"], v1, "{q:?}");

    // 2. Real edit after cancel (both hook edit and direct disk write) lands with new agent.
    let s_edit = Scene::new("rebind-real-edit", &["a"]);
    s_edit.pre_land("cat > /dev/null; exit 0");
    s_edit.session_start("a", "s1");
    s_edit.edit("a", "s1", "f.txt", "draft 1\n");
    cancel_current(&s_edit, "a");
    s_edit.session_end("a", "s1");
    s_edit.session_start("a", "s2");
    s_edit.write("a", "g.txt", "direct edit before stop\n");
    assert!(s_edit.stop("a", "s2", Some(0), false).is_null());
    s_edit.settle();
    assert_eq!(
        s_edit.on_main("g.txt").as_deref(),
        Some("direct edit before stop\n")
    );
    let main_msg = s_edit.git(
        &s_edit.repo,
        &["log", "-1", "--format=%B", "refs/aigit/main"],
    );
    assert!(main_msg.contains("Aigit-Agent: claude/s2"), "{main_msg}");

    // 3. Edit-then-restore (v1(T1) -> v2(T2) -> v3(T1)): real edits happened, so v3 lands!
    let s_restore = Scene::new("rebind-edit-restore", &["a"]);
    s_restore.pre_land("cat > /dev/null; exit 0");
    s_restore.session_start("a", "s1");
    s_restore.edit("a", "s1", "f.txt", "v1 content\n");
    cancel_current(&s_restore, "a");
    s_restore.session_end("a", "s1");
    s_restore.session_start("a", "s2");
    s_restore.edit("a", "s2", "f.txt", "v2 intermediate\n");
    s_restore.edit("a", "s2", "f.txt", "v1 content\n");
    assert_eq!(s_restore.status("a")["status"]["versions"], 3);
    assert!(s_restore.stop("a", "s2", Some(0), false).is_null());
    s_restore.settle();
    assert_eq!(s_restore.on_main("f.txt").as_deref(), Some("v1 content\n"));
}

#[test]
fn same_tree_on_different_base_or_different_change_is_not_blocked() {
    // 1. Different base with the exact same content tree (peer adds & reverts a file on main).
    let s_base = Scene::new("rebind-diff-base", &["a", "b"]);
    s_base.pre_land("cat > /dev/null; exit 0");
    s_base.config("aigit.follow", "false");
    s_base.session_start("a", "s1");
    s_base.edit("a", "s1", "f.txt", "same tree\n");
    cancel_current(&s_base, "a");
    let v1_tree = s_base.status("a")["status"]["version"]["tree"]
        .as_str()
        .unwrap()
        .to_string();

    // Advance main twice so main's commit changes while main's tree matches original base.
    s_base.write("b", "g.txt", "temp main change\n");
    assert_eq!(s_base.aigit(&s_base.dir("b"), &["land"])["ok"], true);
    s_base.settle();
    assert_eq!(s_base.aigit(&s_base.dir("b"), &["sync"])["ok"], true);
    s_base.write("b", "g.txt", "g\n");
    assert_eq!(s_base.aigit(&s_base.dir("b"), &["land"])["ok"], true);
    s_base.settle();

    // Catch up `a` via `aigit sync` so base moves while tree stays identical to v1_tree.
    let synced = s_base.aigit(&s_base.dir("a"), &["sync"]);
    assert_eq!(synced["ok"], true, "{synced}");
    let st_after_sync = s_base.status("a");
    assert_eq!(st_after_sync["status"]["version"]["tree"], v1_tree);
    assert_eq!(st_after_sync["status"]["versions"], 2);

    s_base.session_end("a", "s1");
    s_base.session_start("a", "s2");
    assert!(s_base.stop("a", "s2", Some(0), false).is_null());
    s_base.settle();
    assert_eq!(
        s_base.on_main("f.txt").as_deref(),
        Some("same tree\n"),
        "same tree on a newer base must not be blocked"
    );

    // 2. Different change with identical content tree and same base.
    let s_chg = Scene::new("rebind-diff-change", &["a"]);
    s_chg.pre_land("cat > /dev/null; exit 0");
    s_chg.session_start("a", "s1");
    s_chg.edit("a", "s1", "f.txt", "reopened work\n");
    let c1 = s_chg.status("a")["status"]["change"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    cancel_current(&s_chg, "a");
    let closed = s_chg.aigit(&s_chg.repo, &["close", &c1]);
    assert_eq!(closed["ok"], true, "{closed}");

    s_chg.session_end("a", "s1");
    s_chg.session_start("a", "s2");
    assert!(s_chg.stop("a", "s2", Some(0), false).is_null());
    s_chg.settle();
    assert_eq!(
        s_chg.on_main("f.txt").as_deref(),
        Some("reopened work\n"),
        "new change with same tree must not be blocked by closed change"
    );
}

#[test]
fn untracked_files_in_existing_version_vs_new_untracked_files_after_switch() {
    let scene = Scene::new("rebind-untracked", &["a"]);
    scene.pre_land("cat > /dev/null; exit 0");
    scene.session_start("a", "s1");
    scene.edit("a", "s1", "new_in_v1.txt", "untracked v1\n");
    cancel_current(&scene, "a");

    // Zero edits after switch: untracked file already in v1 must not trigger v2 or landing.
    scene.session_end("a", "s1");
    scene.session_start("a", "s2");
    assert!(scene.stop("a", "s2", Some(0), false).is_null());
    scene.settle();
    assert_eq!(scene.status("a")["status"]["versions"], 1);
    assert_eq!(scene.queue().len(), 1);
    assert!(scene.on_main("new_in_v1.txt").is_none());

    // Brand-new untracked file written directly on disk must mint v2 with s2 and land both.
    scene.write("a", "brand_new.txt", "from s2\n");
    assert!(scene.stop("a", "s2", Some(0), false).is_null());
    scene.settle();
    assert_eq!(
        scene.on_main("new_in_v1.txt").as_deref(),
        Some("untracked v1\n")
    );
    assert_eq!(scene.on_main("brand_new.txt").as_deref(), Some("from s2\n"));
    let main_msg = scene.git(
        &scene.repo,
        &["log", "-1", "--format=%B", "refs/aigit/main"],
    );
    assert!(main_msg.contains("Aigit-Agent: claude/s2"), "{main_msg}");
}

#[test]
fn aigit_ignore_and_failed_edit_tool_never_resurrect_canceled_change() {
    // The publish snapshot honors aigit.ignore even when git status would show ?? .
    let scene = Scene::new("rebind-aigit-ignore", &["a"]);
    scene.pre_land("cat > /dev/null; exit 0");
    scene.config("aigit.ignore", "scratch.local");
    scene.write("a", "scratch.local", "ignored by aigit only\n");
    scene.session_start("a", "s1");
    scene.edit("a", "s1", "f.txt", "do not land\n");
    cancel_current(&scene, "a");

    scene.session_end("a", "s1");
    scene.session_start("a", "s2");
    assert!(scene.stop("a", "s2", Some(0), false).is_null());
    scene.settle();
    assert_eq!(scene.status("a")["status"]["versions"], 1);
    assert_eq!(
        scene.queue().len(),
        1,
        "aigit.ignore must still not resurrect canceled change: {:?}",
        scene.queue()
    );
    assert_eq!(scene.on_main("f.txt").as_deref(), Some("one\ntwo\nthree\n"));

    // 2. A failed Edit tool (`ok=false`) that left f.txt untouched after session switch
    //    must not mint a duplicate version or resurrect the manual cancel.
    let scene2 = Scene::new("rebind-failed-edit", &["a"]);
    scene2.pre_land("cat > /dev/null; exit 0");
    scene2.session_start("a", "s1");
    scene2.edit("a", "s1", "f.txt", "do not land\n");
    cancel_current(&scene2, "a");

    scene2.session_end("a", "s1");
    scene2.session_start("a", "s2");
    let mut failed_edit = post_tool(
        &scene2.dir("a"),
        "s2",
        "Edit",
        json!({"file_path": scene2.dir("a").join("f.txt")}),
    );
    failed_edit["hook_event_name"] = json!("PostToolUseFailure");
    failed_edit["error"] = json!("old_string not found");
    scene2.hook(&failed_edit);
    assert!(scene2.stop("a", "s2", Some(0), false).is_null());
    scene2.settle();
    assert_eq!(scene2.status("a")["status"]["versions"], 1);
    assert_eq!(scene2.queue().len(), 1);
    assert_eq!(
        scene2.on_main("f.txt").as_deref(),
        Some("one\ntwo\nthree\n")
    );
}
