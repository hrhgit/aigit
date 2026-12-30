//! Concurrent deferred-lookup re-verification tests (`core/session/deferred.rs`):
//! host takeover during deferred wake discovery and foreign mid-session attach
//! during deferred lineage resolution, paired with same-host controls.

use crate::common;

use aigit_agent::contract::{
    CONTRACT_VERSION, HookEvent, HookInput, HookResolvers, HostBinding, Lineage, Moment,
    NoResolvers, Reply, ReplyCapabilities, Subagent, Tool, WakeWitness,
};
use aigit_agent::core::delivery::receipt::decide_bound;
use common::Scene;
use serde_json::Value;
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
        diagnostics: Vec::new(),
        failed_cargo_packages: Vec::new(),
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
}

impl HookResolvers for Bound<'_> {
    fn binding(&self) -> Option<&HostBinding> {
        Some(self.binding)
    }
}

fn adapter(version: u32) -> HostBinding {
    serde_json::from_value(serde_json::json!({"version": version, "wake": {}})).unwrap()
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

#[test]
fn protocol_version_binding_allows_same_version_and_requires_session_start_for_version_change() {
    let scene = Scene::new("binding-version", &["a"]);
    let (v1, v2) = (adapter(1), adapter(2));

    common::replay::input(
        &main_hook(&scene, "a", Moment::SessionStart, "s1"),
        &Bound { binding: &v1 },
    );
    assert_eq!(
        scene.state("a")["session"]["binding"],
        serde_json::to_value(&v1).unwrap()
    );

    // Mid-session hooks with the same protocol version succeed; a different version is rejected.
    common::replay::input(
        &main_hook(&scene, "a", Moment::AfterTool, "s1"),
        &Bound { binding: &v1 },
    );
    assert!(
        decide_bound(
            &main_hook(&scene, "a", Moment::AfterTool, "s1"),
            &Bound { binding: &v2 },
        )
        .is_err()
    );

    // Ending and starting a new session updates the protocol version cleanly.
    common::replay::input(
        &main_hook(&scene, "a", Moment::SessionEnd, "s1"),
        &Bound { binding: &v1 },
    );
    common::replay::input(
        &main_hook(&scene, "a", Moment::SessionStart, "s2"),
        &Bound { binding: &v2 },
    );
    let session = &scene.state("a")["session"];
    assert_eq!(session["id"], "s2", "{session}");
    assert!(session["ended"].is_null());
    assert_eq!(session["binding"], serde_json::to_value(&v2).unwrap());
}
