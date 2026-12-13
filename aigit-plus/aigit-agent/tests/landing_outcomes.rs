//! Stateless landing-outcome reconciliation (`landing::settle(state, place, view, at)`),
//! `on-event` single-call batch view lookup, `detail.infra`-only env fault classification,
//! and regression guards for coherence audit #03 (items #1–#8), #112, and S-12.

mod common;
#[path = "landing_outcomes/merge_rules.rs"]
mod merge_rules;
#[cfg(unix)]
#[path = "landing_outcomes/requests.rs"]
mod requests;

#[cfg(unix)]
use common::base;
use common::wake::agy_hook;
use common::{Scene, wait_for};
use serde_json::{Value, json};
use std::fs;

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

fn kept_land_failed(scene: &Scene, dir: &str) -> Value {
    scene.state(dir)["inbox"]["notes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|w| {
            w["key"]
                .as_str()
                .is_some_and(|k| k.starts_with("land-failed:"))
        })
        .expect("kept land-failed note in state")
        .clone()
}

/// Once a newer version lands on agy, stale `land-failed:<entry>` clears before
/// `PreInvocation`; reverting to main (`same_as_main`) also clears it.
#[test]
fn stale_rejection_clears_after_newer_version_lands_or_reverts_to_main() {
    let scene = Scene::new("stale-rej-agy", &["a"]);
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
    assert_eq!(scene.aigit(&a, &["land"])["ok"], true);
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

    let scene2 = Scene::new("stale-rej-revert", &["a"]);
    scene2.pre_land("echo 'rustfmt fail' >&2; exit 1");
    scene2.session_start("a", "s1");
    scene2.edit("a", "s1", "src/lib.rs", "pub fn bad() {}\n");
    scene2.read("a", "s1");
    let _ = scene2.aigit(&scene2.dir("a"), &["land", "--no-wait"]);
    scene2.settle();
    scene2.prompt("a", "s1");
    assert!(
        scene2.agent_status("a")["rejected"].is_object(),
        "precondition: active rejection must show in status"
    );
    assert!(
        !has_key_prefix(&scene2.agent_status("a"), "land-failed:"),
        "mid-turn prompt must not hang land-failed"
    );

    scene2.edit("a", "s1", "src/lib.rs", "pub fn x() {}\n");
    assert!(scene2.stop("a", "s1", Some(0), false).is_null());
    assert_eq!(scene2.agent_status("a")["held"], json!([]));
    assert!(scene2.agent_status("a")["rejected"].is_null());
}

/// Newer landed + pending queue entries supersede and clear stale `land-failed`.
#[test]
fn stale_rejection_clears_when_superseded_by_newer_landed_and_pending_entry() {
    let scene3 = Scene::new("stale-rej-pending", &["a"]);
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
    assert!(scene3.agent_status("a")["rejected"].is_object());

    scene3.write("a", "src/lib.rs", "pub fn x() {\n    2;\n}\n");
    let _ = scene3.aigit(&a3, &["land"]);
    scene3.settle();
    scene3.write("a", "src/lib.rs", "pub fn x() { /* PENDING */ }\n");
    let _ = scene3.aigit(&a3, &["land", "--no-wait"]);
    scene3.settle();

    scene3.prompt("a", "s1");
    assert!(
        scene3.agent_status("a")["rejected"].is_null()
            && !has_key_prefix(&scene3.agent_status("a"), "land-failed:"),
        "#112: newer pending/landed entry must clear stale rejection: {}",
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
    // Mid-turn prompt stays silent; sub-g's SubagentStop boundary narrows land-failed
    // to blamed g.txt (owned by sub-g) and hands it over to sub-g.
    assert!(!has_key_prefix(&scene.agent_status("a"), "land-failed:"));
    let mut sub_stop = base(&scene.dir("a"), "sa", "SubagentStop");
    sub_stop["stop_hook_active"] = json!(false);
    sub_stop["background_tasks"] = json!([]);
    let sub_stop = scene.sent_by(sub_stop, sub_g);
    let on_sub = Scene::said(&scene.hook(&sub_stop));
    assert!(
        on_sub.contains("g.txt needs fix"),
        "sub-g turn end must receive blamed g.txt rejection: {on_sub:?}"
    );
    let lf = kept_land_failed(&scene, "a");
    assert_eq!(
        lf["paths"],
        json!(["g.txt"]),
        "detail.paths must narrow land-failed to blamed g.txt only: {lf}"
    );
    assert_eq!(
        lf["owner"], "sub-g",
        "blamed g.txt must attribute ownership to sub-g, not main who edited f.txt: {lf}"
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
    let scene = Scene::new("stale-land-env", &["a"]);
    scene.session_start("a", "s1");
    scene.edit("a", "s1", "f.txt", "needs land\n");
    let started = scene.root.join("bad-hook-started");
    let release = scene.root.join("bad-hook-release");
    scene.pre_land(&format!(
        "touch '{}'\nwhile [ ! -e '{}' ]; do sleep 0.05; done\necho '{{\"decision\":\"bogus\",\"reason\":\"bad hook\"}}'",
        started.display(),
        release.display()
    ));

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
        wait_for("pre-land hook started", || started.exists());
        scene_ref.session_start("a", "s2");
        fs::write(&release, "").unwrap();
        stop_thread.join().unwrap()
    });
    assert!(out.status.success(), "{out:?}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!stderr.contains("落地因环境故障被拒"), "{stderr}");
    assert!(has_key_prefix(&scene.agent_status("a"), "land-env:"));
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
    scene.settle();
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
        st["rejected"]["reason"]
            .as_str()
            .unwrap_or("")
            .contains("v2 rejected"),
        "#03-1: v2 rejection must remain visible in status even with v1 landed: {st}"
    );
    let stop = scene.stop("a", "s1", Some(0), false);
    assert!(
        Scene::said(&stop).contains("v2 rejected"),
        "#03-1: boundary must still deliver v2 rejection even with v1 landed: {stop}"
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
    scene.settle();
    fs::remove_file(&allow).unwrap();
    scene.write("a", "g.txt", "c2 edit\n");
    let _ = scene.aigit(&a, &["land", "--no-wait"]);
    scene.settle();

    // Next hook observes change switch C1 -> C2: keeps C2 rejection visible in status
    // without hanging mid-turn, then TurnEnd hangs and delivers it.
    scene.prompt("a", "s1");
    let st = scene.agent_status("a");
    assert!(
        st["rejected"]["reason"]
            .as_str()
            .unwrap_or("")
            .contains("c2 rejected"),
        "#03-2: change switch C1->C2 must keep C2 rejection: {st}"
    );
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

/// #03-4: when an entry is rejected (e.g. hook denial at M1) and main then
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

/// #03-5: when `detail.paths` is absent, TurnEnd boundary with `on-event` installed
/// and without `on-event` attach the failure to the exact same `version_files` set.
#[test]
fn hook_refresh_and_on_event_agree_on_fallback_version_files() {
    let scene = Scene::new("c03-5-paths", &["a", "b"]);
    scene.agent(&scene.repo, &["install", "--json"]);
    scene.pre_land("echo 'plain denial without paths' >&2; exit 1");

    // Dir `a`: `on-event` runs mid-turn (silent), then TurnEnd hangs with `version_files`.
    scene.session_start("a", "sa");
    scene.edit("a", "sa", "src/lib.rs", "pub fn a() {}\n");
    let _ = scene.aigit(&scene.dir("a"), &["land", "--no-wait"]);
    scene.settle();
    run_plugins(&scene);
    assert!(
        scene.agent_status("a")["held"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert!(
        Scene::said(&scene.stop("a", "sa", Some(0), false)).contains("plain denial without paths")
    );

    // Dir `b`: no `on-event`, TurnEnd hangs with `version_files`.
    scene.agent(&scene.repo, &["uninstall", "--json"]);
    scene.session_start("b", "sb");
    scene.edit("b", "sb", "src/lib.rs", "pub fn b() {}\n");
    scene.read("b", "sb");
    let _ = scene.aigit(&scene.dir("b"), &["land", "--no-wait"]);
    scene.settle();
    assert!(
        Scene::said(&scene.stop("b", "sb", Some(0), false)).contains("plain denial without paths")
    );

    let paths_a = kept_land_failed(&scene, "a")["paths"].clone();
    let paths_b = kept_land_failed(&scene, "b")["paths"].clone();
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

    // Unverified Stop waits for the active external entry and hands over its denial.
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
        scene.agent_status("a")["rejected"].is_object(),
        "v1 rejection must show in status while v1 is still the latest version"
    );

    // Fix src/lib.rs -> hook publishes v2: old v1 rejection must NOT be injected
    // into the tool result and must NOT appear in `aigit-agent status`.
    let fix_reply = scene.edit("a", "s1", "src/lib.rs", "pub fn x() {\n    1;\n}\n");
    assert!(
        !Scene::said(&fix_reply).contains("没能进主干"),
        "fixing and publishing v2 must not deliver stale v1 rejection: {fix_reply}"
    );
    assert!(
        scene.agent_status("a")["rejected"].is_null()
            && !has_key_prefix(&scene.agent_status("a"), "land-failed:"),
        "status must clear stale v1 rejection once v2 is published: {}",
        scene.agent_status("a")
    );

    // Part 2 ([7714] style): v3 is rejected, then an external `aigit publish` records v4
    // without running any hook -> `aigit-agent status` drops it.
    scene.edit("a", "s1", "src/lib.rs", "pub fn x() { /* BADFMT */ }\n");
    scene.read("a", "s1");
    let _ = scene.aigit(&a, &["land", "--no-wait"]);
    scene.settle();
    scene.prompt("a", "s1");
    assert!(scene.agent_status("a")["rejected"].is_object());

    scene.write("a", "src/lib.rs", "pub fn x() {\n    2;\n}\n");
    let pub_out = scene.aigit(&a, &["publish"]);
    assert_eq!(pub_out["ok"], true, "{pub_out}");
    assert!(
        scene.agent_status("a")["rejected"].is_null()
            && !has_key_prefix(&scene.agent_status("a"), "land-failed:"),
        "external publish of v4 must hide stale v3 rejection in status: {}",
        scene.agent_status("a")
    );
}
