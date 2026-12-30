use super::*;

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
        diagnostics: Vec::new(),
        failed_cargo_packages: Vec::new(),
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
            prompt: None,
            turn_end: None,
            raw: Value::Null,
        },
        session_source: None,
        replies: ReplyCapabilities::default(),
        before_model: true,
        foreground_hold: false,
        background_cwd_unknown: false,
        command_origin: None,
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

        // A real end invalidates the outstanding lookup while the lock is free.
        let mut end = start_mock_session(a.clone(), "s1", WakeWitness::Keep);
        end.event.moment = Moment::SessionEnd;
        common::replay::input(&end, &NoResolvers);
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
            reply: None,
            continued: false,
        }),
    );
    std::thread::scope(|s| {
        let handle = s.spawn(|| common::replay::input(&stop_s1, &stale_res));
        entered_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("stale wake resolution entered");

        let mut end = start_mock_session(a.clone(), "s1", WakeWitness::Keep);
        end.event.moment = Moment::SessionEnd;
        common::replay::input(&end, &NoResolvers);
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
