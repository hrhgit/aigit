//! Events delivered on either side of the cleanup lock release.

use crate::common::{DISK, Lab, make_tagged_cache};
use aigit_plugin_kit::{fsutil, platform, testing::wait_for_ok};
use serde_json::{Value, json};
use std::fs;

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
    let out = lab.disk(&["_resume"]);
    assert_eq!(out.code, 0, "{out:?}");
    wait_for_ok("清理续上", || {
        (!cache.exists()).then_some(()).ok_or("还没清理")
    });
}

#[test]
fn last_event_starts_a_full_round_after_delivery() {
    if !platform::supports_process_table() {
        return;
    }
    for point in [
        "after_review_verify",
        "before_sweep_unlock",
        "after_sweep_unlock",
    ] {
        let lab = Lab::new("event-handoff");
        let gate = lab.root.join("pause");
        let spec = format!("{point}:{}", gate.display());
        make_tagged_cache(&lab.repo(), "target", 20_000, 4096);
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
            wait_for_ok("第一圈到达暂停点", || {
                gate.join("reached").exists().then_some(()).ok_or("未到达")
            });
            let late = make_tagged_cache(&lab.repo(), "build", 20_000, 4096);
            let event = [json!({"kind": "landed"})];
            let out = lab.on_event_env(&event, &[]);
            assert_eq!(out.code, 0, "{}", out.err);
            if point != "after_sweep_unlock" {
                let out = lab.on_event_env(&event, &[]);
                assert_eq!(out.code, 0, "{}", out.err);
                assert!(mark.is_file(), "{point}");
                // A direct sweep that hits the same lock shares the marker.
                assert_eq!(lab.sweep().code, 0);
            }
            fs::write(gate.join("go"), b"1").unwrap();
            assert_eq!(first.join().unwrap().code, 0);
            wait_for_ok("最后事件后的清理完成", || {
                let records: Vec<Value> = fs::read_to_string(&log)
                    .unwrap_or_default()
                    .lines()
                    .filter_map(|line| serde_json::from_str(line).ok())
                    .collect();
                if late.exists()
                    || mark.exists()
                    || fsutil::probe_lock_busy(&lab.data_dir().join("disk/lock")).unwrap()
                {
                    return Err(format!("{point}: {records:?}"));
                }
                assert_eq!(records.len(), 2, "{point}: {records:?}");
                assert_eq!(records[1]["cleaned"], 1, "{records:?}");
                let trigger = if point == "after_sweep_unlock" {
                    "event"
                } else {
                    "pending"
                };
                assert_eq!(records[1]["trigger"], trigger, "{records:?}");
                Ok(())
            });
        });
    }
}
