//! Single-center differential against the last pre-shared binary, 6a1fab4bd~1.
#[path = "kernel_single_diff/center.rs"]
mod center;
#[path = "kernel_single_diff/exceptions.rs"]
mod exceptions;
use crate::common;
use crate::common::MAIN;
use center::{CHANGE, Center};
use serde_json::{Value, json};
use std::path::PathBuf;

fn baseline() -> Option<PathBuf> {
    let p = std::env::var_os("AIGIT_OLD_BIN")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from("/home/user/wt/klandfix-scripts/old-target/release/aigit")
        });
    if !p.is_file() {
        eprintln!("跳过单机旧版差分，找不到 6a1fab4bd~1 程序 {}", p.display());
        return None;
    }
    Some(p)
}

#[derive(Clone, Copy, Debug)]
enum Op {
    Publish,
    Land,
    Revert,
    Rollback,
    Outside,
    Duplicate,
    Close,
    Abandon,
}
fn step(c: &mut Center, op: Op, index: usize, n: usize) -> Value {
    let tip = c.git(&["rev-parse", MAIN]);
    let v = &c.versions[index];
    let body = match op {
        Op::Publish => json!({"op":"publish","change":CHANGE,"commit":v}),
        Op::Land => json!({"op":"enqueue","change":CHANGE,"version":v}),
        Op::Revert => json!({"op":"enqueue","revert":c.last_land.as_ref().unwrap_or(&c.base)}),
        Op::Rollback => json!({"op":"enqueue","to":c.base,"expect":{"main":tip}}),
        Op::Close | Op::Abandon => {
            json!({"op":"close","change":CHANGE,"reason":if matches!(op,Op::Close){"landed"}else{"abandoned"}})
        }
        Op::Outside | Op::Duplicate => {
            let subject = format!("external {n}");
            let msg = if matches!(op, Op::Duplicate) {
                format!("{subject}\n\nAigit-Change: {CHANGE}\nAigit-Version: {v}")
            } else {
                subject
            };
            let sha = c.raw_commit(&tip, &msg);
            c.git(&["update-ref", MAIN, &sha]);
            if matches!(op, Op::Duplicate) {
                c.last_land = Some(sha);
            }
            json!({"op":"main"})
        }
    };
    let answer = c.request(body);
    let post = c.git(&["rev-parse", MAIN]);
    if post != tip {
        c.remember(&post, n);
        if matches!(op, Op::Land) {
            c.last_land = Some(post);
        }
    }
    let [events, changes] = c.observed();
    c.canonical(json!([answer, events, changes]))
}

// ExternalRewrite: main can be moved outside the kernel. Compare every legacy change
// field, allowing the specified reopen, and independently check each lost landing.
fn rewrite(c: &Center) -> Value {
    let before = c.observed();
    let change = &before[1][1]["changes"][0];
    let live: Vec<_> = change["landings"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["reverted"].is_null())
        .map(|r| r["main_commit"].clone())
        .collect();
    let cursor = before[1][1]["last_event"].clone();
    c.git(&["update-ref", MAIN, &c.base]);
    let [_, changes] = c.observed();
    let mut item = changes[1]["changes"][0].clone();
    if c.bin == std::path::Path::new(aigit_test_kit::cargo_bin!("aigit")) {
        let events = c.request(json!({"op":"events","since":cursor}));
        let lost: Vec<_> = events[1]["events"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["kind"] == "reverted")
            .map(|e| {
                assert_eq!(e["data"]["main"], c.base);
                e["data"]["landing"].clone()
            })
            .collect();
        assert_eq!(lost, live);
    }
    if change["close_reason"] == "landed" && !live.is_empty() {
        if c.bin == std::path::Path::new(aigit_test_kit::cargo_bin!("aigit")) {
            assert_eq!(item["state"], "open");
        }
        item["state"] = json!("open");
        item["closed"] = Value::Null;
        item["close_reason"] = Value::Null;
    }
    c.canonical(item)
}

#[test]
fn random_single_center_matches_old_requests_events_and_changes() {
    let Some(old) = baseline() else { return };
    let long = common::expensive();
    let (groups, extra) = if long { (24, 20) } else { (4, 8) };
    for seed in 0..groups {
        let mut a = Center::new(old.clone());
        let mut b = Center::new(aigit_test_kit::cargo_bin!("aigit").into());
        let mut rng = seed + 1u64;
        let mut draw = || {
            rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1);
            (rng >> 32) as usize
        };
        // Publish all three first. LateVersionPromotion and ReachableRollback have
        // their own history below because they intentionally change subsequent state.
        let mut ops = vec![
            (Op::Publish, 0),
            (Op::Land, 0),
            (Op::Duplicate, 0),
            (Op::Publish, 1),
            (Op::Publish, 2),
        ];
        let choices = [
            Op::Land,
            Op::Revert,
            Op::Rollback,
            Op::Outside,
            Op::Duplicate,
            Op::Close,
            Op::Abandon,
            Op::Publish,
        ];
        ops.extend((0..extra).map(|_| (choices[draw() % choices.len()], draw() % 3)));
        for (n, (op, i)) in ops.iter().copied().enumerate() {
            assert_eq!(
                step(&mut a, op, i, n),
                step(&mut b, op, i, n),
                "seed={seed} step={n} {op:?} version={i}"
            );
        }
        assert_eq!(rewrite(&a), rewrite(&b), "ExternalRewrite seed={seed}");
    }
    eprintln!("单机差分 {groups} 组，每组 {} 步（含改写）", extra + 6);
}
