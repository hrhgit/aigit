//! Events delivered on either side of the cleanup lock release.

use crate::common::{DISK, Lab, make_tagged_cache};
use aigit_plugin_kit::{fsutil, platform, testing::wait_for_ok};
use serde_json::{Value, json};
use std::fs;
use std::path::Path;

#[test]
fn refresh_recovers_a_sweep_killed_after_consuming_the_event() {
    if !platform::supports_process_table() {
        return;
    }
    let lab = Lab::new("resume");
    lab.install();
    let cache = make_tagged_cache(&lab.repo(), "target", 20_000, 4096);
    let gate = lab.root.join("pause");
    let mut child = lab
        .command(DISK, &lab.repo())
        .env("AIGIT_EXE", &lab.aigit)
        .env(
            "AIGIT_DISK_TEST_PAUSE",
            format!("after_review_verify:{}", gate.display()),
        )
        .arg("sweep")
        .spawn()
        .unwrap();
    wait_for_ok("清理已经开始", || {
        gate.join("reached").exists().then_some(()).ok_or("未到达")
    });
    child.kill().unwrap();
    child.wait().unwrap();
    let out = lab.disk(&["_tick"]);
    assert_eq!(out.code, 0, "{out:?}");
    wait_for_ok("清理续上", || {
        (!cache.exists()).then_some(()).ok_or("还没清理")
    });
}

fn wait_for_pause(gate: &Path) {
    wait_for_ok("清理进程到达暂停点", || {
        gate.join("reached").exists().then_some(()).ok_or("未到达")
    });
}

fn resume(gate: &Path) {
    fs::write(gate.join("go"), b"1").unwrap();
}

#[test]
fn last_event_starts_a_full_round_after_delivery() {
    if !platform::supports_process_table() {
        return;
    }
    #[derive(PartialEq)]
    enum WorkerTurn {
        Locked,
        First,
        During,
        Last,
    }
    use WorkerTurn::*;

    // Each entry is (trigger, caches cleaned) for one completed sweep.
    for (point, worker_turn, expected) in [
        (
            "after_review_verify",
            Locked,
            &[("sweep", 1), ("pending", 1)][..],
        ),
        (
            "before_sweep_unlock",
            Locked,
            &[("sweep", 1), ("pending", 1)],
        ),
        ("after_sweep_unlock", First, &[("sweep", 1), ("event", 1)]),
        // A busy worker marks another round while the original sweep holds the lock.
        (
            "after_sweep_unlock",
            During,
            &[("sweep", 1), ("pending", 1), ("pending", 0)],
        ),
        // The event worker has started but the original sweep takes the marker
        // first. The worker still runs, now with nothing left to clean.
        (
            "after_sweep_unlock",
            Last,
            &[("sweep", 1), ("pending", 1), ("event", 0)],
        ),
    ] {
        let lab = Lab::new("event-handoff");
        let gate = lab.root.join("pause");
        let mut spec = format!("{point}:{}", gate.display());
        let second = lab.root.join("second");
        if worker_turn == During {
            // Let the first unlock through and stop at the second one.
            fs::create_dir(&second).unwrap();
            resume(&second);
            spec.push_str(&format!(",before_sweep_unlock:{}", second.display()));
        }
        let initial = make_tagged_cache(&lab.repo(), "target", 20_000, 4096);
        let log = lab.data_dir().join("disk/sweep.log");
        let mark = lab.data_dir().join("disk/pending");
        std::thread::scope(|scope| {
            let first = scope.spawn(|| {
                lab.exec(
                    DISK,
                    &lab.repo(),
                    &["sweep"],
                    &[
                        ("AIGIT_EXE", lab.aigit.to_str().unwrap()),
                        ("AIGIT_DISK_TEST_PAUSE", &spec),
                    ],
                    None,
                )
            });
            wait_for_pause(&gate);
            let late = make_tagged_cache(&lab.repo(), "build", 20_000, 4096);
            let event = [json!({"kind": "landed"})];
            let worker_gate = lab.root.join("worker");
            let worker_spec = format!("before_sweep_lock:{}", worker_gate.display());
            let out = lab.on_event_env(&event, &[("AIGIT_DISK_TEST_PAUSE", &worker_spec)]);
            assert_eq!(out.code, 0, "{}", out.err);
            if worker_turn == Locked {
                let out = lab.on_event_env(&event, &[]);
                assert_eq!(out.code, 0, "{}", out.err);
                assert!(mark.is_file(), "{point}");
                // A direct sweep that hits the same lock shares the marker.
                assert_eq!(lab.sweep().code, 0);
            } else {
                wait_for_pause(&worker_gate);
                assert!(mark.is_file());
                if worker_turn == First {
                    resume(&worker_gate);
                    wait_for_ok("事件进程先清理", || {
                        (!late.exists()).then_some(()).ok_or("还没清理")
                    });
                }
                if worker_turn == During {
                    fs::remove_file(second.join("go")).unwrap();
                    fs::remove_file(second.join("reached")).unwrap();
                }
            }
            resume(&gate);
            if worker_turn == During {
                wait_for_pause(&second);
                assert!(!mark.exists());
                let logged = fs::metadata(&log).unwrap().len();
                resume(&worker_gate);
                // The marker appears before the worker retries the lock. Wait
                // for its busy output too, so the retry also sees the held lock.
                wait_for_ok("事件进程遇忙退出", || {
                    let reported = fs::metadata(&log).unwrap().len() > logged;
                    (mark.is_file() && reported).then_some(()).ok_or("还没结束")
                });
                resume(&second);
            }
            assert_eq!(first.join().unwrap().code, 0);
            if worker_turn == Last {
                assert!(!late.exists());
                resume(&worker_gate);
            }
            wait_for_ok("最后事件后的清理完成", || {
                if fsutil::probe_lock_busy(&lab.data_dir().join("disk/lock")).unwrap() {
                    return Err(format!("{point}: 清理还在运行"));
                }
                let records: Vec<Value> = fs::read_to_string(&log)
                    .unwrap_or_default()
                    .lines()
                    .filter_map(|line| serde_json::from_str(line).ok())
                    .collect();
                if late.exists() || mark.exists() || records.len() < expected.len() {
                    return Err(format!("{point}: {records:?}"));
                }
                assert!(!initial.exists());
                assert_eq!(records.len(), expected.len(), "{point}: {records:?}");
                for (record, &(trigger, cleaned)) in records.iter().zip(expected) {
                    assert_eq!(record["trigger"], trigger, "{records:?}");
                    assert_eq!(record["cleaned"], cleaned, "{records:?}");
                    assert_eq!(record["status"], "done", "{records:?}");
                    assert_eq!(record["failed"], 0, "{records:?}");
                }
                Ok(())
            });
        });
    }
}
