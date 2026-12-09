//! Recomputing active conflicts outside SQLite's write lock and applying the
//! sparse diff inside it.
use super::apply::{Computed, Found, apply_computed};
use super::filter::{Footprint, MainDiff, attr_dir, candidate_pairs};
use super::text::TextScreen;
use crate::error::{Result, err};
use crate::git::{DiffEntry, DiffKind, Merge};
use crate::merges::MergeBatch;
use crate::merges::effective_base;
use crate::publish::{VersionSnap, latest_open};
use crate::store::{Store, column, meta_get, try_take};
use rusqlite::params;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

enum OntoMain {
    /// Not computed yet (proven clean onto `main` via `MainDiff` or disjoint text spans).
    CleanLazy,
    /// Computed via `merge3(base_tree, latest.tree, main_tree)`.
    Merged(Merge),
    /// `merge3` failed; skip advice for pairs involving this change.
    Failed,
}

impl OntoMain {
    fn is_clean(&self) -> bool {
        match self {
            OntoMain::CleanLazy => true,
            OntoMain::Merged(m) => m.clean(),
            OntoMain::Failed => false,
        }
    }
}

struct Shape {
    latest: VersionSnap,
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
        latest: VersionSnap,
        main_tree: &str,
        main_diffs: &mut HashMap<String, MainDiff>,
        screen: &mut TextScreen,
        batch: &mut MergeBatch,
    ) -> Option<Shape> {
        let base_tree =
            effective_base(store, &latest.change, Some(latest.seq), &latest.base).ok()?;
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
                onto_main: OntoMain::CleanLazy,
                independent_of_main: true,
                double_delete: false,
                has_add,
                has_del,
                touches_attrs,
            });
        }

        if screen.quick_pair_clean(store, &base_tree, &latest.tree, main_tree, &diff) {
            return Some(Shape {
                latest,
                base_tree,
                diff,
                onto_diff: None,
                onto_main: OntoMain::CleanLazy,
                independent_of_main: false,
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
        if matches!(self.onto_main, OntoMain::CleanLazy) {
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

/// Recompute conflicts for one change (`scope`) or for all open changes.
///
/// Whoever makes them out of date leaves a note (`mark_stale`) in the same
/// transaction. The notes that were there when we started are removed when
/// our result is written: what they asked for is in it.
pub fn refresh(store: &Store, scope: Option<&str>) -> Result<()> {
    // One at a time: the next finds the merges of the one before already
    // worked out, where two at once would each work them all out. It is
    // advice, so nobody waits long for it: after a while, go ahead regardless.
    let lock = store.open_lock("refresh.lock")?;
    let until = Instant::now() + Duration::from_secs(2);
    while !try_take(&lock)? && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(2));
    }
    let scopes: Vec<String> = scope.into_iter().map(str::to_string).collect();
    refresh_locked(store, &scopes)
}

fn check_one_direction(
    store: &Store,
    screen: &mut TextScreen,
    base: &str,
    ours: &str,
    theirs: &str,
    ours_diff: &[DiffEntry],
    batch: &mut MergeBatch,
) -> Result<Vec<String>> {
    if screen.quick_pair_clean(store, base, ours, theirs, ours_diff) {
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
    screen: &mut TextScreen,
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
    let has_custom_driver = !screen.plain_text_cfg() && store.git.has_custom_merge_driver();

    for (x, y) in pairs {
        if shapes[x].base_tree == shapes[y].base_tree
            && screen.quick_triple_clean(
                store,
                &shapes[x].base_tree,
                main_tree,
                &shapes[x].latest.tree,
                &shapes[y].latest.tree,
                &shapes[x].diff,
                &shapes[y].diff,
            )
        {
            continue;
        }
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
            screen,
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
                        screen,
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
    let mut screen = TextScreen::new(store);
    let mut shapes: Vec<Shape> = vec![];
    let mut deferred: Vec<VersionSnap> = vec![];
    let mut any_clean_scoped = false;

    // Phase 1: build scoped changes (or all changes on full refresh).
    // Changes proven clean via `MainDiff` or disjoint text spans skip `onto_main` merge3.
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
        let Some(s) = Shape::build(
            store,
            latest,
            main_tree,
            &mut main_diffs,
            &mut screen,
            &mut out.batch,
        ) else {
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
            OntoMain::CleanLazy => any_clean_scoped = true,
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

    // Phase 2: build non-scoped open changes. Those clean via `MainDiff` or
    // disjoint text spans skip `onto_main`; those interacting with main compute
    // `onto_diff` so cross-baseline renames are indexed before pair matching.
    for latest in deferred {
        if let Some(s) = Shape::build(
            store,
            latest,
            main_tree,
            &mut main_diffs,
            &mut screen,
            &mut out.batch,
        ) && !matches!(s.onto_main, OntoMain::Failed)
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
        &mut screen,
        scope_set.as_ref(),
        &mut out,
    );
    Ok(out)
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
    let lock = store.open_lock("refresh.lock");
    if !lock
        .as_ref()
        .is_ok_and(|lock| matches!(try_take(lock), Ok(true)))
    {
        return;
    }
    if owed.iter().any(String::is_empty) {
        let _ = refresh_locked(store, &[]);
    } else {
        let _ = refresh_locked(store, &owed);
    }
}
