use super::{
    CONTRACT_VERSION, HookEvent, HookInput, HookResolvers, Host, HostBinding, HostCapabilities,
    HostHookResolvers, Lineage, Moment, NoResolvers, Output, ReadRange, Reply, ReplyCapabilities,
    Subagent, SubagentMoment, TaskState, Tool, ToolHoldSpec, TurnDisposition, TurnEnd, TurnOutcome,
    WakeAdapter, WakeCall, WakeCapabilities, WakeOutcome, WakeRegistry, WakeWitness,
};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

fn bare_event(host: &str, moment: Moment) -> HookEvent {
    HookEvent {
        host: host.into(),
        moment,
        hook_name: String::new(),
        session: Some("sess-1".into()),
        subagent: None,
        cwd: None,
        tool: None,
        prompt: None,
        turn_end: None,
        raw: Value::Null,
    }
}

fn bare_tool(name: &str) -> Tool {
    Tool {
        name: name.into(),
        id: None,
        writes: None,
        whole_file_writes: vec![],
        reads: vec![],
        read_ranges: vec![],
        looks: vec![],
        command: None,
        ok: None,
        background: None,
        task_id: None,
    }
}

struct StubWakeAdapter;

impl WakeAdapter for StubWakeAdapter {
    fn wake_capabilities(&self) -> WakeCapabilities {
        WakeCapabilities::default()
    }

    fn wake(&self, _call: &WakeCall) -> WakeOutcome {
        WakeOutcome::Failed("stub".into())
    }
}

struct StubHost {
    wake_addr: Option<String>,
    body_calls: AtomicUsize,
}

impl StubHost {
    fn new(wake_addr: Option<&str>) -> Self {
        Self {
            wake_addr: wake_addr.map(str::to_string),
            body_calls: AtomicUsize::new(0),
        }
    }
}

impl Host for StubHost {
    fn name(&self) -> &'static str {
        "stub"
    }

    fn parse_fields(
        &self,
        hook: Option<&str>,
        payload: &Value,
    ) -> Result<Option<HookEvent>, String> {
        let name = hook.or_else(|| payload.get("hook_event_name").and_then(Value::as_str));
        if name == Some("Ignored") {
            return Ok(None);
        }
        let mut ev = bare_event("", Moment::SessionStart);
        ev.hook_name = name.unwrap_or("SessionStart").into();
        Ok(Some(ev))
    }

    fn resolve_lineage(&self, _event: &HookEvent) -> Option<(Option<String>, bool)> {
        Some((Some("parent-1".into()), true))
    }

    fn before_tool_spec(&self) -> ToolHoldSpec {
        ToolHoldSpec {
            foreground_tools: &["shell"],
            background_tools: &["bg_run"],
            background_bool_keys: &["bg"],
            whole_file_write_tools: &["write_all"],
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

    fn needs_wake_resolve(&self, _event: &HookEvent, prev: Option<&str>) -> bool {
        prev.is_none()
    }

    fn wake_address(&self, _event: &HookEvent) -> Option<String> {
        self.wake_addr.clone()
    }

    fn wake_address_with_prev(&self, _event: &HookEvent, prev: Option<&str>) -> Option<String> {
        prev.map(|p| format!("{p}:kept"))
            .or_else(|| self.wake_addr.clone())
    }

    fn body(&self, _event: &HookEvent, reply: &Reply) -> Option<Value> {
        self.body_calls.fetch_add(1, Ordering::SeqCst);
        match reply {
            Reply::Nothing | Reply::Rewrite { .. } => None,
            Reply::Context { text } => Some(json!({"ctx": text})),
            Reply::Deny { reason } => Some(json!({"deny": reason})),
            Reply::Continue { reason } => Some(json!({"cont": reason})),
        }
    }
}

#[test]
fn disposition_is_derived_from_orthogonal_outcome_and_background() {
    let cases = [
        (TurnOutcome::Normal, Some(false), TurnDisposition::Complete),
        (
            TurnOutcome::Normal,
            Some(true),
            TurnDisposition::WaitingBackground,
        ),
        (TurnOutcome::Normal, None, TurnDisposition::Unverified),
        (TurnOutcome::Failed, Some(false), TurnDisposition::Failed),
        (TurnOutcome::Failed, Some(true), TurnDisposition::Failed),
        (TurnOutcome::Failed, None, TurnDisposition::Failed),
        (
            TurnOutcome::Unknown,
            Some(false),
            TurnDisposition::Unverified,
        ),
        (
            TurnOutcome::Unknown,
            Some(true),
            TurnDisposition::WaitingBackground,
        ),
        (TurnOutcome::Unknown, None, TurnDisposition::Unverified),
    ];
    for (outcome, background, expected) in cases {
        let te = TurnEnd {
            outcome,
            background,
            can_continue: false,
            reply: None,
            continued: false,
        };
        assert_eq!(te.disposition(), expected, "{outcome:?} / {background:?}");
        let encoded = serde_json::to_value(&te).unwrap();
        let decoded: TurnEnd = serde_json::from_value(encoded).unwrap();
        assert_eq!(decoded, te);
    }

    let minimal: TurnEnd = serde_json::from_value(json!({})).unwrap();
    assert_eq!(minimal.outcome, TurnOutcome::Unknown);
    assert_eq!(minimal.background, None);
    assert_eq!(minimal.disposition(), TurnDisposition::Unverified);
    assert!(!minimal.can_continue);
    assert!(!minimal.continued);
}

#[test]
fn hook_input_reply_and_witness_wire_serde_compatibility() {
    let minimal: HookInput = serde_json::from_value(json!({
        "event": {"host": "alpha", "moment": "session_start", "session": "s1"},
        "replies": {"context": true, "continue": true}
    }))
    .unwrap();
    assert_eq!(minimal.version, CONTRACT_VERSION);
    assert_eq!(minimal.event.hook_name, "");
    assert_eq!(minimal.event.raw, Value::Null);
    assert_eq!(minimal.session_source, None);
    assert!(!minimal.before_model && !minimal.foreground_hold);
    assert_eq!(minimal.wake_witness, WakeWitness::Keep);
    assert_eq!(
        minimal.replies,
        ReplyCapabilities {
            context: true,
            deny: false,
            shell: None,
            continue_turn: true,
        }
    );
    let encoded_caps = serde_json::to_value(minimal.replies).unwrap();
    assert_eq!(encoded_caps, json!({"context": true, "continue": true}));

    for (reply, wire) in [
        (Reply::Nothing, json!({"kind": "nothing"})),
        (
            Reply::Context { text: "hi".into() },
            json!({"kind": "context", "text": "hi"}),
        ),
        (
            Reply::Deny {
                reason: "stop".into(),
            },
            json!({"kind": "deny", "reason": "stop"}),
        ),
        (
            Reply::Continue {
                reason: "more".into(),
            },
            json!({"kind": "continue", "reason": "more"}),
        ),
    ] {
        assert_eq!(serde_json::to_value(&reply).unwrap(), wire);
        assert_eq!(serde_json::from_value::<Reply>(wire).unwrap(), reply);
    }

    for (witness, wire) in [
        (WakeWitness::Keep, json!({"kind": "keep"})),
        (
            WakeWitness::Address {
                address: "sock://1".into(),
            },
            json!({"kind": "address", "address": "sock://1"}),
        ),
        (
            WakeWitness::Deferred { hint: None },
            json!({"kind": "deferred"}),
        ),
        (
            WakeWitness::Deferred {
                hint: Some("/hint".into()),
            },
            json!({"kind": "deferred", "hint": "/hint"}),
        ),
    ] {
        assert_eq!(serde_json::to_value(&witness).unwrap(), wire);
        assert_eq!(
            serde_json::from_value::<WakeWitness>(wire).unwrap(),
            witness
        );
    }
}

#[test]
fn moment_tool_subagent_and_lineage_wire_defaults_and_omissions() {
    let task_no_id = Moment::TaskUpdate {
        task_id: None,
        state: TaskState::Finished,
    };
    assert_eq!(
        serde_json::to_value(&task_no_id).unwrap(),
        json!({"task_update": {"state": "finished"}})
    );
    assert_eq!(
        serde_json::from_value::<Moment>(json!({"task_update": {"state": "finished"}})).unwrap(),
        task_no_id
    );
    let task_with_id = Moment::TaskUpdate {
        task_id: Some("t-1".into()),
        state: TaskState::Running,
    };
    assert_eq!(
        serde_json::to_value(&task_with_id).unwrap(),
        json!({"task_update": {"task_id": "t-1", "state": "running"}})
    );

    let minimal_tool: Tool = serde_json::from_value(json!({
        "name": "edit",
        "id": null,
        "writes": null,
        "command": null,
        "ok": null
    }))
    .unwrap();
    assert_eq!(minimal_tool, bare_tool("edit"));
    let encoded_tool = serde_json::to_value(&minimal_tool).unwrap();
    assert!(encoded_tool.get("whole_file_writes").is_none());
    assert!(encoded_tool.get("read_ranges").is_none());
    assert!(encoded_tool.get("task_id").is_none());

    let mut rich_tool = bare_tool("read");
    rich_tool.read_ranges.push(ReadRange {
        path: PathBuf::from("a.rs"),
        start: 1,
        end: 20,
    });
    assert_eq!(
        serde_json::from_value::<Tool>(serde_json::to_value(&rich_tool).unwrap()).unwrap(),
        rich_tool
    );

    let minimal_sub: Subagent = serde_json::from_value(json!({
        "id": "sub-1",
        "kind": null
    }))
    .unwrap();
    assert!(minimal_sub.parent.is_none() && !minimal_sub.parent_is_root);
    assert!(
        serde_json::to_value(&minimal_sub)
            .unwrap()
            .get("moment")
            .is_none()
    );

    let mut ev = bare_event("stub", Moment::TurnEnd);
    ev.subagent = Some(Subagent {
        moment: Some(SubagentMoment::End),
        ..minimal_sub.clone()
    });
    assert!(ev.is_subagent_end());
    ev.moment = Moment::AfterTool;
    assert!(!ev.is_subagent_end());
    ev.moment = Moment::TurnEnd;
    ev.subagent = Some(minimal_sub);
    assert!(!ev.is_subagent_end());

    let empty_lineage: Lineage = serde_json::from_value(json!({})).unwrap();
    assert_eq!(empty_lineage, Lineage::default());
    assert_eq!(serde_json::to_value(&empty_lineage).unwrap(), json!({}));
}

#[test]
fn wake_capabilities_binding_serde_and_registry_isolation() {
    assert_eq!(
        serde_json::from_value::<WakeCapabilities>(json!({})).unwrap(),
        WakeCapabilities::default()
    );
    assert_eq!(
        serde_json::to_value(WakeCapabilities::default()).unwrap(),
        json!({})
    );

    let binding = HostBinding {
        version: CONTRACT_VERSION,
        wake: WakeCapabilities {
            can_wake: true,
            checks_idle: false,
        },
    };
    let wire = serde_json::to_value(&binding).unwrap();
    assert_eq!(
        wire,
        json!({
            "version": CONTRACT_VERSION,
            "wake": {"can_wake": true}
        })
    );
    assert_eq!(
        serde_json::from_value::<HostBinding>(wire).unwrap(),
        binding
    );

    struct CountingRegistry(AtomicUsize);
    impl WakeRegistry for CountingRegistry {
        fn bound(&self, host: &str, binding: Option<&HostBinding>) -> Option<Box<dyn WakeAdapter>> {
            if binding.is_some() {
                return None;
            }
            self.0.fetch_add(1, Ordering::SeqCst);
            (host == "stub").then(|| Box::new(StubWakeAdapter) as _)
        }
    }

    let reg = CountingRegistry(AtomicUsize::new(0));
    assert!(reg.bound("stub", Some(&binding)).is_none());
    assert_eq!(
        reg.0.load(Ordering::SeqCst),
        0,
        "bound sessions must never fall back to name-based lookup"
    );
    let adapter = reg.bound("stub", None).expect("unbound lookup delegates");
    assert_eq!(reg.0.load(Ordering::SeqCst), 1);
    assert_eq!(adapter.wake_capabilities(), WakeCapabilities::default());
    let call = WakeCall {
        session: "s1",
        dir: Path::new("/tmp"),
        address: None,
        text: "ping",
    };
    assert!(matches!(adapter.wake(&call), WakeOutcome::Failed(_)));
    assert_eq!(WakeOutcome::from(Ok(())), WakeOutcome::Delivered);
    assert_eq!(
        WakeOutcome::from(Err("busy".into())),
        WakeOutcome::Failed("busy".into())
    );
}

#[test]
fn reply_capabilities_and_blank_reply_normalization_match_hosts() {
    let none = ReplyCapabilities::default();
    assert!(none.allows(&Reply::Nothing));
    assert!(!none.allows(&Reply::Context { text: "a".into() }));
    assert!(!none.allows(&Reply::Deny { reason: "a".into() }));
    let rewrite = Reply::Rewrite {
        command: "ls".into(),
    };
    assert!(!none.allows(&rewrite));
    assert!(!none.allows(&Reply::Continue { reason: "a".into() }));

    let all = ReplyCapabilities {
        context: true,
        deny: true,
        shell: Some(super::ShellAction::Rewrite),
        continue_turn: true,
    };
    assert!(all.allows(&rewrite));
    assert!(all.allows(&Reply::Context { text: "a".into() }));
    assert!(all.allows(&Reply::Deny { reason: "a".into() }));
    assert!(all.allows(&Reply::Continue { reason: "a".into() }));

    for blank in [
        Reply::Nothing,
        Reply::Rewrite {
            command: String::new(),
        },
        Reply::Context {
            text: " \t\n".into(),
        },
        Reply::Deny {
            reason: String::new(),
        },
        Reply::Continue {
            reason: "   ".into(),
        },
    ] {
        assert_eq!(blank.non_empty(), &Reply::Nothing);
    }
    for text in [
        Reply::Context { text: "ok".into() },
        Reply::Deny {
            reason: "no".into(),
        },
        Reply::Continue {
            reason: "go".into(),
        },
    ] {
        assert_eq!(text.non_empty(), &text);
    }

    let caps = HostCapabilities {
        before_model: true,
        context_session_start: true,
        context_turn_start: true,
        context_before_model: true,
        context_before_tool: true,
        context_after_tool: true,
        context_task_update: true,
    };
    assert!(caps.can_context(&Moment::SessionStart));
    assert!(caps.can_context(&Moment::TaskUpdate {
        task_id: None,
        state: TaskState::Unknown,
    }));
    assert!(!caps.can_context(&Moment::SessionEnd));
    assert!(!caps.can_context(&Moment::TurnEnd));
}

#[test]
fn default_host_parse_and_normalize_contract() {
    let host = StubHost::new(Some("addr://1"));
    assert_eq!(host.parse(Some("Ignored"), &json!({"x": 1})).unwrap(), None);
    let raw = json!({"hook_event_name": "SessionStart", "source": "  resume  "});
    let parsed = host.parse(None, &raw).unwrap().unwrap();
    let owned = host.parse_owned(None, raw.clone()).unwrap().unwrap();
    assert_eq!(parsed, owned);
    assert_eq!(parsed.raw, raw);

    let input = host.normalize(&parsed);
    assert_eq!(input.version, CONTRACT_VERSION);
    assert_eq!(input.event.host, "stub");
    assert_eq!(input.event.raw, Value::Null);
    assert_eq!(input.session_source.as_deref(), Some("resume"));
    assert!(input.before_model && !input.foreground_hold);
    assert!(input.replies.context && !input.replies.deny && !input.replies.continue_turn);
    assert_eq!(
        input.wake_witness,
        WakeWitness::Address {
            address: "addr://1".into()
        }
    );

    let mut pre_fg = bare_event("custom", Moment::BeforeTool);
    pre_fg.tool = Some(bare_tool("shell"));
    let pre_fg_in = host.normalize(&pre_fg);
    assert_eq!(pre_fg_in.event.host, "custom");
    assert!(pre_fg_in.foreground_hold);
    assert!(pre_fg_in.replies.deny && !pre_fg_in.replies.context);

    let mut pre_write = bare_event("stub", Moment::BeforeTool);
    pre_write.tool = Some(bare_tool("write_all"));
    assert!(host.before_tool_spec().matches_tool_name("write_all"));
    assert!(!host.normalize(&pre_write).foreground_hold);

    let mut turn_end = bare_event("stub", Moment::TurnEnd);
    turn_end.turn_end = Some(TurnEnd {
        outcome: TurnOutcome::Normal,
        background: Some(false),
        can_continue: false,
        reply: None,
        continued: false,
    });
    assert!(!host.normalize(&turn_end).replies.continue_turn);
    turn_end.turn_end.as_mut().unwrap().can_continue = true;
    assert!(host.normalize(&turn_end).replies.continue_turn);

    let mut sub_ev = bare_event("stub", Moment::AfterTool);
    sub_ev.subagent = Some(Subagent {
        id: Some("sub-1".into()),
        kind: None,
        parent: None,
        parent_is_root: false,
        moment: None,
    });
    assert_eq!(host.normalize(&sub_ev).wake_witness, WakeWitness::Keep);
    assert_eq!(
        host.normalize(&bare_event("stub", Moment::SessionEnd))
            .wake_witness,
        WakeWitness::Keep
    );
    assert_eq!(
        StubHost::new(Some("")).normalize(&parsed).wake_witness,
        WakeWitness::Keep
    );
}

#[test]
fn default_host_render_and_resolvers_contract() {
    let host = StubHost::new(Some("addr://1"));
    let parsed = host
        .parse(None, &json!({"hook_event_name": "SessionStart"}))
        .unwrap()
        .unwrap();

    assert_eq!(
        host.render_hook(None, None, &Reply::Context { text: "x".into() }),
        Output::quiet()
    );
    assert_eq!(
        host.render(
            &parsed,
            &Reply::Continue {
                reason: "unsupported".into()
            }
        ),
        Output::quiet()
    );
    assert_eq!(
        host.body_calls.load(Ordering::SeqCst),
        0,
        "missing event or disallowed reply must not invoke body()"
    );
    assert_eq!(
        host.render(
            &parsed,
            &Reply::Context {
                text: " \n ".into()
            }
        ),
        Output::quiet()
    );
    assert_eq!(
        host.render(&parsed, &Reply::Context { text: "ok".into() }),
        Output::json(&json!({"ctx": "ok"}))
    );

    assert!(NoResolvers.binding().is_none());
    assert!(!NoResolvers.can_resolve_lineage());
    assert!(NoResolvers.resolve_lineage().is_none());
    assert!(!NoResolvers.needs_wake_resolve(None));
    assert!(NoResolvers.resolve_wake_address(None).is_none());

    let resolvers = HostHookResolvers::new(&host, &parsed);
    assert!(resolvers.binding().is_none());
    assert!(resolvers.can_resolve_lineage());
    assert_eq!(
        resolvers.resolve_lineage(),
        Some(Lineage {
            parent: Some("parent-1".into()),
            parent_is_root: true,
        })
    );
    assert!(resolvers.needs_wake_resolve(None));
    assert!(!resolvers.needs_wake_resolve(Some("old")));
    assert_eq!(
        resolvers.resolve_wake_address(Some("old")).as_deref(),
        Some("old:kept")
    );
}
