//! Replay tests for Phase 1 reverse-wake boundary (`WakeAdapter` / `WakeRegistry`)
//! and lock-free deferred lineage / wake-address resolution with session-switch guards.

use crate::common;
#[path = "host_wake_replay/deferred.rs"]
mod deferred;

use aigit_agent::contract::{
    CONTRACT_VERSION, HookEvent, HookInput, HookResolvers, Lineage, Moment, NoResolvers, Reply,
    ReplyCapabilities, Subagent, Tool, TurnEnd, TurnOutcome, WakeAdapter, WakeCall,
    WakeCapabilities, WakeOutcome, WakeRegistry, WakeWitness,
};
use aigit_agent::core;
use common::{Scene, tell, undelivered};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

#[derive(Clone, Debug, PartialEq, Eq)]
struct RecordedWake {
    host: String,
    session: String,
    address: Option<String>,
    text: String,
}

#[derive(Clone)]
struct MockWakeHost {
    name: String,
    caps: WakeCapabilities,
    outcome: Arc<Mutex<WakeOutcome>>,
    log: Arc<Mutex<Vec<RecordedWake>>>,
}

impl WakeAdapter for MockWakeHost {
    fn wake_capabilities(&self) -> WakeCapabilities {
        self.caps
    }

    fn wake(&self, call: &WakeCall) -> WakeOutcome {
        self.log.lock().unwrap().push(RecordedWake {
            host: self.name.clone(),
            session: call.session.to_string(),
            address: call.address.map(str::to_string),
            text: call.text.to_string(),
        });
        self.outcome.lock().unwrap().clone()
    }
}

struct MockWakeRegistry {
    hosts: BTreeMap<String, MockWakeHost>,
}

impl WakeRegistry for MockWakeRegistry {
    fn bound(
        &self,
        host: &str,
        _binding: Option<&aigit_agent::contract::HostBinding>,
    ) -> Option<Box<dyn WakeAdapter>> {
        self.hosts
            .get(host)
            .cloned()
            .map(|h| Box::new(h) as Box<dyn WakeAdapter>)
    }
}

fn make_input(
    host: &str,
    moment: Moment,
    cwd: PathBuf,
    session: &str,
    wake_witness: WakeWitness,
    turn_end: Option<TurnEnd>,
) -> HookInput {
    HookInput {
        diagnostics: Vec::new(),
        failed_cargo_packages: Vec::new(),
        version: CONTRACT_VERSION,
        event: HookEvent {
            host: host.into(),
            moment,
            hook_name: "mock".into(),
            session: Some(session.into()),
            subagent: None,
            cwd: Some(cwd),
            tool: None,
            prompt: None,
            turn_end,
            raw: Value::Null,
        },
        session_source: None,
        replies: ReplyCapabilities {
            context: true,
            ..ReplyCapabilities::default()
        },
        before_model: true,
        foreground_hold: false,
        background_cwd_unknown: false,
        command_origin: None,
        wake_witness,
    }
}

fn idle_turn(
    host: &str,
    cwd: PathBuf,
    session: &str,
    address: &str,
    confirmed: bool,
) -> (HookInput, HookInput) {
    let start = make_input(
        host,
        Moment::SessionStart,
        cwd.clone(),
        session,
        WakeWitness::Address {
            address: address.into(),
        },
        None,
    );
    let stop = make_input(
        host,
        Moment::TurnEnd,
        cwd,
        session,
        WakeWitness::Keep,
        Some(TurnEnd {
            outcome: TurnOutcome::Normal,
            background: confirmed.then_some(false),
            can_continue: true,
            reply: None,
            continued: false,
        }),
    );
    (start, stop)
}

fn mock_host(
    name: &str,
    can_wake: bool,
    checks_idle: bool,
    outcome: Arc<Mutex<WakeOutcome>>,
    log: Arc<Mutex<Vec<RecordedWake>>>,
) -> (String, MockWakeHost) {
    (
        name.into(),
        MockWakeHost {
            name: name.into(),
            caps: WakeCapabilities {
                can_wake,
                checks_idle,
            },
            outcome,
            log,
        },
    )
}

#[test]
fn fictional_fifth_host_reverse_wake_checks_idle_and_outcomes() {
    let scene = Scene::new("fifth-reverse-wake-outcomes", &["a", "b"]);
    let log = Arc::new(Mutex::new(Vec::new()));
    let strict_out = Arc::new(Mutex::new(WakeOutcome::Delivered));
    let checked_out = Arc::new(Mutex::new(WakeOutcome::Failed("busy".into())));
    let registry = MockWakeRegistry {
        hosts: BTreeMap::from([
            mock_host("fifth-strict", true, false, strict_out, Arc::clone(&log)),
            mock_host(
                "fifth-checked",
                true,
                true,
                Arc::clone(&checked_out),
                Arc::clone(&log),
            ),
        ]),
    };

    // Dir a (`fifth-strict`, checks_idle=false) with UNVERIFIED idle must NOT wake.
    let (s_a, stop_a_unverified) = idle_turn(
        "fifth-strict",
        scene.dir("a"),
        "shared-sess-42",
        "strict://a",
        false,
    );
    common::replay::input(&s_a, &NoResolvers);
    common::replay::input(&stop_a_unverified, &NoResolvers);
    tell(
        &scene,
        "a",
        &[
            "--key",
            "k1",
            "--todo",
            "--to-responsible",
            "--text",
            "todo-a",
        ],
    );
    let root_a = scene.git(&scene.dir("a"), &["rev-parse", "--show-toplevel"]);
    core::wake_dir_with(&scene.data(), &root_a, &registry).unwrap();
    assert!(log.lock().unwrap().is_empty());
    assert_eq!(undelivered(&scene, "a").len(), 1);

    // Dir a confirmed idle -> wakes `fifth-strict` with exact address and finishes todo.
    let (_, mut stop_a_complete) = idle_turn(
        "fifth-strict",
        scene.dir("a"),
        "shared-sess-42",
        "strict://a",
        true,
    );
    stop_a_complete.replies.continue_turn = false;
    common::replay::input(&stop_a_complete, &NoResolvers);
    core::wake_dir_with(&scene.data(), &root_a, &registry).unwrap();
    let calls = log.lock().unwrap().clone();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].host, "fifth-strict");
    assert_eq!(calls[0].session, "shared-sess-42");
    assert_eq!(calls[0].address.as_deref(), Some("strict://a"));
    assert!(calls[0].text.contains("todo-a"));
    assert!(undelivered(&scene, "a").is_empty());

    // Dir b (`fifth-checked`, checks_idle=true) with SAME session id and UNVERIFIED idle:
    // Failed keeps todo and idle; Unconfirmed preserves the todo for a normal hook and flips Busy.
    let (s_b, stop_b_unverified) = idle_turn(
        "fifth-checked",
        scene.dir("b"),
        "shared-sess-42",
        "checked://b",
        false,
    );
    common::replay::input(&s_b, &NoResolvers);
    common::replay::input(&stop_b_unverified, &NoResolvers);
    tell(
        &scene,
        "b",
        &[
            "--key",
            "kb",
            "--todo",
            "--to-responsible",
            "--text",
            "todo-b",
        ],
    );
    let root_b = scene.git(&scene.dir("b"), &["rev-parse", "--show-toplevel"]);
    core::wake_dir_with(&scene.data(), &root_b, &registry).unwrap();
    assert_eq!(undelivered(&scene, "b").len(), 1);
    assert_eq!(scene.agent_status("b")["woken"]["ok"], false);

    *checked_out.lock().unwrap() = WakeOutcome::Unconfirmed("timeout".into());
    core::wake_dir_with(&scene.data(), &root_b, &registry).unwrap();
    assert_eq!(undelivered(&scene, "b").len(), 1);
    assert!(!scene.agent_status("b")["idle"].is_null());
    let sent = log.lock().unwrap().len();
    core::wake_dir_with(&scene.data(), &root_b, &registry).unwrap();
    assert_eq!(log.lock().unwrap().len(), sent);
    let next = make_input(
        "fifth-checked",
        Moment::TurnStart,
        scene.dir("b"),
        "shared-sess-42",
        WakeWitness::Keep,
        None,
    );
    let reply = common::replay::input(&next, &NoResolvers);
    assert!(
        matches!(reply, Reply::Context { text: ref s } if s.contains("todo-b")),
        "{reply:?}"
    );
    assert!(undelivered(&scene, "b").is_empty());
}

#[test]
fn fictional_fifth_host_reverse_wake_isolation_and_nowake() {
    let scene = Scene::new("fifth-reverse-wake-iso", &["a", "c"]);
    let log = Arc::new(Mutex::new(Vec::new()));
    let registry = MockWakeRegistry {
        hosts: BTreeMap::from([mock_host(
            "fifth-nowake",
            false,
            false,
            Arc::new(Mutex::new(WakeOutcome::Delivered)),
            Arc::clone(&log),
        )]),
    };

    // Dir c (`fifth-nowake`) must NEVER wake or fall back to another host.
    let (s_c, stop_c) = idle_turn(
        "fifth-nowake",
        scene.dir("c"),
        "shared-sess-42",
        "nowake://c",
        true,
    );
    common::replay::input(&s_c, &NoResolvers);
    common::replay::input(&stop_c, &NoResolvers);
    tell(
        &scene,
        "c",
        &[
            "--key",
            "kc",
            "--todo",
            "--to-responsible",
            "--text",
            "todo-c",
        ],
    );
    let root_c = scene.git(&scene.dir("c"), &["rev-parse", "--show-toplevel"]);
    core::wake_dir_with(&scene.data(), &root_c, &registry).unwrap();
    assert!(log.lock().unwrap().is_empty());
    assert_eq!(undelivered(&scene, "c").len(), 1);

    // Unregistered host id in empty registry must not route to any other adapter.
    let empty_reg = MockWakeRegistry {
        hosts: BTreeMap::new(),
    };
    let (s_a, stop_a) = idle_turn(
        "fifth-strict",
        scene.dir("a"),
        "s-missing",
        "strict://a",
        true,
    );
    common::replay::input(&s_a, &NoResolvers);
    common::replay::input(&stop_a, &NoResolvers);
    tell(
        &scene,
        "a",
        &[
            "--key",
            "k-miss",
            "--todo",
            "--to-responsible",
            "--text",
            "miss",
        ],
    );
    let root_a = scene.git(&scene.dir("a"), &["rev-parse", "--show-toplevel"]);
    core::wake_dir_with(&scene.data(), &root_a, &empty_reg).unwrap();
    assert_eq!(undelivered(&scene, "a").len(), 1);
}
