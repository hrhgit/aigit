//! What a batch of landings costs while other changes are open: conflicts
//! are worked out once after the batch, outside the queue's lock, not once
//! per landing inside it (docs/core/merge.md, docs/core/performance/queue.md).
mod common;

use common::{Lab, helper_version};
use serde_json::json;
use std::time::Instant;

fn conflict_snapshot(lab: &Lab, change: &str) -> (usize, usize) {
    let db = common::native_db(lab);
    db.read(|db| {
        let stale = db.scan(&[29]..&[30], false, usize::MAX)?.len();
        let with_change = db
            .scan(&[27]..&[28], false, usize::MAX)?
            .into_iter()
            .filter(|(_, bytes)| {
                let row: serde_json::Value = serde_json::from_slice(bytes).unwrap();
                row["a"].as_str() == Some(change) || row["b"].as_str() == Some(change)
            })
            .count();
        Ok::<_, std::io::Error>((stale, with_change))
    })
    .unwrap()
}

/// `open` changes that are only published and `queued` changes that are
/// asked to land, each in a file of its own. Returns the queued changes.
fn changes(lab: &Lab, open: usize, queued: usize) -> Vec<String> {
    let main = lab.main();
    // Hold entries in line with a named check during setup so all K land
    // together in one `pass` batch once the check is removed.
    lab.git(&lab.repo(), &["config", "aigit.preLand", "hold"]);
    let mut asked = vec![];
    for i in 0..open + queued {
        let change = format!("{:032x}", i + 1);
        let file = format!("f{i:03}.txt");
        let commit = helper_version(lab, &change, &main, &main, &file, &format!("{i}\n"));
        let r = lab.request(json!({"op": "publish", "change": change, "commit": commit}));
        assert_eq!(r.code, 0, "{}", r.out);
        if i >= open {
            let r = lab.request(json!({"op": "enqueue", "change": change, "version": commit}));
            assert_eq!(r.code, 0, "{}", r.out);
            asked.push(change);
        }
    }
    asked
}

/// How long one `queue run` takes for the batch, in milliseconds.
fn run_ms(lab: &Lab) -> u128 {
    lab.git(&lab.repo(), &["config", "--unset-all", "aigit.preLand"]);
    let began = Instant::now();
    let r = lab.run(
        &lab.repo(),
        &["queue", "run"],
        &[("AIGIT_NO_RUNNER", "1")],
        None,
    );
    let took = began.elapsed().as_millis();
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    took
}

// 一批落地之后冲突已经按最后的主干算好：没有留下“要重算”的记号，落地的改动不再
// 出现在冲突里，还开着的改动和主干的冲突照样报出来。
#[test]
fn conflicts_are_up_to_date_after_a_batch() {
    let lab = Lab::new("batch-conflicts");
    let queued = changes(&lab, 3, 3);
    // One more, on the line a queued change also writes: it conflicts with
    // main once that has landed.
    let main = lab.main();
    let late = format!("{:032x}", 99);
    let commit = helper_version(&lab, &late, &main, &main, "f003.txt", "other\n");
    let r = lab.request(json!({"op": "publish", "change": late, "commit": commit}));
    assert_eq!(r.code, 0, "{}", r.out);
    run_ms(&lab);
    // Read before any other command, which would catch up by itself.
    let (owed, with_late) = conflict_snapshot(&lab, &late);
    assert_eq!(owed, 0, "the conflicts were worked out after the batch");
    assert_eq!(with_late, 1, "its conflict, with main as it is now");
    for change in &queued {
        let st = lab
            .request(json!({"op": "changes", "ids": [change], "with": ["landings"]}))
            .json;
        assert_eq!(
            st["changes"][0]["landings"].as_array().map_or(0, Vec::len),
            1,
            "{st}"
        );
    }
    let st = lab
        .request(json!({"op": "changes", "ids": [late], "with": ["conflicts"]}))
        .json;
    let conflicts = st["changes"][0]["conflicts"].as_array().unwrap();
    assert_eq!(conflicts.len(), 1, "{st}");
    assert!(
        conflicts[0]["with"].is_null(),
        "with main, as it is now: {st}"
    );
}

// 量：开着 N 个改动时一次落 K 个，`queue run` 花多久（全量级，打印出来写进
// docs/core/performance/queue.md）。
#[test]
fn batch_landing_with_open_changes() {
    if !common::expensive() {
        return;
    }
    for (open, queued) in [(10, 5), (20, 10), (40, 10), (40, 20)] {
        let lab = Lab::new(&format!("batch-speed-{open}-{queued}"));
        changes(&lab, open, queued);
        let took = run_ms(&lab);
        println!("queue_speed open={open} queued={queued} queue_run_ms={took}");
    }
}
