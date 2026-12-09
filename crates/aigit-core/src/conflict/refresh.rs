//! Recomputing active conflicts outside SQLite's write lock and applying the
//! sparse diff inside it. Every merge is git's (`git merge-tree`); a
//! refresh asks them in a few rounds, each round in as few gits as it can
//! (docs/core/merge-check.md).
use super::apply::{Computed, Found, apply_computed};
use super::pairs::eval_pairs;
use super::shape::{Context, Onto, Shape};
use crate::error::{Result, err};
use crate::git::MergePolicy;
use crate::publish::{VersionSnap, latest_open};
use crate::store::{Store, column, meta_get, test_pause, try_take};
use rusqlite::params;
use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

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

/// Shapes of `latest`, merged onto main where that is not known already.
fn shapes_of(
    cx: &mut Context<'_>,
    open: Vec<VersionSnap>,
    out: &mut Computed,
) -> Result<Vec<Shape>> {
    let mut shapes: Vec<Shape> = open.into_iter().filter_map(|l| cx.shape(l)).collect();
    let all: Vec<usize> = (0..shapes.len()).collect();
    cx.settle(&mut shapes, &all, false, &mut out.batch)?;
    // A change whose merge failed gets no advice, and must not take
    // everyone else's away. Asking to land it says what is wrong with it.
    shapes.retain(|s| !matches!(s.onto, Onto::Failed));
    Ok(shapes)
}

/// Note a change's conflict with main. Whether it goes onto main cleanly.
fn note_main(s: &Shape, main: &str, out: &mut Computed) -> bool {
    let change = s.latest.change.clone();
    let version = s.latest.version.clone();
    out.evaluated_main.insert(change.clone(), version.clone());
    out.evaluated_paths.insert(change.clone(), version.clone());
    match &s.onto {
        Onto::Merged(onto) if !onto.clean() => {
            out.dirty_on_main.insert(change.clone());
            let found = Found {
                a: change.clone(),
                b: String::new(),
                a_version: version,
                b_version: main.to_string(),
                paths: onto.conflicts.clone(),
            };
            out.active.insert((change, String::new()), found);
            false
        }
        _ => true,
    }
}

fn compute_conflicts(
    store: &Store,
    main: &str,
    main_tree: &str,
    scopes: &[String],
    policy: Arc<MergePolicy>,
) -> Result<Computed> {
    let scope_set: Option<HashSet<&str>> =
        (!scopes.is_empty()).then(|| scopes.iter().map(String::as_str).collect());
    let mut out = Computed::default();
    let mut cx = Context::new(store, main_tree, policy);
    let (wanted, deferred): (Vec<_>, Vec<_>) = latest_open(&store.db)?.into_iter().partition(|l| {
        scope_set
            .as_ref()
            .is_none_or(|s| s.contains(l.change.as_str()))
    });

    // Phase 1: the changes asked about (all of them on a full refresh).
    let mut shapes = shapes_of(&mut cx, wanted, &mut out)?;
    let mut any_clean = false;
    for s in &shapes {
        any_clean |= note_main(s, main, &mut out);
    }
    if !any_clean {
        return Ok(out);
    }

    // Phase 2: the rest, as far as pairs need: those that met main are
    // merged onto it, so cross-baseline renames are indexed.
    for s in shapes_of(&mut cx, deferred, &mut out)? {
        out.evaluated_paths
            .insert(s.latest.change.clone(), s.latest.version.clone());
        if !s.onto.is_clean() {
            out.dirty_on_main.insert(s.latest.change.clone());
        }
        shapes.push(s);
    }
    shapes.sort_by(|a, b| a.latest.change.cmp(&b.latest.change));

    // Phase 3: candidate pairs, merged.
    eval_pairs(&mut cx, &mut shapes, scope_set.as_ref(), &mut out)?;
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
    // What the result is good for: this main, under these rules.
    let Some(policy) = store.same_rules(true)? else {
        return err("git", "读不出合并规则");
    };
    let rules = policy.key.clone();
    let main_tree = store.git.tree_of(&main)?;
    let mut computed = compute_conflicts(store, &main, &main_tree, scopes, policy)?;
    let wrote = computed.batch.wrote();
    test_pause("refresh_before_write");
    store.write(|db| {
        computed.batch.flush(db)?;
        if meta_get(db, "last_main")?.as_deref() != Some(main.as_str()) {
            return Ok(()); // main moved while we computed; the mover refreshes
        }
        if meta_get(db, "merge_rules")?.as_deref() != Some(rules.as_str()) {
            return Ok(()); // the rules changed; whoever saw it left a note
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
    })?;
    if wrote || scopes.is_empty() {
        store.trim_caches()?;
    }
    Ok(())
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
