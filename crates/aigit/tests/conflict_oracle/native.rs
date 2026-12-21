use crate::common::{Lab, NativeKeyPart::Text, native_db, native_json_rows, native_key};
use aigit_store::Durability;
use std::collections::BTreeSet;

const META: u8 = 1;
const CONFLICT: u8 = 27;
const STALE: u8 = 29;

pub fn all_conflict_pairs(lab: &Lab) -> BTreeSet<(String, String)> {
    native_json_rows(lab, CONFLICT)
        .into_iter()
        .map(|(_, row)| {
            let a = row["a"].as_str().unwrap().to_owned();
            let b = row["b"].as_str().unwrap().to_owned();
            (a, b)
        })
        .collect()
}

pub fn insert_stale(lab: &Lab) {
    let db = native_db(lab);
    db.write(Durability::Buffered, |db| -> std::io::Result<()> {
        let generation: i64 = db
            .get(&native_key(META, &[Text("refresh")]))?
            .map(|v| serde_json::from_slice(&v).unwrap())
            .unwrap_or(0);
        db.put(
            native_key(STALE, &[Text("")]),
            serde_json::to_vec(&(String::new(), generation)).unwrap(),
        );
        Ok(())
    })
    .unwrap();
}

#[allow(dead_code, reason = "only cold-cache tests clear merges")]
pub fn clear_merge_cache(lab: &Lab) {
    const MERGE: u8 = 30;
    const MERGE_AGE: u8 = 32;
    let db = native_db(lab);
    db.write(Durability::Buffered, |db| -> std::io::Result<()> {
        for tag in [MERGE, MERGE_AGE] {
            for (key, _) in db.scan(&[tag]..&[tag + 1], false, usize::MAX)? {
                db.delete(key);
            }
        }
        db.delete(native_key(META, &[Text("merges")]));
        Ok(())
    })
    .unwrap();
}
