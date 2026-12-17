//! Observe AIGITDB1 directly. A request issued here could reconcile the
//! center or flush events before the tests have checked the original state.
use crate::common::Lab;
use aigit_store::Database;
use serde_json::Value;

const CHANGE: u8 = 2;
const VERSION: u8 = 6;
const EVENT: u8 = 14;
const STALE: u8 = 29;

fn open(lab: &Lab) -> Database {
    Database::open(&lab.data().join("state.db"), false).unwrap()
}

pub fn change_state(lab: &Lab, change: &str) -> &'static str {
    let key = [&[CHANGE], change.as_bytes()].concat();
    let row: Value = serde_json::from_slice(&open(lab).get(&key).unwrap().unwrap()).unwrap();
    if row["closed"].is_null() {
        "open"
    } else {
        "closed"
    }
}

pub fn stale_count(lab: &Lab) -> usize {
    open(lab)
        .scan(&[STALE]..&[STALE + 1], false, usize::MAX)
        .unwrap()
        .len()
}

pub fn observe_publish<T: Send>(lab: &Lab, send: impl FnOnce() -> T + Send) -> T {
    let db = open(lab);
    let versions = || db.scan(&[VERSION]..&[VERSION + 1], false, 3).unwrap().len();
    assert_eq!(versions(), 0);
    let replies = std::thread::scope(|scope| {
        let writer = scope.spawn(send);
        while !writer.is_finished() {
            assert!(
                matches!(versions(), 0 | 2),
                "observed a partially committed batch"
            );
            std::thread::yield_now();
        }
        writer.join().unwrap()
    });
    assert_eq!(versions(), 2);
    let (newest, durable) = db.watermarks().unwrap();
    assert_eq!(newest, durable);
    replies
}

pub fn queue_events(lab: &Lab) -> Vec<String> {
    open(lab)
        .scan(&[EVENT]..&[EVENT + 1], false, usize::MAX)
        .unwrap()
        .into_iter()
        .map(|(_, value)| {
            serde_json::from_slice::<Value>(&value).unwrap()[2]
                .as_str()
                .unwrap()
                .to_string()
        })
        .filter(|kind| matches!(kind.as_str(), "enqueued" | "candidate" | "landed"))
        .collect()
}
