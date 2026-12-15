use super::*;
use crate::core::alarms;
use crate::core::run::now;
use crate::core::snapshot::LastLanded;
use serde_json::json;
use std::path::PathBuf;

fn dummy_place() -> Place {
    Place::dummy(PathBuf::from("/tmp/aigit-agent-outcome-unit"))
}

fn rejected_entry(id: i64, version: &str, detail: Value) -> QueueEntry {
    QueueEntry {
        entry: id,
        kind: "land".into(),
        state: "rejected".into(),
        version: version.into(),
        reason_code: "hook".into(),
        main_at: Some("m1".into()),
        detail,
        head: Some("h1".into()),
        updated: 1_700_000_000,
        ..QueueEntry::default()
    }
}

#[test]
fn why_does_not_repeat_aigit_plugin_prefix() {
    let entry = json!({
        "reason": "hook",
        "detail": {
            "by": "ghost",
            "message": "aigit-ghost：没有找到程序 aigit-ghost（配置 aigit.preLand 里登记了 ghost）"
        }
    });
    assert_eq!(
        why(&entry),
        "aigit-ghost：没有找到程序 aigit-ghost（配置 aigit.preLand 里登记了 ghost）"
    );
    let plain = json!({
        "reason": "hook",
        "detail": {"by": "lint", "message": "unused import"}
    });
    assert_eq!(why(&plain), "lint：unused import");
    let hook = json!({
        "reason": "hook",
        "detail": {"by": "pre-land", "message": "cargo fmt 没过"}
    });
    assert_eq!(why(&hook), "cargo fmt 没过");
}

#[test]
fn settle_is_idempotent_and_keys_notes_by_entry() {
    let place = dummy_place();
    let mut st = DirState::fresh("/tmp/demo");
    let view = LandingView {
        change: Some("c1".into()),
        version: Some("v1".into()),
        main: Some("m1".into()),
        last_entry: Some(rejected_entry(
            7,
            "v1",
            json!({"message": "fmt needed", "paths": ["a.rs"]}),
        )),
        last_landed: None,
        ..LandingView::default()
    };
    // Mid-turn settle never hangs a new land-failed note.
    settle(&mut st, &place, &view, SettleAt::MidTurn);
    assert!(st.note(CORE, "land-failed:7").is_none());

    // Boundary settle hangs it; repeated settle on same view keeps finished state.
    settle(&mut st, &place, &view, SettleAt::Boundary);
    let w = st.note(CORE, "land-failed:7").expect("entry-keyed note");
    assert!(w.todo && w.keep && !w.finished());
    assert_eq!(w.paths, vec!["a.rs"]);

    // Simulate delivery (`finish`): repeated settle on same view does NOT re-open it.
    let i = st.find(CORE, "land-failed:7").unwrap();
    st.inbox.notes[i].finish(100);
    settle(&mut st, &place, &view, SettleAt::Boundary);
    assert!(st.note(CORE, "land-failed:7").unwrap().finished());

    // A new rejected entry #8 withdraws #7 mid-turn without hanging #8, then hangs at boundary.
    let view2 = LandingView {
        last_entry: Some(rejected_entry(
            8,
            "v2",
            json!({"message": "fmt needed", "paths": ["a.rs"]}),
        )),
        version: Some("v2".into()),
        ..view
    };
    settle(&mut st, &place, &view2, SettleAt::MidTurn);
    assert!(st.note(CORE, "land-failed:7").is_none());
    assert!(st.note(CORE, "land-failed:8").is_none());
    settle(&mut st, &place, &view2, SettleAt::Boundary);
    let w2 = st.note(CORE, "land-failed:8").expect("new entry note");
    assert!(!w2.finished());
}

#[test]
fn settle_classifies_env_fault_solely_by_detail_infra() {
    let place = dummy_place();
    let mut st = DirState::fresh("/tmp/demo");
    // Chinese prefix WITHOUT `detail.infra: true` is actionable `land-failed`.
    let no_infra = LandingView {
        change: Some("c1".into()),
        version: Some("v1".into()),
        main: Some("m1".into()),
        last_entry: Some(rejected_entry(
            1,
            "v1",
            json!({"message": "hook 无法启动：spoofed", "paths": ["a.rs"]}),
        )),
        last_landed: None,
        ..LandingView::default()
    };
    let res = settle(&mut st, &place, &no_infra, SettleAt::Boundary);
    assert!(res.env_fault.is_none());
    assert!(st.note(CORE, "land-failed:1").is_some());
    assert!(alarms::compute(&st, None, false, now(), || 1800).is_empty());

    // `detail.infra: true` classifies as `land_env` regardless of message text.
    let with_infra = LandingView {
        last_entry: Some(rejected_entry(
            2,
            "v1",
            json!({"message": "custom infra crash", "paths": ["b.rs"], "infra": true}),
        )),
        ..no_infra.clone()
    };
    let res2 = settle(&mut st, &place, &with_infra, SettleAt::Boundary);
    assert_eq!(res2.env_fault.as_ref().map(|e| e.entry), Some(2));
    assert!(st.note(CORE, "land-failed:1").is_none());
    assert!(st.note(CORE, "land-env-alarm").is_none());
    assert_eq!(st.note(CORE, "land-env:2").unwrap().paths, vec!["b.rs"]);
    // Without kernel view (hook hot path), `land_env` is omitted.
    assert!(
        alarms::compute(&st, None, false, now(), || 1800)
            .iter()
            .all(|a| a.kind != "land_env")
    );
    // With live kernel view, `land_env` is derived directly from `last_entry`.
    let computed = alarms::compute(&st, Some(&with_infra), false, now(), || 1800);
    let env_alarm = computed
        .iter()
        .find(|a| a.kind == "land_env")
        .expect("land_env alarm computed from kernel view");
    assert_eq!(env_alarm.since, 1_700_000_000);
    assert!(env_alarm.text.contains("custom infra crash"));
    // Non-infra rejection never produces `land_env`.
    assert!(
        alarms::compute(&st, Some(&no_infra), false, now(), || 1800)
            .iter()
            .all(|a| a.kind != "land_env")
    );
}

#[test]
fn settle_ignores_revert_preserves_v2_rejection_over_v1_landed_and_handles_change_switch() {
    let place = dummy_place();
    let mut st = DirState::fresh("/tmp/demo");
    st.repo.change = Some("c1".into());

    // Switching from c1 to c2 must close c1 FIRST and still hang c2's rejection.
    let c2_rej = LandingView {
        change: Some("c2".into()),
        version: Some("v2".into()),
        main: Some("m2".into()),
        last_entry: Some(rejected_entry(
            10,
            "v2",
            json!({"message": "c2 denied", "paths": ["c2.rs"]}),
        )),
        last_landed: Some(LastLanded {
            version: "v1".into(),
            head: Some("h1".into()),
            main: "m1".into(),
        }),
        ..LandingView::default()
    };
    settle(&mut st, &place, &c2_rej, SettleAt::Boundary);
    assert_eq!(st.repo.change.as_deref(), Some("c2"));
    assert!(
        st.note(CORE, "land-failed:10").is_some(),
        "v1 in last_landed must not erase v2 rejection, and change switch must not eat c2 rejection"
    );

    // `kind == "revert"` is never hung on the author.
    let revert_view = LandingView {
        last_entry: Some(QueueEntry {
            kind: "revert".into(),
            ..rejected_entry(11, "v2", json!({"message": "revert denied"}))
        }),
        ..c2_rej
    };
    settle(&mut st, &place, &revert_view, SettleAt::Boundary);
    assert!(st.note(CORE, "land-failed:11").is_none());
    assert!(st.note(CORE, "land-failed:10").is_none());
}

#[test]
fn settle_waited_requires_exact_change_version_and_entry_and_tracks_env_report() {
    let mut st = DirState::fresh("/tmp/demo");
    st.repo.change = Some("c1".into());

    // Replaced version in the same queue row (#7 now holds v2, waited on v1):
    // must settle as MidTurn (no land-failed hung on the old wait boundary).
    let replaced = LandingView {
        change: Some("c1".into()),
        version: Some("v2".into()),
        main: Some("m1".into()),
        last_entry: Some(rejected_entry(
            7,
            "v2",
            json!({"message": "v2 denied", "paths": ["a.rs"]}),
        )),
        ..LandingView::default()
    };
    assert!(!waited_entry_matches(&replaced, Some("c1"), Some("v1"), 7));
    settle_waited_precomputed(
        &mut st,
        &replaced,
        None,
        Some("c1"),
        Some("v1"),
        7,
        true,
        MainGuard::Advance(None),
    );
    assert!(st.note(CORE, "land-failed:7").is_none());

    // Exact match on (c1, v2, #7) settles at Boundary and hangs land-failed:7.
    assert!(waited_entry_matches(&replaced, Some("c1"), Some("v2"), 7));
    settle_waited_precomputed(
        &mut st,
        &replaced,
        None,
        Some("c1"),
        Some("v2"),
        7,
        true,
        MainGuard::Advance(None),
    );
    assert!(st.note(CORE, "land-failed:7").is_some());

    // Without detail.paths, prefetched files populate the rejection note purely in memory.
    let no_paths = LandingView {
        change: Some("c1".into()),
        version: Some("v2".into()),
        main: Some("m1".into()),
        last_entry: Some(rejected_entry(8, "v2", json!({"message": "no paths"}))),
        ..LandingView::default()
    };
    let prefetched = vec!["from_prefetch.rs".to_string()];
    settle_waited_precomputed(
        &mut st,
        &no_paths,
        Some(&prefetched),
        Some("c1"),
        Some("v2"),
        8,
        true,
        MainGuard::Advance(None),
    );
    assert_eq!(
        st.note(CORE, "land-failed:8").unwrap().paths,
        vec!["from_prefetch.rs"]
    );

    // Env fault with print_env=false preserves land-env note; print_env=true records cursor and withdraws it.
    let env_view = LandingView {
        change: Some("c1".into()),
        version: Some("v2".into()),
        main: Some("m1".into()),
        last_entry: Some(rejected_entry(
            9,
            "v2",
            json!({"message": "broken hook", "paths": ["a.rs"], "infra": true}),
        )),
        ..LandingView::default()
    };
    settle_waited_precomputed(
        &mut st,
        &env_view,
        None,
        Some("c1"),
        Some("v2"),
        9,
        false,
        MainGuard::Advance(None),
    );
    assert!(st.note(CORE, "land-env:9").is_some());
    assert_eq!(st.landing.reported_env_entry, None);

    settle_waited_precomputed(
        &mut st,
        &env_view,
        None,
        Some("c1"),
        Some("v2"),
        9,
        true,
        MainGuard::Advance(None),
    );
    assert!(st.note(CORE, "land-env:9").is_none());
    assert_eq!(st.landing.reported_env_entry, Some(9));
}

#[test]
fn main_conflict_clear_retires_stale_conflict_rejection_without_affecting_hook_denial() {
    let place = dummy_place();
    let mut st = DirState::fresh("/tmp/demo");
    let conflict_entry = QueueEntry {
        reason_code: "conflict".into(),
        ..rejected_entry(9, "v1", json!({"message": "conflict", "paths": ["f.txt"]}))
    };
    let active_conflict = LandingView {
        change: Some("c1".into()),
        version: Some("v1".into()),
        main: Some("m1".into()),
        last_entry: Some(conflict_entry.clone()),
        main_conflict_clear: false,
        ..LandingView::default()
    };
    settle(&mut st, &place, &active_conflict, SettleAt::Boundary);
    assert!(st.note(CORE, "land-failed:9").is_some());

    let cleared = LandingView {
        main_conflict_clear: true,
        ..active_conflict
    };
    assert!(active_rejection(&cleared).is_none());
    assert!(is_stale_landing_note(
        st.note(CORE, "land-failed:9").unwrap(),
        Some(&cleared)
    ));
    settle(&mut st, &place, &cleared, SettleAt::Boundary);
    assert!(st.note(CORE, "land-failed:9").is_none());

    // Positive control: a `hook` denial remains active even when main conflicts are empty.
    let hook_denial = LandingView {
        last_entry: Some(rejected_entry(
            10,
            "v1",
            json!({"message": "lint failed", "paths": ["f.txt"]}),
        )),
        ..cleared
    };
    assert_eq!(active_rejection(&hook_denial).map(|e| e.entry), Some(10));
    settle(&mut st, &place, &hook_denial, SettleAt::Boundary);
    assert!(st.note(CORE, "land-failed:10").is_some());
}

#[test]
fn settle_never_regresses_repo_main_past_newer_commit() {
    use std::fs;
    use std::process::Command;

    let root = std::env::temp_dir().join(format!(
        "aigit-agent-outcome-main-guard-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .current_dir(&root)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    };
    git(&["init", "-q", "-b", "main"]);
    git(&["config", "user.name", "t"]);
    git(&["config", "user.email", "t@e"]);
    fs::write(root.join("a.txt"), "1\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-qm", "m1"]);
    let m1 = git(&["rev-parse", "HEAD"]);
    fs::write(root.join("a.txt"), "2\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-qm", "m2"]);
    let m2 = git(&["rev-parse", "HEAD"]);
    fs::create_dir_all(root.join(".git/aigit/hooks")).unwrap();

    let place = Place::locate_at(&root).expect("real test repo place");
    let mut st = DirState::fresh(root.to_str().unwrap());
    st.repo.main = Some(m2.clone());

    // Stale snapshot carrying ancestor `m1` must not regress `state.repo.main` from `m2`.
    let stale_view = LandingView {
        main: Some(m1.clone()),
        ..LandingView::default()
    };
    settle(&mut st, &place, &stale_view, SettleAt::MidTurn);
    assert_eq!(st.repo.main.as_deref(), Some(m2.as_str()));

    // Forward advance from `m1` to `m2` succeeds normally.
    st.repo.main = Some(m1.clone());
    let newer_view = LandingView {
        main: Some(m2.clone()),
        ..LandingView::default()
    };
    settle(&mut st, &place, &newer_view, SettleAt::MidTurn);
    assert_eq!(st.repo.main.as_deref(), Some(m2.as_str()));

    // Pure in-memory `MainGuard::Preserve` also refuses to overwrite `state.repo.main`.
    settle_waited_precomputed(
        &mut st,
        &stale_view,
        None,
        None,
        None,
        1,
        false,
        MainGuard::Preserve,
    );
    assert_eq!(st.repo.main.as_deref(), Some(m2.as_str()));

    let _ = fs::remove_dir_all(&root);
}
