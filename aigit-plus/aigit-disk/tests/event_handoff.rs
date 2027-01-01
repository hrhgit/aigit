//! Events delivered on either side of the cleanup lock release.

use crate::common::{Lab, disk_bin, make_tagged_cache};
use aigit_plugin_kit::fsutil;
use aigit_test_kit::wait_for_ok;
use serde_json::{Value, json};
use std::fs;
use std::path::Path;

#[test]
fn healthy_sweep_does_not_requeue_ordinary_events() {
    let lab = Lab::new("healthy-sweep");
    lab.config_set("aigit-disk.minFree", "0%");
    lab.config_set("aigit-disk.maxProjectSize", "1G");
    let disk = lab.data_dir().join("disk");
    assert_eq!(lab.sweep().code, 0);

    let marked = std::thread::scope(|scope| {
        // 模拟编译结果仍在发布，真实清理拿到锁、写好 sweeping 后停在计量前。
        let publishing = fsutil::lock_shared_checked(&disk.join("build-budget.lock")).unwrap();
        let worker = scope.spawn(|| lab.sweep());
        wait_for_ok("清理已接手本轮", || {
            disk.join("sweeping").exists().then_some(()).ok_or("未开始")
        });
        assert_eq!(lab.disk(&["_tick"]).code, 0);
        assert!(!disk.join("pending").exists());
        for kind in ["version", "version", "landed", "closed", "dir_connected"] {
            let out = lab.on_event_env(&[json!({"kind": kind})], &[]);
            assert_eq!(out.code, 0, "{out:?}");
        }
        let marked = disk.join("pending").exists();
        drop(publishing);
        assert_eq!(worker.join().unwrap().code, 0);
        marked
    });
    let log = fs::read_to_string(disk.join("sweep.log")).unwrap();
    assert!(!marked, "普通事件留下了下一轮：{log}");
    assert_eq!(log.lines().count(), 2, "{log}");
}

#[test]
fn busy_sweep_honors_direct_requests_and_due_version_events() {
    for direct in [true, false] {
        let lab = Lab::new("due-handoff");
        let disk = lab.data_dir().join("disk");
        assert_eq!(lab.sweep().code, 0);
        if !direct {
            // 只有第二种情形到期。写回本轮结果前，version 仍应按上次的时间判断。
            let path = disk.join("state.json");
            let mut state: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            state["last"]["time"] = json!(1);
            fs::write(path, state.to_string()).unwrap();
        }
        let initial = make_tagged_cache(&lab.repo(), "target", 20_000, 4096);
        let (out, late) =
            crate::sweep_race_guards::paused_at(&lab, &["sweep"], "after_review_verify", || {
                assert_eq!(lab.disk(&["_tick"]).code, 0);
                assert!(!disk.join("pending").exists());
                let late = make_tagged_cache(&lab.repo(), "build", 20_000, 4096);
                let request = if direct {
                    lab.sweep()
                } else {
                    lab.on_event_env(&[json!({"kind": "version"})], &[])
                };
                assert_eq!(request.code, 0, "{request:?}");
                assert!(disk.join("pending").is_file());
                late
            });
        assert_eq!(out.code, 0, "{out:?}");
        assert!(!initial.exists() && !late.exists());
        assert!(!disk.join("pending").exists() && !disk.join("sweeping").exists());
        let log = fs::read_to_string(disk.join("sweep.log")).unwrap();
        assert_eq!(log.lines().count(), 3, "{log}");
    }
}

#[test]
fn manual_clean_hands_an_eligible_event_to_a_full_sweep() {
    let lab = Lab::new("manual-event");
    let initial = make_tagged_cache(&lab.repo(), "target", 20_000, 4096);
    let disk = lab.data_dir().join("disk");
    let (out, late) = crate::sweep_race_guards::paused_at(
        &lab,
        &["clean", "--json"],
        "after_review_verify",
        || {
            let late = make_tagged_cache(&lab.repo(), "build", 20_000, 4096);
            let event = lab.on_event_env(&[json!({"kind": "landed"})], &[]);
            assert_eq!(event.code, 0, "{event:?}");
            assert!(disk.join("pending").is_file());
            late
        },
    );
    assert_eq!(out.code, 0, "{out:?}");
    assert!(!initial.exists());
    wait_for_ok("手动清理交接给自动清理", || {
        (!late.exists() && !disk.join("sweeping").exists())
            .then_some(())
            .ok_or("未完成")
    });
}

#[test]
fn refresh_recovers_a_sweep_killed_after_consuming_the_event() {
    recover_interrupted(true);
    recover_interrupted(false);
}

fn recover_interrupted(tick: bool) {
    let lab = Lab::new("resume");
    lab.install();
    // 上一轮刚成功且没清出东西。普通事件和定时检查都只能靠中断标记接手。
    assert_eq!(lab.sweep().code, 0);
    let cache = make_tagged_cache(&lab.repo(), "target", 20_000, 4096);
    let gate = lab.root.join("pause");
    let mut child = lab
        .command(disk_bin(), &lab.repo())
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
    let out = if tick {
        lab.disk(&["_tick"])
    } else {
        lab.on_event_env(&[json!({"kind": "version"})], &[])
    };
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

fn finish_late_worker(gate: &Path, log: &Path) {
    // Wait for the worker's own output (busy result or another sweep) before
    // counting completed rounds. Other workers are paused or have exited.
    let logged = fs::metadata(log).unwrap().len();
    resume(gate);
    wait_for_ok("迟到的事件进程已报告结果", || {
        let reported = fs::metadata(log).unwrap().len() > logged;
        reported.then_some(()).ok_or("还没结束")
    });
}

#[test]
fn late_worker_checks_for_new_events_after_releasing_the_lock() {
    let lab = Lab::new("late-worker");
    let disk = lab.data_dir().join("disk");
    let log = disk.join("sweep.log");
    let before = lab.root.join("before");
    let release = lab.root.join("release");
    let spec = format!(
        "before_sweep_lock:{},before_sweep_unlock:{}",
        before.display(),
        release.display()
    );
    let event = [json!({"kind": "landed"})];
    let initial = make_tagged_cache(&lab.repo(), "target", 20_000, 4096);
    let out = lab.on_event_env(&event, &[("AIGIT_DISK_TEST_PAUSE", &spec)]);
    assert_eq!(out.code, 0, "{out:?}");
    wait_for_pause(&before);
    assert_eq!(lab.sweep().code, 0);
    assert!(!initial.exists());
    resume(&before);
    wait_for_pause(&release);
    assert_eq!(fs::read_to_string(&log).unwrap().lines().count(), 1);

    // 旧事件已经办完，迟到的进程刚检查过没有待办，但还没放锁。
    let late = make_tagged_cache(&lab.repo(), "build", 20_000, 4096);
    assert_eq!(lab.on_event_env(&event, &[]).code, 0);
    assert!(disk.join("pending").exists());
    finish_late_worker(&release, &log);
    assert!(!late.exists());
    assert!(!disk.join("pending").exists());
    assert_eq!(fs::read_to_string(&log).unwrap().lines().count(), 2);
}

#[test]
fn last_event_starts_a_full_round_after_delivery() {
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
        // The original sweep has already taken the event. A late worker must
        // neither put it back while the lock is held nor run it after unlock.
        (
            "after_sweep_unlock",
            During,
            &[("sweep", 1), ("pending", 1)],
        ),
        ("after_sweep_unlock", Last, &[("sweep", 1), ("pending", 1)]),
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
                    disk_bin(),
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
                // Keep the lock until the worker has reported the busy result.
                finish_late_worker(&worker_gate, &log);
                resume(&second);
            }
            assert_eq!(first.join().unwrap().code, 0);
            if worker_turn == Last {
                assert!(!late.exists());
                finish_late_worker(&worker_gate, &log);
            }
            wait_for_ok("最后事件后的清理完成", || {
                // Observing the lock here can itself make the event worker lose
                // both acquisition attempts. Wait for its completed log entry.
                let records: Vec<Value> = fs::read_to_string(&log)
                    .unwrap_or_default()
                    .lines()
                    .filter_map(|line| serde_json::from_str(line).ok())
                    .collect();
                if late.exists()
                    || mark.exists()
                    || mark.with_file_name("sweeping").exists()
                    || records.len() < expected.len()
                {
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
