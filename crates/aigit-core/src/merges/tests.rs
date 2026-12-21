use super::{MAX_CACHE_ROWS, TRIM_STEP, cache};
use crate::git::Git;
use crate::store::Store;
use crate::store::native::Index;
use std::fs;
use std::path::PathBuf;

struct TempRepo(PathBuf);

impl TempRepo {
    fn new() -> (Self, Store) {
        let dir = std::env::temp_dir().join(format!(
            "aigit-merge-cache-{}",
            crate::names::new_id().unwrap()
        ));
        fs::create_dir(&dir).unwrap();
        let repo = Self(dir);
        Git::around(&repo.0)
            .run(&["init", "-q", "-b", "main", "--template="])
            .unwrap();
        let store = Store::init(&repo.0.join(".git"), &repo.0, Some("main")).unwrap();
        (repo, store)
    }
}

impl Drop for TempRepo {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn trim_caches_counts_overflow_after_deleting_expired_rows() {
    let cutoff = 1_000_000;
    let caches = [
        (Index::Merge, Index::MergeAge, "merges"),
        (Index::Diff, Index::DiffAge, "diffs"),
    ];
    for (fresh, expired, remaining) in [
        (MAX_CACHE_ROWS - 500, 1_000, MAX_CACHE_ROWS - 500),
        (MAX_CACHE_ROWS + 300, 200, MAX_CACHE_ROWS),
        (MAX_CACHE_ROWS + TRIM_STEP + 1, 5, MAX_CACHE_ROWS + 1),
    ] {
        let (_repo, store) = TempRepo::new();
        store
            .write(|db| {
                for (records, ages, name) in caches {
                    for time in (cutoff - expired)..(cutoff + fresh) {
                        let key = records.number(time);
                        ages.number(time).raw(key.bytes()).put(db, &())?;
                        key.put(db, &())?;
                    }
                    Index::Meta.text(name).put(db, &(expired + fresh))?;
                }
                Ok(())
            })
            .unwrap();
        cache::trim(&store, cutoff).unwrap();
        store
            .read_snapshot(|db| {
                for (records, ages, name) in caches {
                    let oldest = cutoff + fresh - remaining;
                    let oldest_key = records.number(oldest);
                    let rows = records.key().scan(db, false, usize::MAX)?;
                    let age_rows = ages.key().scan(db, false, usize::MAX)?;
                    assert_eq!(rows.len(), remaining as usize, "{name}");
                    assert_eq!(age_rows.len(), rows.len(), "{name}");
                    assert_eq!(rows[0].0, oldest_key.bytes(), "{name}");
                    assert_eq!(
                        age_rows[0].0,
                        ages.number(oldest).raw(oldest_key.bytes()).bytes(),
                        "{name}"
                    );
                    assert_eq!(Index::Meta.text(name).get(db)?, Some(remaining), "{name}");
                }
                Ok(())
            })
            .unwrap();
    }
}

#[test]
fn store_changed_hits_memory_after_trimming_the_persisted_diff() {
    let (_repo, store) = TempRepo::new();
    let a = store.git.empty_tree().unwrap();
    let blob = store
        .git
        .run_env(&["hash-object", "-w", "--stdin"], &[], Some("hello\n"))
        .unwrap();
    let entry = format!("100644 blob {blob}\textra.txt\n");
    let b = store.git.run_env(&["mktree"], &[], Some(&entry)).unwrap();
    let changed = store.changed(&a, &b).unwrap();
    assert_eq!(changed, [("extra.txt".to_string(), false)]);
    assert!(cache::diff(&store.db, &a, &b).unwrap().is_some());

    store
        .write(|db| {
            Index::Diff.key().clear(db)?;
            Index::DiffAge.key().clear(db)?;
            Index::Meta.text("diffs").delete(db);
            Ok(())
        })
        .unwrap();
    let started = store.git.started();
    assert_eq!(store.changed(&a, &b).unwrap(), changed);
    assert_eq!(store.git.started(), started);
    assert!(cache::diff(&store.db, &a, &b).unwrap().is_none());
}
