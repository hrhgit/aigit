//! Replay tests for Phase 1 normalized host facts, reply capabilities,
//! lock-free deferred lineage, four-host rendering/decision parity, and
//! fictional in-memory fifth-host forward driving.

use crate::common;

use aigit_agent::contract::{
    CONTRACT_VERSION, HookEvent, HookInput, Host, HostCapabilities, Moment, NoResolvers, Reply,
    ReplyCapabilities, Subagent, Tool, ToolHoldSpec, TurnEnd, TurnOutcome, WakeWitness,
};
use aigit_agent::core;
use aigit_host_claude::Claude;
use common::replay::decide;
use common::{Scene, kernel_holds, tell, undelivered, wait_caught_up};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

struct ToggleDenyHost {
    can_deny: bool,
}

impl Host for ToggleDenyHost {
    fn name(&self) -> &'static str {
        "toggle-deny"
    }

    fn parse_fields(
        &self,
        _hook: Option<&str>,
        _payload: &Value,
    ) -> Result<Option<HookEvent>, String> {
        Ok(None)
    }

    fn before_tool_spec(&self) -> ToolHoldSpec {
        ToolHoldSpec {
            foreground_tools: &["patch_overwrite"],
            background_tools: &[],
            background_bool_keys: &[],
            whole_file_write_tools: &["patch_overwrite"],
        }
    }

    fn capabilities(&self) -> HostCapabilities {
        HostCapabilities {
            before_model: true,
            context_session_start: true,
            context_after_tool: true,
            ..HostCapabilities::default()
        }
    }

    fn can_reply(&self, event: &HookEvent, reply: &Reply) -> bool {
        match reply {
            Reply::Nothing => true,
            Reply::Rewrite { .. } => false,
            Reply::Context { .. } => self.capabilities().can_context(&event.moment),
            Reply::Deny { .. } => self.can_deny && event.moment == Moment::BeforeTool,
            Reply::Continue { .. } => {
                event.moment == Moment::TurnEnd
                    && event.turn_end.as_ref().is_some_and(|t| t.can_continue)
            }
        }
    }

    fn body(&self, _event: &HookEvent, _reply: &Reply) -> Option<Value> {
        None
    }
}

fn prepare_session(host: &dyn Host, root: &std::path::Path, session: &str, read: bool) {
    for name in ["SessionStart", "PostToolUse"] {
        let mut event = Claude.parse(Some(name), &json!({
            "hook_event_name":name, "cwd":root, "session_id":session,
            "source":"startup", "tool_response":{"success":true}, "tool_name":"Read", "tool_input":{"file_path":root.join("f.txt")}
        })).unwrap().unwrap();
        event.host = host.name().into();
        decide(host, &event);
        if !read {
            break;
        }
    }
}

fn tool_event(host: &str, moment: Moment, cwd: PathBuf, session: &str, tool: Tool) -> HookEvent {
    HookEvent {
        host: host.into(),
        moment,
        hook_name: "tool".into(),
        session: Some(session.into()),
        subagent: None,
        cwd: Some(cwd),
        tool: Some(tool),
        prompt: None,
        turn_end: None,
        raw: Value::Null,
    }
}

fn patch_tool(path: PathBuf, after: bool) -> Tool {
    Tool {
        name: "patch_overwrite".into(),
        id: Some("call-1".into()),
        writes: Some(vec![path.clone()]),
        whole_file_writes: vec![path],
        reads: vec![],
        read_ranges: vec![],
        looks: vec![],
        command: None,
        ok: after.then_some(true),
        background: Some(false),
        task_id: None,
    }
}

fn fifth_input(
    moment: Moment,
    cwd: PathBuf,
    session: &str,
    replies: ReplyCapabilities,
    before_model: bool,
) -> HookInput {
    HookInput {
        diagnostics: Vec::new(),
        failed_cargo_packages: Vec::new(),
        version: CONTRACT_VERSION,
        event: HookEvent {
            host: "mock-fifth".into(),
            moment,
            hook_name: "mock".into(),
            session: Some(session.into()),
            subagent: None,
            cwd: Some(cwd),
            tool: None,
            prompt: None,
            turn_end: None,
            raw: Value::Null,
        },
        session_source: None,
        replies,
        before_model,
        foreground_hold: false,
        background_cwd_unknown: false,
        command_origin: None,
        wake_witness: WakeWitness::Keep,
    }
}

#[test]
fn before_tool_respects_deny_capability_and_keeps_hold_when_deny_unavailable() {
    let scene_ctrl = Scene::new("ctrl-can-deny", &["a", "b"]);
    let a_ctrl = scene_ctrl.dir("a");
    let ctrl_host = ToggleDenyHost { can_deny: true };
    prepare_session(&ctrl_host, &a_ctrl, "sa", true);
    scene_ctrl.edit("b", "sb", "f.txt", "one\npeer change\nthree\n");
    assert!(scene_ctrl.stop("b", "sb", Some(0), false).is_null());
    wait_caught_up(&scene_ctrl, "a", "f.txt", "one\npeer change\nthree\n");

    let ctrl_ev = tool_event(
        "toggle-deny",
        Moment::BeforeTool,
        a_ctrl.clone(),
        "sa",
        patch_tool(a_ctrl.join("f.txt"), false),
    );
    let ctrl_reply = decide(&ctrl_host, &ctrl_ev);
    assert!(
        matches!(ctrl_reply, Reply::Deny { ref reason } if reason.contains("f.txt")),
        "control with can_deny=true must deny: {ctrl_reply:?}"
    );
    assert!(
        !kernel_holds(&scene_ctrl, "a"),
        "denied BeforeTool must not acquire foreground hold"
    );

    let scene = Scene::new("fail-no-deny", &["a", "b"]);
    let a = scene.dir("a");
    let no_deny_host = ToggleDenyHost { can_deny: false };
    prepare_session(&no_deny_host, &a, "sa", true);
    scene.edit("b", "sb", "f.txt", "one\npeer change 2\nthree\n");
    assert!(scene.stop("b", "sb", Some(0), false).is_null());
    wait_caught_up(&scene, "a", "f.txt", "one\npeer change 2\nthree\n");

    let pre_ev = tool_event(
        "toggle-deny",
        Moment::BeforeTool,
        a.clone(),
        "sa",
        patch_tool(a.join("f.txt"), false),
    );
    assert_eq!(decide(&no_deny_host, &pre_ev), Reply::Nothing);
    assert!(
        kernel_holds(&scene, "a"),
        "un-denied foreground tool must still acquire kernel hold"
    );

    scene.write("a", "f.txt", "one\nstale overwrite\nthree\n");
    let post_ev = tool_event(
        "toggle-deny",
        Moment::AfterTool,
        a.clone(),
        "sa",
        patch_tool(a.join("f.txt"), true),
    );
    let post_reply = decide(&no_deny_host, &post_ev);
    assert!(
        matches!(post_reply, Reply::Context { ref text } if text.contains("f.txt")),
        "unread caught-up must remain deliverable at AfterTool: {post_reply:?}"
    );
    assert!(!kernel_holds(&scene, "a"));
}

struct BarrierLineageHost {
    calls: Arc<AtomicUsize>,
    entered: mpsc::Sender<()>,
    release: std::sync::Mutex<Option<mpsc::Receiver<()>>>,
}

impl Host for BarrierLineageHost {
    fn name(&self) -> &'static str {
        "slow-lineage"
    }

    fn parse_fields(
        &self,
        _hook: Option<&str>,
        _payload: &Value,
    ) -> Result<Option<HookEvent>, String> {
        Ok(None)
    }

    fn resolve_lineage(&self, _event: &HookEvent) -> Option<(Option<String>, bool)> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let _ = self.entered.send(());
        if let Some(rx) = self.release.lock().unwrap().take() {
            let _ = rx.recv_timeout(Duration::from_secs(5));
        }
        Some((None, true))
    }

    fn capabilities(&self) -> HostCapabilities {
        HostCapabilities {
            before_model: true,
            context_after_tool: true,
            ..HostCapabilities::default()
        }
    }

    fn body(&self, _event: &HookEvent, _reply: &Reply) -> Option<Value> {
        None
    }
}

#[test]
fn deferred_lineage_runs_outside_directory_lock_and_is_cached() {
    let scene = Scene::new("deferred-lineage-lockfree", &["a"]);
    let a = scene.dir("a");

    let calls = Arc::new(AtomicUsize::new(0));
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let host = BarrierLineageHost {
        calls: Arc::clone(&calls),
        entered: entered_tx,
        release: std::sync::Mutex::new(Some(release_rx)),
    };

    prepare_session(&host, &a, "sess-1", false);
    let sub_ev = HookEvent {
        host: "slow-lineage".into(),
        moment: Moment::AfterTool,
        hook_name: "PostToolUse".into(),
        session: Some("sess-1".into()),
        subagent: Some(Subagent {
            id: Some("sub-1".into()),
            kind: Some("worker".into()),
            parent: None,
            parent_is_root: false,
            moment: None,
        }),
        cwd: Some(a.clone()),
        tool: Some(Tool {
            name: "read".into(),
            id: Some("r1".into()),
            writes: Some(vec![]),
            whole_file_writes: vec![],
            reads: vec![],
            read_ranges: vec![],
            looks: vec![],
            command: None,
            ok: Some(true),
            background: Some(false),
            task_id: None,
        }),
        prompt: None,
        turn_end: None,
        raw: Value::Null,
    };

    let root_str = scene.git(&a, &["rev-parse", "--show-toplevel"]);
    let lock_path = scene
        .data()
        .join("agent/dirs")
        .join(format!("{}.lock", core::state::key(&root_str)));

    std::thread::scope(|s| {
        let h = s.spawn(|| decide(&host, &sub_ev));
        entered_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("resolve_lineage must be called on first subagent hook");

        let started = Instant::now();
        let probe = aigit_plugin_kit::fsutil::try_lock_exclusive_checked(&lock_path)
            .expect("probe dir lock");
        assert!(
            probe.is_some(),
            "directory lock must be released during deferred resolve_lineage (elapsed={:?})",
            started.elapsed()
        );
        drop(probe);

        let _ = release_tx.send(());
        assert_eq!(h.join().unwrap(), Reply::Nothing);
    });

    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(decide(&host, &sub_ev), Reply::Nothing);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[test]
fn session_source_ignores_blank_strings() {
    let ev = Claude
        .parse(
            Some("SessionStart"),
            &json!({
                "hook_event_name": "SessionStart",
                "session_id": "s1",
                "source": "   "
            }),
        )
        .unwrap()
        .unwrap();
    assert_eq!(ev.session_source(), None);
    assert_eq!(Claude.normalize(&ev).session_source, None);
}

fn fifth_tool(name: &str, id: &str, writes: Option<Vec<PathBuf>>, ok: Option<bool>) -> Tool {
    Tool {
        name: name.into(),
        id: Some(id.into()),
        writes,
        whole_file_writes: vec![],
        reads: vec![],
        read_ranges: vec![],
        looks: vec![],
        command: (name == "fifth_shell").then(|| "echo hi".into()),
        ok,
        background: Some(false),
        task_id: None,
    }
}

#[test]
fn fictional_fifth_host_drives_session_holds_and_before_model_reclaim() {
    let scene = Scene::new("fifth-host-holds", &["a"]);
    let a = scene.dir("a");

    let mut start_silent = fifth_input(
        Moment::SessionStart,
        a.clone(),
        "fifth-s1",
        ReplyCapabilities::default(),
        false,
    );
    start_silent.session_source = Some("startup".into());
    start_silent.wake_witness = WakeWitness::Address {
        address: "pipe://fifth/s1".into(),
    };
    assert_eq!(
        common::replay::input(&start_silent, &NoResolvers),
        Reply::Nothing
    );
    assert_eq!(scene.state("a")["session"]["host"], "mock-fifth");
    assert_eq!(scene.state("a")["session"]["wake_to"], "pipe://fifth/s1");
    assert!(scene.state("a")["session"]["reminded"].is_null());

    let start_loud = fifth_input(
        Moment::SessionStart,
        a.clone(),
        "fifth-s1",
        ReplyCapabilities {
            context: true,
            ..ReplyCapabilities::default()
        },
        false,
    );
    assert!(matches!(
        common::replay::input(&start_loud, &NoResolvers),
        Reply::Context { .. }
    ));
    assert_eq!(scene.state("a")["session"]["wake_to"], "pipe://fifth/s1");

    // Unidentified foreground hold on before_model=false is reclaimed by M-06
    // on an unrelated AfterTool, while an identified foreground hold stays
    // isolated from unrelated AfterTool and drains cleanly at TurnEnd.
    let deny_caps = ReplyCapabilities {
        deny: true,
        ..ReplyCapabilities::default()
    };
    for id in [None, Some("fg-ident")] {
        let mut pre = fifth_input(Moment::BeforeTool, a.clone(), "fifth-s1", deny_caps, false);
        pre.foreground_hold = true;
        let mut tool = fifth_tool("fifth_shell", id.unwrap_or(""), None, None);
        tool.id = id.map(str::to_string);
        pre.event.tool = Some(tool);
        assert_eq!(common::replay::input(&pre, &NoResolvers), Reply::Nothing);
    }
    assert_eq!(
        scene.state("a")["session"]["holds"]
            .as_array()
            .unwrap()
            .len(),
        2
    );

    let mut after = fifth_input(
        Moment::AfterTool,
        a.clone(),
        "fifth-s1",
        ReplyCapabilities::default(),
        false,
    );
    let mut read_tool = fifth_tool("fifth_read", "r-other", Some(vec![]), Some(true));
    read_tool.reads = vec![a.join("f.txt")];
    read_tool.looks = vec![a.join("f.txt")];
    after.event.tool = Some(read_tool);
    assert_eq!(common::replay::input(&after, &NoResolvers), Reply::Nothing);
    let st = scene.state("a");
    let remaining: Vec<_> = st["session"]["holds"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|h| h["kind"]["tool_id"].as_str())
        .collect();
    assert_eq!(remaining, vec!["fg-ident"]);

    let mut end = fifth_input(
        Moment::TurnEnd,
        a,
        "fifth-s1",
        ReplyCapabilities::default(),
        false,
    );
    end.event.turn_end = Some(TurnEnd {
        outcome: TurnOutcome::Normal,
        background: None,
        can_continue: true,
        reply: None,
        continued: false,
    });
    assert_eq!(common::replay::input(&end, &NoResolvers), Reply::Nothing);
    assert!(!kernel_holds(&scene, "a"));
}

#[test]
fn fictional_fifth_host_defers_after_tool_note_to_before_model() {
    let scene = Scene::new("fifth-host-defer", &["a"]);
    let a = scene.dir("a");
    let ctx_caps = ReplyCapabilities {
        context: true,
        ..ReplyCapabilities::default()
    };
    common::replay::input(
        &fifth_input(Moment::SessionStart, a.clone(), "fifth-s1", ctx_caps, true),
        &NoResolvers,
    );

    tell(
        &scene,
        "a",
        &[
            "--key",
            "fifth-note",
            "--path",
            "f.txt",
            "--to-responsible",
            "--text",
            "aigit-test：检查 f.txt",
        ],
    );
    scene.write("a", "f.txt", "one\nfrom mock-fifth\nthree\n");
    let mut after_edit = fifth_input(
        Moment::AfterTool,
        a.clone(),
        "fifth-s1",
        ReplyCapabilities::default(),
        true,
    );
    after_edit.event.tool = Some(fifth_tool(
        "fifth_edit",
        "e1",
        Some(vec![a.join("f.txt")]),
        Some(true),
    ));
    assert_eq!(
        common::replay::input(&after_edit, &NoResolvers),
        Reply::Nothing
    );

    let before_model = fifth_input(Moment::BeforeModel, a, "fifth-s1", ctx_caps, true);
    let bm_reply = common::replay::input(&before_model, &NoResolvers);
    assert!(
        matches!(bm_reply, Reply::Context { ref text } if text.contains("检查 f.txt")),
        "deferred note must surface at BeforeModel: {bm_reply:?}"
    );
    assert!(undelivered(&scene, "a").is_empty());
}

#[test]
fn fictional_fifth_host_gates_turn_end_continue_by_capability() {
    let scene = Scene::new("fifth-host-turn-end", &["a"]);
    let a = scene.dir("a");
    let ctx_caps = ReplyCapabilities {
        context: true,
        ..ReplyCapabilities::default()
    };
    common::replay::input(
        &fifth_input(Moment::SessionStart, a.clone(), "fifth-s1", ctx_caps, true),
        &NoResolvers,
    );
    scene.write("a", "f.txt", "one\nfrom mock-fifth\nthree\n");
    let mut after_edit = fifth_input(
        Moment::AfterTool,
        a.clone(),
        "fifth-s1",
        ReplyCapabilities::default(),
        true,
    );
    after_edit.event.tool = Some(fifth_tool(
        "fifth_edit",
        "e1",
        Some(vec![a.join("f.txt")]),
        Some(true),
    ));
    assert_eq!(
        common::replay::input(&after_edit, &NoResolvers),
        Reply::Nothing
    );

    tell(
        &scene,
        "a",
        &[
            "--key",
            "fifth-todo",
            "--todo",
            "--to-responsible",
            "--text",
            "aigit-test：待办",
        ],
    );
    let mut stop_no_cont = fifth_input(
        Moment::TurnEnd,
        a.clone(),
        "fifth-s1",
        ReplyCapabilities::default(),
        true,
    );
    stop_no_cont.event.turn_end = Some(TurnEnd {
        outcome: TurnOutcome::Normal,
        background: Some(false),
        can_continue: false,
        reply: None,
        continued: false,
    });
    assert_eq!(
        common::replay::input(&stop_no_cont, &NoResolvers),
        Reply::Nothing
    );

    let mut stop_cont = fifth_input(
        Moment::TurnEnd,
        a,
        "fifth-s1",
        ReplyCapabilities {
            continue_turn: true,
            ..ReplyCapabilities::default()
        },
        true,
    );
    stop_cont.event.turn_end = Some(TurnEnd {
        outcome: TurnOutcome::Normal,
        background: Some(false),
        can_continue: true,
        reply: None,
        continued: false,
    });
    let cont_reply = common::replay::input(&stop_cont, &NoResolvers);
    assert!(
        matches!(cont_reply, Reply::Continue { ref reason } if reason.contains("待办")),
        "TurnEnd with continue capability must hand over todo: {cont_reply:?}"
    );
    scene.settle();
    assert_eq!(
        scene.on_main("f.txt").as_deref(),
        Some("one\nfrom mock-fifth\nthree\n")
    );
}
