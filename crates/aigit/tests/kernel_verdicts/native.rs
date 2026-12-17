use crate::common::Lab;
use aigit_store::Database;

const VERDICT: u8 = 26;

pub fn verdict_count(lab: &Lab, commit: &str) -> i64 {
    let db = Database::open(&lab.data().join("state.db"), false).unwrap();
    let mut key = vec![VERDICT];
    key.extend_from_slice(&(commit.len() as u64).to_be_bytes());
    key.extend_from_slice(commit.as_bytes());
    let end = next_prefix(key.clone());
    db.scan(&key..&end, false, usize::MAX).unwrap().len() as i64
}

fn next_prefix(mut key: Vec<u8>) -> Vec<u8> {
    *key.last_mut().unwrap() += 1;
    key
}
