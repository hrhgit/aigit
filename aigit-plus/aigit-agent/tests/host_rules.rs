//! Shared four-host rules (`#08`), host timeout parity (`#07`), and generated
//! `hosts/dsh/lib/` consistency checks.

use aigit_agent::contract::{
    Host, Moment, Output, Reply, SubagentMoment, TurnDisposition, TurnOutcome,
};
use aigit_host_agy::Agy;
use aigit_host_claude::Claude;
use aigit_host_codex::Codex;
use aigit_host_dsh::Dsh;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

#[test]
fn codex_subagent_stop_matches_claude_normal_outcome_and_disposition() {
    let payload = json!({
        "hook_event_name": "SubagentStop",
        "session_id": "sess-root",
        "agent_id": "sub-1",
        "agent_type": "worker",
        "background_tasks": [],
        "stop_hook_active": false
    });
    let claude_ev = Claude
        .parse(Some("SubagentStop"), &payload)
        .unwrap()
        .unwrap();
    let codex_ev = Codex
        .parse(Some("SubagentStop"), &payload)
        .unwrap()
        .unwrap();

    assert_eq!(claude_ev.turn_end, codex_ev.turn_end);
    let te = codex_ev.turn_end.as_ref().unwrap();
    assert_eq!(te.outcome, TurnOutcome::Normal);
    assert_eq!(te.background, Some(false));
    assert_eq!(te.disposition(), TurnDisposition::Complete);
    assert!(te.can_continue);
    assert!(codex_ev.is_subagent_end());

    // Failed Codex SubagentStop is Failed, still ends the subagent when no background work.
    let failed = Codex
        .parse(
            Some("SubagentStop"),
            &json!({
                "hook_event_name": "SubagentStop",
                "session_id": "sess-root",
                "agent_id": "sub-2",
                "error": "tool crashed"
            }),
        )
        .unwrap()
        .unwrap();
    assert_eq!(
        failed.turn_end.as_ref().unwrap().outcome,
        TurnOutcome::Failed
    );
    assert!(failed.is_subagent_end());
}

#[test]
fn agy_subagent_stop_marks_end_unless_fully_idle_is_false() {
    let agy_failed_no_idle = Agy
        .parse(
            Some("Stop"),
            &json!({
                "hookEventName": "Stop",
                "conversationId": "sub-agy-1",
                "rootConversationId": "root-agy",
                "error": "rate limit"
            }),
        )
        .unwrap()
        .unwrap();
    assert!(agy_failed_no_idle.is_subagent_end());
    assert_eq!(
        agy_failed_no_idle.subagent.as_ref().unwrap().moment,
        Some(SubagentMoment::End)
    );

    let agy_missing_idle = Agy
        .parse(
            Some("Stop"),
            &json!({
                "hookEventName": "Stop",
                "conversationId": "sub-agy-2",
                "rootConversationId": "root-agy",
                "terminationReason": "NO_TOOL_CALL"
            }),
        )
        .unwrap()
        .unwrap();
    assert!(agy_missing_idle.is_subagent_end());

    let agy_waiting_bg = Agy
        .parse(
            Some("Stop"),
            &json!({
                "hookEventName": "Stop",
                "conversationId": "sub-agy-3",
                "rootConversationId": "root-agy",
                "terminationReason": "NO_TOOL_CALL",
                "fullyIdle": false
            }),
        )
        .unwrap()
        .unwrap();
    assert!(!agy_waiting_bg.is_subagent_end());
    assert_eq!(agy_waiting_bg.subagent.as_ref().unwrap().moment, None);
}

#[test]
fn claude_codex_and_dsh_subagent_end_follows_background_not_true() {
    let claude_bg = Claude
        .parse(
            Some("SubagentStop"),
            &json!({
                "hook_event_name": "SubagentStop",
                "session_id": "s1",
                "agent_id": "sub-c1",
                "background_tasks": [{"id": "t1"}]
            }),
        )
        .unwrap()
        .unwrap();
    assert!(!claude_bg.is_subagent_end());

    let codex_bg = Codex
        .parse(
            Some("SubagentStop"),
            &json!({
                "hook_event_name": "SubagentStop",
                "session_id": "s1",
                "agent_id": "sub-x1",
                "active_jobs": 1
            }),
        )
        .unwrap()
        .unwrap();
    assert!(!codex_bg.is_subagent_end());

    let dsh_bg = Dsh
        .parse(
            Some("turn-end"),
            &json!({
                "hook": "turn-end",
                "dsh_event": "agent/turn-stopping",
                "session_id": "sub-d1",
                "stop_reason": "completed",
                "active_jobs": 1,
                "active_subagents": 0,
                "subagent": {"id": "sub-d1", "parent_is_root": true}
            }),
        )
        .unwrap()
        .unwrap();
    assert!(!dsh_bg.is_subagent_end());

    let dsh_unknown_reason = Dsh
        .parse(
            Some("turn-end"),
            &json!({
                "hook": "turn-end",
                "dsh_event": "turn/end",
                "session_id": "sub-d2",
                "stop_reason": "unknown",
                "subagent": {"id": "sub-d2", "parent_is_root": true}
            }),
        )
        .unwrap()
        .unwrap();
    assert_eq!(
        dsh_unknown_reason.turn_end.as_ref().unwrap().outcome,
        TurnOutcome::Unknown
    );
    assert!(dsh_unknown_reason.is_subagent_end());
}

#[test]
fn all_four_hosts_trim_whitespace_session_and_cwd_fields() {
    let claude_ev = Claude
        .parse(
            Some("SessionStart"),
            &json!({
                "hook_event_name": "SessionStart",
                "session_id": "   ",
                "cwd": "\t \n"
            }),
        )
        .unwrap()
        .unwrap();
    assert_eq!(claude_ev.session, None);
    assert_eq!(claude_ev.cwd, None);

    let codex_ev = Codex
        .parse(
            Some("SessionStart"),
            &json!({
                "hook_event_name": "SessionStart",
                "session_id": "  s-trim  ",
                "cwd": "   "
            }),
        )
        .unwrap()
        .unwrap();
    assert_eq!(codex_ev.session.as_deref(), Some("s-trim"));
    assert_eq!(codex_ev.cwd, None);

    let agy_ev = Agy
        .parse(
            Some("SessionStart"),
            &json!({
                "hookEventName": "SessionStart",
                "conversationId": "   ",
                "cwd": "  ",
                "workspacePaths": ["  ", " /work/agy "]
            }),
        )
        .unwrap()
        .unwrap();
    assert_eq!(agy_ev.session, None);
    assert_eq!(agy_ev.cwd.as_deref(), Some(Path::new("/work/agy")));

    let dsh_ev = Dsh
        .parse(
            Some("session-start"),
            &json!({
                "hook": "session-start",
                "session_id": " \t ",
                "cwd": "  /work/dsh  "
            }),
        )
        .unwrap()
        .unwrap();
    assert_eq!(dsh_ev.session, None);
    assert_eq!(dsh_ev.cwd.as_deref(), Some(Path::new("/work/dsh")));
}

#[test]
fn all_four_hosts_suppress_blank_replies_and_task_update_context() {
    let claude_ev = Claude
        .parse(
            Some("SessionStart"),
            &json!({"hook_event_name": "SessionStart"}),
        )
        .unwrap()
        .unwrap();
    let codex_ev = Codex
        .parse(
            Some("SessionStart"),
            &json!({"hook_event_name": "SessionStart"}),
        )
        .unwrap()
        .unwrap();
    let agy_ev = Agy
        .parse(
            Some("SessionStart"),
            &json!({"hookEventName": "SessionStart"}),
        )
        .unwrap()
        .unwrap();
    let dsh_ev = Dsh
        .parse(Some("session-start"), &json!({"hook": "session-start"}))
        .unwrap()
        .unwrap();

    let blank_ctx = Reply::Context {
        text: "  \n\t ".into(),
    };
    let blank_cont = Reply::Continue {
        reason: "   ".into(),
    };

    assert_eq!(Claude.render(&claude_ev, &blank_ctx), Output::quiet());
    assert_eq!(Codex.render(&codex_ev, &blank_ctx), Output::quiet());
    assert_eq!(Dsh.render(&dsh_ev, &blank_ctx), Output::quiet());
    assert_eq!(Agy.render(&agy_ev, &blank_ctx), Output::json(&json!({})));

    let agy_stop = Agy
        .parse(Some("Stop"), &json!({"hookEventName": "Stop"}))
        .unwrap()
        .unwrap();
    let claude_stop = Claude
        .parse(Some("Stop"), &json!({"hook_event_name": "Stop"}))
        .unwrap()
        .unwrap();
    let codex_stop = Codex
        .parse(Some("Stop"), &json!({"hook_event_name": "Stop"}))
        .unwrap()
        .unwrap();
    let dsh_stop = Dsh
        .parse(
            Some("turn-end"),
            &json!({"hook": "turn-end", "dsh_event": "agent/turn-stopping"}),
        )
        .unwrap()
        .unwrap();

    assert_eq!(Claude.render(&claude_stop, &blank_cont), Output::quiet());
    assert_eq!(Codex.render(&codex_stop, &blank_cont), Output::quiet());
    assert_eq!(Dsh.render(&dsh_stop, &blank_cont), Output::quiet());
    assert_eq!(Agy.render(&agy_stop, &blank_cont), Output::json(&json!({})));

    assert!(!Agy.capabilities().can_context(&Moment::TaskUpdate {
        task_id: None,
        state: aigit_agent::contract::TaskState::Finished,
    }));
}

#[test]
fn codex_and_agy_failed_background_post_tool_clears_background() {
    let failed_codex = Codex
        .parse(
            Some("PostToolUse"),
            &json!({
                "hook_event_name": "PostToolUse",
                "session_id": "s1",
                "cwd": "/tmp",
                "tool_name": "Bash",
                "tool_input": {"command": "sleep 10", "background": true},
                "tool_response": {"exit_code": 1, "is_error": true}
            }),
        )
        .unwrap()
        .unwrap()
        .tool
        .unwrap();
    assert_eq!(failed_codex.background, Some(false));
    assert_eq!(failed_codex.ok, Some(false));

    let failed_agy = Agy
        .parse(
            Some("PostToolUse"),
            &json!({
                "hookEventName": "PostToolUse",
                "conversationId": "c1",
                "rootConversationId": "c1",
                "cwd": "/tmp",
                "toolCall": {"name": "invoke_subagent", "args": {"TypeName": "research"}},
                "error": "quota exceeded"
            }),
        )
        .unwrap()
        .unwrap()
        .tool
        .unwrap();
    assert_eq!(failed_agy.background, Some(false));
    assert_eq!(failed_agy.ok, Some(false));
}

#[test]
fn all_four_host_bundles_use_unified_630s_turn_end_timeout() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("hosts");

    let agy: Value =
        serde_json::from_str(&fs::read_to_string(root.join("agy/hooks.json")).unwrap()).unwrap();
    assert_eq!(agy["aigit"]["Stop"][0]["timeout"], json!(630));

    let claude: Value =
        serde_json::from_str(&fs::read_to_string(root.join("claude/hooks/hooks.json")).unwrap())
            .unwrap();
    assert_eq!(
        claude["hooks"]["Stop"][0]["hooks"][0]["timeout"],
        json!(630)
    );
    assert_eq!(
        claude["hooks"]["SubagentStop"][0]["hooks"][0]["timeout"],
        json!(630)
    );

    let codex: Value =
        serde_json::from_str(&fs::read_to_string(root.join("codex/hooks/hooks.json")).unwrap())
            .unwrap();
    assert_eq!(codex["hooks"]["Stop"][0]["hooks"][0]["timeout"], json!(630));
    assert_eq!(
        codex["hooks"]["SubagentStop"][0]["hooks"][0]["timeout"],
        json!(630)
    );

    let spawn_ts = fs::read_to_string(root.join("dsh/src/spawn.ts")).unwrap();
    assert!(
        spawn_ts.contains("DEFAULT_TURN_END_TIMEOUT_MS = 630_000"),
        "hosts/dsh/src/spawn.ts must set DEFAULT_TURN_END_TIMEOUT_MS = 630_000"
    );
}

fn find_tsc(dsh_dir: &Path) -> Option<PathBuf> {
    let local = dsh_dir.join("node_modules/.bin/tsc");
    if local.is_file() {
        return Some(local);
    }
    aigit_plugin_kit::platform::on_path("tsc")
}

fn find_type_roots(dsh_dir: &Path, tsc_path: &Path) -> Option<PathBuf> {
    let local = dsh_dir.join("node_modules/@types");
    if local.join("node").is_dir() {
        return Some(local);
    }
    // Check sibling `@types` next to the resolved `tsc` executable (e.g. `.../node_modules/.bin/tsc`).
    for base in [tsc_path.to_path_buf()]
        .into_iter()
        .chain(fs::canonicalize(tsc_path).ok())
    {
        for ancestor in base.ancestors() {
            let candidate = ancestor.join("@types");
            if candidate.join("node").is_dir() {
                return Some(candidate);
            }
            let nm_candidate = ancestor.join("node_modules/@types");
            if nm_candidate.join("node").is_dir() {
                return Some(nm_candidate);
            }
        }
    }
    None
}

fn read_dir_tree(root: &Path) -> BTreeMap<String, Vec<u8>> {
    fn walk(base: &Path, dir: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            if path.is_dir() {
                walk(base, &path, out);
            } else {
                let rel = path
                    .strip_prefix(base)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/");
                out.insert(rel, fs::read(&path).unwrap());
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

#[test]
fn dsh_lib_matches_compiled_src() {
    let dsh_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("hosts/dsh");
    let Some(tsc) = find_tsc(&dsh_dir) else {
        eprintln!("skipping dsh_lib_matches_compiled_src: tsc not found on PATH");
        return;
    };

    static SEQ: AtomicU64 = AtomicU64::new(0);
    let out_dir = std::env::temp_dir().join(format!(
        "aigit-dsh-tsc-check-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = fs::remove_dir_all(&out_dir);
    fs::create_dir_all(&out_dir).unwrap();

    let mut cmd = Command::new(&tsc);
    cmd.args(["-p"])
        .arg(dsh_dir.join("tsconfig.json"))
        .args(["--outDir"])
        .arg(&out_dir);
    if let Some(roots) = find_type_roots(&dsh_dir, &tsc) {
        cmd.args(["--typeRoots"]).arg(roots);
    }
    let output = cmd.output().expect("run tsc");
    if !output.status.success() {
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        let _ = fs::remove_dir_all(&out_dir);
        if stdout.contains("TS2688") || stderr.contains("TS2688") {
            eprintln!(
                "skipping dsh_lib_matches_compiled_src: @types/node not available ({})",
                stdout.trim()
            );
            return;
        }
        panic!("tsc failed:\nstdout:\n{stdout}\nstderr:\n{stderr}");
    }

    let expected = read_dir_tree(&out_dir);
    let actual = read_dir_tree(&dsh_dir.join("lib"));
    let _ = fs::remove_dir_all(&out_dir);

    let expected_keys: Vec<&String> = expected.keys().collect();
    let actual_keys: Vec<&String> = actual.keys().collect();
    assert_eq!(
        actual_keys, expected_keys,
        "hosts/dsh/lib file list differs from tsc output; rebuild with `npm run build`"
    );
    for (rel, exp_bytes) in &expected {
        assert_eq!(
            actual.get(rel).unwrap(),
            exp_bytes,
            "hosts/dsh/lib/{rel} is out of date with hosts/dsh/src; rebuild with `npm run build`"
        );
    }
}
