//! Sidecar `<key>.seen.json`, looklog `reads/<key>.log` generation/identity,
//! bounded finished notes, light-lock sidecar skipping, and sidecar error handling.

use crate::common;

use common::{Scene, Sub, base, kernel_holds, post_tool, tell, undelivered};
use serde_json::{Value, json};
use std::fs;

#[test]
fn looklog_carries_session_gen_and_resets_with_sidecar_on_same_id_restart() {
    let scene = Scene::new("looklog-session-gen", &["a"]);
    scene.session_start("a", "s1");
    scene.read_file("a", "s1", "f.txt");

    let key = scene
        .state_file("a")
        .file_stem()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let log_path = scene.data().join("agent/reads").join(format!("{key}.log"));
    let first_log = fs::read_to_string(&log_path).unwrap();
    let gen1 = scene.state("a")["session"]["session_gen"].as_u64().unwrap();
    assert!(
        first_log.starts_with(&format!("#session {gen1} s1\n")),
        "looklog header must record session_gen: {first_log:?}"
    );

    scene.session_end("a", "s1");
    scene.session_start("a", "s1");
    scene.read_file("a", "s1", "g.txt");
    let gen2 = scene.state("a")["session"]["session_gen"].as_u64().unwrap();
    assert!(gen2 > gen1, "same-id restart must advance session_gen");
    let second_log = fs::read_to_string(&log_path).unwrap();
    assert!(
        second_log.starts_with(&format!("#session {gen2} s1\n")),
        "new looklog must carry bumped generation {gen2}: {second_log:?}"
    );
    assert!(
        !second_log.contains("f.txt") && second_log.contains("g.txt"),
        "old generation reads must be cleared: {second_log:?}"
    );
}

#[test]
fn standalone_subagent_looklog_tracks_agent_identity_and_resets_across_agents() {
    let scene = Scene::new("looklog-subagent-id", &["a"]);
    let a = scene.dir("a");

    let read_as = |sub_id: &str, file: &str| {
        let mut ev = post_tool(&a, "s-root", "Read", json!({"file_path": a.join(file)}));
        ev["agent_id"] = json!(sub_id);
        ev["tool_response"] = json!({"ok": true});
        scene.hook(&ev);
    };

    read_as("sub-a", "f.txt");
    assert_eq!(scene.agent_status("a")["read"], json!(["f.txt"]));

    read_as("sub-b", "g.txt");
    assert_eq!(
        scene.agent_status("a")["read"],
        json!(["g.txt"]),
        "switching standalone subagent must reset looklog"
    );

    let ev_main = post_tool(&a, "s-main", "Bash", json!({"command": "true"}));
    scene.hook(&ev_main);
    assert_eq!(
        scene.agent_status("a")["read"],
        json!(["g.txt"]),
        "is_attach must preserve reads after retagging from agent:sub-b to s-main"
    );
}

#[test]
fn is_attach_propagates_sidecar_io_error_instead_of_swallowing() {
    let scene = Scene::new("is-attach-err", &["a"]);
    let sub1 = Sub {
        id: "sub1",
        parent: None,
    };
    scene.sub_edit("a", "s-ext", sub1, "f.txt", "sub edit\n");
    assert!(scene.state("a")["session"]["id"].is_null());

    let sidecar = scene.state_file("a").with_extension("seen.json");
    let _ = fs::remove_file(&sidecar);
    fs::create_dir_all(&sidecar).unwrap();

    let payload = post_tool(
        &scene.dir("a"),
        "s-main",
        "Bash",
        json!({"command": "true"}),
    );
    let out = scene.hook_raw(&payload);
    assert!(
        !String::from_utf8_lossy(&out.stderr).trim().is_empty(),
        "is_attach must report sidecar IO error to stderr"
    );
    assert!(
        scene.state("a")["session"]["id"].is_null(),
        "is_attach must not overwrite session.id after sidecar IO failure"
    );
    let _ = fs::remove_dir_all(&sidecar);
}

#[test]
fn stale_sidecar_from_prior_session_does_not_pollute_new_session() {
    let scene = Scene::new("sidecar-gen", &["a"]);
    let dir = scene.dir("a");
    scene.session_start("a", "s1");
    scene.sub_edit(
        "a",
        "s1",
        Sub {
            id: "sub1",
            parent: None,
        },
        "f.txt",
        "from sub1\n",
    );

    let state_path = scene.state_file("a");
    let sidecar_path = state_path.with_extension("seen.json");
    let s1_sidecar = fs::read(&sidecar_path).expect("s1 sidecar exists");

    scene.session_end("a", "s1");
    scene.session_start("a", "s2");
    fs::write(&sidecar_path, &s1_sidecar).unwrap();
    tell(
        &scene,
        "a",
        &[
            "--key",
            "k2",
            "--todo",
            "--path",
            "f.txt",
            "--to-responsible",
            "--text",
            "fix f in s2",
        ],
    );
    let k2 = undelivered(&scene, "a")
        .into_iter()
        .find(|w| w["key"] == "k2")
        .expect("k2 undelivered");
    assert_eq!(k2["to"]["ids"], serde_json::json!(["s2"]), "{k2}");

    scene.edit("a", "s2", "g.txt", "v1\n");
    let s2_old = fs::read(&sidecar_path).expect("s2 sidecar exists");
    let dir_a = scene.git(&dir, &["rev-parse", "--show-toplevel"]);
    {
        let mut locked = aigit_agent::core::state::lock(&scene.data(), &dir_a).unwrap();
        locked.state.close_session();
        locked.save(true).unwrap();
    }
    scene.session_start("a", "s2");
    fs::write(&sidecar_path, &s2_old).unwrap();
    let locked = aigit_agent::core::state::lock(&scene.data(), &dir_a).unwrap();
    assert!(locked.state.session.writers.is_empty());
}

#[test]
fn failed_sidecar_removal_aborts_main_state_write() {
    let scene = Scene::new("sidecar-remove-err", &["a"]);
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
        assert!(locked.save(true).is_err());
    }
    assert_eq!(fs::read(&state_path).unwrap(), before_main);
    fs::remove_dir_all(&sidecar_path).unwrap();
}

#[test]
fn recovered_state_ignores_orphan_sidecar_and_switch_session_ends_subagents() {
    let scene = Scene::new("orphan-sidecar", &["a"]);
    scene.session_start("a", "s1");
    scene.sub_edit(
        "a",
        "s1",
        Sub {
            id: "sub1",
            parent: None,
        },
        "f.txt",
        "sub1 edit\n",
    );

    let state_path = scene.state_file("a");
    let sidecar_path = state_path.with_extension("seen.json");
    assert!(sidecar_path.is_file());
    fs::write(&state_path, br#"{"format":5,"dir":"#).unwrap();

    tell(
        &scene,
        "a",
        &[
            "--key", "k1", "--todo", "--path", "f.txt", "--to", "s1", "--text", "fix f",
        ],
    );
    let st = scene.agent_status("a");
    assert_eq!(st["recovered"], true, "{st}");
    assert_eq!(st["held"][0]["to"]["ids"], serde_json::json!(["s1"]));
    assert!(!sidecar_path.exists());

    let scene2 = Scene::new("switch-ends-sub", &["a"]);
    scene2.sub_edit(
        "a",
        "s-ext",
        Sub {
            id: "sub-orphan",
            parent: None,
        },
        "f.txt",
        "standalone edit\n",
    );
    tell(
        &scene2,
        "a",
        &[
            "--key",
            "k-sub",
            "--todo",
            "--path",
            "f.txt",
            "--to-responsible",
            "--text",
            "must stay with the original writer",
        ],
    );
    assert_eq!(
        undelivered(&scene2, "a")[0]["to"]["ids"],
        serde_json::json!(["sub-orphan"])
    );
    scene2.session_start("a", "s2");
    assert_eq!(
        undelivered(&scene2, "a")[0]["to"]["ids"],
        serde_json::json!(["sub-orphan"])
    );
}

#[test]
fn sidecar_load_propagates_io_error_and_recovers_corrupt_json() {
    let scene = Scene::new("corrupt-sidecar", &["a"]);
    scene.session_start("a", "s1");
    scene.edit("a", "s1", "f.txt", "v1\n");
    let sidecar = scene.state_file("a").with_extension("seen.json");
    fs::write(&sidecar, b"{broken json").unwrap();
    scene.read("a", "s1");
    assert_eq!(scene.agent_status("a")["recovered"], true);

    let scene2 = Scene::new("eisdir-sidecar", &["a"]);
    scene2.session_start("a", "s1");
    scene2.edit("a", "s1", "f.txt", "v1\n");
    let sidecar2 = scene2.state_file("a").with_extension("seen.json");
    fs::remove_file(&sidecar2).unwrap();
    fs::create_dir_all(&sidecar2).unwrap();

    let dir_a = scene2.git(&scene2.dir("a"), &["rev-parse", "--show-toplevel"]);
    assert!(aigit_agent::core::state::lock(&scene2.data(), &dir_a).is_err());
    let told = scene2.agent(
        &scene2.dir("a"),
        &[
            "tell",
            "--key",
            "k",
            "--todo",
            "--path",
            "f.txt",
            "--to-responsible",
            "--text",
            "hi",
        ],
    );
    assert_eq!(told["ok"], false, "{told}");
    assert!(sidecar2.is_dir());
}

#[test]
fn single_file_read_does_not_rewrite_sidecar_and_save_clears_dirty() {
    let scene = Scene::new("single-lru", &["a"]);
    scene.session_start("a", "s1");
    scene.read_file("a", "s1", "f.txt");

    let dir_a = scene.git(&scene.dir("a"), &["rev-parse", "--show-toplevel"]);
    let mut locked = aigit_agent::core::state::lock(&scene.data(), &dir_a).unwrap();
    assert!(!locked.state.session.seen_dirty);
    let head = locked.state.repo.head.clone().unwrap();
    locked.state.note_seen("", &head, &["f.txt".to_string()]);
    assert!(!locked.state.session.seen_dirty);
    locked.state.note_seen("", &head, &["g.txt".to_string()]);
    assert!(locked.state.session.seen_dirty);
    locked.save(false).unwrap();
    assert!(!locked.state.session.seen_dirty);
}

#[test]
fn finished_notes_are_bounded_and_seen_stays_out_of_state_json() {
    let scene = Scene::new("bounded-notes", &["a", "b", "c"]);
    scene.session_start("a", "sa");
    tell(
        &scene,
        "a",
        &[
            "--key",
            "keep-todo",
            "--todo",
            "--to",
            "sa",
            "--text",
            "important todo",
        ],
    );
    scene.session_end("a", "sa");

    let st_path = scene.state_file("a");
    let mut raw_st: Value = serde_json::from_slice(&fs::read(&st_path).unwrap()).unwrap();
    let notes_arr = raw_st["inbox"]["notes"].as_array_mut().unwrap();
    for i in 0..265 {
        notes_arr.push(json!({
            "key": format!("seed-{i}"),
            "from": "tell",
            "todo": false,
            "paths": ["f.txt"],
            "to": {"mode": "ids", "ids": ["sa"]},
            "text": format!("note {i}"),
            "since": 100 + i,
            "told": ["f.txt"],
            "said": 100 + i,
            "keep": true,
        }));
    }
    fs::write(&st_path, serde_json::to_vec(&raw_st).unwrap()).unwrap();
    scene.session_start("a", "sa");
    for i in 0..5 {
        let key = format!("done-{i}");
        let msg = format!("note {i}");
        tell(
            &scene,
            "a",
            &[
                "--key", &key, "--path", "f.txt", "--to", "sa", "--text", &msg,
            ],
        );
    }
    scene.read_file("a", "sa", "f.txt");
    let st = scene.state("a");
    let notes = st["inbox"]["notes"].as_array().unwrap();
    assert!(notes.len() <= 257, "got {}", notes.len());
    assert!(notes.iter().any(|w| w["key"] == "keep-todo"));

    scene.session_start("b", "sb");
    scene.read_file("b", "sb", "g.txt");
    assert!(scene.state("b")["session"].get("seen").is_none());
    scene.session_start("c", "sc");
    scene.edit("c", "sc", "g.txt", "from c for sidecar test\n");
    assert!(scene.stop("c", "sc", Some(0), false).is_null());
    common::wait_caught_up(&scene, "b", "g.txt", "from c for sidecar test\n");
    let said = Scene::said(&scene.edit("b", "sb", "g.txt", "b overwrote without reading\n"));
    assert!(said.contains("刚被主干的新内容改过"), "{said}");
}

#[test]
fn light_lock_hooks_skip_seen_sidecar() {
    let scene = Scene::new("light-lock-skip", &["a"]);
    let dir_a = scene.dir("a");
    scene.session_start("a", "s1");
    scene.edit("a", "s1", "f.txt", "v1\n");

    let sidecar = scene.state_file("a").with_extension("seen.json");
    assert!(sidecar.is_file());
    fs::remove_file(&sidecar).unwrap();
    fs::create_dir_all(&sidecar).unwrap();

    let mut pre_bash = base(&dir_a, "s1", "PreToolUse");
    pre_bash["tool_name"] = json!("Bash");
    pre_bash["tool_use_id"] = json!("t-light");
    pre_bash["tool_input"] = json!({"command": "ls"});
    let out = scene.hook_raw(&pre_bash);
    assert!(out.status.success(), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stderr).trim().is_empty());
    assert!(kernel_holds(&scene, "a"));

    let batch = base(&dir_a, "s1", "PostToolBatch");
    let out_batch = scene.hook_raw(&batch);
    assert!(out_batch.status.success(), "{out_batch:?}");
    assert!(String::from_utf8_lossy(&out_batch.stderr).trim().is_empty());
    assert!(!kernel_holds(&scene, "a"));

    let mut grep = post_tool(&dir_a, "s1", "Grep", json!({"pattern": "foo"}));
    grep["tool_use_id"] = json!("t-grep");
    let out_grep = scene.hook_raw(&grep);
    assert!(out_grep.status.success(), "{out_grep:?}");
    assert!(String::from_utf8_lossy(&out_grep.stderr).trim().is_empty());
    fs::remove_dir_all(&sidecar).unwrap();
}
