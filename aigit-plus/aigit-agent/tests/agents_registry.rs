//! Single-table `session.agents` registry, unified `forget_agent` cleanup,
//! unknown-lineage caching, `dsh` missing `delegationDepth` parent resolution,
//! single-pass `where_dir` without an 8-path cap, and `agy` visitor main-checkout
//! warning deferral.

use crate::common;

use common::{Scene, Sub};
use serde_json::{Value, json};
use std::fs;
use std::path::PathBuf;

#[test]
fn liveness_uses_only_session_agents_so_lone_surviving_subagent_becomes_lead() {
    let scene = Scene::new("agents-lone-lead", &["a"]);
    let sub1 = Sub {
        id: "sub1",
        parent: None,
    };
    let sub2 = Sub {
        id: "sub2",
        parent: None,
    };
    // Two standalone subagents edit the same worktree (no main session).
    scene.sub_edit("a", "s-ext", sub1, "f.txt", "sub1 work\n");
    scene.sub_edit("a", "s-ext", sub2, "g.txt", "sub2 work\n");

    let agents = &scene.state("a")["session"]["agents"];
    assert!(!agents["sub1"]["ended"].as_bool().unwrap_or(false));
    assert!(!agents["sub2"]["ended"].as_bool().unwrap_or(false));

    // sub1 stops while sub2 is alive -> sub1 is Helper, marks `ended: true` in registry.
    assert!(scene.sub_stop("a", "s-ext", sub1, false).is_null());
    let agents = &scene.state("a")["session"]["agents"];
    assert_eq!(agents["sub1"]["ended"], true, "{agents}");

    // Now sub2 is the sole live agent in `session.agents` -> becomes Lead and lands!
    let mut stop2 = common::base(&scene.dir("a"), "s-ext", "SubagentStop");
    stop2["stop_hook_active"] = json!(false);
    stop2["background_tasks"] = json!([]);
    assert!(scene.hook(&scene.sent_by(stop2, sub2)).is_null());
    scene.settle();
    assert_eq!(
        scene.on_main("g.txt").as_deref(),
        Some("sub2 work\n"),
        "sole surviving subagent must be recognized as Lead from session.agents"
    );
}

#[test]
fn forget_agent_removes_registry_data_but_preserves_history_and_addresses() {
    let mut st = aigit_agent::core::state::DirState::fresh("/w");
    st.register_agent("p", None, true, false, 10);
    st.register_agent("c", Some("p"), false, false, 20);
    st.wrote("p", &["a.rs".into()]);
    st.note_seen("p", "h1", &["a.rs".into()]);
    st.set_last_files("p", vec!["a.rs".into()]);
    st.session.agent_heads.insert("p".into(), "h1".into());
    st.queue_unattached_note("p", "note for p".into());
    st.put(
        aigit_agent::core::delivery::note::Note::new(
            aigit_agent::core::delivery::note::TELL,
            "t1",
            true,
            vec!["a.rs".into()],
            "fix a".into(),
        ),
        false,
    );

    st.forget_agent("p");
    assert!(st.session.agents.entry("p").is_none());
    assert_eq!(st.session.agents.entry("c").unwrap().parent, "p");
    assert_eq!(
        st.session.writers.get("a.rs").map(String::as_str),
        Some("p")
    );
    assert!(!st.session.seen.contains_key("p"));
    assert!(!st.session.last_files.contains_key("p"));
    assert!(!st.session.agent_heads.contains_key("p"));
    let t1 = st
        .note(aigit_agent::core::delivery::note::TELL, "t1")
        .unwrap();
    assert_eq!(
        t1.to,
        aigit_agent::core::delivery::note::RecipientSpec::Accessor
    );
    assert!(
        st.inbox
            .notes
            .iter()
            .any(|w| w.text == "note for p" && w.to.matches("p") && !w.finished()),
        "forgetting registry metadata must preserve the note address"
    );
}

#[test]
fn where_dir_resolves_more_than_8_write_paths_and_multi_repo_in_one_pass() {
    let scene = Scene::new("where-over-8", &["a", "b"]);
    // 1. Outside-repo session writes 8 outside files + 9th file in main checkout -> detected!
    let mut paths = Vec::new();
    for i in 0..8 {
        let p = scene.root.join(format!("outside-{i}.txt"));
        fs::write(&p, "x").unwrap();
        paths.push(p);
    }
    let main_f = scene.repo.join("f.txt");
    fs::write(&main_f, "main touched\n").unwrap();
    paths.push(main_f);

    let patch: String = paths
        .iter()
        .map(|p| format!("*** Update File: {}\n@@\n-x\n+y\n", p.display()))
        .collect();
    let out = scene.host_hook(
        "dsh",
        "tools/post-execute",
        &json!({
            "hook": "tools/post-execute",
            "session_id": "s-out",
            "cwd": scene.root,
            "tool_name": "apply_patch",
            "tool_input": {"input": patch},
            "tool_result": {"is_error": false}
        }),
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("主检出"),
        "single-pass where_dir must detect 9th path in main checkout without 8-path cap: {stdout}"
    );

    // 2. Two repos: session in repo1/a writes repo1/b (Visitor) + repo2 main checkout -> warned!
    let scene2 = Scene::new("where-repo2", &["x"]);
    let b_file = scene.write("b", "f.txt", "visitor edit\n");
    let repo2_main = scene2.repo.join("f.txt");
    fs::write(&repo2_main, "repo2 main edit\n").unwrap();
    let patch2 = format!(
        "*** Update File: {}\n@@\n-one\n+visitor edit\n*** Update File: {}\n@@\n-one\n+repo2 main edit\n",
        b_file.display(),
        repo2_main.display()
    );
    let out2 = scene.host_hook(
        "dsh",
        "tools/post-execute",
        &json!({
            "hook": "tools/post-execute",
            "session_id": "sa",
            "cwd": scene.dir("a"),
            "tool_name": "apply_patch",
            "tool_input": {"input": patch2},
            "tool_result": {"is_error": false}
        }),
    );
    let stdout2 = String::from_utf8_lossy(&out2.stdout);
    assert!(
        stdout2.contains("主检出"),
        "single-pass where_dir must warn on second repo's main checkout: {stdout2}"
    );
}

#[test]
fn agy_visitor_main_checkout_warning_defers_to_origin_worktree() {
    for (actor, root) in [
        ("c-main", "c-main"),
        ("c-sub", "c-main"),
        ("c-sub", "other"),
    ] {
        check_visitor_warning(actor, root);
    }
}

fn check_visitor_warning(actor: &str, root: &str) {
    let scene = Scene::new("agy-visitor-main", &["a", "b"]);
    let dir_a = scene.dir("a");

    // Start agy session in worktree `a`.
    let start = json!({
        "hookEventName": "SessionStart",
        "conversationId": "c-main",
        "rootConversationId": "c-main",
        "cwd": dir_a,
    });
    assert!(
        scene
            .host_hook("agy", "SessionStart", &start)
            .status
            .success()
    );

    // agy PostToolUse from cwd=`a` writes BOTH to worktree `b` (Target::Visitor)
    // AND to main checkout (`main_warnings` non-empty). PostToolUse cannot carry Context.
    let b_file = scene.write("b", "f.txt", "visitor edit b\n");
    let main_file = scene.repo.join("oops-main.txt");
    fs::write(&main_file, "oops\n").unwrap();
    let post = json!({
        "hookEventName": "PostToolUse",
        "conversationId": actor,
        "rootConversationId": root,
        "cwd": dir_a,
        "toolCall": {
            "id": "p1",
            "name": "multi_edit_file",
            "args": {"Edits": [{"Path": b_file}, {"Path": main_file}]}
        },
        "toolResult": {}
    });
    assert!(
        scene
            .host_hook("agy", "PostToolUse", &post)
            .status
            .success()
    );

    // Warning must be queued in `a`'s `inbox.notes` (not dropped!) and delivered on PreInvocation.
    let queued = |dir| {
        scene.state(dir)["inbox"]["notes"]
            .to_string()
            .contains("oops-main.txt")
    };
    assert!(!queued("b"));
    assert_eq!(queued("a"), root == "c-main", "{actor}/{root}");
    if root != "c-main" {
        return;
    }
    let pre = json!({
        "hookEventName": "PreInvocation",
        "conversationId": actor,
        "rootConversationId": root,
        "cwd": dir_a,
        "invocationNum": 1
    });
    let out = scene.host_hook("agy", "PreInvocation", &pre);
    assert!(out.status.success(), "{out:?}");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("oops-main.txt") && stdout.contains("主检出"),
        "agy visitor main-checkout warning must defer into origin dir and deliver at PreInvocation: {stdout}"
    );
}

#[test]
fn unknown_lineage_is_cached_and_dsh_missing_depth_uses_main_parent() {
    let scene = Scene::new("lineage-cache-dsh", &["a", "b"]);
    let dir_a = scene.dir("a");
    let dir_b = scene.dir("b");
    assert!(
        scene
            .host_hook(
                "agy",
                "SessionStart",
                &json!({"cwd":dir_a,"conversationId":"root-conv","hookEventName":"SessionStart"})
            )
            .status
            .success()
    );

    // 1. agy subagent whose transcript does not exist on disk caches `lineage_unknown: true`
    //    with `parent: ""` on its first hook.
    let agy_sub = json!({
        "hookEventName": "PostToolUse",
        "conversationId": "sub-missing-transcript",
        "rootConversationId": "root-conv",
        "cwd": dir_a,
        "error": "",
        "result": "ok",
        "toolCall": {"id": "r1", "name": "read_file", "args": {"Path": dir_a.join("f.txt")}}
    });
    assert!(
        scene
            .host_hook("agy", "PostToolUse", &agy_sub)
            .status
            .success()
    );
    let entry = &scene.state("a")["session"]["agents"]["sub-missing-transcript"];
    assert_eq!(entry["parent"], "", "{entry}");
    assert_eq!(entry["lineage_unknown"], true, "{entry}");

    // 2. dsh subagent without `delegationDepth` (and no parent) registers `parent: ""` (MAIN),
    //    NOT the main session id.
    assert!(
        scene
            .host_hook(
                "dsh",
                "agent/created",
                &json!({"cwd": dir_b, "session_id": "root-conv"})
            )
            .status
            .success()
    );
    let dsh_sub = json!({
        "cwd": dir_b,
        "session_id": "root-conv",
        "subagent": {"id": "dsh-sub-1"},
        "tool_name": "read_file",
        "tool_input": {"path": PathBuf::from(&dir_b).join("f.txt")},
        "tool_result": {"is_error": false}
    });
    let out = scene.host_hook("dsh", "tools/post-execute", &dsh_sub);
    assert!(out.status.success(), "{out:?}");
    let dsh_entry = &scene.state("b")["session"]["agents"]["dsh-sub-1"];
    assert_eq!(
        dsh_entry["parent"], "",
        "dsh missing delegationDepth must set parent to MAIN (\"\"), not session id: {dsh_entry}"
    );
    let _ = Value::Null;
}
