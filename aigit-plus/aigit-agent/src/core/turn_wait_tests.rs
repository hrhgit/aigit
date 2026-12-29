use super::*;
use crate::core::delivery::note::{CORE, Note, TELL};
use crate::core::snapshot::QueueEntry;
use crate::core::state::MainConflict;
use serde_json::json;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;

fn make_fake_place(label: &str) -> (PathBuf, Place, String) {
    let root = std::env::temp_dir().join(format!(
        "aigit-agent-turn-wait-{label}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    let gitdir = root.join(".git");
    std::fs::create_dir_all(gitdir.join("refs").join("aigit")).unwrap();
    std::fs::create_dir_all(gitdir.join("aigit").join("hooks")).unwrap();
    std::fs::write(gitdir.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    let place = Place::locate_at(&root).expect("locate fake git repo");
    let dir = place.root.to_string_lossy().into_owned();
    (root, place, dir)
}

fn seed_state(place: &Place, dir: &str, init: impl FnOnce(&mut DirState)) -> PathBuf {
    let path = state::state_path(&place.data(), dir);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut st = DirState::fresh(dir);
    init(&mut st);
    std::fs::write(&path, serde_json::to_vec(&st).unwrap()).unwrap();
    path
}

fn rejected_prepared(
    change: &str,
    version: &str,
    main: &str,
    entry: i64,
    main_conflict: Vec<&str>,
    infra: bool,
    prefetched: Option<Vec<&str>>,
) -> PreparedWaitedStatus {
    let mut detail = json!({"message": "check denied"});
    if infra {
        detail["infra"] = json!(true);
    }
    let snap = Snapshot {
        change: Some(change.into()),
        version: Some(version.into()),
        main: Some(main.into()),
        main_conflict: main_conflict.into_iter().map(str::to_string).collect(),
        has_conflicts: true,
        last_entry: Some(QueueEntry {
            entry,
            kind: "land".into(),
            state: "rejected".into(),
            version: version.into(),
            reason_code: "hook".into(),
            main_at: Some(main.into()),
            detail,
            ..QueueEntry::default()
        }),
        ..Snapshot::default()
    };
    let view = snap.landing_view();
    PreparedWaitedStatus {
        snap,
        view,
        prefetched: prefetched.map(|v| v.into_iter().map(str::to_string).collect()),
    }
}

#[test]
fn turn_is_fresh_rejects_session_change_hook_seq_advance_and_session_end() {
    let mut st = DirState::fresh("/tmp/demo");
    st.session.id = Some("s1".into());
    st.session.hook_seq = 7;
    assert!(turn_is_fresh(&st, &Some("s1".into()), 7));

    let mut advanced = st.clone();
    advanced.session.hook_seq = 8;
    assert!(!turn_is_fresh(&advanced, &Some("s1".into()), 7));

    let mut switched = st.clone();
    switched.session.id = Some("s2".into());
    assert!(!turn_is_fresh(&switched, &Some("s1".into()), 7));

    let mut ended = st.clone();
    ended.session.ended = Some(100);
    assert!(!turn_is_fresh(&ended, &Some("s1".into()), 7));
}

#[test]
fn probe_watched_items_tracks_only_watched_note_and_freshness_without_seen_sidecar() {
    let tmp = std::env::temp_dir().join(format!(
        "aigit-agent-wait-probe-{}.json",
        std::process::id()
    ));
    let mut st = DirState::fresh("/tmp/demo");
    st.session.id = Some("s1".into());
    st.session.hook_seq = 3;
    st.repo.main = Some("m2".into());
    let mut w = Note::new(
        crate::core::delivery::note::RecipientSpec::one(""),
        TELL,
        "tests",
        true,
        vec!["a.rs".into()],
        "fix".into(),
    );
    w.since = 1000;
    w.premise_mut().main = Some("m1".into());
    st.inbox.notes.push(w);
    std::fs::write(&tmp, serde_json::to_vec(&st).unwrap()).unwrap();

    let watched = vec![(TELL.to_string(), "tests".to_string())];
    let wait = Wait {
        confirm: 10,
        check: 60,
    };
    assert_eq!(
        probe_watched_items(&tmp, &watched, wait, 1005, &Some("s1".into()), 3),
        Some(ProbeStatus::StillWaiting)
    );
    // Confirming the watched word flips to Resolved immediately.
    st.confirm(TELL, "tests", None, Some("m2".into()));
    std::fs::write(&tmp, serde_json::to_vec(&st).unwrap()).unwrap();
    assert_eq!(
        probe_watched_items(&tmp, &watched, wait, 1005, &Some("s1".into()), 3),
        Some(ProbeStatus::Resolved)
    );
    // Advancing hook_seq flips to Stale.
    st.session.hook_seq = 4;
    std::fs::write(&tmp, serde_json::to_vec(&st).unwrap()).unwrap();
    assert_eq!(
        probe_watched_items(&tmp, &watched, wait, 1005, &Some("s1".into()), 3),
        Some(ProbeStatus::Stale)
    );
    let _ = std::fs::remove_file(&tmp);
}

#[test]
fn main_after_landing_refreshes_only_when_an_unfinished_main_note_exists() {
    let (root, place, _) = make_fake_place("main-after-landing");
    let m1 = "1111111111111111111111111111111111111111";
    let m2 = "2222222222222222222222222222222222222222";
    std::fs::write(
        root.join(".git").join("refs").join("aigit").join("main"),
        format!("{m2}\n"),
    )
    .unwrap();
    assert_eq!(place.main_fast().as_deref(), Some(m2));

    // No unfinished `--main` note: skips reading `refs/aigit/main`.
    let mut st = DirState::fresh(root.to_str().unwrap());
    st.repo.main = Some(m1.into());
    st.inbox.notes.push(Note::new(
        crate::core::delivery::note::RecipientSpec::one(""),
        TELL,
        "plain",
        true,
        vec![],
        "fix".into(),
    ));
    main_after_landing(&place, &mut st);
    assert_eq!(st.repo.main.as_deref(), Some(m1));

    // Finished `--main` note: also skips reading `refs/aigit/main`.
    let mut done = Note::new(
        crate::core::delivery::note::RecipientSpec::one(""),
        TELL,
        "done",
        true,
        vec![],
        "fix".into(),
    );
    done.premise_mut().main = Some(m1.into());
    done.finish(100);
    st.inbox.notes.push(done);
    main_after_landing(&place, &mut st);
    assert_eq!(st.repo.main.as_deref(), Some(m1));

    // Unfinished `--main` note: refreshes `state.repo.main` from `refs/aigit/main`.
    let mut live = Note::new(
        crate::core::delivery::note::RecipientSpec::one(""),
        TELL,
        "live",
        true,
        vec![],
        "fix".into(),
    );
    live.premise_mut().main = Some(m1.into());
    st.inbox.notes.push(live);
    main_after_landing(&place, &mut st);
    assert_eq!(st.repo.main.as_deref(), Some(m2));

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn reconcile_after_wait_releases_lock_and_discards_stale_snapshot_after_session_and_version_advance()
 {
    let (root, place, dir) = make_fake_place("stale-switch-v2");
    let data = place.data();
    let _state_path = seed_state(&place, &dir, |st| {
        st.session.id = Some("s1".into());
        st.session.hook_seq = 5;
        st.repo.change = Some("c1".into());
        st.repo.version = Some("v1".into());
        st.repo.main = Some("m1".into());
    });

    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let calls = AtomicUsize::new(0);
    let target = WaitTarget {
        host: None,
        change: Some("c1"),
        version: Some("v1"),
        entry: 7,
        snap_session: &Some("s1".into()),
        snap_seq: 5,
        snap_main: Some("m1"),
        snap_stir_seq: 0,
    };

    let res = std::thread::scope(|s| {
        let dir_ref = &dir;
        let target_ref = &target;
        let calls_ref = &calls;
        let waiter = s.spawn(move || {
            reconcile_after_wait(&place, dir_ref, target_ref, || {
                calls_ref.fetch_add(1, Ordering::SeqCst);
                let _ = entered_tx.send(());
                release_rx
                    .recv_timeout(Duration::from_secs(5))
                    .expect("release barrier");
                Ok(rejected_prepared(
                    "c1",
                    "v1",
                    "m1",
                    7,
                    vec!["stale.rs"],
                    false,
                    Some(vec!["f.txt"]),
                ))
            })
        });

        entered_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("fetch entered outside lock");
        // Directory lock must be free during fetch: switch to s2 and publish v2.
        let mut other = state::lock(&data, &dir).unwrap();
        other.state.switch_session("s2".into());
        other.state.session.hook_seq = 6;
        other.state.repo.version = Some("v2".into());
        other.state.repo.main = Some("m2".into());
        other.state.repo.main_conflict = None;
        other.save(false).unwrap();
        drop(other);

        let _ = release_tx.send(());
        waiter.join().unwrap()
    });

    assert!(res.is_none(), "superseded turn must return None");
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "stale turn after version advance must fetch once"
    );
    let after = state::lock(&data, &dir).unwrap();
    assert_eq!(after.state.session.id.as_deref(), Some("s2"));
    assert_eq!(after.state.repo.version.as_deref(), Some("v2"));
    assert_eq!(after.state.repo.main.as_deref(), Some("m2"));
    assert!(after.state.repo.main_conflict.is_none());
    assert!(after.state.note(CORE, "land-failed:7").is_none());

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn reconcile_after_wait_merges_without_retry_when_on_event_and_tell_update_during_fetch() {
    let (root, place, dir) = make_fake_place("merge-on-event");
    let data = place.data();
    let _state_path = seed_state(&place, &dir, |st| {
        st.session.id = Some("s1".into());
        st.session.hook_seq = 5;
        st.repo.change = Some("c1".into());
        st.repo.version = Some("v1".into());
        st.repo.main = Some("m1".into());
    });

    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let calls = AtomicUsize::new(0);
    let target = WaitTarget {
        host: None,
        change: Some("c1"),
        version: Some("v1"),
        entry: 7,
        snap_session: &Some("s1".into()),
        snap_seq: 5,
        snap_main: Some("m1"),
        snap_stir_seq: 0,
    };

    let res = std::thread::scope(|s| {
        let dir_ref = &dir;
        let target_ref = &target;
        let calls_ref = &calls;
        let waiter = s.spawn(move || {
            reconcile_after_wait(&place, dir_ref, target_ref, || {
                calls_ref.fetch_add(1, Ordering::SeqCst);
                let _ = entered_tx.send(());
                release_rx
                    .recv_timeout(Duration::from_secs(5))
                    .expect("release barrier");
                // Snapshot captured before on-event/tell moved main to m2.
                Ok(rejected_prepared(
                    "c1",
                    "v1",
                    "m1",
                    7,
                    vec![],
                    false,
                    Some(vec!["f.txt"]),
                ))
            })
        });

        entered_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("fetch entered outside lock");
        let mut other = state::lock(&data, &dir).unwrap();
        other.state.inbox.stir_seq = 1;
        other.state.inbox.event_seq = 11;
        other.state.repo.main = Some("m2".into());
        other.state.repo.main_conflict = Some(MainConflict {
            paths: vec!["g.txt".into()],
            ..MainConflict::default()
        });
        other.state.put(
            Note::new(
                crate::core::delivery::note::RecipientSpec::one(""),
                TELL,
                "during-fetch",
                true,
                vec![],
                "check me".into(),
            ),
            false,
        );
        other.save(false).unwrap();
        drop(other);

        let _ = release_tx.send(());
        waiter.join().unwrap()
    });

    let locked = res.expect("fresh turn must return locked state without retry");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(locked.state.repo.main.as_deref(), Some("m2"));
    assert_eq!(
        locked
            .state
            .repo
            .main_conflict
            .as_ref()
            .map(|c| c.paths.as_slice()),
        Some(&["g.txt".to_string()][..])
    );
    assert!(locked.state.note(TELL, "during-fetch").is_some());
    assert_eq!(
        locked.state.note(CORE, "land-failed:7").unwrap().paths,
        vec!["f.txt"]
    );
    drop(locked);

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn reconcile_after_wait_preserves_land_env_when_new_session_starts_during_fetch() {
    let (root, place, dir) = make_fake_place("s12-during-fetch");
    let data = place.data();
    let _state_path = seed_state(&place, &dir, |st| {
        st.session.id = Some("s1".into());
        st.session.hook_seq = 5;
        st.repo.change = Some("c1".into());
        st.repo.version = Some("v1".into());
        st.repo.main = Some("m1".into());
    });

    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let calls = AtomicUsize::new(0);
    let target = WaitTarget {
        host: None,
        change: Some("c1"),
        version: Some("v1"),
        entry: 8,
        snap_session: &Some("s1".into()),
        snap_seq: 5,
        snap_main: Some("m1"),
        snap_stir_seq: 0,
    };

    let res = std::thread::scope(|s| {
        let dir_ref = &dir;
        let target_ref = &target;
        let calls_ref = &calls;
        let waiter = s.spawn(move || {
            reconcile_after_wait(&place, dir_ref, target_ref, || {
                calls_ref.fetch_add(1, Ordering::SeqCst);
                let _ = entered_tx.send(());
                release_rx
                    .recv_timeout(Duration::from_secs(5))
                    .expect("release barrier");
                Ok(rejected_prepared(
                    "c1",
                    "v1",
                    "m1",
                    8,
                    vec![],
                    true,
                    Some(vec!["f.txt"]),
                ))
            })
        });

        entered_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("fetch entered outside lock");
        // New session starts on the same change/version during post-wait status fetch.
        let mut other = state::lock(&data, &dir).unwrap();
        other.state.switch_session("s2".into());
        other.state.session.hook_seq = 6;
        other.save(false).unwrap();
        drop(other);

        let _ = release_tx.send(());
        waiter.join().unwrap()
    });

    assert!(res.is_none(), "stale s1 turn must return None");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let after = state::lock(&data, &dir).unwrap();
    assert_eq!(after.state.session.id.as_deref(), Some("s2"));
    assert_eq!(after.state.session.hook_seq, 6);
    assert_eq!(
        after.state.note(CORE, "land-env:8").unwrap().paths,
        vec!["f.txt"]
    );
    assert!(serde_json::to_value(&after.state).unwrap()["landing"]["reported_env_entry"].is_null());

    let _ = std::fs::remove_dir_all(&root);
}
