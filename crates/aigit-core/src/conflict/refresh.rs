//! Recomputing active conflicts outside SQLite's write lock and applying the
//! sparse diff inside it.
use super::filter::{Footprint, MainDiff, attr_dir, candidate_pairs, quick_pair_clean};
use super::{Latest, announce, effective_base, latest_open};
use crate::error::{Result, err};
use crate::git::{DiffEntry, DiffKind, Merge};
use crate::merges::MergeBatch;
use crate::store::{Store, column, meta_get, now, rows};
use rusqlite::{Connection, params};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

enum OntoMain {
    /// Not computed yet (proven independent of `main` via `MainDiff`).
    CleanIndependent,
    /// Computed via `merge3(base_tree, latest.tree, main_tree)`.
    Merged(Merge),
    /// `merge3` failed; skip advice for pairs involving this change.
    Failed,
}

impl OntoMain {
    fn is_clean(&self) -> bool {
        match self {
            OntoMain::CleanIndependent => true,
            OntoMain::Merged(m) => m.clean(),
            OntoMain::Failed => false,
        }
    }
}

struct Shape {
    latest: Latest,
    base_tree: String,
    diff: Arc<[DiffEntry]>,
    /// `diff(main_tree, onto_main.tree)` when `base_tree != main_tree` and the
    /// change interacted with `main` (e.g. cross-baseline rename `foo -> bar`).
    onto_diff: Option<Arc<[DiffEntry]>>,
    onto_main: OntoMain,
    independent_of_main: bool,
    double_delete: bool,
    has_add: bool,
    has_del: bool,
    touches_attrs: bool,
}

impl Shape {
    fn build(
        store: &Store,
        latest: Latest,
        main_tree: &str,
        main_diffs: &mut HashMap<String, MainDiff>,
        batch: &mut MergeBatch,
    ) -> Option<Shape> {
        let base_tree = effective_base(store, &latest).ok()?;
        let diff = store.diff(&base_tree, &latest.tree).ok()?;
        let has_add = diff.iter().any(|e| e.kind == DiffKind::Added);
        let has_del = diff.iter().any(|e| e.kind == DiffKind::Deleted);
        let mut touches_attrs = diff.iter().any(|e| attr_dir(&e.path).is_some());

        if base_tree == main_tree {
            let onto = Merge {
                tree: latest.tree.clone(),
                conflicts: vec![],
            };
            return Some(Shape {
                latest,
                base_tree,
                diff,
                onto_diff: None,
                onto_main: OntoMain::Merged(onto),
                independent_of_main: true,
                double_delete: false,
                has_add,
                has_del,
                touches_attrs,
            });
        }

        let main_diff = get_main_diff(store, &base_tree, main_tree, main_diffs)?;
        if main_diff.is_independent(&diff) {
            return Some(Shape {
                latest,
                base_tree,
                diff,
                onto_diff: None,
                onto_main: OntoMain::CleanIndependent,
                independent_of_main: true,
                double_delete: false,
                has_add,
                has_del,
                touches_attrs,
            });
        }

        let double_delete = main_diff.has_double_delete(&diff);
        let onto = match store.merge3_batched(&base_tree, &latest.tree, main_tree, batch) {
            Ok(m) => m,
            Err(_) => {
                return Some(Shape {
                    latest,
                    base_tree,
                    diff,
                    onto_diff: None,
                    onto_main: OntoMain::Failed,
                    independent_of_main: false,
                    double_delete,
                    has_add,
                    has_del,
                    touches_attrs,
                });
            }
        };
        let onto_diff = if onto.clean() {
            let od = store.diff(main_tree, &onto.tree).ok()?;
            touches_attrs |= od.iter().any(|e| attr_dir(&e.path).is_some());
            Some(od)
        } else {
            None
        };
        Some(Shape {
            latest,
            base_tree,
            diff,
            onto_diff,
            onto_main: OntoMain::Merged(onto),
            independent_of_main: false,
            double_delete,
            has_add,
            has_del,
            touches_attrs,
        })
    }

    fn ensure_onto_tree(
        &mut self,
        store: &Store,
        main_tree: &str,
        batch: &mut MergeBatch,
    ) -> Option<String> {
        if matches!(self.onto_main, OntoMain::CleanIndependent) {
            self.onto_main =
                match store.merge3_batched(&self.base_tree, &self.latest.tree, main_tree, batch) {
                    Ok(m) => OntoMain::Merged(m),
                    Err(_) => OntoMain::Failed,
                };
        }
        match &self.onto_main {
            OntoMain::Merged(m) if m.clean() => Some(m.tree.clone()),
            _ => None,
        }
    }

    fn footprint(&self) -> Footprint<'_> {
        Footprint {
            diffs: [&self.diff, self.onto_diff.as_deref().unwrap_or(&[])],
            double_delete: self.double_delete,
            eligible: self.onto_main.is_clean(),
        }
    }
}

fn get_main_diff<'a>(
    store: &Store,
    base_tree: &str,
    main_tree: &str,
    cache: &'a mut HashMap<String, MainDiff>,
) -> Option<&'a MainDiff> {
    if !cache.contains_key(base_tree) {
        let entries = store.diff(base_tree, main_tree).ok()?;
        cache.insert(base_tree.to_string(), MainDiff::from_entries(&entries));
    }
    cache.get(base_tree)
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
    batch: MergeBatch,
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

fn check_one_direction(
    store: &Store,
    plain_text_cfg: bool,
    base: &str,
    ours: &str,
    theirs: &str,
    ours_diff: &[DiffEntry],
    batch: &mut MergeBatch,
) -> Result<Vec<String>> {
    if quick_pair_clean(store, plain_text_cfg, base, ours, theirs, ours_diff) {
        return Ok(vec![]);
    }
    Ok(store.merge3_batched(base, ours, theirs, batch)?.conflicts)
}

fn can_project_to_base(
    x: &Shape,
    y: &Shape,
    main_tree: &str,
    main_diffs: &HashMap<String, MainDiff>,
) -> bool {
    if x.base_tree != y.base_tree || !(x.independent_of_main && y.independent_of_main) {
        return false;
    }
    if x.base_tree == main_tree {
        return true;
    }
    let Some(md) = main_diffs.get(&x.base_tree) else {
        return false;
    };
    !(md.has_del && (x.has_add || y.has_add)) && !(md.has_add && (x.has_del || y.has_del))
}

fn eval_pair_conflicts(
    store: &Store,
    main_tree: &str,
    shapes: &mut [Shape],
    main_diffs: &HashMap<String, MainDiff>,
    scope_set: Option<&HashSet<&str>>,
    out: &mut Computed,
) {
    let footprints: Vec<Footprint<'_>> = shapes.iter().map(Shape::footprint).collect();
    let pairs = candidate_pairs(&footprints, |i| {
        scope_set.is_none_or(|s| s.contains(shapes[i].latest.change.as_str()))
    });
    if pairs.is_empty() {
        return;
    }
    let plain_text_cfg = store.git.plain_text_merge_only();
    let has_custom_driver = !plain_text_cfg && store.git.has_custom_merge_driver();

    for (x, y) in pairs {
        let x_id = shapes[x].latest.change.clone();
        let y_id = shapes[y].latest.change.clone();
        let project = can_project_to_base(&shapes[x], &shapes[y], main_tree, main_diffs);
        let (x_theirs, y_theirs) = if project {
            (shapes[x].latest.tree.clone(), shapes[y].latest.tree.clone())
        } else {
            let xo = shapes[x].ensure_onto_tree(store, main_tree, &mut out.batch);
            let yo = shapes[y].ensure_onto_tree(store, main_tree, &mut out.batch);
            let (Some(xo), Some(yo)) = (xo, yo) else {
                if matches!(shapes[x].onto_main, OntoMain::Failed)
                    || matches!(shapes[y].onto_main, OntoMain::Failed)
                {
                    out.skipped_pairs.insert((x_id, y_id));
                }
                continue;
            };
            (xo, yo)
        };

        // Direction 1: does `y` still merge cleanly after `x` lands?
        let dir1 = check_one_direction(
            store,
            plain_text_cfg,
            &shapes[y].base_tree,
            &shapes[y].latest.tree,
            &x_theirs,
            &shapes[y].diff,
            &mut out.batch,
        );
        let conflicts = match dir1 {
            Ok(c) if !c.is_empty() => Ok(c),
            Ok(_) => {
                // Direction 2: check the reverse order whenever landing order can
                // affect outcome (different bases / interacted with main, `.gitattributes`,
                // or a custom merge driver).
                let asymmetric = !project
                    || shapes[x].touches_attrs
                    || shapes[y].touches_attrs
                    || has_custom_driver;
                if asymmetric {
                    check_one_direction(
                        store,
                        plain_text_cfg,
                        &shapes[x].base_tree,
                        &shapes[x].latest.tree,
                        &y_theirs,
                        &shapes[x].diff,
                        &mut out.batch,
                    )
                } else {
                    Ok(vec![])
                }
            }
            Err(e) => Err(e),
        };
        match conflicts {
            Ok(paths) if !paths.is_empty() => {
                out.active.insert(
                    (x_id.clone(), y_id.clone()),
                    Found {
                        a: x_id,
                        b: y_id,
                        a_version: shapes[x].latest.version.clone(),
                        b_version: shapes[y].latest.version.clone(),
                        paths,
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
    let mut main_diffs: HashMap<String, MainDiff> = HashMap::new();
    let mut shapes: Vec<Shape> = vec![];
    let mut deferred: Vec<Latest> = vec![];
    let mut any_clean_scoped = false;

    // Phase 1: build scoped changes (or all changes on full refresh).
    // Changes proven independent of `diff(base, main)` skip `onto_main` merge3.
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
        let Some(s) = Shape::build(store, latest, main_tree, &mut main_diffs, &mut out.batch)
        else {
            continue;
        };
        if matches!(s.onto_main, OntoMain::Failed) {
            continue;
        }
        let change = s.latest.change.clone();
        let version = s.latest.version.clone();
        out.evaluated_main.insert(change.clone(), version.clone());
        out.evaluated_paths.insert(change.clone(), version.clone());
        match &s.onto_main {
            OntoMain::CleanIndependent => any_clean_scoped = true,
            OntoMain::Merged(onto) if onto.clean() => any_clean_scoped = true,
            OntoMain::Merged(onto) => {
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
            OntoMain::Failed => {}
        }
        shapes.push(s);
    }

    if !any_clean_scoped {
        return Ok(out);
    }

    // Phase 2: build non-scoped open changes. Those independent of main skip
    // `onto_main`; those interacting with main compute `onto_diff` so cross-baseline
    // renames are indexed before pair matching.
    for latest in deferred {
        if let Some(s) = Shape::build(store, latest, main_tree, &mut main_diffs, &mut out.batch)
            && !matches!(s.onto_main, OntoMain::Failed)
        {
            out.evaluated_paths
                .insert(s.latest.change.clone(), s.latest.version.clone());
            if !s.onto_main.is_clean() {
                out.dirty_on_main.insert(s.latest.change.clone());
            }
            shapes.push(s);
        }
    }
    shapes.sort_by(|a, b| a.latest.change.cmp(&b.latest.change));

    // Phase 3: evaluate only candidate pairs via unified index.
    eval_pair_conflicts(
        store,
        main_tree,
        &mut shapes,
        &main_diffs,
        scope_set.as_ref(),
        &mut out,
    );
    Ok(out)
}

type ExistingRow = (String, String, String, String, String);

fn apply_computed(db: &Connection, scopes: &[String], computed: &Computed) -> Result<()> {
    let scope_set: Option<HashSet<&str>> =
        (!scopes.is_empty()).then(|| scopes.iter().map(String::as_str).collect());
    let in_scope = |id: &str| scope_set.as_ref().is_none_or(|s| s.contains(id));

    let current_open: HashMap<String, String> = latest_open(db)?
        .into_iter()
        .map(|l| (l.change, l.version))
        .collect();
    let existing: Vec<ExistingRow> = if scopes.len() == 1 {
        rows(
            db,
            "SELECT a, b, a_version, b_version, paths FROM conflicts WHERE a=?1 OR b=?1",
            [&scopes[0]],
        )?
    } else {
        rows(
            db,
            "SELECT a, b, a_version, b_version, paths FROM conflicts",
            [],
        )?
    };
    let existing_map: HashMap<(&str, &str), (&str, &str, &str)> = existing
        .iter()
        .map(|(a, b, av, bv, p)| {
            (
                (a.as_str(), b.as_str()),
                (av.as_str(), bv.as_str(), p.as_str()),
            )
        })
        .collect();

    // 1. Insert or update active conflicts (skipping unchanged rows).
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
                    "INSERT INTO conflicts(a, b, a_version, b_version, paths, since)
                     VALUES(?1, ?2, ?3, ?4, ?5, ?6)",
                )?
                .execute(params![
                    f.a,
                    f.b,
                    f.a_version,
                    f.b_version,
                    paths,
                    now()
                ])?;
                announce(db, "conflict_found", &f.a, &f.b, &f.paths)?;
            }
            Some(&(old_av, old_bv, old_paths)) => {
                if old_av != f.a_version || old_bv != f.b_version || old_paths != paths {
                    db.prepare_cached(
                        "UPDATE conflicts SET a_version=?3, b_version=?4, paths=?5
                         WHERE a=?1 AND b=?2",
                    )?
                    .execute(params![
                        f.a,
                        f.b,
                        f.a_version,
                        f.b_version,
                        paths
                    ])?;
                    if old_paths != paths {
                        announce(db, "conflict_found", &f.a, &f.b, &f.paths)?;
                    }
                }
            }
        }
    }

    // 2. Delete conflicts that were evaluated in scope and no longer exist, or
    //    that involve a change no longer open (replaces trailing full-table `purge`).
    let still = |map: &HashMap<String, String>, id: &str| -> bool {
        current_open
            .get(id)
            .is_some_and(|cur| map.get(id) == Some(cur))
    };
    for (a, b, _, _, _) in &existing {
        let closed =
            !current_open.contains_key(a) || (!b.is_empty() && !current_open.contains_key(b));
        if closed {
            db.prepare_cached("DELETE FROM conflicts WHERE a=?1 AND b=?2")?
                .execute([a, b])?;
            announce(db, "conflict_cleared", a, b, &[])?;
            continue;
        }
        let key = (a.clone(), b.clone());
        if computed.active.contains_key(&key) || computed.skipped_pairs.contains(&key) {
            continue;
        }
        let clear = if b.is_empty() {
            in_scope(a) && still(&computed.evaluated_main, a)
        } else if in_scope(a) || in_scope(b) {
            let a_dirty = computed.dirty_on_main.contains(a)
                && still(&computed.evaluated_paths, a)
                && current_open.contains_key(b);
            let b_dirty = computed.dirty_on_main.contains(b)
                && still(&computed.evaluated_paths, b)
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
        computed.batch.flush(db)?;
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
        Ok(())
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
