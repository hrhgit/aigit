//! Host adapters count notes as delivered after a native write.
//! Exercise both the protocol receipt and real hook pipes in temporary repositories.

use crate::common;

#[path = "host_receipts/golden.rs"]
mod golden;
#[path = "host_receipts/mod.rs"]
mod repro;

use aigit_agent::contract::{
    CONTRACT_VERSION, HookEvent, HookInput, Moment, NoResolvers, Reply, ReplyCapabilities, Tool,
    TurnEnd, TurnOutcome, WakeWitness,
};
use aigit_agent::core::delivery::receipt::{Receipt, decide_bound};
use common::{Scene, tell, undelivered};
use serde_json::{Value, json};
use std::path::PathBuf;

const CTX: ReplyCapabilities = ReplyCapabilities {
    context: true,
    deny: false,
    shell: None,
    continue_turn: false,
};

fn input(moment: Moment, cwd: PathBuf, session: &str, replies: ReplyCapabilities) -> HookInput {
    HookInput {
        diagnostics: Vec::new(),
        failed_cargo_packages: Vec::new(),
        version: CONTRACT_VERSION,
        event: HookEvent {
            host: "demo".into(),
            moment,
            hook_name: "demo".into(),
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
        before_model: true,
        foreground_hold: false,
        background_cwd_unknown: false,
        command_origin: None,
        wake_witness: WakeWitness::Keep,
    }
}

fn edit_tool(id: &str, file: PathBuf) -> Tool {
    Tool {
        name: "demo_edit".into(),
        id: Some(id.into()),
        writes: Some(vec![file]),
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

fn ext(input: &HookInput) -> (Reply, Option<Receipt>) {
    decide_bound(input, &NoResolvers).expect("valid external input")
}

fn text(reply: &Reply) -> String {
    match reply {
        Reply::Context { text } => text.clone(),
        Reply::Continue { reason } => reason.clone(),
        Reply::Deny { reason } => reason.clone(),
        Reply::Nothing => String::new(),
        Reply::Rewrite { .. } => panic!("unexpected command rewrite"),
    }
}

/// The agent in `a` edits `file` (new content each time); `replies` for this AfterTool.
fn edit(scene: &Scene, n: u32, file: &str, replies: ReplyCapabilities) -> (Reply, Option<Receipt>) {
    let path = scene.write("a", file, &format!("edit {n}\n"));
    let mut after = input(Moment::AfterTool, scene.dir("a"), "s1", replies);
    after.event.tool = Some(edit_tool(&format!("e{n}"), path));
    ext(&after)
}

fn start(scene: &Scene, session: &str) {
    let (_, receipt) = ext(&input(Moment::SessionStart, scene.dir("a"), session, CTX));
    assert!(receipt.is_none(), "the reminder alone needs no receipt");
}

fn held(scene: &Scene, key: &str) -> Option<Value> {
    undelivered(scene, "a")
        .into_iter()
        .find(|h| h["key"] == key)
}

fn turn_end(scene: &Scene, session: &str) -> HookInput {
    let caps = ReplyCapabilities {
        continue_turn: true,
        ..ReplyCapabilities::default()
    };
    let mut stop = input(Moment::TurnEnd, scene.dir("a"), session, caps);
    stop.event.turn_end = Some(TurnEnd {
        outcome: TurnOutcome::Normal,
        background: Some(false),
        can_continue: true,
        reply: None,
        continued: false,
    });
    stop
}

/// A todo on f.txt, and a reply carrying it with its receipt.
fn note_out(scene: &Scene, label: &str) -> Receipt {
    start(scene, "s1");
    edit(scene, 0, "f.txt", ReplyCapabilities::default());
    tell(
        scene,
        "a",
        &[
            "--key",
            "k",
            "--todo",
            "--to-responsible",
            "--text",
            label,
            "--path",
            "f.txt",
        ],
    );
    let (reply, receipt) = edit(scene, 1, "f.txt", CTX);
    assert!(text(&reply).contains(label), "{reply:?}");
    receipt.expect("a reply carrying a todo has a receipt")
}

#[test]
fn a_plain_note_counts_as_said_only_after_the_receipt() {
    let scene = Scene::new("receipt-info-one-lock", &["a"]);
    start(&scene, "s1");
    edit(&scene, 0, "f.txt", ReplyCapabilities::default());
    tell(
        &scene,
        "a",
        &[
            "--key",
            "info",
            "--to-responsible",
            "--text",
            "普通附注",
            "--path",
            "f.txt",
        ],
    );
    let (reply, receipt) = edit(&scene, 1, "f.txt", CTX);
    assert!(text(&reply).contains("普通附注"), "{reply:?}");
    drop(receipt.expect("a reply carrying a note has a receipt"));
    assert!(held(&scene, "info").is_some(), "the lost reply told nobody");
    let (again, receipt) = edit(&scene, 2, "other.txt", CTX);
    assert!(text(&again).contains("普通附注"), "{again:?}");
    assert_eq!(receipt.expect("receipt").confirm(), Ok(true));
    assert!(held(&scene, "info").is_none());
}

#[test]
fn a_note_counts_as_said_only_after_the_receipt() {
    let scene = Scene::new("receipt-note", &["a"]);
    let receipt = note_out(&scene, "附注甲");
    let waiting = held(&scene, "k").expect("still undelivered before the receipt");
    assert_eq!(waiting["sent"], true, "{waiting}");
    // In flight: a hook meanwhile does not say it twice.
    let (again, none) = edit(&scene, 2, "f.txt", CTX);
    assert!(!text(&again).contains("附注甲"), "{again:?}");
    assert!(none.is_none());

    assert_eq!(receipt.confirm(), Ok(true));
    assert!(held(&scene, "k").is_none(), "said once confirmed");
    let (after, _) = edit(&scene, 3, "f.txt", CTX);
    assert!(!text(&after).contains("附注甲"), "{after:?}");
}

#[test]
fn a_lost_receipt_lets_the_next_hook_say_it_again() {
    let scene = Scene::new("receipt-lost", &["a"]);
    drop(note_out(&scene, "附注乙"));
    let back = held(&scene, "k").expect("kept undelivered");
    assert_eq!(back["sent"], false, "{back}");
    // Due from the lost reply: said at the next hook that can carry it.
    let (reply, receipt) = edit(&scene, 2, "f.txt", CTX);
    assert!(text(&reply).contains("附注乙"), "{reply:?}");
    assert_eq!(receipt.expect("receipt").confirm(), Ok(true));
    assert!(held(&scene, "k").is_none());
}

#[test]
fn a_note_told_again_or_rebuilt_before_the_receipt_is_said_again() {
    let scene = Scene::new("receipt-retold", &["a"]);
    let receipt = note_out(&scene, "旧话");
    tell(
        &scene,
        "a",
        &[
            "--key",
            "k",
            "--todo",
            "--to-responsible",
            "--text",
            "新话",
            "--path",
            "f.txt",
        ],
    );
    assert_eq!(
        receipt.confirm(),
        Ok(false),
        "the new text was never written"
    );
    let fresh = held(&scene, "k").expect("new text waits");
    assert_eq!(fresh["text"], "新话");
    assert_eq!(fresh["sent"], false);
    let (reply, receipt) = edit(&scene, 2, "f.txt", CTX);
    assert!(text(&reply).contains("新话"), "{reply:?}");

    // Withdrawn and hung again with the same text within the same second.
    tell(&scene, "a", &["--key", "k", "--clear"]);
    tell(
        &scene,
        "a",
        &[
            "--key",
            "k",
            "--todo",
            "--to-responsible",
            "--text",
            "新话",
            "--path",
            "f.txt",
        ],
    );
    assert_eq!(receipt.expect("receipt").confirm(), Ok(false));
    assert_eq!(
        held(&scene, "k").expect("rebuilt note waits")["sent"],
        false
    );
}

#[test]
fn a_continue_lost_before_the_receipt_comes_at_the_next_turn_without_landing_twice() {
    let scene = Scene::new("receipt-turn-end", &["a"]);
    start(&scene, "s1");
    edit(&scene, 0, "f.txt", ReplyCapabilities::default());
    tell(
        &scene,
        "a",
        &[
            "--key",
            "t",
            "--todo",
            "--to-responsible",
            "--text",
            "待办甲",
        ],
    );
    let (reply, receipt) = ext(&turn_end(&scene, "s1"));
    assert!(
        matches!(&reply, Reply::Continue { reason } if reason.contains("待办甲")),
        "{reply:?}"
    );
    scene.settle();
    let landed = scene.queue().len();
    assert!(landed >= 1, "turn end asked for landing");
    assert_eq!(scene.on_main("f.txt").as_deref(), Some("edit 0\n"));

    drop(receipt.expect("a Continue carrying a todo has a receipt"));
    assert!(
        held(&scene, "t").is_some(),
        "the todo stays to be handed over"
    );
    let (next, receipt) = ext(&input(Moment::TurnStart, scene.dir("a"), "s1", CTX));
    assert!(text(&next).contains("待办甲"), "{next:?}");
    assert_eq!(receipt.expect("receipt").confirm(), Ok(true));
    assert!(held(&scene, "t").is_none());
    scene.settle();
    assert_eq!(scene.queue().len(), landed, "no second landing request");
}

#[test]
fn a_receipt_after_the_session_changed_is_not_confirmed() {
    let scene = Scene::new("receipt-session", &["a"]);
    start(&scene, "s1");
    edit(&scene, 0, "f.txt", ReplyCapabilities::default());
    tell(
        &scene,
        "a",
        &[
            "--key",
            "t",
            "--todo",
            "--to-responsible",
            "--text",
            "待办乙",
        ],
    );
    let (_, receipt) = ext(&turn_end(&scene, "s1"));
    let receipt = receipt.expect("receipt");
    start(&scene, "s2");
    ext(&input(Moment::SessionEnd, scene.dir("a"), "s1", CTX));
    assert_eq!(receipt.confirm(), Ok(false));
    assert!(
        held(&scene, "t").is_some(),
        "the note remains pending for s1"
    );
    let (reply, receipt) = ext(&turn_end(&scene, "s2"));
    assert!(
        !text(&reply).contains("待办乙"),
        "foreign session must not receive it: {reply:?}"
    );
    assert!(receipt.is_none(), "foreign session must not get a receipt");

    // Returning to the addressed session is the legal delivery path.
    start(&scene, "s1");
    let (reply, receipt) = ext(&turn_end(&scene, "s1"));
    assert!(text(&reply).contains("待办乙"), "{reply:?}");
    assert_eq!(receipt.expect("receipt").confirm(), Ok(true));
}

#[test]
fn replay_receiver_confirms_after_consuming_the_reply() {
    let scene = Scene::new("receipt-native", &["a"]);
    start(&scene, "s1");
    edit(&scene, 0, "f.txt", ReplyCapabilities::default());
    tell(
        &scene,
        "a",
        &[
            "--key",
            "t",
            "--todo",
            "--to-responsible",
            "--text",
            "待办丙",
        ],
    );
    let reply = common::replay::input(&turn_end(&scene, "s1"), &NoResolvers);
    assert!(text(&reply).contains("待办丙"), "{reply:?}");
    assert!(held(&scene, "t").is_none());
}

#[test]
fn external_input_is_checked_before_deciding() {
    let scene = Scene::new("receipt-input", &["a"]);
    let mut raw = input(Moment::TurnStart, scene.dir("a"), "s1", CTX);
    raw.event.raw = json!({"native": true});
    assert!(decide_bound(&raw, &NoResolvers).is_err());
    let mut newer = input(Moment::TurnStart, scene.dir("a"), "s1", CTX);
    newer.version = CONTRACT_VERSION + 1;
    assert!(decide_bound(&newer, &NoResolvers).is_err());
    let mut nameless = input(Moment::TurnStart, scene.dir("a"), "s1", CTX);
    nameless.event.host = " ".into();
    assert!(decide_bound(&nameless, &NoResolvers).is_err());
    assert!(!scene.state_file("a").exists(), "nothing decided");
}

#[test]
fn broken_native_stdout_keeps_the_note_for_the_next_hook() {
    for (host, todo) in [
        ("claude", true),
        ("codex", true),
        ("claude", false),
        ("codex", false),
    ] {
        let scene = Scene::new(&format!("native-pipe-{host}-{todo}"), &["a"]);
        scene.host_reply(host, &common::base(&scene.dir("a"), "sa", "SessionStart"));
        let mut note = vec!["--key", "k", "--to-responsible", "--text", "retry-me"];
        note.extend(["--path", "f.txt"]);
        note.extend(todo.then_some("--todo"));
        tell(&scene, "a", &note);
        let path = scene.write("a", "f.txt", "one edit\n");
        let payload = common::post_tool(&scene.dir("a"), "sa", "Edit", json!({"file_path": path}));
        repro::broken_stdout(&scene, host, "PostToolUse", &payload);
        let rows = aigit_plugin_kit::log::read(&scene.repo.join(".git"));
        assert!(
            rows.iter().any(|r| r.code.as_deref() == Some("broken_pipe")
                && r.level == aigit_plugin_kit::log::Level::Info),
            "{rows:?}"
        );
        let note = held(&scene, "k").expect("a failed write must not consume the todo");
        assert_eq!(note["sent"], false, "{note}");
        let before = scene.status("a")["status"]["version"]["commit"].clone();
        assert!(before.is_string());
        let retry = Scene::said(&scene.host_reply(host, &payload));
        assert!(retry.contains("retry-me"), "{retry}");
        assert!(held(&scene, "k").is_none());
        assert!(!Scene::said(&scene.host_reply(host, &payload)).contains("retry-me"));
        assert_eq!(scene.status("a")["status"]["version"]["commit"], before);
    }
}
