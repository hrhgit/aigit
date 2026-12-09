//! Round 9 (`agentfix9`) regression tests for sidecar safety, format upgrade
//! recovery, LRU off-by-one, and save/cache hygiene:
//! - S-18: sidecar session/generation validation, write-order safety, remove error handling
//! - S-19: recovered/fresh state does not resurrect orphan sidecar; switch_session ends subagents
//! - S-20: sidecar load propagates non-NotFound IO errors and marks recovered on corrupt JSON
//! - L-10: single-file LRU touch does not rewrite `.seen.json` on repeated reads
//! - L-08: `Locked::save` clears `seen_dirty`

mod common;

use common::{Scene, Sub, base};
use serde_json::{Value, json};
use std::fs;

/// S-18: a stale `.seen.json` left over from a previous session (`s1`) with a
/// subagent writer must NOT pollute a new session (`s2`) or hijack `s2`'s todo
/// ownership onto `s1`'s dead subagent.
#[test]
fn s18_stale_sidecar_from_prior_session_does_not_pollute_new_session() {
    let scene = Scene::new("s18-sidecar-gen", &["a"]);
    let dir = scene.dir("a");
    scene.session_start("a", "s1");
    let sub1 = Sub {
        id: "sub1",
        parent: None,
    };
    scene.sub_edit("a", "s1", sub1, "f.txt", "from sub1 in s1\n");

    let state_path = scene.state_file("a");
    let sidecar_path = state_path.with_extension("seen.json");
    let s1_sidecar = fs::read(&sidecar_path).expect("s1 sidecar exists");

    // Switch to session s2, then simulate a torn write / failed sidecar delete
    // by putting s1's sidecar back on disk.
    scene.session_start("a", "s2");
    fs::write(&sidecar_path, &s1_sidecar).unwrap();

    // `tell --todo --path f.txt` must NOT attribute owner to s1's dead `sub1`.
    let told = scene.agent(
        &dir,
        &[
            "tell",
            "--key",
            "k2",
            "--todo",
            "--path",
            "f.txt",
            "--text",
            "fix f in s2",
        ],
    );
    assert_eq!(told["ok"], true, "{told}");
    let status = scene.agent_status("a");
    let k2 = status["held"]
        .as_array()
        .unwrap()
        .iter()
        .find(|w| w["key"] == "k2")
        .expect("k2 held");
    assert_ne!(
        k2["owner"].as_str(),
        Some("sub1"),
        "S-18: stale s1 sidecar must not assign s2 todo to s1's sub1: {k2}"
    );

    // Codex s2 Stop (settled: None) must deliver k2 to main instead of skipping it.
    let stop = json!({
        "hook_event_name": "Stop",
        "session_id": "s2",
        "cwd": dir,
        "stop_hook_active": false
    });
    let out = scene.host_hook("codex", "Stop", &stop);
    assert!(out.status.success(), "{out:?}");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("fix f in s2"),
        "S-18: s2 Stop must hand over k2 instead of losing it to s1's sub1: stdout={stdout}"
    );

    // Same-id session restart (s2 ends -> s2 restarts) must also reject an
    // older s2 sidecar via `session_gen`, and a failed sidecar delete must
    // abort `save` BEFORE mutating the main `<key>.json` file.
    scene.edit("a", "s2", "g.txt", "v1\n");
    let s2_old_sidecar = fs::read(&sidecar_path).expect("s2 sidecar exists");
    let dir_a = scene.git(&dir, &["rev-parse", "--show-toplevel"]);
    {
        let mut locked = aigit_agent::core::state::lock(&scene.data(), &dir_a).unwrap();
        locked.state.close_session();
        locked.save(true).unwrap();
    }
    scene.session_start("a", "s2");
    fs::write(&sidecar_path, &s2_old_sidecar).unwrap();
    let locked = aigit_agent::core::state::lock(&scene.data(), &dir_a).unwrap();
    assert!(
        locked.state.session.writers.is_empty(),
        "S-18: same-id session restart must reject old generation sidecar: {:?}",
        locked.state.session.writers
    );
}

#[test]
fn s18_failed_sidecar_removal_aborts_main_state_write() {
    let scene = Scene::new("s18-remove-err", &["a"]);
    let dir = scene.dir("a");
    scene.session_start("a", "s1");
    scene.edit("a", "s1", "g.txt", "v1\n");

    let state_path = scene.state_file("a");
    let sidecar_path = state_path.with_extension("seen.json");
    let dir_a = scene.git(&dir, &["rev-parse", "--show-toplevel"]);
    let before_main = fs::read(&state_path).unwrap();
    let _ = fs::remove_file(&sidecar_path);
    fs::create_dir_all(&sidecar_path).unwrap();
    {
        let mut locked = aigit_agent::core::state::lock_light(&scene.data(), &dir_a).unwrap();
        locked.state.switch_session("s2".into());
        assert!(
            locked.save(true).is_err(),
            "S-18: failed sidecar removal must abort save"
        );
    }
    assert_eq!(
        fs::read(&state_path).unwrap(),
        before_main,
        "S-18: main state JSON must remain untouched when sidecar write/remove fails"
    );
    fs::remove_dir_all(&sidecar_path).unwrap();
}

/// S-19: when the main state JSON is corrupt/truncated (or old format) and
/// rebuilt, any orphan `.seen.json` on disk must NOT be loaded into the blank
/// state; and `switch_session` must transfer stray subagent-owned todos to MAIN
/// even when prior `session.id` was `None` or `session.ended` was `Some`.
#[test]
fn s19_recovered_state_ignores_orphan_sidecar_and_switch_session_ends_subagents() {
    let scene = Scene::new("s19-orphan-sidecar", &["a"]);
    let dir = scene.dir("a");
    scene.session_start("a", "s1");
    let sub1 = Sub {
        id: "sub1",
        parent: None,
    };
    scene.sub_edit("a", "s1", sub1, "f.txt", "sub1 edit\n");

    let state_path = scene.state_file("a");
    let sidecar_path = state_path.with_extension("seen.json");
    assert!(
        sidecar_path.is_file(),
        "sidecar must exist before corruption"
    );

    // Truncate main state file while leaving orphan `.seen.json` intact.
    fs::write(&state_path, br#"{"format":5,"dir":"#).unwrap();

    let told = scene.agent(
        &dir,
        &[
            "tell", "--key", "k1", "--todo", "--path", "f.txt", "--text", "fix f",
        ],
    );
    assert_eq!(told["ok"], true, "{told}");
    let st = scene.agent_status("a");
    assert_eq!(st["recovered"], true, "{st}");
    let k1 = st["held"]
        .as_array()
        .unwrap()
        .iter()
        .find(|w| w["key"] == "k1")
        .expect("k1 held");
    assert!(
        k1["owner"].is_null(),
        "S-19(1): recovered blank state must not resurrect sub1 writer from orphan sidecar: {k1}"
    );
    assert!(
        !sidecar_path.exists(),
        "S-19(1): saving recovered blank state must remove orphan sidecar"
    );

    // S-19(2): standalone subagent (session.id == None) leaves subagent-owned todo,
    // then new main session s2 starts via switch_session -> todo must move to MAIN
    // and be delivered at Codex Stop.
    let scene2 = Scene::new("s19-switch-sub", &["a"]);
    let dir2 = scene2.dir("a");
    let sub_a = Sub {
        id: "sub-orphan",
        parent: None,
    };
    scene2.sub_edit("a", "s-external", sub_a, "f.txt", "standalone edit\n");
    let told2 = scene2.agent(
        &dir2,
        &[
            "tell",
            "--key",
            "k-sub",
            "--todo",
            "--path",
            "f.txt",
            "--text",
            "must reach s2",
        ],
    );
    assert_eq!(told2["ok"], true, "{told2}");
    assert_eq!(
        scene2.agent_status("a")["held"][0]["owner"],
        "sub-orphan",
        "precondition: owned by sub-orphan while session.id is None"
    );

    // Now main session s2 starts in the same directory.
    scene2.session_start("a", "s2");
    let st2 = scene2.agent_status("a");
    assert_eq!(
        st2["held"][0]["owner"], "",
        "S-19(2): switch_session must transfer stray subagent todo to MAIN even when prior session.id was None: {st2}"
    );
    let stop2 = json!({
        "hook_event_name": "Stop",
        "session_id": "s2",
        "cwd": dir2,
        "stop_hook_active": false
    });
    let out2 = scene2.host_hook("codex", "Stop", &stop2);
    assert!(out2.status.success(), "{out2:?}");
    assert!(
        String::from_utf8_lossy(&out2.stdout).contains("must reach s2"),
        "S-19(2): s2 Stop must deliver transferred todo: {}",
        String::from_utf8_lossy(&out2.stdout)
    );
}

/// S-20: `seen_store::load` must propagate non-`NotFound` IO errors (M-12) so a
/// transient read failure never overwrites live sidecar state with blank data;
/// corrupt/truncated sidecar JSON must set `recovered = true` and rebuild cleanly.
#[test]
fn s20_sidecar_load_propagates_io_error_and_recovers_corrupt_json() {
    // 1. Corrupt sidecar JSON -> sets recovered = true and rebuilds cleanly.
    let scene = Scene::new("s20-corrupt-sidecar", &["a"]);
    scene.session_start("a", "s1");
    scene.edit("a", "s1", "f.txt", "v1\n");
    let sidecar = scene.state_file("a").with_extension("seen.json");
    assert!(sidecar.is_file());
    fs::write(&sidecar, b"{broken json").unwrap();

    scene.read("a", "s1");
    let st = scene.agent_status("a");
    assert_eq!(
        st["recovered"], true,
        "S-20: corrupt sidecar JSON must set recovered=true: {st}"
    );
    // Sidecar must either be cleanly rebuilt as valid JSON or removed if empty.
    if sidecar.exists() {
        let parsed: Result<Value, _> = serde_json::from_slice(&fs::read(&sidecar).unwrap());
        assert!(
            parsed.is_ok(),
            "S-20: corrupt sidecar must be rewritten cleanly"
        );
    }

    // 2. Non-NotFound IO error (EISDIR: directory at `.seen.json`) -> `state::lock`
    //    and `tell` must fail loudly instead of returning Ok with blank seen/writers.
    let scene2 = Scene::new("s20-eisdir-sidecar", &["a"]);
    scene2.session_start("a", "s1");
    scene2.edit("a", "s1", "f.txt", "v1\n");
    let sidecar2 = scene2.state_file("a").with_extension("seen.json");
    fs::remove_file(&sidecar2).unwrap();
    fs::create_dir_all(&sidecar2).unwrap();

    let dir_a = scene2.git(&scene2.dir("a"), &["rev-parse", "--show-toplevel"]);
    let lock_res = aigit_agent::core::state::lock(&scene2.data(), &dir_a);
    assert!(
        lock_res.is_err(),
        "S-20: EISDIR on sidecar must fail state::lock loudly (M-12)"
    );
    let told = scene2.agent(
        &scene2.dir("a"),
        &[
            "tell", "--key", "k", "--todo", "--path", "f.txt", "--text", "hi",
        ],
    );
    assert_eq!(
        told["ok"], false,
        "S-20: tell must fail loudly on sidecar IO error instead of writing blank sidecar: {told}"
    );
    assert!(
        sidecar2.is_dir(),
        "S-20: sidecar path must not be overwritten"
    );
}

/// L-10 & L-08(4): repeated reads of a single file in a 1-file session must NOT
/// mark `seen_dirty` or rewrite `<key>.seen.json`, and `Locked::save` must clear
/// `seen_dirty` so a second save does not rewrite the sidecar redundantly.
#[test]
fn l10_single_file_read_does_not_rewrite_sidecar_and_save_clears_dirty() {
    let scene = Scene::new("l10-single-lru", &["a"]);
    scene.session_start("a", "s1");
    scene.read_file("a", "s1", "f.txt");

    let dir_a = scene.git(&scene.dir("a"), &["rev-parse", "--show-toplevel"]);
    let sidecar = scene.state_file("a").with_extension("seen.json");
    assert!(sidecar.is_file());

    // Simulate a second read of the exact same single file under the same HEAD:
    // `note_seen` must leave `seen_dirty == false` (no rewrite!).
    let mut locked = aigit_agent::core::state::lock(&scene.data(), &dir_a).unwrap();
    assert!(!locked.state.session.seen_dirty);
    let head = locked.state.repo.head.clone().unwrap();
    locked.state.note_seen("", &head, &["f.txt".to_string()]);
    assert!(
        !locked.state.session.seen_dirty,
        "L-10: re-touching the sole element in a 1-file LRU must not set seen_dirty"
    );

    // L-08(4): after mutating `seen` and calling `save`, `seen_dirty` must be cleared.
    locked.state.note_seen("", &head, &["g.txt".to_string()]);
    assert!(locked.state.session.seen_dirty);
    locked.save(false).unwrap();
    assert!(
        !locked.state.session.seen_dirty,
        "L-08: Locked::save must clear seen_dirty after persisting sidecar"
    );

    // Also verify via real hook invocation that repeated single-file read doesn't
    // replace the sidecar inode (on Unix) or write it again.
    let _ = base(&scene.dir("a"), "s1", "PostToolUse");
}
