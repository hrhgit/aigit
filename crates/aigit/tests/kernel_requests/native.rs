//! Observe AIGITDB1 directly. A request issued here could reconcile the
//! center or flush events before the tests have checked the original state.
use crate::common::Lab;
use aigit_store::Database;
use serde_json::Value;

const CHANGE: u8 = 2;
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
