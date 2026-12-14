//! Concurrent deferred-lookup re-verification tests (`core/session/deferred.rs`):
//! host takeover during deferred wake discovery and foreign mid-session attach
//! during deferred lineage resolution, paired with same-host controls.

mod common;

use aigit_agent::contract::{
    CONTRACT_VERSION, HookEvent, HookInput, HookResolvers, HostBinding, Lineage, Moment,
    NoResolvers, Reply, ReplyCapabilities, Subagent, Tool, WakeWitness,
};
use aigit_agent::core::delivery::receipt::decide_bound;
use common::Scene;
use serde_json::Value;
use std::cell::Cell;
use std::path::PathBuf;
use std::sync::{Mutex, mpsc};
use std::time::Duration;

struct PausedResolver {
    lineage: Option<Lineage>,
    wake_addr: Option<String>,
    entered: mpsc::Sender<()>,
    release: Mutex<Option<mpsc::Receiver<()>>>,
}

impl HookResolvers for PausedResolver {
    fn can_resolve_lineage(&self) -> bool {
        self.lineage.is_some()
    }

    fn resolve_lineage(&self) -> Option<Lineage> {
        let _ = self.entered.send(());
        if let Some(rx) = self.release.lock().unwrap().take() {
            let _ = rx.recv_timeout(Duration::from_secs(5));
        }
        self.lineage.clone()
    }

    fn needs_wake_resolve(&self, _prev: Option<&str>) -> bool {
        self.wake_addr.is_some()
    }

    fn resolve_wake_address(&self, _prev: Option<&str>) -> Option<String> {
        let _ = self.entered.send(());
        if let Some(rx) = self.release.lock().unwrap().take() {
            let _ = rx.recv_timeout(Duration::from_secs(5));
        }
        self.wake_addr.clone()
    }
}

fn plain_read_tool() -> Tool {
    Tool {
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
    }
}

fn hook_input(
    host: &str,
    moment: Moment,
    cwd: PathBuf,
    session: Option<&str>,
    subagent: Option<&str>,
    wake_witness: WakeWitness,
) -> HookInput {
    let tool = matches!(moment, Moment::AfterTool).then(plain_read_tool);
    HookInput {
        version: CONTRACT_VERSION,
        event: HookEvent {
            host: host.into(),
            moment,
            hook_name: "hook".into(),
            session: session.map(str::to_string),
            subagent: subagent.map(|id| Subagent {
                id: Some(id.into()),
                kind: None,
                parent: None,
                parent_is_root: false,
                moment: None,
            }),
            cwd: Some(cwd),
            tool,
            turn_end: None,
            raw: Value::Null,
        },
        session_source: None,
        replies: ReplyCapabilities::default(),
        before_model: true,
        foreground_hold: false,
        wake_witness,
    }
}

fn run_paused_race(
    first: &HookInput,
    lineage: Option<Lineage>,
    wake_addr: Option<&str>,
    concurrent: &HookInput,
) {
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let resolver = PausedResolver {
        lineage,
        wake_addr: wake_addr.map(str::to_string),
        entered: entered_tx,
        release: Mutex::new(Some(release_rx)),
    };
    std::thread::scope(|s| {
        let h = s.spawn(|| common::replay::input(first, &resolver));
        entered_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(
            common::replay::input(concurrent, &NoResolvers),
            Reply::Nothing
        );
        let _ = release_tx.send(());
        assert_eq!(h.join().unwrap(), Reply::Nothing);
    });
}

#[test]
fn deferred_wake_address_does_not_write_back_after_concurrent_host_takeover() {
    let scene = Scene::new("deferred-wake-host-race", &["a", "b"]);
    let (a, b) = (scene.dir("a"), scene.dir("b"));
    for dir in [&a, &b] {
        common::replay::input(
            &hook_input(
                "agy",
                Moment::SessionStart,
                dir.clone(),
                Some("s1"),
                None,
                WakeWitness::Keep,
            ),
            &NoResolvers,
        );
    }

    // Failure scenario: `agy` resolves wake_to out of lock while `claude` takes over same id.
    run_paused_race(
        &hook_input(
            "agy",
            Moment::TurnStart,
            a.clone(),
            Some("s1"),
            None,
            WakeWitness::Deferred { hint: None },
        ),
        None,
        Some("http://127.0.0.1:4242"),
        &hook_input(
            "claude",
            Moment::AfterTool,
            a,
            Some("s1"),
            None,
            WakeWitness::Keep,
        ),
    );
    let st_a = scene.state("a");
    assert_eq!(st_a["session"]["host"], "claude", "{st_a}");
    assert!(
        st_a["session"]["wake_to"].is_null(),
        "stale agy wake_to must not pollute claude session: {st_a}"
    );

    // Control: same host concurrent hook without changing host/wake_to still persists wake_to.
    run_paused_race(
        &hook_input(
            "agy",
            Moment::TurnStart,
            b.clone(),
            Some("s1"),
            None,
            WakeWitness::Deferred { hint: None },
        ),
        None,
        Some("http://127.0.0.1:4343"),
        &hook_input(
            "agy",
            Moment::AfterTool,
            b,
            Some("s1"),
            None,
            WakeWitness::Keep,
        ),
    );
    assert_eq!(
        scene.state("b")["session"]["wake_to"],
        "http://127.0.0.1:4343"
    );
}

#[test]
fn deferred_lineage_rejects_foreign_mid_session_attach_and_allows_same_host_attach() {
    let scene = Scene::new("deferred-lineage-attach-race", &["a", "b"]);
    let lineage = || {
        Some(Lineage {
            parent: Some("parent-a".into()),
            parent_is_root: false,
        })
    };

    // Failure scenario: fresh dir, subagent from host-a resolves lineage while host-b attaches.
    let a = scene.dir("a");
    run_paused_race(
        &hook_input(
            "host-a",
            Moment::AfterTool,
            a.clone(),
            Some("sa"),
            Some("sub-foreign"),
            WakeWitness::Keep,
        ),
        lineage(),
        None,
        &hook_input(
            "host-b",
            Moment::AfterTool,
            a,
            Some("sb"),
            None,
            WakeWitness::Keep,
        ),
    );
    let st_a = scene.state("a");
    assert_eq!(st_a["session"]["host"], "host-b", "{st_a}");
    assert_eq!(st_a["session"]["id"], "sb", "{st_a}");
    assert!(
        st_a["session"].get("agents").is_none()
            || st_a["session"]["agents"].get("sub-foreign").is_none(),
        "foreign subagent must not register into concurrently attached host-b session: {st_a}"
    );

    // Control: same host-a attaches session sa while host-a subagent resolves lineage -> allowed.
    let b = scene.dir("b");
    run_paused_race(
        &hook_input(
            "host-a",
            Moment::AfterTool,
            b.clone(),
            Some("sa"),
            Some("sub-same"),
            WakeWitness::Keep,
        ),
        lineage(),
        None,
        &hook_input(
            "host-a",
            Moment::AfterTool,
            b,
            Some("sa"),
            None,
            WakeWitness::Keep,
        ),
    );
    let st_b = scene.state("b");
    assert_eq!(st_b["session"]["host"], "host-a", "{st_b}");
    assert_eq!(st_b["session"]["agents"]["sub-same"]["parent"], "parent-a");
}

#[test]
fn agy_child_admission_after_concurrent_attach_requires_the_same_root() {
    use aigit_agent::contract::Host;
    use aigit_host_agy::Agy;
    let scene = Scene::new("agy-child-attach", &["a", "b"]);
    for (dir, root) in [("a", "main"), ("b", "previous")] {
        let cwd = scene.dir(dir);
        let read = |actor, owner| {
            let event = Agy.parse(Some("PostToolUse"), &serde_json::json!({
                "conversationId": actor, "rootConversationId":owner, "cwd":cwd,
                "toolCall":{"id":actor,"name":"read_file","args":{"Path":cwd.join("f.txt")}},
                "toolResult":{}
            })).unwrap().unwrap();
            Agy.normalize(&event)
        };
        run_paused_race(
            &read("child", root),
            Some(Lineage {
                parent: None,
                parent_is_root: true,
            }),
            None,
            &read("main", "main"),
        );
        let state = scene.state(dir);
        assert_eq!(state["session"]["id"], "main");
        // The same stale event arriving after the lookup must stay rejected, too.
        if root != "main" {
            assert!(
                aigit_agent::core::delivery::receipt::decide_bound(
                    &read("child", root),
                    &NoResolvers
                )
                .is_err()
            );
        }
        assert_eq!(
            state["session"]["agents"]["child"].is_object(),
            root == "main",
            "{state}"
        );
    }
}

struct Bound<'a> {
    binding: &'a HostBinding,
    verify: &'a dyn Fn() -> Result<(), String>,
}

impl HookResolvers for Bound<'_> {
    fn binding(&self) -> Option<&HostBinding> {
        Some(self.binding)
    }

    fn verify_binding(&self) -> Result<(), String> {
        (self.verify)()
    }
}

fn adapter(version: u64) -> HostBinding {
    serde_json::from_value(serde_json::json!({
        "program": format!("/v{version}/adapter"),
        "stamp": {"id": {"a": 1, "b": version}, "len": 10, "modified": 0},
        "wake": {}
    }))
    .unwrap()
}

fn main_hook(scene: &Scene, dir: &str, moment: Moment, session: &str) -> HookInput {
    hook_input(
        "demo",
        moment,
        scene.dir(dir),
        Some(session),
        None,
        WakeWitness::Keep,
    )
}

fn replay_plain(scene: &Scene, dir: &str, moment: Moment, session: &str, binding: &HostBinding) {
    let resolver = Bound {
        binding,
        verify: &|| Ok(()),
    };
    common::replay::input(&main_hook(scene, dir, moment, session), &resolver);
}

fn rejected(input: &HookInput, resolvers: &dyn HookResolvers) -> String {
    decide_bound(input, resolvers)
        .err()
        .expect("opening should be rejected")
}

#[test]
fn opening_covers_first_start_post_end_and_concurrent_end_handoff() {
    let scene = Scene::new("opening-normal", &["a", "b", "c"]);
    let (v1, v2) = (adapter(1), adapter(2));

    // First opening verifies once; normal tools never invoke verify_binding;
    // reopening after a persisted SessionEnd succeeds in a single verification.
    let checks = Cell::new(0);
    let count_ok = || {
        checks.set(checks.get() + 1);
        Ok(())
    };
    let bound = |binding| Bound {
        binding,
        verify: &count_ok,
    };
    common::replay::input(
        &main_hook(&scene, "a", Moment::SessionStart, "s1"),
        &bound(&v1),
    );
    assert_eq!(checks.get(), 1);
    assert_eq!(
        scene.state("a")["session"]["binding"],
        serde_json::to_value(&v1).unwrap()
    );

    checks.set(0);
    common::replay::input(
        &main_hook(&scene, "a", Moment::AfterTool, "s1"),
        &bound(&v1),
    );
    assert_eq!(checks.get(), 0, "normal tools must not re-verify binding");

    replay_plain(&scene, "a", Moment::SessionEnd, "s1", &v1);
    common::replay::input(
        &main_hook(&scene, "a", Moment::SessionStart, "s2"),
        &bound(&v2),
    );
    let session = &scene.state("a")["session"];
    assert_eq!(checks.get(), 1);
    assert_eq!(session["id"], "s2", "已结束会话阻断了正常开场：{session}");
    assert!(session["ended"].is_null());
    assert_eq!(session["binding"], serde_json::to_value(&v2).unwrap());

    // Same-version (v1 -> v1) and upgrade (v1 -> v2) concurrent normal handoff.
    for (dir, next_binding) in [("b", &v1), ("c", &v2)] {
        replay_plain(&scene, dir, Moment::SessionStart, "s1", &v1);
        let rechecks = Cell::new(0);
        let next = Bound {
            binding: next_binding,
            verify: &|| {
                rechecks.set(rechecks.get() + 1);
                if rechecks.get() == 1 {
                    replay_plain(&scene, dir, Moment::SessionEnd, "s1", &v1);
                }
                Ok(())
            },
        };
        common::replay::input(&main_hook(&scene, dir, Moment::SessionStart, "s2"), &next);
        let session = &scene.state(dir)["session"];
        assert_eq!(session["id"], "s2", "{session}");
        assert!(session["ended"].is_null());
        assert_eq!(
            session["binding"],
            serde_json::to_value(next_binding).unwrap()
        );
        assert_eq!(rechecks.get(), 2);
        assert_eq!(session["hook_seq"], 3);
    }
}

#[test]
fn opening_rejects_takeover_in_first_or_second_recheck() {
    let scene = Scene::new("opening-takeover", &["a", "b", "c"]);
    let (v1, v2) = (adapter(1), adapter(2));
    for dir in ["a", "b", "c"] {
        replay_plain(&scene, dir, Moment::SessionStart, "s1", &v1);
    }

    // Takeover during 1st check (s1 ends and s3 starts before first relock).
    let checks = Cell::new(0);
    let first_race = Bound {
        binding: &v2,
        verify: &|| {
            checks.set(checks.get() + 1);
            if checks.get() == 1 {
                replay_plain(&scene, "a", Moment::SessionEnd, "s1", &v1);
                replay_plain(&scene, "a", Moment::SessionStart, "s3", &v1);
            }
            Ok(())
        },
    };
    let err = rejected(
        &main_hook(&scene, "a", Moment::SessionStart, "s2"),
        &first_race,
    );
    assert!(err.contains("已被其他会话接管"), "{err}");
    assert_eq!(checks.get(), 1);
    assert_eq!(scene.state("a")["session"]["id"], "s3");
    assert_eq!(
        scene.state("a")["session"]["binding"],
        serde_json::to_value(&v1).unwrap()
    );

    // Takeover during 2nd recheck: both active takeover ("b") and start+end ("c").
    for (dir, end_usurper) in [("b", false), ("c", true)] {
        let rechecks = Cell::new(0);
        let second_race = Bound {
            binding: &v2,
            verify: &|| {
                rechecks.set(rechecks.get() + 1);
                match rechecks.get() {
                    1 => replay_plain(&scene, dir, Moment::SessionEnd, "s1", &v1),
                    2 => {
                        replay_plain(&scene, dir, Moment::SessionStart, "s3", &v2);
                        if end_usurper {
                            replay_plain(&scene, dir, Moment::SessionEnd, "s3", &v2);
                        }
                    }
                    _ => {}
                }
                Ok(())
            },
        };
        let err = rejected(
            &main_hook(&scene, dir, Moment::SessionStart, "s2"),
            &second_race,
        );
        assert!(err.contains("已被其他会话接管"), "{err}");
        assert_eq!(rechecks.get(), 2);
        let session = &scene.state(dir)["session"];
        assert_eq!(
            session["id"], "s3",
            "二次重验期间接管被迟到开场夺回：{session}"
        );
        assert_eq!(session["ended"].is_null(), !end_usurper);
    }
}

#[test]
fn late_old_version_opening_cannot_reclaim_session() {
    let scene = Scene::new("opening-stale-version", &["a", "b"]);
    let (v1, v2) = (adapter(1), adapter(2));

    // Dir a: v2 already took over; stale v1 opening fails binding verification.
    replay_plain(&scene, "a", Moment::SessionStart, "s1", &v1);
    replay_plain(&scene, "a", Moment::SessionStart, "s2", &v2);
    let checks = Cell::new(0);
    let stale_a = Bound {
        binding: &v1,
        verify: &|| {
            checks.set(checks.get() + 1);
            Err("宿主开场等待期间登记或程序已更换，请重新开始会话".into())
        },
    };
    let err = rejected(
        &main_hook(&scene, "a", Moment::SessionStart, "s-old"),
        &stale_a,
    );
    assert!(err.contains("已更换"), "{err}");
    assert_eq!(checks.get(), 1);
    assert_eq!(scene.state("a")["session"]["id"], "s2");
    assert_eq!(
        scene.state("a")["session"]["binding"],
        serde_json::to_value(&v2).unwrap()
    );

    // Dir b: s1 ends concurrently while stale v1 fails verify_binding -> no 2nd check, no reclaim.
    replay_plain(&scene, "b", Moment::SessionStart, "s1", &v1);
    checks.set(0);
    let stale_b = Bound {
        binding: &v1,
        verify: &|| {
            checks.set(checks.get() + 1);
            replay_plain(&scene, "b", Moment::SessionEnd, "s1", &v1);
            Err("宿主开场等待期间登记或程序已更换，请重新开始会话".into())
        },
    };
    let err = rejected(
        &main_hook(&scene, "b", Moment::SessionStart, "s-old"),
        &stale_b,
    );
    assert!(err.contains("已更换"), "{err}");
    assert_eq!(checks.get(), 1);
    let session = &scene.state("b")["session"];
    assert_eq!(session["id"], "s1", "旧版本夺回了已结束目录：{session}");
    assert!(session["ended"].is_u64());
    assert!(session["binding"].is_null());
}
