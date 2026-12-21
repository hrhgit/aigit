use crate::common::Lab;
use aigit_store::{Database, Durability};
use serde_json::Value;

const VERDICT: u8 = 26;

pub fn age_verdicts(lab: &Lab, seconds: i64) {
    let db = Database::open(&lab.data().join("state.db"), false).unwrap();
    db.write(Durability::Buffered, |db| -> std::io::Result<()> {
        for (key, value) in db.scan(&[VERDICT]..&[VERDICT + 1], false, usize::MAX)? {
            let mut row: Value = serde_json::from_slice(&value).unwrap();
            if let Some(time) = row["time"].as_i64() {
                row["time"] = (time - seconds).into();
                db.put(key, serde_json::to_vec(&row).unwrap());
            }
        }
        Ok(())
    })
    .unwrap();
}
