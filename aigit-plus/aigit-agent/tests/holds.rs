//! Core hold rules (`#02` #6–9):
//! - Background and foreground tool holds keep main out of busy work directories.
//! - Single shared expiry (`until`): local state and kernel hold expire together;
//!   `backgroundHold = 0` / `foregroundHold = 0` releases any existing hold.
//! - Source-tracked background holds (`tool_id -> Confirmed | Pending`, id-less
//!   pending keyed by `call:<seq>`).
//! - Promoting `K` foreground holds calls `aigit hold` once.

mod common;

use common::{
    Scene, WAIT_LIMIT, base, hold_keys, kernel_holds as held, post_tool, wait_center_idle,
    wait_for_ok, write_exec,
};
use serde_json::json;
use std::fs;
use std::time::{Duration, Instant};

fn background(scene: &Scene, dir: &str, session: &str, command: &str) {
    let input = json!({"command": command, "run_in_background": true});
    let mut payload = post_tool(&scene.dir(dir), session, "Bash", input);
    payload["tool_response"] = json!({"backgroundTaskId": "bg1"});
    scene.hook(&payload);
}

fn has_bg_hold(scene: &Scene, dir: &str) -> bool {
    scene.state(dir)["session"]["holds"]
        .as_array()
        .is_some_and(|hs| hs.iter().any(|h| h["kind"]["kind"] == "background"))
}

fn wait_released(scene: &Scene, dir: &str, what: &str) {
    wait_for_ok(what, || {
        let holds = scene.aigit(&scene.dir(dir), &["hold", "--list"]);
        if holds["held"] != true {
            Ok(())
        } else {
            let local = std::fs::read_to_string(scene.state_file(dir)).unwrap_or_default();
            Err(format!("dir={dir} holds={holds} state={local}"))
        }
    });
}

fn b_lands_and_a_follows(scene: &Scene, text: &str) -> bool {
    scene.edit("b", "sb", "g.txt", text);
    assert!(scene.stop("b", "sb", Some(0), false).is_null());
    scene.settle();
    assert_eq!(scene.on_main("g.txt").unwrap(), text);
    let read = |dir: &str| std::fs::read_to_string(scene.dir(dir).join("g.txt")).ok();
    wait_for_ok("main came into c", || {
        let got = read("c");
        if got.as_deref() == Some(text) {
            Ok(())
        } else {
            Err(format!("c/g.txt={got:?} want={text:?}"))
        }
    });
    wait_center_idle(&scene.data(), &[], WAIT_LIMIT);
    read("a").as_deref() == Some(text)
}

#[test]
fn main_stays_out_while_a_background_command_runs() {
    let scene = Scene::new("bg-hold", &["a", "b", "c"]);
    scene.session_start("a", "sa");
    background(&scene, "a", "sa", "cargo bench");
    assert!(has_bg_hold(&scene, "a"));
    assert!(held(&scene, "a"), "held as soon as the hook returns");
    assert!(!b_lands_and_a_follows(&scene, "b1\n"));
    assert!(scene.stop("a", "sa", Some(1), false).is_null());
    assert!(held(&scene, "a"));
    assert!(!b_lands_and_a_follows(&scene, "b2\n"));
    assert!(scene.stop("a", "sa", Some(0), false).is_null());
    assert!(!has_bg_hold(&scene, "a"));
    wait_released(&scene, "a", "let go");
    assert!(b_lands_and_a_follows(&scene, "b3\n"));
}

#[test]
fn a_turn_end_that_cannot_tell_keeps_hold_and_session_end_lets_go() {
    let scene = Scene::new("bg-unsure", &["a"]);
    scene.session_start("a", "sa");
    background(&scene, "a", "sa", "sleep 100");
    assert!(held(&scene, "a"));
    assert!(scene.stop("a", "sa", None, false).is_null());
    assert!(held(&scene, "a"), "unsure host must keep confirmed bg hold");
    assert!(scene.stop("a", "sa", Some(0), false).is_null());
    wait_released(&scene, "a", "let go at complete end");
    background(&scene, "a", "sa", "sleep 100");
    assert!(held(&scene, "a"));
    background(&scene, "a", "sa", "sleep 200");
    scene.session_end("a", "sa");
    wait_released(&scene, "a", "let go at the session's end");
}

#[test]
fn held_at_most_background_hold_seconds() {
    let scene = Scene::new("bg-limit", &["a"]);
    scene.config("aigit-agent.backgroundHold", "2");
    scene.session_start("a", "sa");
    let started = Instant::now();
    background(&scene, "a", "sa", "sleep 100");
    assert!(held(&scene, "a"));
    wait_released(&scene, "a", "let go after the limit");
    assert!(started.elapsed() < Duration::from_secs(10));
}

/// A completed foreground `PostToolUse` without a preceding `PreToolUse`
/// acquires neither a foreground hold nor a background hold.
#[test]
fn foreground_post_tool_without_pre_tool_leaves_no_hold() {
    let scene = Scene::new("bg-none", &["a"]);
    scene.session_start("a", "sa");
    scene.bash("a", "sa", "cargo test");
    assert!(!has_bg_hold(&scene, "a"));
    assert!(!held(&scene, "a"));
}

#[test]
fn turn_end_with_running_background_keeps_hold_and_lands_when_it_ends() {
    let scene = Scene::new("bg-land-keep-hold", &["a"]);
    scene.session_start("a", "sa");
    scene.edit("a", "sa", "src/lib.rs", "pub fn x() { 1; }\n");
    background(&scene, "a", "sa", "cargo bench");
    scene.write("a", "g.txt", "wip during bench\n");

    let mut stop_busy = base(&scene.dir("a"), "sa", "Stop");
    stop_busy["stop_hook_active"] = json!(false);
    stop_busy["background_tasks"] = json!([{"id": "bg1"}]);
    let out = scene.hook_raw(&stop_busy);
    assert!(out.status.success(), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stdout).trim().is_empty());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        !err.contains("后台命令还在跑"),
        "background turn end must stay silent, got: {err}"
    );
    assert_eq!(
        scene.on_main("g.txt").unwrap(),
        "g\n",
        "nothing lands while the background task is open"
    );
    assert!(held(&scene, "a"), "background hold must remain active");
    assert!(scene.agent_status("a")["idle"].is_null());

    let mut stop_done = base(&scene.dir("a"), "sa", "Stop");
    stop_done["stop_hook_active"] = json!(false);
    stop_done["background_tasks"] = json!([]);
    let out = scene.hook_raw(&stop_done);
    assert!(out.status.success(), "{out:?}");
    wait_released(&scene, "a", "let go after settled turn end");
    assert_eq!(scene.on_main("g.txt").unwrap(), "wip during bench\n");
}

#[test]
fn unsure_host_keeps_bg_hold_without_landing_and_hold_timeout_does_not_self_land() {
    let scene = Scene::new("bg-hold-fallback", &["a"]);
    scene.config("aigit-agent.backgroundHold", "2");
    scene.session_start("a", "sa");
    scene.edit("a", "sa", "src/lib.rs", "pub fn x() { 2; }\n");
    background(&scene, "a", "sa", "sleep 100");
    assert!(held(&scene, "a"));

    let mut stop_unknown = base(&scene.dir("a"), "sa", "Stop");
    stop_unknown["stop_hook_active"] = json!(false);
    let out = scene.hook_raw(&stop_unknown);
    assert!(out.status.success(), "{out:?}");
    assert!(!String::from_utf8_lossy(&out.stderr).contains("后台命令还在跑"));
    assert_eq!(
        scene.on_main("src/lib.rs").unwrap(),
        "pub fn x() {}\n",
        "the kept background task is still open: no landing"
    );
    assert!(held(&scene, "a"));

    // A later edit made while the hold counts down must NOT self-land on timeout alone.
    scene.edit("a", "sa", "src/lib.rs", "pub fn x() { 3; }\n");
    let entries_before = scene.queue().len();
    wait_released(&scene, "a", "hold expires after limit");
    assert_eq!(
        scene.queue().len(),
        entries_before,
        "timeout must not land on its own"
    );
    assert_eq!(scene.on_main("src/lib.rs").unwrap(), "pub fn x() {}\n");

    let mut stop_settled = base(&scene.dir("a"), "sa", "Stop");
    stop_settled["stop_hook_active"] = json!(false);
    stop_settled["background_tasks"] = json!([]);
    let out = scene.hook_raw(&stop_settled);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(scene.on_main("src/lib.rs").unwrap(), "pub fn x() { 3; }\n");
}

#[test]
fn pre_tool_use_with_run_in_background_acquires_hold_before_command_runs() {
    let scene = Scene::new("bg-pre-tool", &["a", "b", "c"]);

    assert!(scene.pre_edit("a", "sa", "f.txt").is_null());
    assert!(!held(&scene, "a"));
    assert!(!scene.state_file("a").exists());

    let mut pre_fg = base(&scene.dir("a"), "sa", "PreToolUse");
    pre_fg["tool_name"] = json!("Bash");
    pre_fg["tool_use_id"] = json!("call-fg-1");
    pre_fg["tool_input"] = json!({"command": "cargo test", "run_in_background": false});
    assert!(scene.hook(&pre_fg).is_null());
    assert!(!has_bg_hold(&scene, "a"));
    assert!(
        hold_keys(&scene, "a")
            .iter()
            .any(|k| k.starts_with("aigit-agent-tool-")),
        "{:?}",
        hold_keys(&scene, "a")
    );
    assert!(!b_lands_and_a_follows(&scene, "from b during fg bash\n"));

    let mut post_fg = post_tool(
        &scene.dir("a"),
        "sa",
        "Bash",
        json!({"command": "cargo test", "run_in_background": false}),
    );
    post_fg["tool_use_id"] = json!("call-fg-1");
    assert!(scene.hook(&post_fg).is_null());
    assert!(!held(&scene, "a"));

    let mut pre_bg = base(&scene.dir("a"), "sa", "PreToolUse");
    pre_bg["tool_name"] = json!("Bash");
    pre_bg["tool_input"] = json!({"command": "cargo test", "run_in_background": true});
    assert!(scene.hook(&pre_bg).is_null());
    assert!(has_bg_hold(&scene, "a"));
    assert!(hold_keys(&scene, "a").iter().any(|k| k == "aigit-agent-bg"));
    assert!(!b_lands_and_a_follows(
        &scene,
        "from b during pre-tool bg\n"
    ));

    assert!(scene.stop("a", "sa", Some(0), false).is_null());
    wait_released(&scene, "a", "let go after complete stop");
    assert!(b_lands_and_a_follows(&scene, "from b after bg done\n"));
}

#[test]
fn foreground_tool_hold_parallel_promotion_denial_and_disable() {
    let scene = Scene::new("fg-hold-edges", &["a"]);
    scene.session_start("a", "sa");

    for id in ["t1", "t2"] {
        let mut pre = base(&scene.dir("a"), "sa", "PreToolUse");
        pre["tool_name"] = json!("Bash");
        pre["tool_use_id"] = json!(id);
        pre["tool_input"] = json!({"command": "sleep 1"});
        assert!(scene.hook(&pre).is_null());
    }
    assert_eq!(hold_keys(&scene, "a").len(), 2);

    let mut post1 = post_tool(&scene.dir("a"), "sa", "Bash", json!({"command": "sleep 1"}));
    post1["tool_use_id"] = json!("t1");
    assert!(scene.hook(&post1).is_null());
    assert_eq!(hold_keys(&scene, "a").len(), 1);

    let mut post2 = post_tool(&scene.dir("a"), "sa", "Bash", json!({"command": "sleep 1"}));
    post2["tool_use_id"] = json!("t2");
    post2["tool_response"] = json!({"backgroundTaskId": "bg-promoted"});
    assert!(scene.hook(&post2).is_null());
    assert_eq!(hold_keys(&scene, "a"), vec!["aigit-agent-bg"]);

    assert!(scene.stop("a", "sa", Some(0), false).is_null());
    assert!(!held(&scene, "a"));

    let mut denied = base(&scene.dir("a"), "sa", "PreToolUse");
    denied["tool_name"] = json!("Bash");
    denied["tool_use_id"] = json!("t-denied");
    denied["tool_input"] = json!({"command": "rm -rf /tmp/x"});
    assert!(scene.hook(&denied).is_null());
    assert!(held(&scene, "a"));
    scene.prompt("a", "sa");
    assert!(!held(&scene, "a"));

    scene.config("aigit-agent.foregroundHold", "0");
    let mut disabled = base(&scene.dir("a"), "sa", "PreToolUse");
    disabled["tool_name"] = json!("Bash");
    disabled["tool_use_id"] = json!("t-disabled");
    disabled["tool_input"] = json!({"command": "cargo test"});
    assert!(scene.hook(&disabled).is_null());
    assert!(!held(&scene, "a"));
}

/// II.1: single shared expiry — `backgroundHold = 0` releases any existing
/// background hold instead of keeping local-only state, and a short TTL expires
/// both kernel hold and local state together.
#[test]
fn single_expiry_zero_releases_and_short_ttl_expires_both() {
    let scene = Scene::new("s07-zero", &["a"]);
    let dir_a = scene.dir("a");
    scene.session_start("a", "s1");
    let mut bg = post_tool(
        &dir_a,
        "s1",
        "Bash",
        json!({"command": "sleep 60", "run_in_background": true}),
    );
    bg["tool_response"] = json!({"backgroundTaskId": "bg-0"});
    scene.hook(&bg);
    assert!(held(&scene, "a"));

    scene.config("aigit-agent.backgroundHold", "0");
    scene.hook(&bg);
    assert!(!held(&scene, "a"));
    assert!(
        scene.state("a")["session"]["holds"]
            .as_array()
            .is_none_or(Vec::is_empty),
        "backgroundHold=0 must clear local hold too: {}",
        scene.state("a")
    );

    let scene2 = Scene::new("s07-short-ttl", &["a"]);
    scene2.config("aigit-agent.backgroundHold", "2");
    let dir2 = scene2.dir("a");
    scene2.session_start("a", "s1");
    let mut bg2 = post_tool(
        &dir2,
        "s1",
        "Bash",
        json!({"command": "sleep 60", "run_in_background": true}),
    );
    bg2["tool_response"] = json!({"backgroundTaskId": "bg-ttl"});
    scene2.hook(&bg2);
    assert!(held(&scene2, "a"));
    wait_released(&scene2, "a", "kernel hold expires after 2s");
    wait_for_ok("expired hold cleared locally too", || {
        scene2.read("a", "s1");
        let st = scene2.state("a");
        if st["session"]["holds"].as_array().is_none_or(Vec::is_empty) {
            Ok(())
        } else {
            Err(format!("state={st}"))
        }
    });
}

/// background holds track a `tool_id -> Confirmed | Pending` map:
/// - adding a pending source onto a confirmed hold keeps both states distinct;
/// - releasing one `tool_id` keeps other live sources alive;
/// - an id-less pending `BeforeTool` keys by call seq so unrelated `AfterTool`
///   cannot drop it.
#[test]
fn background_sources_track_per_tool_id_pending_and_idless_call_seq() {
    let scene = Scene::new("bg-sources", &["a"]);
    let dir_a = scene.dir("a");
    scene.session_start("a", "s1");

    // 1. Confirmed `t1` + pending `t2`: both appear in `sources` with exact states.
    let mut bg1 = post_tool(
        &dir_a,
        "s1",
        "Bash",
        json!({"command": "sleep 60", "run_in_background": true}),
    );
    bg1["tool_use_id"] = json!("t1");
    bg1["tool_response"] = json!({"backgroundTaskId": "bg-1"});
    scene.hook(&bg1);

    let mut pre2 = base(&dir_a, "s1", "PreToolUse");
    pre2["tool_name"] = json!("Bash");
    pre2["tool_use_id"] = json!("t2");
    pre2["tool_input"] = json!({"command": "sleep 60", "run_in_background": true});
    scene.hook(&pre2);

    let sources = &scene.state("a")["session"]["holds"][0]["kind"]["sources"];
    assert_eq!(sources["t1"], json!("confirmed"), "{sources}");
    assert_eq!(sources["t2"], json!("pending"), "{sources}");

    // 2. PostToolBatch strips pending `t2` while keeping confirmed `t1` alive.
    scene.hook(&base(&dir_a, "s1", "PostToolBatch"));
    let sources = &scene.state("a")["session"]["holds"][0]["kind"]["sources"];
    assert_eq!(sources["t1"], json!("confirmed"), "{sources}");
    assert!(sources.get("t2").is_none(), "{sources}");
    assert!(held(&scene, "a"));

    // 3. Add confirmed `t3`; finishing `t1` keeps `t3` alive; finishing `t3` releases.
    let mut bg3 = post_tool(
        &dir_a,
        "s1",
        "Bash",
        json!({"command": "sleep 60", "run_in_background": true}),
    );
    bg3["tool_use_id"] = json!("t3");
    bg3["tool_response"] = json!({"backgroundTaskId": "bg-3"});
    scene.hook(&bg3);

    let mut done1 = post_tool(&dir_a, "s1", "Bash", json!({"command": "sleep 60"}));
    done1["tool_use_id"] = json!("t1");
    done1["tool_response"] = json!({"stdout": "ok", "interrupted": false});
    scene.hook(&done1);
    assert!(held(&scene, "a"), "t3 must keep background hold alive");

    let mut done3 = post_tool(&dir_a, "s1", "Bash", json!({"command": "sleep 60"}));
    done3["tool_use_id"] = json!("t3");
    done3["tool_response"] = json!({"stdout": "ok", "interrupted": false});
    scene.hook(&done3);
    assert!(!held(&scene, "a"), "releasing last source must drop hold");

    // 4. Id-less pending `BeforeTool` uses `call:<seq>` so unrelated id-less `AfterTool`
    //    cannot release it.
    let mut pre_idless = base(&dir_a, "s1", "PreToolUse");
    pre_idless["tool_name"] = json!("Bash");
    pre_idless["tool_input"] = json!({"command": "sleep 30", "run_in_background": true});
    scene.hook(&pre_idless);
    let src_obj = scene.state("a")["session"]["holds"][0]["kind"]["sources"]
        .as_object()
        .unwrap()
        .clone();
    assert!(
        src_obj.keys().any(|k| k.starts_with("call:")),
        "id-less pending must key by call:<seq>: {src_obj:?}"
    );
    scene.read("a", "s1");
    assert!(
        held(&scene, "a"),
        "unrelated AfterTool must not release id-less pending hold"
    );
}

/// promoting `K` unclosed foreground holds on `BeforeModel` acquires the
/// background hold with ONE `aigit hold` call, not `K` calls.
#[test]
fn promoting_k_foreground_holds_calls_aigit_hold_once() {
    let scene = Scene::new("promote-once", &["a"]);
    let dir_a = scene.dir("a");
    for (idx, id) in [(10, "r1"), (11, "r2"), (12, "r3")] {
        let pre = json!({
            "hookEventName": "PreToolUse",
            "conversationId": "conv-k",
            "rootConversationId": "conv-k",
            "cwd": dir_a,
            "stepIdx": idx,
            "toolCall": {
                "id": id,
                "name": "run_command",
                "args": {"CommandLine": "cargo test", "WaitMsBeforeAsync": 500}
            }
        });
        assert!(scene.host_hook("agy", "PreToolUse", &pre).status.success());
    }
    assert_eq!(hold_keys(&scene, "a").len(), 3);

    let log_file = scene.root.join("promote-aigit.log");
    let real_aigit = common::bin_dir().join("aigit");
    let wrapper = scene.root.join("wrap-promote.sh");
    write_exec(
        &wrapper,
        &format!(
            "#!/bin/sh\necho \"$*\" >> \"{}\"\nexec \"{}\" \"$@\"\n",
            log_file.display(),
            real_aigit.display()
        ),
    );

    let pre_inv = json!({
        "hookEventName": "PreInvocation",
        "conversationId": "conv-k",
        "rootConversationId": "conv-k",
        "cwd": dir_a,
        "invocationNum": 2
    });
    let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_aigit-agent"));
    cmd.args(["hook", "agy", "PreInvocation"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    scene.env(&mut cmd);
    cmd.env("AIGIT_EXE", &wrapper);
    let mut child = cmd.spawn().unwrap();
    common::write_stdin(&mut child, pre_inv.to_string().as_bytes(), false);
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{out:?}");

    let log = fs::read_to_string(&log_file).unwrap();
    let acquire_bg_calls: Vec<&str> = log
        .lines()
        .filter(|l| l.contains("hold") && !l.contains("--release") && l.contains("aigit-agent-bg"))
        .collect();
    assert_eq!(
        acquire_bg_calls.len(),
        1,
        "promoting 3 foreground holds must invoke `aigit hold` once, got: {acquire_bg_calls:?}\nfull log:\n{log}"
    );
    let sources = &scene.state("a")["session"]["holds"][0]["kind"]["sources"];
    for id in ["r1", "r2", "r3"] {
        assert_eq!(sources[id], json!("confirmed"), "{sources}");
    }
}

#[test]
fn codex_and_agy_background_pre_tool_acquires_and_promotes_hold() {
    let scene = Scene::new("codex-pre-bg", &["a"]);
    let pre_codex = json!({
        "hook_event_name": "PreToolUse",
        "session_id": "s-codex",
        "cwd": scene.dir("a"),
        "tool_name": "custom_runner",
        "tool_input": {"background": true},
    });
    assert!(
        scene
            .host_hook("codex", "PreToolUse", &pre_codex)
            .status
            .success()
    );
    assert!(has_bg_hold(&scene, "a"), "{}", scene.state("a"));

    let scene2 = Scene::new("agy-pre-wf", &["a"]);
    let pre_agy = json!({
        "hookEventName": "PreToolUse",
        "conversationId": "c1",
        "rootConversationId": "c1",
        "cwd": scene2.dir("a"),
        "toolCall": {"name": "run_workflow", "id": "wf1", "args": {"Description": "fan out"}}
    });
    assert!(
        scene2
            .host_hook("agy", "PreToolUse", &pre_agy)
            .status
            .success()
    );
    let st2 = scene2.state("a");
    assert!(
        st2["session"]["holds"]
            .as_array()
            .is_some_and(|hs| hs.iter().any(|h| h["kind"]["may_promote_async"] == true)),
        "{st2}"
    );
    let pre_inv = json!({
        "hookEventName": "PreInvocation",
        "conversationId": "c1",
        "rootConversationId": "c1",
        "cwd": scene2.dir("a"),
        "invocationNum": 1
    });
    assert!(
        scene2
            .host_hook("agy", "PreInvocation", &pre_inv)
            .status
            .success()
    );
    assert!(has_bg_hold(&scene2, "a"), "{}", scene2.state("a"));
}
