//! Kernel event stream filtering and snapshot consistency (`publish::events`).

use crate::event_storage as storage;

use crate::common::{Lab, event_storage::EventStorage};
use serde_json::json;

// 大量全仓 main_advanced 事件不会挤掉工作目录 status/sync 的 200 条事件窗口。
#[test]
fn events_exclude_prevents_main_advanced_starvation_in_report() {
    let lab = Lab::new("events-exclude");
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "mine");
    lab.ok(&w, &["sync"]);
    let change = lab.change(&w);

    // Inject >210 durable main_advanced events followed by a change-specific event.
    let mut events = Vec::with_capacity(217);
    for i in 0..215 {
        events.push((
            "main_advanced".to_owned(),
            None,
            format!(r#"{{"to":"m{i}"}}"#),
        ));
    }
    events.push((
        "conflict_found".to_owned(),
        Some(change.clone()),
        r#"{"paths":["f.txt"],"with":null}"#.to_owned(),
    ));
    let conflict_index = events.len() - 1;
    // Trailing main_advanced after conflict_found.
    events.push((
        "main_advanced".to_owned(),
        None,
        r#"{"to":"m_tail"}"#.to_owned(),
    ));
    let seqs = storage::append_many(&lab, &events, true);
    let last_seq = seqs[214];
    let conflict_seq = seqs[conflict_index];
    let tail_seq = *seqs.last().unwrap();
    assert!(conflict_seq > last_seq);

    // Read-only status still sees conflict_found despite 215 preceding main_advanced events.
    let st = lab.ok(&w, &["status"]);
    let evs = st["events"].as_array().unwrap();
    assert!(
        evs.iter()
            .any(|e| e["kind"] == "conflict_found" && e["seq"] == conflict_seq),
        "conflict_found must not be starved by main_advanced: {st}"
    );
    assert!(evs.iter().all(|e| e["kind"] != "main_advanced"));

    // Direct events request with exclude advances next past trailing excluded events.
    let direct = lab
        .request(json!({
            "op": "events",
            "since": 0,
            "change": change,
            "limit": 50,
            "exclude": ["main_advanced"],
        }))
        .json;
    assert_eq!(direct["next"], tail_seq, "{direct}");
}

// publish::events 带 exclude 在并发写入下共用同一读快照，游标 next 不会越过并发事件。
#[test]
fn events_exclude_uses_one_snapshot_and_does_not_skip_concurrent_events() {
    let lab = Lab::new("events-exclude-snap");
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "mine");
    lab.quiet(&w, &["publish"]);
    let change = lab.change(&w);

    // Seed a trailing excluded event so query 2 advances `next` past it.
    let before_seq = storage::append_many(
        &lab,
        &[("main_advanced".to_owned(), None, "{}".to_owned())],
        false,
    )[0];

    let gate = lab.root.join("events-snap-gate");
    std::fs::create_dir_all(&gate).unwrap();
    let pause = format!("events_exclude_after_select={}", gate.display());
    let req = json!({
        "protocol": 2,
        "op": "events",
        "since": 0,
        "change": change,
        "limit": 50,
        "exclude": ["main_advanced"],
    })
    .to_string();

    let (first_res, concurrent_seq) = std::thread::scope(|s| {
        let reader = s.spawn(|| {
            lab.run(
                &lab.repo(),
                &["request"],
                &[
                    ("AIGIT_NO_RUNNER", "1"),
                    ("AIGIT_TEST_PAUSE", pause.as_str()),
                ],
                Some(&req),
            )
        });
        lab.wait_until("reader paused between selects", || {
            gate.join("reached").exists() || reader.is_finished()
        });
        assert!(gate.join("reached").exists(), "pause point must be hit");

        // Another writer commits a non-excluded event while reader is between query 1 and query 2.
        let concurrent_seq = storage::append_many(
            &lab,
            &[(
                "conflict_found".to_owned(),
                Some(change.clone()),
                r#"{"paths":["f.txt"]}"#.to_owned(),
            )],
            false,
        )[0];

        std::fs::write(gate.join("go"), "").unwrap();
        (reader.join().unwrap(), concurrent_seq)
    });

    assert_eq!(first_res.code, 0, "{} {}", first_res.out, first_res.err);
    assert!(concurrent_seq > before_seq);
    let next = first_res.json["next"].as_i64().unwrap();
    // It may stop short of `before_seq`: past left-out events the place
    // jumps only as far as is already on the disk.
    assert!(
        next <= before_seq,
        "next must not jump past concurrent event {concurrent_seq}: {}",
        first_res.out
    );

    // Next poll from `next` must observe the concurrent event.
    let follow = lab
        .request(json!({
            "op": "events",
            "since": next,
            "change": change,
            "limit": 50,
            "exclude": ["main_advanced"],
        }))
        .json;
    let evs = follow["events"].as_array().unwrap();
    assert!(
        evs.iter()
            .any(|e| e["seq"] == concurrent_seq && e["kind"] == "conflict_found"),
        "concurrent event was lost: {follow}"
    );
}

/// Events put straight into the data, as nothing else hands them out:
/// none of them is on the disk yet (`events_durable` stays where it was).
fn seed_events(lab: &Lab, n: usize) -> (i64, i64) {
    let low = durable(lab);
    let notes = vec![("note".to_owned(), None, "{}".to_owned()); n];
    let seqs = storage::append_many(lab, &notes, false);
    (low, seqs.last().copied().unwrap_or(low))
}

fn durable(lab: &Lab) -> i64 {
    storage::durable(lab)
}

#[test]
fn event_wait_is_optional_and_only_valid_on_a_standalone_read() {
    let lab = Lab::new("events-wait-check");
    let since = durable(&lab);
    for wait in [json!(-1), json!(1.5), json!("1")] {
        let reply = lab.request(json!({"op":"events", "wait_ms":wait}));
        assert_eq!(reply.json["error"], "usage", "{}", reply.out);
    }
    let nested = lab.request(json!({"op":"changes", "ids":[], "events":{"wait_ms":0}}));
    assert_eq!(nested.json["error"], "usage", "{}", nested.out);
    let plain = lab.request(json!({"op":"events", "since":since}));
    for wait in [json!(0), json!(null)] {
        let reply = lab.request(json!({"op":"events", "since":since, "wait_ms":wait}));
        assert_eq!(plain.json, reply.json);
    }
}

#[test]
fn wait_checks_durable_cursor_even_without_another_file_write() {
    let lab = Lab::new("events-wait-watermark");
    let (since, last) = seed_events(&lab, 2);
    let args = json!({"op":"events", "since":since, "on_disk":true, "wait_ms":20});
    let empty = lab.request(args);
    assert_eq!(empty.json["events"], json!([]), "{}", empty.out);
    assert_eq!(empty.json["next"], since);
    assert_eq!(durable(&lab), since);

    let gate = lab.root.join("await-sync");
    std::fs::create_dir(&gate).unwrap();
    let pause = format!("events_wait={}", gate.display());
    let req = json!({"protocol":2, "op":"events", "since":since, "on_disk":true,
                     "wait_ms":30000, "kinds":["note"], "limit":1})
    .to_string();
    let result = std::thread::scope(|scope| {
        let reader = scope.spawn(|| {
            lab.run(
                &lab.repo(),
                &["request"],
                &[("AIGIT_NO_RUNNER", "1"), ("AIGIT_TEST_PAUSE", &pause)],
                Some(&req),
            )
        });
        lab.wait_until("empty on-disk event read", || {
            gate.join("reached").exists() || reader.is_finished()
        });
        assert!(gate.join("reached").exists());
        let db = aigit_store::Database::open(&lab.data().join("state.db"), false).unwrap();
        db.sync_events().unwrap();
        std::fs::write(gate.join("go"), "").unwrap();
        reader.join().unwrap()
    });
    assert_eq!(result.code, 0, "{} {}", result.err, result.out);
    assert_eq!(result.json["events"].as_array().unwrap().len(), 1);
    assert_eq!(result.json["events"][0]["seq"], last - 1);
    assert_eq!(result.json["next"], last - 1);
    let tail = lab.request(json!({"op":"events", "since":last - 1, "wait_ms":30000}));
    assert_eq!(tail.json["events"][0]["seq"], last);
}

#[test]
fn waiting_ahead_of_durable_replies_with_the_final_clamped_cursor() {
    let lab = Lab::new("events-wait-ahead");
    let (before, last) = seed_events(&lab, 2);
    assert!(before < last);
    let gate = lab.root.join("await-final-cursor");
    std::fs::create_dir(&gate).unwrap();
    let pause = format!("events_wait={}", gate.display());
    let req = json!({"protocol":2, "op":"events", "since":last, "on_disk":true,
                     "wait_ms":500, "limit":1})
    .to_string();
    let result = std::thread::scope(|scope| {
        let reader = scope.spawn(|| {
            lab.run(
                &lab.repo(),
                &["request"],
                &[("AIGIT_NO_RUNNER", "1"), ("AIGIT_TEST_PAUSE", &pause)],
                Some(&req),
            )
        });
        lab.wait_until("initial clamped cursor", || {
            gate.join("reached").exists() || reader.is_finished()
        });
        assert!(gate.join("reached").exists());
        let db = aigit_store::Database::open(&lab.data().join("state.db"), false).unwrap();
        db.sync_events().unwrap();
        std::fs::write(gate.join("go"), "").unwrap();
        reader.join().unwrap()
    });
    assert_eq!(result.code, 0, "{} {}", result.err, result.out);
    assert_eq!(result.json["events"], json!([]));
    assert_eq!(result.json["next"], last);
}

#[test]
fn waiting_reader_notices_external_main_even_when_git_packs_the_ref() {
    let lab = Lab::new("wait-external-main");
    let repo = lab.repo();
    let parent = lab.main();
    let tree = lab.git(&repo, &["rev-parse", &format!("{parent}^{{tree}}")]);
    let next = lab.git(
        &repo,
        &["commit-tree", &tree, "-p", &parent, "-m", "external"],
    );
    let since = durable(&lab).to_string();
    let gate = lab.root.join("before-ref-update");
    std::fs::create_dir(&gate).unwrap();
    let pause = format!("events_wait={}", gate.display());
    let result = std::thread::scope(|scope| {
        let reader = scope.spawn(|| {
            lab.run(
                &repo,
                &[
                    "events",
                    "--since",
                    &since,
                    "--wait",
                    "30",
                    "--kind",
                    "main_advanced",
                ],
                &[("AIGIT_NO_RUNNER", "1"), ("AIGIT_TEST_PAUSE", &pause)],
                None,
            )
        });
        lab.wait_until("waiting before ref update", || {
            gate.join("reached").exists() || reader.is_finished()
        });
        assert!(gate.join("reached").exists());
        lab.git(&repo, &["update-ref", crate::common::MAIN, &next, &parent]);
        lab.git(&repo, &["pack-refs", "--all"]);
        std::fs::write(gate.join("go"), "").unwrap();
        reader.join().unwrap()
    });
    assert_eq!(result.code, 0, "{} {}", result.err, result.out);
    assert_eq!(
        result.json["events"][0]["data"]["to"], next,
        "{}",
        result.out
    );
}

#[test]
fn waiting_reader_reconciles_a_temporary_loose_shadow() {
    let lab = Lab::new("wait-packed-shadow");
    let repo = lab.repo();
    let parent = lab.main();
    lab.git(&repo, &["pack-refs", "--all", "--prune"]);
    let next = lab.git(
        &repo,
        &["commit-tree", "HEAD^{tree}", "-p", &parent, "-m", "shadow"],
    );
    let gate = lab.root.join("before-shadow");
    std::fs::create_dir(&gate).unwrap();
    let pause = format!("events_wait={}", gate.display());
    let req = json!({"protocol":2, "op":"events", "since":durable(&lab),
                     "wait_ms":30000, "kinds":["main_advanced"]})
    .to_string();
    let result = std::thread::scope(|scope| {
        let reader = scope.spawn(|| {
            lab.run(
                &repo,
                &["request"],
                &[("AIGIT_NO_RUNNER", "1"), ("AIGIT_TEST_PAUSE", &pause)],
                Some(&req),
            )
        });
        lab.wait_until("waiting before shadow", || {
            gate.join("reached").exists() || reader.is_finished()
        });
        assert!(gate.join("reached").exists());
        lab.git(&repo, &["update-ref", crate::common::MAIN, &next, &parent]);
        assert_eq!(lab.request(json!({"op":"main"})).code, 0);
        std::fs::remove_file(repo.join(".git").join(crate::common::MAIN)).unwrap();
        assert_eq!(lab.main(), parent);
        std::fs::write(gate.join("go"), "").unwrap();
        reader.join().unwrap()
    });
    assert_eq!(result.code, 0, "{} {}", result.err, result.out);
    assert_eq!(result.json["events"][0]["data"]["to"], next);
    assert_eq!(
        result.json["events"][1]["data"]["to"], parent,
        "{}",
        result.out
    );
}

#[test]
fn waiting_process_resumes_from_the_same_cursor_after_compaction() {
    use aigit_store::{Database, Durability};
    use std::fs;

    let lab = Lab::new("events-wait-compact");
    // Pause after an empty poll but before the waiter syncs the unissued note.
    let (_, since) = seed_events(&lab, 1);
    let gate = lab.root.join("first-poll");
    fs::create_dir(&gate).unwrap();
    let pause = format!("durable_checked={}", gate.display());
    let path = lab.data().join("state.db");
    let (result, seq) = std::thread::scope(|scope| {
        let waiter = scope.spawn(|| {
            lab.run(
                &lab.repo(),
                &["events", "--since", &since.to_string(), "--wait", "30"],
                &[("AIGIT_NO_RUNNER", "1"), ("AIGIT_TEST_PAUSE", &pause)],
                None,
            )
        });
        lab.wait_until("first events poll", || {
            gate.join("reached").exists() || waiter.is_finished()
        });
        assert!(gate.join("reached").exists());
        let db = Database::open(&path, false).unwrap();
        for n in 0..12 {
            db.write(Durability::Buffered, |tx| -> std::io::Result<()> {
                tx.put(vec![255], vec![n; 96 * 1024]);
                Ok(())
            })
            .unwrap();
        }
        assert!(fs::metadata(&path).unwrap().len() < 1024 * 1024);
        let seq = storage::append_many(&lab, &[("note".into(), None, "{}".into())], true)[0];
        fs::write(gate.join("go"), "").unwrap();
        (waiter.join().unwrap(), seq)
    });
    assert_eq!(result.code, 0, "{} {}", result.err, result.out);
    assert_eq!(seq, since + 1);
    assert_eq!(result.json["events"].as_array().unwrap().len(), 1);
    assert_eq!(result.json["events"][0]["seq"], seq);
    assert_eq!(result.json["next"], seq);
    assert_eq!(durable(&lab), seq);
}

// M11: a reader that saw the durable mark low and was overtaken while it
// waited for the write lock does not pull the mark back down.
#[test]
fn the_durable_mark_only_goes_up() {
    let lab = Lab::new("durable-up");
    lab.connect("w1");
    let (low, newest) = seed_events(&lab, 6);
    let gate = lab.root.join("durable-gate");
    std::fs::create_dir_all(&gate).unwrap();
    let pause = format!("durable_checked={}", gate.display());
    let short = json!({"protocol": 2, "op": "events", "since": low, "limit": 2}).to_string();
    let slow = std::thread::scope(|s| {
        let reader = s.spawn(|| {
            lab.run(
                &lab.repo(),
                &["request"],
                &[
                    ("AIGIT_NO_RUNNER", "1"),
                    ("AIGIT_TEST_PAUSE", pause.as_str()),
                ],
                Some(&short),
            )
        });
        lab.wait_until("reader checked the mark", || {
            gate.join("reached").exists() || reader.is_finished()
        });
        assert!(gate.join("reached").exists(), "pause point must be hit");
        let all = lab.request(json!({"op": "events", "since": low, "limit": 100}));
        assert_eq!(all.json["next"], newest, "{}", all.out);
        assert_eq!(durable(&lab), newest);
        std::fs::write(gate.join("go"), "").unwrap();
        reader.join().unwrap()
    });
    assert_eq!(slow.json["next"], low + 2, "{}", slow.out);
    assert_eq!(durable(&lab), newest, "the mark went back down");
}

// #8/#9: `changes` with `events` reads both in one go and, when everything it
// hands out is already on the disk, writes nothing; the reader's place is
// its own (`since`), nothing kept for it moves.
#[test]
fn status_with_events_reads_once_and_writes_nothing_when_all_is_on_disk() {
    let lab = Lab::new("status-events");
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "mine");
    lab.quiet(&w, &["sync"]);
    let change = lab.change(&w);
    let ask = json!({"op": "changes", "ids": [change],
        "events": {"since": 0, "exclude": ["main_advanced"]}});
    let first = lab.request(ask.clone());
    assert_eq!(first.code, 0, "{}", first.out);
    let evs = first.json["events"].as_array().unwrap();
    assert!(evs.iter().any(|e| e["kind"] == "opened"), "{}", first.out);
    assert_eq!(first.json["changes"][0]["id"], change);
    let next = first.json["next"].as_i64().unwrap();
    let store = EventStorage::open(&lab);
    assert!(store.durable() >= next);
    let version = store.data_version();
    let again = lab.request(ask);
    assert_eq!(again.code, 0, "{}", again.out);
    assert_eq!(again.json["events"], first.json["events"], "{}", again.out);
    assert_eq!(
        store.data_version(),
        version,
        "a read with all on the disk wrote"
    );

    let bad = lab.request(json!({"op": "changes", "ids": [change], "events": 3}));
    assert_eq!(bad.json["error"], "usage", "{}", bad.out);
}

// L10: every event number an answer hands out, `opened_seq` too, is on the
// disk before the answer leaves.
#[test]
fn a_handed_out_opened_seq_is_on_the_disk() {
    let lab = Lab::new("opened-durable");
    let w = lab.connect("w1");
    let (_, newest) = seed_events(&lab, 3);
    lab.set_line(&w, "f.txt", 2, "mine");
    let published = lab.quiet(&w, &["publish"]);
    let opened = published["status"]["change"]["opened_seq"]
        .as_i64()
        .unwrap();
    assert!(opened > newest, "{published}");
    assert!(durable(&lab) >= opened, "{published}");
}
