//! Recomputing active conflicts outside SQLite's write lock and applying the
//! sparse diff inside it.
use super::{Latest, announce, effective_base, latest_open, purge};
use crate::error::{Result, err};
use crate::git::Merge;
use crate::store::{Store, column, meta_get, now, rows};
use rusqlite::{Connection, params};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::time::{Duration, Instant};

struct Shape {
    latest: Latest,
    base_tree: String,
    paths: Vec<String>,
    /// `None`: not computed yet (lazy for non-scoped changes).
    /// `Some(None)`: `merge3` failed; skip advice for pairs involving this change.
    onto_main: Option<Option<Merge>>,
}

impl Shape {
    fn build(store: &Store, latest: Latest) -> Option<Shape> {
        let base_tree = effective_base(store, &latest).ok()?;
        let paths = store.changed_paths(&base_tree, &latest.tree).ok()?;
        Some(Shape {
            latest,
            base_tree,
            paths,
            onto_main: None,
        })
    }

    fn ensure_onto_main(&mut self, store: &Store, main_tree: &str) -> Option<&Merge> {
        if self.onto_main.is_none() {
            let merged = store
                .merge3(&self.base_tree, &self.latest.tree, main_tree)
                .ok();
            self.onto_main = Some(merged);
        }
        self.onto_main.as_ref().and_then(Option::as_ref)
    }
}

struct Found {
    a: String,
    b: String, // empty: main
    a_version: String,
    b_version: String,
    paths: Vec<String>,
}

/// Output of conflict computation outside SQLite's write lock, applied sparsely.
#[derive(Default)]
struct Computed {
    active: BTreeMap<(String, String), Found>,
    evaluated_main: HashMap<String, String>,
    evaluated_paths: HashMap<String, String>,
    dirty_on_main: HashSet<String>,
    skipped_pairs: HashSet<(String, String)>,
}

/// Recompute conflicts for one change (`scope`) or for all open changes.
///
/// Whoever makes them out of date leaves a note (`mark_stale`) in the same
/// transaction. The notes that were there when we started are removed when
/// our result is written: what they asked for is in it.
pub fn refresh(store: &Store, scope: Option<&str>) -> Result<()> {
    // One at a time: the next finds the merges of the one before already
    // worked out, where two at once would each work them all out. It is
    // advice, so nobody waits long for it: after a while, go ahead regardless.
    let lock = store.lock_file("refresh.lock")?;
    let until = Instant::now() + Duration::from_secs(2);
    while lock.try_lock().is_err() && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(2));
    }
    let scopes: Vec<String> = scope.into_iter().map(str::to_string).collect();
    refresh_locked(store, &scopes)
}

fn eval_pair_conflicts(
    store: &Store,
    main_tree: &str,
    shapes: &mut [Shape],
    scope_set: Option<&HashSet<&str>>,
    out: &mut Computed,
) {
    let path_refs: Vec<&[String]> = shapes.iter().map(|s| s.paths.as_slice()).collect();
    let pairs = overlapping_pairs(&path_refs, |i| {
        scope_set.is_none_or(|s| s.contains(shapes[i].latest.change.as_str()))
            && shapes[i]
                .onto_main
                .as_ref()
                .and_then(Option::as_ref)
                .is_some_and(Merge::clean)
    });
    for (x, y) in pairs {
        let x_id = shapes[x].latest.change.clone();
        let y_id = shapes[y].latest.change.clone();
        let x_onto = shapes[x].ensure_onto_main(store, main_tree).cloned();
        let y_onto = shapes[y].ensure_onto_main(store, main_tree).cloned();
        let (Some(x_onto), Some(y_onto)) = (x_onto, y_onto) else {
            out.skipped_pairs.insert((x_id, y_id));
            continue;
        };
        if !(x_onto.clean() && y_onto.clean()) {
            continue;
        }
        // Always ask the same question for a pair: does the second still
        // merge once the first has landed?
        match store.merge3(&shapes[y].base_tree, &shapes[y].latest.tree, &x_onto.tree) {
            Ok(merged) if !merged.conflicts.is_empty() => {
                out.active.insert(
                    (x_id.clone(), y_id.clone()),
                    Found {
                        a: x_id,
                        b: y_id,
                        a_version: shapes[x].latest.version.clone(),
                        b_version: shapes[y].latest.version.clone(),
                        paths: merged.conflicts,
                    },
                );
            }
            Ok(_) => {}
            Err(_) => {
                out.skipped_pairs.insert((x_id, y_id)); // no advice; what was known stays
            }
        }
    }
}

fn compute_conflicts(
    store: &Store,
    main: &str,
    main_tree: &str,
    scopes: &[String],
) -> Result<Computed> {
    let scope_set: Option<HashSet<&str>> =
        (!scopes.is_empty()).then(|| scopes.iter().map(String::as_str).collect());

    let open = latest_open(&store.db)?;
    let mut out = Computed::default();
    let mut shapes: Vec<Shape> = vec![];
    let mut deferred: Vec<Latest> = vec![];
    let mut any_clean_scoped = false;

    // Phase 1: build scoped changes (or all changes on full refresh) and compute `onto_main`.
    for latest in open {
        if scope_set
            .as_ref()
            .is_some_and(|s| !s.contains(latest.change.as_str()))
        {
            deferred.push(latest);
            continue;
        }
        // A change whose version cannot be read gets no advice, and must not take
        // everyone else's away. Asking to land it says what is wrong with it.
        let Some(mut s) = Shape::build(store, latest) else {
            continue;
        };
        let Some(onto) = s.ensure_onto_main(store, main_tree).cloned() else {
            continue;
        };
        let change = s.latest.change.clone();
        let version = s.latest.version.clone();
        out.evaluated_main.insert(change.clone(), version.clone());
        out.evaluated_paths.insert(change.clone(), version.clone());
        if onto.clean() {
            any_clean_scoped = true;
        } else {
            out.dirty_on_main.insert(change.clone());
            out.active.insert(
                (change.clone(), String::new()),
                Found {
                    a: change,
                    b: String::new(),
                    a_version: version,
                    b_version: main.to_string(),
                    paths: onto.conflicts.clone(),
                },
            );
        }
        shapes.push(s);
    }

    if !any_clean_scoped {
        return Ok(out);
    }

    // Phase 2: build path shapes (without `onto_main`) for non-scoped open changes.
    for latest in deferred {
        if let Some(s) = Shape::build(store, latest) {
            out.evaluated_paths
                .insert(s.latest.change.clone(), s.latest.version.clone());
            shapes.push(s);
        }
    }
    shapes.sort_by(|a, b| a.latest.change.cmp(&b.latest.change));

    // Phase 3: evaluate only overlapping pairs via inverted index, computing `onto_main` lazily.
    eval_pair_conflicts(store, main_tree, &mut shapes, scope_set.as_ref(), &mut out);
    Ok(out)
}

fn apply_computed(db: &Connection, scopes: &[String], computed: &Computed) -> Result<()> {
    let scope_set: Option<HashSet<&str>> =
        (!scopes.is_empty()).then(|| scopes.iter().map(String::as_str).collect());
    let in_scope = |id: &str| scope_set.as_ref().is_none_or(|s| s.contains(id));

    let current_open: HashMap<String, String> = latest_open(db)?
        .into_iter()
        .map(|l| (l.change, l.version))
        .collect();
    let existing: Vec<(String, String, String)> =
        rows(db, "SELECT a, b, paths FROM conflicts", [])?;
    let existing_map: HashMap<(&str, &str), &str> = existing
        .iter()
        .map(|(a, b, p)| ((a.as_str(), b.as_str()), p.as_str()))
        .collect();

    // 1. Insert or update active conflicts (O(K_new)).
    for f in computed.active.values() {
        if current_open.get(&f.a).map(String::as_str) != Some(f.a_version.as_str())
            || (!f.b.is_empty()
                && current_open.get(&f.b).map(String::as_str) != Some(f.b_version.as_str()))
        {
            continue; // computed from a version that has been replaced since
        }
        let paths = serde_json::to_string(&f.paths)?;
        match existing_map.get(&(f.a.as_str(), f.b.as_str())) {
            None => {
                db.prepare_cached(
                    "INSERT INTO conflicts(a, b, a_version, b_version, paths, since) VALUES(?1, ?2, ?3, ?4, ?5, ?6)",
                )?
                .execute(params![f.a, f.b, f.a_version, f.b_version, paths, now()])?;
                announce(db, "conflict_found", &f.a, &f.b, &f.paths)?;
            }
            Some(&old) => {
                db.prepare_cached(
                    "UPDATE conflicts SET a_version=?3, b_version=?4, paths=?5 WHERE a=?1 AND b=?2",
                )?
                .execute(params![f.a, f.b, f.a_version, f.b_version, paths])?;
                if old != paths {
                    announce(db, "conflict_found", &f.a, &f.b, &f.paths)?;
                }
            }
        }
    }

    // 2. Delete conflicts that were evaluated in scope and no longer exist (O(K_old)).
    let still = |map: &HashMap<String, String>, id: &str| -> bool {
        current_open
            .get(id)
            .is_some_and(|cur| map.get(id) == Some(cur))
    };
    for (a, b, _) in &existing {
        let key = (a.clone(), b.clone());
        if computed.active.contains_key(&key) || computed.skipped_pairs.contains(&key) {
            continue;
        }
        let clear = if b.is_empty() {
            in_scope(a) && still(&computed.evaluated_main, a)
        } else if in_scope(a) || in_scope(b) {
            let a_dirty = computed.dirty_on_main.contains(a)
                && still(&computed.evaluated_main, a)
                && current_open.contains_key(b);
            let b_dirty = computed.dirty_on_main.contains(b)
                && still(&computed.evaluated_main, b)
                && current_open.contains_key(a);
            a_dirty
                || b_dirty
                || (still(&computed.evaluated_paths, a) && still(&computed.evaluated_paths, b))
        } else {
            false
        };
        if clear {
            db.prepare_cached("DELETE FROM conflicts WHERE a=?1 AND b=?2")?
                .execute([a, b])?;
            announce(db, "conflict_cleared", a, b, &[])?;
        }
    }
    Ok(())
}

fn refresh_locked(store: &Store, scopes: &[String]) -> Result<()> {
    if std::env::var("AIGIT_TEST_ERRORPOINT").is_ok_and(|point| point == "conflict_refresh") {
        return err("test_refresh", "测试用冲突重算错误");
    }
    let owed: i64 = store
        .db
        .query_row("SELECT COALESCE(MAX(id), 0) FROM stale", [], |r| r.get(0))?;
    let Some(main) = store.meta("last_main")? else {
        return Ok(());
    };
    let main_tree = store.git.tree_of(&main)?;
    let computed = compute_conflicts(store, &main, &main_tree, scopes)?;
    store.write(|db| {
        if meta_get(db, "last_main")?.as_deref() != Some(main.as_str()) {
            return Ok(()); // main moved while we computed; the mover refreshes
        }
        apply_computed(db, scopes, &computed)?;
        if scopes.is_empty() {
            db.execute("DELETE FROM stale WHERE id<=?1", [owed])?;
        } else {
            let mut stmt = db.prepare_cached("DELETE FROM stale WHERE id<=?1 AND change_id=?2")?;
            for change in scopes {
                stmt.execute(params![owed, change])?;
            }
        }
        purge(db)
    })
}

/// Do the refreshes that were asked for and never finished: whoever asked died
/// before doing them, or is about to. Advice only, so a failure here is not
/// the caller's failure; the note stays and the next command tries again.
pub fn catch_up(store: &Store) {
    // Merge rules changed since the conflicts were worked out: they are
    // owed again (`merges.rs`).
    let _ = store.same_rules(false);
    let owed = column::<String>(&store.db, "SELECT DISTINCT change_id FROM stale", []);
    let Ok(owed) = owed else { return };
    if owed.is_empty() {
        return;
    }
    // Someone is refreshing right now, so they are alive. What they do not
    // cover keeps its note, and the next command looks again.
    let lock = store.lock_file("refresh.lock");
    if !lock.as_ref().is_ok_and(|lock| lock.try_lock().is_ok()) {
        return;
    }
    if owed.iter().any(String::is_empty) {
        let _ = refresh_locked(store, &[]);
    } else {
        let _ = refresh_locked(store, &owed);
    }
}

/// Find all deduplicated index pairs `(x, y)` (`x < y`) that touch the same
/// path or have a file on one side where the other side has a directory,
/// restricted to pairs where at least one side satisfies `want`.
/// Runs in O(total_paths * depth + overlapping_pairs) instead of O(N^2).
fn overlapping_pairs<F: Fn(usize) -> bool>(
    path_sets: &[&[String]],
    want: F,
) -> Vec<(usize, usize)> {
    let mut by_exact: HashMap<&str, Vec<usize>> = HashMap::new();
    let mut by_dir: HashMap<&str, Vec<usize>> = HashMap::new();
    for (i, paths) in path_sets.iter().enumerate() {
        for p in *paths {
            let exact = by_exact.entry(p.as_str()).or_default();
            if exact.last() != Some(&i) {
                exact.push(i);
            }
            for (slash, _) in p.match_indices('/') {
                let dir = by_dir.entry(&p[..slash]).or_default();
                if dir.last() != Some(&i) {
                    dir.push(i);
                }
            }
        }
    }
    let mut pairs: BTreeSet<(usize, usize)> = BTreeSet::new();
    for (i, paths) in path_sets.iter().enumerate() {
        if !want(i) {
            continue;
        }
        for p in *paths {
            for d in and_up(p) {
                if let Some(others) = by_exact.get(d) {
                    for &j in others {
                        if i != j {
                            pairs.insert((i.min(j), i.max(j)));
                        }
                    }
                }
            }
            if let Some(others) = by_dir.get(p.as_str()) {
                for &j in others {
                    if i != j {
                        pairs.insert((i.min(j), i.max(j)));
                    }
                }
            }
        }
    }
    pairs.into_iter().collect()
}

/// The directories a path is in, then the path itself.
fn and_up(path: &str) -> impl Iterator<Item = &str> {
    let dirs = path.match_indices('/').map(|(i, _)| &path[..i]);
    dirs.chain([path])
}

#[cfg(test)]
mod tests {
    use super::{and_up, overlapping_pairs};
    use std::collections::HashSet;

    fn naive_overlap(a: &[String], b: &[String]) -> bool {
        let set_a: HashSet<&str> = a.iter().map(String::as_str).collect();
        let set_b: HashSet<&str> = b.iter().map(String::as_str).collect();
        b.iter().any(|p| and_up(p).any(|d| set_a.contains(d)))
            || a.iter().any(|p| and_up(p).any(|d| set_b.contains(d)))
    }

    fn v(xs: &[&str]) -> Vec<String> {
        xs.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn overlap_same_file_or_file_against_directory() {
        assert!(naive_overlap(&v(&["a/b.rs"]), &v(&["x", "a/b.rs"])));
        assert!(naive_overlap(&v(&["a"]), &v(&["a/b.rs"])));
        assert!(naive_overlap(&v(&["a/b/c"]), &v(&["a/b"])));
        assert!(!naive_overlap(&v(&["a/b.rs"]), &v(&["a/c.rs"])));
        assert!(!naive_overlap(&v(&["ab"]), &v(&["a/b"])));
        assert!(!naive_overlap(&v(&[]), &v(&["a"])));
    }

    #[test]
    fn inverted_index_matches_naive_overlap_for_full_and_scoped_queries() {
        let sets = [
            v(&["a/b.rs", "d/x.txt"]),
            v(&["a/c.rs"]),
            v(&["a"]),
            v(&["a/b/c", "z.txt"]),
            v(&["a/b"]),
            v(&["ab", "d/y.txt"]),
            v(&["x", "a/b.rs"]),
            v(&[]),
        ];
        let refs: Vec<&[String]> = sets.iter().map(Vec::as_slice).collect();
        let check = |want: &dyn Fn(usize) -> bool| {
            let got = overlapping_pairs(&refs, want);
            let mut expected = vec![];
            for i in 0..sets.len() {
                for j in (i + 1)..sets.len() {
                    if (want(i) || want(j)) && naive_overlap(&sets[i], &sets[j]) {
                        expected.push((i, j));
                    }
                }
            }
            assert_eq!(got, expected);
        };
        check(&|_| true);
        for single in 0..sets.len() {
            check(&|i| i == single);
        }
        check(&|i| i % 2 == 0);
    }
}
