//! Replay tests for Phase 1 reverse-wake boundary (`WakeAdapter` / `WakeRegistry`)
//! and lock-free deferred lineage / wake-address resolution with session-switch guards.

mod common;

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
    fn get(&self, host: &str) -> Option<Box<dyn WakeAdapter>> {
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
        version: CONTRACT_VERSION,
        event: HookEvent {
            host: host.into(),
            moment,
            hook_name: "mock".into(),
            session: Some(session.into()),
            subagent: None,
            cwd: Some(cwd),
            tool: None,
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
    tell(&scene, "a", &["--key", "k1", "--todo", "--text", "todo-a"]);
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
    tell(&scene, "b", &["--key", "kb", "--todo", "--text", "todo-b"]);
    let root_b = scene.git(&scene.dir("b"), &["rev-parse", "--show-toplevel"]);
    core::wake_dir_with(&scene.data(), &root_b, &registry).unwrap();
    assert_eq!(undelivered(&scene, "b").len(), 1);
    assert_eq!(scene.agent_status("b")["woken"]["ok"], false);

    *checked_out.lock().unwrap() = WakeOutcome::Unconfirmed("timeout".into());
    core::wake_dir_with(&scene.data(), &root_b, &registry).unwrap();
    assert_eq!(undelivered(&scene, "b").len(), 1);
    assert!(scene.agent_status("b")["idle"].is_null());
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
    tell(&scene, "c", &["--key", "kc", "--todo", "--text", "todo-c"]);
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
        &["--key", "k-miss", "--todo", "--text", "miss"],
    );
    let root_a = scene.git(&scene.dir("a"), &["rev-parse", "--show-toplevel"]);
    core::wake_dir_with(&scene.data(), &root_a, &empty_reg).unwrap();
    assert_eq!(undelivered(&scene, "a").len(), 1);
}

struct ControlledResolver {
    lineage_calls: Arc<AtomicUsize>,
    wake_calls: Arc<AtomicUsize>,
    can_lineage: bool,
    lineage_result: Option<Lineage>,
    needs_wake_io: bool,
    wake_result: Option<String>,
    entered: Option<mpsc::Sender<()>>,
    release: Mutex<Option<mpsc::Receiver<()>>>,
}

impl HookResolvers for ControlledResolver {
    fn can_resolve_lineage(&self) -> bool {
        self.can_lineage
    }

    fn resolve_lineage(&self) -> Option<Lineage> {
        self.lineage_calls.fetch_add(1, Ordering::SeqCst);
        if let Some(tx) = &self.entered {
            let _ = tx.send(());
        }
        if let Some(rx) = self.release.lock().unwrap().take() {
            let _ = rx.recv_timeout(Duration::from_secs(5));
        }
        self.lineage_result.clone()
    }

    fn needs_wake_resolve(&self, _prev: Option<&str>) -> bool {
        self.needs_wake_io
    }

    fn resolve_wake_address(&self, _prev: Option<&str>) -> Option<String> {
        self.wake_calls.fetch_add(1, Ordering::SeqCst);
        if let Some(tx) = &self.entered {
            let _ = tx.send(());
        }
        if let Some(rx) = self.release.lock().unwrap().take() {
            let _ = rx.recv_timeout(Duration::from_secs(5));
        }
        self.wake_result.clone()
    }
}

fn lineage_resolver(
    calls: Arc<AtomicUsize>,
    lineage_result: Option<Lineage>,
    entered: Option<mpsc::Sender<()>>,
    release: Option<mpsc::Receiver<()>>,
) -> ControlledResolver {
    ControlledResolver {
        lineage_calls: calls,
        wake_calls: Arc::new(AtomicUsize::new(0)),
        can_lineage: true,
        lineage_result,
        needs_wake_io: false,
        wake_result: None,
        entered,
        release: Mutex::new(release),
    }
}

fn sub_read_input(cwd: PathBuf, session: &str, id: &str, parent: Option<&str>) -> HookInput {
    let sub = Subagent {
        id: Some(id.into()),
        kind: None,
        parent: parent.map(str::to_string),
        parent_is_root: false,
        moment: None,
    };
    HookInput {
        version: CONTRACT_VERSION,
        event: HookEvent {
            host: "mock-fifth".into(),
            moment: Moment::AfterTool,
            hook_name: "after-tool".into(),
            session: Some(session.into()),
            subagent: Some(sub),
            cwd: Some(cwd),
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
            turn_end: None,
            raw: Value::Null,
        },
        session_source: None,
        replies: ReplyCapabilities::default(),
        before_model: true,
        foreground_hold: false,
        wake_witness: WakeWitness::Keep,
    }
}

#[test]
fn deferred_lineage_unknown_is_cached_and_inline_lineage_never_probes() {
    let scene = Scene::new("lineage-cache-and-inline", &["a"]);
    let a = scene.dir("a");
    common::replay::input(
        &start_mock_session(a.clone(), "s1", WakeWitness::Keep),
        &NoResolvers,
    );

    // Inline lineage never calls resolve_lineage.
    let inline_calls = Arc::new(AtomicUsize::new(0));
    let inline_res = lineage_resolver(
        Arc::clone(&inline_calls),
        Some(Lineage {
            parent: Some("should-not-run".into()),
            parent_is_root: false,
        }),
        None,
        None,
    );
    let inline_ev = sub_read_input(a.clone(), "s1", "sub-inline", Some("p-inline"));
    common::replay::input(&inline_ev, &inline_res);
    assert_eq!(inline_calls.load(Ordering::SeqCst), 0);
    assert_eq!(
        scene.state("a")["session"]["agents"]["sub-inline"]["parent"],
        "p-inline"
    );

    // Unknown deferred lineage resolves ONCE, caches `lineage_unknown: true`, and skips subsequent tools.
    let unknown_calls = Arc::new(AtomicUsize::new(0));
    let unknown_res = lineage_resolver(Arc::clone(&unknown_calls), None, None, None);
    let unknown_ev = sub_read_input(a, "s1", "sub-unk", None);
    common::replay::input(&unknown_ev, &unknown_res);
    common::replay::input(&unknown_ev, &unknown_res);
    common::replay::input(&unknown_ev, &unknown_res);
    assert_eq!(unknown_calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        scene.state("a")["session"]["agents"]["sub-unk"]["lineage_unknown"],
        true
    );
}

#[test]
fn deferred_lineage_discards_stale_result_on_concurrent_session_switch() {
    let scene = Scene::new("lineage-stale-switch", &["a"]);
    let a = scene.dir("a");
    common::replay::input(
        &start_mock_session(a.clone(), "s1", WakeWitness::Keep),
        &NoResolvers,
    );

    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let resolver = lineage_resolver(
        Arc::new(AtomicUsize::new(0)),
        Some(Lineage {
            parent: Some("old-parent".into()),
            parent_is_root: false,
        }),
        Some(entered_tx),
        Some(release_rx),
    );
    let sub_ev = sub_read_input(a.clone(), "s1", "sub-stale", None);

    std::thread::scope(|s| {
        let handle = s.spawn(|| common::replay::input(&sub_ev, &resolver));
        entered_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("resolve_lineage entered");

        // Concurrent new session switches `session_gen` while lock is free.
        common::replay::input(
            &start_mock_session(a.clone(), "s2", WakeWitness::Keep),
            &NoResolvers,
        );

        let _ = release_tx.send(());
        assert_eq!(handle.join().unwrap(), Reply::Nothing);
    });

    let st = scene.state("a");
    assert_eq!(st["session"]["id"], "s2");
    assert!(
        st["session"].get("agents").is_none() || st["session"]["agents"].get("sub-stale").is_none(),
        "stale lineage from s1 must not pollute s2: {st}"
    );
}

fn wake_resolver(
    wake_result: &str,
    entered: mpsc::Sender<()>,
    release: mpsc::Receiver<()>,
) -> ControlledResolver {
    ControlledResolver {
        lineage_calls: Arc::new(AtomicUsize::new(0)),
        wake_calls: Arc::new(AtomicUsize::new(0)),
        can_lineage: false,
        lineage_result: None,
        needs_wake_io: true,
        wake_result: Some(wake_result.into()),
        entered: Some(entered),
        release: Mutex::new(Some(release)),
    }
}

fn start_mock_session(cwd: PathBuf, session: &str, witness: WakeWitness) -> HookInput {
    make_input(
        "mock-fifth",
        Moment::SessionStart,
        cwd,
        session,
        witness,
        None,
    )
}

#[test]
fn deferred_wake_address_runs_outside_lock_and_persists() {
    let scene = Scene::new("wake-addr-lockfree", &["a"]);
    let a = scene.dir("a");
    let root_str = scene.git(&a, &["rev-parse", "--show-toplevel"]);
    let lock_path = scene
        .data()
        .join("agent/dirs")
        .join(format!("{}.lock", core::state::key(&root_str)));

    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let ok_res = wake_resolver("resolved://port-9999", entered_tx, release_rx);
    let start_s1 = start_mock_session(a, "s1", WakeWitness::Deferred { hint: None });
    std::thread::scope(|s| {
        let handle = s.spawn(|| common::replay::input(&start_s1, &ok_res));
        entered_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("resolve_wake_address entered");
        let started = Instant::now();
        let probe = aigit_plugin_kit::fsutil::try_lock_exclusive_checked(&lock_path)
            .expect("probe dir lock");
        assert!(
            probe.is_some(),
            "directory lock must be free during deferred wake resolution ({:?})",
            started.elapsed()
        );
        drop(probe);
        let _ = release_tx.send(());
        assert!(matches!(handle.join().unwrap(), Reply::Context { .. }));
    });
    assert_eq!(
        scene.state("a")["session"]["wake_to"],
        "resolved://port-9999"
    );
}

#[test]
fn deferred_wake_address_rejects_stale_session_writeback() {
    let scene = Scene::new("wake-addr-stale", &["a"]);
    let a = scene.dir("a");
    common::replay::input(
        &start_mock_session(
            a.clone(),
            "s1",
            WakeWitness::Address {
                address: "initial://s1".into(),
            },
        ),
        &NoResolvers,
    );

    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let stale_res = wake_resolver("stale://s1-late", entered_tx, release_rx);
    let stop_s1 = make_input(
        "mock-fifth",
        Moment::TurnEnd,
        a.clone(),
        "s1",
        WakeWitness::Deferred { hint: None },
        Some(TurnEnd {
            outcome: TurnOutcome::Normal,
            background: Some(false),
            can_continue: true,
            continued: false,
        }),
    );
    std::thread::scope(|s| {
        let handle = s.spawn(|| common::replay::input(&stop_s1, &stale_res));
        entered_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("stale wake resolution entered");

        let s2 = start_mock_session(
            a,
            "s2",
            WakeWitness::Address {
                address: "fresh://s2".into(),
            },
        );
        common::replay::input(&s2, &NoResolvers);

        let _ = release_tx.send(());
        assert_eq!(handle.join().unwrap(), Reply::Nothing);
    });
    assert_eq!(scene.state("a")["session"]["id"], "s2");
    assert_eq!(scene.state("a")["session"]["wake_to"], "fresh://s2");
}
