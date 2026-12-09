//! Stateless landing-outcome reconciliation (`outcome::settle(state, place, view)`),
//! `on-event` single-call batch view lookup, `detail.infra`-only env fault classification,
//! and regression guards for coherence audit #03 (items #1–#8), #112, and S-12.

mod common;

#[cfg(unix)]
use common::base;
use common::{Scene, wait_for};
use serde_json::{Value, json};
use std::fs;
#[cfg(unix)]
use std::time::Duration;

fn agy_hook(scene: &Scene, event: &str, payload: &Value) -> Value {
    let out = scene.host_hook("agy", event, payload);
    assert!(out.status.success(), "agy {event} failed: {out:?}");
    let text = String::from_utf8_lossy(&out.stdout);
    serde_json::from_str(text.trim()).unwrap_or(Value::Null)
}

fn run_plugins(scene: &Scene) {
    wait_for("aigit plugin run finishes", || {
        let out = scene.aigit(&scene.repo, &["plugin", "run"]);
        out["running"] == false
    });
}

fn has_key_prefix(st: &Value, prefix: &str) -> bool {
    st["held"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|w| w["key"].as_str().is_some_and(|k| k.starts_with(prefix)))
}

/// #112: once a newer version lands, hits `noop`/`same_as_main`, or is superseded by
/// a newer pending entry, stale `land-failed:<entry>` clears cleanly everywhere.
#[test]
fn stale_rejection_clears_after_newer_version_lands_or_noop() {
    // Part 1: agy `due` land-failed cleared before PreInvocation once newer version lands.
    let scene = Scene::new("f112-agy-due", &["a"]);
    let a = scene.dir("a");
    scene.pre_land(
        "cand=$(python3 -c 'import json,sys; print(json.load(sys.stdin)[\"candidate\"])')\n\
         if git show \"$cand:src/lib.rs\" | grep -q BADFMT; then \
         echo '这些文件没按 rustfmt 格式化：src/lib.rs' >&2; exit 1; fi",
    );

    let p = scene.write("a", "src/lib.rs", "pub fn x() { /* BADFMT */ }\n");
    agy_hook(
        &scene,
        "PostToolUse",
        &json!({
            "hookEventName": "PostToolUse",
            "conversationId": "c112",
            "rootConversationId": "c112",
            "cwd": a,
            "toolCall": {"id": "e1", "name": "edit_file", "args": {"Path": p}},
            "result": "ok",
            "error": "",
        }),
    );
    let _ = scene.aigit(&a, &["land", "--no-wait"]);
    scene.settle();

    scene.write("a", "src/lib.rs", "pub fn x() {\n    112;\n}\n");
    agy_hook(
        &scene,
        "PostToolUse",
        &json!({
            "hookEventName": "PostToolUse",
            "conversationId": "c112",
            "rootConversationId": "c112",
            "cwd": a,
            "toolCall": {"id": "e2", "name": "edit_file", "args": {"Path": p}},
            "result": "ok",
            "error": "",
        }),
    );
    let l2 = scene.aigit(&a, &["land"]);
    assert_eq!(l2["ok"], true, "{l2}");
    scene.settle();

    let pre_reply = agy_hook(
        &scene,
        "PreInvocation",
        &json!({
            "hookEventName": "PreInvocation",
            "conversationId": "c112",
            "rootConversationId": "c112",
            "cwd": a,
            "invocationNum": 5,
        }),
    );
    assert_eq!(pre_reply, json!({}), "{pre_reply}");
    assert_eq!(scene.agent_status("a")["held"], json!([]));

    // Part 2: reverting to main (`same_as_main`) clears stale `land-failed:<entry>`.
    let scene2 = Scene::new("f112-same-as-main", &["a"]);
    scene2.pre_land("echo 'rustfmt fail' >&2; exit 1");
    scene2.session_start("a", "s1");
    scene2.edit("a", "s1", "src/lib.rs", "pub fn bad() {}\n");
    scene2.read("a", "s1");
    let _ = scene2.aigit(&scene2.dir("a"), &["land", "--no-wait"]);
    scene2.settle();
    scene2.prompt("a", "s1");
    assert!(
        has_key_prefix(&scene2.agent_status("a"), "land-failed:"),
        "precondition: land-failed:<entry> must be held"
    );

    scene2.edit("a", "s1", "src/lib.rs", "pub fn x() {}\n");
    assert!(scene2.stop("a", "s1", Some(0), false).is_null());
    assert_eq!(scene2.agent_status("a")["held"], json!([]));

    // Part 3: newer v2 landed externally AND v3 is pending -> stale v1 rejection clears.
    let scene3 = Scene::new("f112-status-landed", &["a"]);
    let a3 = scene3.dir("a");
    scene3.pre_land(
        "cand=$(python3 -c 'import json,sys; print(json.load(sys.stdin)[\"candidate\"])')\n\
         if git show \"$cand:src/lib.rs\" | grep -q BADFMT; then \
           echo 'rustfmt fail' >&2; exit 1; \
         elif git show \"$cand:src/lib.rs\" | grep -q PENDING; then \
           echo '{\"decision\":\"pending\",\"reason\":\"wait\"}'; \
         fi",
    );
    scene3.session_start("a", "s1");
    scene3.edit("a", "s1", "src/lib.rs", "pub fn x() { /* BADFMT */ }\n");
    scene3.read("a", "s1");
    let _ = scene3.aigit(&a3, &["land", "--no-wait"]);
    scene3.settle();
    scene3.prompt("a", "s1");
    assert!(has_key_prefix(&scene3.agent_status("a"), "land-failed:"));

    scene3.write("a", "src/lib.rs", "pub fn x() {\n    2;\n}\n");
    let _ = scene3.aigit(&a3, &["land"]);
    scene3.settle();
    scene3.write("a", "src/lib.rs", "pub fn x() { /* PENDING */ }\n");
    let _ = scene3.aigit(&a3, &["land", "--no-wait"]);
    scene3.settle();

    scene3.prompt("a", "s1");
    assert!(
        !has_key_prefix(&scene3.agent_status("a"), "land-failed:"),
        "#112: newer pending/landed entry must clear stale land-failed: {}",
        scene3.agent_status("a")
    );
}

/// `detail.paths` narrows `land-failed:<entry>` to the blamed files only.
#[cfg(unix)]
#[test]
fn rejected_detail_paths_narrow_land_failed_to_blamed_files() {
    let scene = Scene::new("detail-paths", &["a"]);
    scene.pre_land(
        "echo '{\"decision\":\"deny\",\"reason\":\"g.txt needs fix\",\"paths\":[\"g.txt\"]}'",
    );

    scene.session_start("a", "sa");
    scene.edit("a", "sa", "f.txt", "good change\n");
    let sub_g = common::Sub {
        id: "sub-g",
        parent: None,
    };
    scene.sub_edit("a", "sa", sub_g, "g.txt", "bad change\n");
    let mut sub_read = common::post_tool(
        &scene.dir("a"),
        "sa",
        "Read",
        json!({"file_path": scene.dir("a").join("g.txt")}),
    );
    sub_read["tool_response"] = json!({"ok": true});
    scene.hook(&scene.sent_by(sub_read, sub_g));
    let _ = scene.aigit(&scene.dir("a"), &["land", "--no-wait"]);
    scene.settle();
    scene.prompt("a", "sa");

    let held = scene.agent_status("a")["held"].clone();
    assert_eq!(
        held[0]["paths"],
        json!(["g.txt"]),
        "detail.paths must narrow land-failed to blamed g.txt only: {held}"
    );
    assert_eq!(
        held[0]["owner"], "sub-g",
        "blamed g.txt must attribute ownership to sub-g, not main who edited f.txt: {held}"
    );
    let mut sub_stop = base(&scene.dir("a"), "sa", "SubagentStop");
    sub_stop["stop_hook_active"] = json!(false);
    sub_stop["background_tasks"] = json!([]);
    let sub_stop = scene.sent_by(sub_stop, sub_g);
    let on_sub = Scene::said(&scene.hook(&sub_stop));
    assert!(
        on_sub.contains("g.txt needs fix"),
        "sub-g turn end must receive blamed g.txt rejection: {on_sub:?}"
    );
}

/// Environment fault classification uses `detail.infra` only — spoofed Chinese
/// error prefixes from an ordinary denial become actionable `land-failed:<entry>`.
#[test]
fn spoofed_chinese_error_prefix_without_detail_infra_is_land_failed() {
    let scene = Scene::new("infra-only", &["a"]);
    scene.pre_land("echo 'hook 无法启动：spoofed by normal denial' >&2; exit 1");
    scene.session_start("a", "s1");
    scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 1; }\n");

    let stop = scene.stop("a", "s1", Some(0), false);
    assert_eq!(
        stop["decision"], "block",
        "denial without detail.infra must block as land-failed, not land_env: {stop}"
    );
    let st = scene.agent_status("a");
    assert!(
        st["alarms"]
            .as_array()
            .unwrap()
            .iter()
            .all(|a| a["kind"] != "land_env"),
        "must not raise land_env alarm without detail.infra: {st}"
    );
}

/// S-12: when `Stop` is waiting on a slow pre-land hook that triggers a real kernel
/// infra fault (`detail.infra: true`, e.g. invalid JSON `BadAnswer`), and a new session
/// `s2` starts during the wait, stale `s1` `Stop` preserves `land-env:<entry>` for `s2`.
#[cfg(unix)]
#[test]
fn stale_stop_wait_preserves_land_env_for_new_session() {
    let scene = Scene::new("s12-stale-land-env", &["a"]);
    scene.config("aigit-agent.turnEndWait", "5");
    scene.session_start("a", "s1");
    scene.edit("a", "s1", "f.txt", "needs land\n");
    // Malformed decision value triggers kernel `InfraKind::BadAnswer` -> `detail.infra: true`.
    scene.pre_land("sleep 1.2\necho '{\"decision\":\"bogus\",\"reason\":\"bad hook\"}'");

    let stop_s1 = json!({
        "hook_event_name": "Stop",
        "session_id": "s1",
        "cwd": scene.dir("a"),
        "stop_hook_active": false,
        "background_tasks": [],
    });
    let scene_ref = &scene;
    let out = std::thread::scope(|scope| {
        let stop_thread = scope.spawn(|| scene_ref.hook_raw(&stop_s1));
        std::thread::sleep(Duration::from_millis(400));
        scene_ref.session_start("a", "s2");
        stop_thread.join().unwrap()
    });
    assert!(out.status.success(), "{out:?}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        !stderr.contains("落地因环境故障被退回"),
        "S-12: stale s1 Stop must not print turn-end env_fault notice to dead stderr: {stderr}"
    );
    let st = scene.agent_status("a");
    assert!(
        has_key_prefix(&st, "land-env:"),
        "S-12: stale s1 Stop must preserve land-env:<entry> note for active s2: {st}"
    );
}

/// #03-1: when v1 lands on a change and later v2 on the SAME change is rejected,
/// `last_landed` (`v1`) must NOT erase `v2`'s `land-failed:<entry>`.
#[test]
fn v1_landed_does_not_erase_v2_rejection() {
    let scene = Scene::new("c03-1-v1-v2", &["a"]);
    scene.pre_land(
        "cand=$(python3 -c 'import json,sys; print(json.load(sys.stdin)[\"candidate\"])')\n\
         if git show \"$cand:src/lib.rs\" | grep -q BAD_V2; then echo 'v2 rejected' >&2; exit 1; fi",
    );
    scene.session_start("a", "s1");
    scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 1; }\n");
    assert!(scene.stop("a", "s1", Some(0), false).is_null());
    assert_eq!(
        scene.on_main("src/lib.rs").as_deref(),
        Some("pub fn x() { 1; }\n")
    );

    // Second version on the same change (or next open change): rejected by pre-land.
    scene.edit("a", "s1", "src/lib.rs", "pub fn x() { /* BAD_V2 */ }\n");
    scene.read("a", "s1");
    let _ = scene.aigit(&scene.dir("a"), &["land", "--no-wait"]);
    scene.settle();
    scene.prompt("a", "s1");

    let st = scene.agent_status("a");
    assert!(
        has_key_prefix(&st, "land-failed:"),
        "#03-1: v2 rejection must remain held even with v1 landed: {st}"
    );
}

/// #03-2: switching from change C1 to C2 closes C1 first and preserves C2's rejection.
#[test]
fn change_switch_closes_old_change_first_and_keeps_new_rejection() {
    let scene = Scene::new("c03-2-switch", &["a"]);
    let a = scene.dir("a");
    let allow = scene.root.join("allow");
    fs::write(&allow, "").unwrap();
    scene.pre_land(&format!(
        "if [ -e '{}' ]; then exit 0; fi\necho 'c2 rejected' >&2; exit 1",
        allow.display()
    ));

    scene.session_start("a", "s1");
    scene.edit("a", "s1", "f.txt", "c1 edit\n");
    // Land C1 externally (closing C1), then open C2 and get C2 rejected before any hook runs.
    let l1 = scene.aigit(&a, &["land"]);
    assert_eq!(l1["ok"], true, "{l1}");
    fs::remove_file(&allow).unwrap();
    scene.write("a", "g.txt", "c2 edit\n");
    let _ = scene.aigit(&a, &["land", "--no-wait"]);
    scene.settle();

    // Next hook observes change switch C1 -> C2: must NOT wipe out C2's rejection!
    scene.prompt("a", "s1");
    let st = scene.agent_status("a");
    assert!(
        has_key_prefix(&st, "land-failed:"),
        "#03-2: change switch C1->C2 must keep C2 rejection: {st}"
    );
    // While v1 is still latest, turn end hands over C2's rejection.
    let said = Scene::said(&scene.stop("a", "s1", Some(0), false));
    assert!(said.contains("c2 rejected"), "{said}");
}

/// #03-3: `on-event` reconciles from kernel status so stale C1 rejections do not pollute C2,
/// and a rejected `aigit revert` (`kind == "revert"`) is NEVER hung on the original author.
#[test]
fn on_event_ignores_stale_change_and_revert_rejections() {
    let scene = Scene::new("c03-3-revert", &["a"]);
    scene.agent(&scene.repo, &["install", "--json"]);
    let deny_revert = scene.root.join("deny-revert");
    scene.pre_land(&format!(
        "if [ -e '{}' ]; then echo 'revert denied' >&2; exit 1; fi",
        deny_revert.display()
    ));

    scene.session_start("a", "s1");
    scene.edit("a", "s1", "f.txt", "landed cleanly\n");
    assert!(scene.stop("a", "s1", Some(0), false).is_null());
    let main_commit = scene.git(&scene.repo, &["rev-parse", "refs/aigit/main"]);

    // Reject a `revert` of `a`'s landed commit.
    fs::write(&deny_revert, "").unwrap();
    let _ = scene.aigit(&scene.repo, &["revert", &main_commit]);
    scene.settle();
    run_plugins(&scene);

    let st = scene.agent_status("a");
    assert!(
        !has_key_prefix(&st, "land-failed:"),
        "#03-3: rejected revert must never hang land-failed on author: {st}"
    );
}

/// #03-4: when an entry is rejected (`main_moved` or hook denial at M1) and main then
/// advances to M2, dedup reads kernel `main_at` (M1 != M2) and allows re-enqueuing on M2.
#[test]
fn rejection_on_old_main_allows_re_enqueue_after_main_advances() {
    let scene = Scene::new("c03-4-main-at", &["a", "b"]);
    let allow = scene.root.join("allow");
    scene.pre_land(&format!(
        "if [ -e '{}' ]; then exit 0; fi\necho 'deny on m1' >&2; exit 1",
        allow.display()
    ));

    scene.session_start("a", "sa");
    scene.edit("a", "sa", "src/lib.rs", "pub fn x() { 4; }\n");
    let s1 = scene.stop("a", "sa", Some(0), false);
    assert_eq!(s1["decision"], "block", "{s1}");
    assert_eq!(scene.queue().len(), 1);

    // Repeating Stop on unchanged main M1 does NOT re-enqueue.
    assert!(scene.stop("a", "sa", Some(0), true).is_null());
    assert_eq!(scene.queue().len(), 1);

    // `b` advances main to M2, hook now allows -> `a` re-enqueues and lands on M2!
    fs::write(&allow, "").unwrap();
    scene.edit("b", "sb", "g.txt", "b moves main\n");
    assert!(scene.stop("b", "sb", Some(0), false).is_null());
    assert!(scene.stop("a", "sa", Some(0), false).is_null());
    assert_eq!(
        scene.on_main("src/lib.rs").as_deref(),
        Some("pub fn x() { 4; }\n")
    );
}

/// #03-5: when `detail.paths` is absent, hook refresh and `on-event` attach the failure
/// to the exact same `version_files` set (the files changed by the rejected version).
#[test]
fn hook_refresh_and_on_event_agree_on_fallback_version_files() {
    let scene = Scene::new("c03-5-paths", &["a", "b"]);
    scene.agent(&scene.repo, &["install", "--json"]);
    scene.pre_land("echo 'plain denial without paths' >&2; exit 1");

    // Dir `a`: learns via `on-event`.
    scene.session_start("a", "sa");
    scene.edit("a", "sa", "src/lib.rs", "pub fn a() {}\n");
    let _ = scene.aigit(&scene.dir("a"), &["land", "--no-wait"]);
    scene.settle();
    run_plugins(&scene);

    // Dir `b`: learns via hook refresh (`prompt`) without relying on `on-event`.
    scene.agent(&scene.repo, &["uninstall", "--json"]);
    scene.session_start("b", "sb");
    scene.edit("b", "sb", "src/lib.rs", "pub fn b() {}\n");
    scene.read("b", "sb");
    let _ = scene.aigit(&scene.dir("b"), &["land", "--no-wait"]);
    scene.settle();
    scene.prompt("b", "sb");

    let paths_a = scene.agent_status("a")["held"][0]["paths"].clone();
    let paths_b = scene.agent_status("b")["held"][0]["paths"].clone();
    assert_eq!(paths_a, json!(["src/lib.rs"]));
    assert_eq!(paths_a, paths_b);
}

/// #03-7: `TurnEnd` waits for the current change's active kernel landing entry even when
/// it was enqueued externally (`aigit land --no-wait`) rather than by a hook.
#[test]
fn turn_end_waits_for_externally_enqueued_landing() {
    let scene = Scene::new("c03-7-ext-wait", &["a"]);
    scene.pre_land("sleep 0.3; echo 'external entry denied' >&2; exit 1");
    scene.session_start("a", "s1");
    scene.edit("a", "s1", "src/lib.rs", "pub fn ext() {}\n");

    let enq = scene.aigit(&scene.dir("a"), &["land", "--no-wait"]);
    assert_eq!(enq["ok"], true, "{enq}");

    // Unknown-settled Stop waits for the active external entry and hands over its denial.
    let ans = scene.stop("a", "s1", None, false);
    assert_eq!(
        ans["decision"], "block",
        "#03-7: TurnEnd must wait for active external landing entry: {ans}"
    );
    assert!(
        ans["reason"]
            .as_str()
            .unwrap_or("")
            .contains("external entry denied"),
        "{ans}"
    );
}

/// #03-8: repeated env-fault entries print stderr once per entry id (even when `on-event`
/// races `Stop` and the `land_env` alarm is already present from an earlier entry).
#[cfg(unix)]
#[test]
fn repeated_env_fault_entries_print_stderr_once_per_entry_even_with_on_event() {
    use std::os::unix::fs::PermissionsExt;

    let scene = Scene::new("c03-8-env-repeat", &["a"]);
    scene.agent(&scene.repo, &["install", "--json"]);
    let hooks = scene.data().join("hooks");
    fs::create_dir_all(&hooks).unwrap();
    let hook_path = hooks.join("pre-land");
    fs::write(&hook_path, "#!/bin/sh\nexit 0\n").unwrap();
    let mut perms = fs::metadata(&hook_path).unwrap().permissions();
    perms.set_mode(0o644);
    fs::set_permissions(&hook_path, perms).unwrap();

    scene.session_start("a", "s1");
    scene.edit("a", "s1", "src/lib.rs", "pub fn e1() {}\n");
    let mut stop = base(&scene.dir("a"), "s1", "Stop");
    stop["stop_hook_active"] = json!(false);
    stop["background_tasks"] = json!([]);

    // Entry #1: prints env fault notice once.
    let out1 = scene.hook_raw(&stop);
    assert!(out1.status.success(), "{out1:?}");
    assert!(String::from_utf8_lossy(&out1.stderr).contains("环境故障"));

    // Same entry #1 on repeated Stop: does NOT print a second time.
    let out1_dup = scene.hook_raw(&stop);
    assert!(out1_dup.status.success(), "{out1_dup:?}");
    assert!(
        !String::from_utf8_lossy(&out1_dup.stderr).contains("环境故障"),
        "same entry must not repeat stderr notice: {}",
        String::from_utf8_lossy(&out1_dup.stderr)
    );

    // New edit -> new entry #2 while `land_env` alarm already exists -> prints once for #2!
    scene.edit("a", "s1", "src/lib.rs", "pub fn e2() {}\n");
    let out2 = scene.hook_raw(&stop);
    assert!(out2.status.success(), "{out2:?}");
    assert!(
        String::from_utf8_lossy(&out2.stderr).contains("环境故障"),
        "#03-8: second env-fault entry must still print stderr notice once: {}",
        String::from_utf8_lossy(&out2.stderr)
    );
}

#[test]
fn stale_rejection_clears_when_newer_version_is_published() {
    let scene = Scene::new("stale-rej-newer-ver", &["a"]);
    let a = scene.dir("a");
    scene.pre_land(
        "cand=$(python3 -c 'import json,sys; print(json.load(sys.stdin)[\"candidate\"])')\n\
         if git show \"$cand:src/lib.rs\" | grep -q BADFMT; then \
           echo '这些文件没按 rustfmt 格式化：src/lib.rs' >&2; exit 1; \
         fi",
    );

    scene.session_start("a", "s1");
    scene.edit("a", "s1", "src/lib.rs", "pub fn x() { /* BADFMT */ }\n");
    scene.read("a", "s1");
    // Mid-turn rejection on v1 (#539/#540 style): v1 is rejected while still latest.
    let _ = scene.aigit(&a, &["land", "--no-wait"]);
    scene.settle();
    scene.prompt("a", "s1");
    assert!(
        has_key_prefix(&scene.agent_status("a"), "land-failed:"),
        "v1 rejection must show while v1 is still the latest version"
    );

    // Fix src/lib.rs -> hook publishes v2: old v1 rejection must NOT be injected
    // into the tool result and must NOT appear in `aigit-agent status`.
    let fix_reply = scene.edit("a", "s1", "src/lib.rs", "pub fn x() {\n    1;\n}\n");
    assert!(
        !Scene::said(&fix_reply).contains("没能进主干"),
        "fixing and publishing v2 must not deliver stale v1 rejection: {fix_reply}"
    );
    assert!(
        !has_key_prefix(&scene.agent_status("a"), "land-failed:"),
        "status must clear stale v1 rejection once v2 is published: {}",
        scene.agent_status("a")
    );

    // Part 2 ([7714] style): v3 is rejected, then an external `aigit publish` records v4
    // without running any hook -> `aigit-agent status` (including plugin fast mode) drops it.
    scene.edit("a", "s1", "src/lib.rs", "pub fn x() { /* BADFMT */ }\n");
    scene.read("a", "s1");
    let _ = scene.aigit(&a, &["land", "--no-wait"]);
    scene.settle();
    scene.prompt("a", "s1");
    assert!(has_key_prefix(&scene.agent_status("a"), "land-failed:"));

    scene.write("a", "src/lib.rs", "pub fn x() {\n    2;\n}\n");
    let pub_out = scene.aigit(&a, &["publish"]);
    assert_eq!(pub_out["ok"], true, "{pub_out}");
    assert!(
        !has_key_prefix(&scene.agent_status("a"), "land-failed:"),
        "external publish of v4 must hide stale v3 rejection in status: {}",
        scene.agent_status("a")
    );
}
