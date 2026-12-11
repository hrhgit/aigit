//! Independent pure commit-level first-parent batch history parser for
//! simulation invariants, reusing `aigit_core::CommitTrailers::parse` (R-37).

use crate::common::{Lab, MAIN};
use aigit_core::{CommitKind, CommitTrailers};
use rusqlite::Connection;
use std::collections::{BTreeMap, BTreeSet};

pub type LandingMap = BTreeMap<String, (String, String)>;
pub type RevertedMap = BTreeMap<String, String>;

fn open_db(lab: &Lab) -> Connection {
    Connection::open(lab.data().join("state.db")).expect("open state.db")
}

fn in_batch_ancestors(
    idx: usize,
    parents: &[Vec<String>],
    by_id: &BTreeMap<String, usize>,
) -> BTreeSet<usize> {
    let mut seen = BTreeSet::new();
    let mut stack = vec![idx];
    seen.insert(idx);
    while let Some(cur) = stack.pop() {
        for p in &parents[cur] {
            if let Some(&pi) = by_id.get(p)
                && seen.insert(pi)
            {
                stack.push(pi);
            }
        }
    }
    seen
}

fn pick_min_dag(
    cands: &[usize],
    ids: &[String],
    parents: &[Vec<String>],
    by_id: &BTreeMap<String, usize>,
) -> Option<usize> {
    let uniq: BTreeSet<usize> = cands.iter().copied().collect();
    let mut minimal = Vec::new();
    for &c in &uniq {
        let ancs = in_batch_ancestors(c, parents, by_id);
        if !uniq.iter().any(|&o| o != c && ancs.contains(&o)) {
            minimal.push(c);
        }
    }
    minimal.into_iter().min_by(|&a, &b| ids[a].cmp(&ids[b]))
}

struct SimHistoryState {
    all_commits: BTreeSet<String>,
    trunk_map: BTreeMap<String, (String, String, Option<String>)>,
}

fn step_sim_batch(st: &mut SimHistoryState, raw: &str) {
    let (mut ids, mut parents, mut kinds, mut by_id) =
        (Vec::new(), Vec::new(), Vec::new(), BTreeMap::new());
    for rec in raw.split('\u{1e}') {
        let rec = rec.trim_start_matches('\n');
        let Some((hdr, msg)) = rec.split_once('\u{1f}') else {
            continue;
        };
        let mut it = hdr.split_whitespace();
        let Some(sha) = it.next() else {
            continue;
        };
        let idx = ids.len();
        st.all_commits.insert(sha.to_string());
        by_id.insert(sha.to_string(), idx);
        ids.push(sha.to_string());
        parents.push(it.map(str::to_string).collect::<Vec<_>>());
        kinds.push(CommitTrailers::parse(msg).into_kind());
    }
    let mut batch_lands: BTreeMap<String, (String, String, usize)> = BTreeMap::new();
    for (idx, kind) in kinds.iter().enumerate() {
        if let CommitKind::Landing { change, version } = kind {
            batch_lands.insert(ids[idx].clone(), (change.clone(), version.clone(), idx));
        }
    }
    let mut prior_rev_by: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    let mut in_rev_by: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for (idx, kind) in kinds.iter().enumerate() {
        let targets = match kind {
            CommitKind::Revert { reverts, .. } | CommitKind::Rollback { reverts, .. } => {
                reverts.as_slice()
            }
            _ => &[],
        };
        for t in targets {
            if let Some((_, _, l_idx)) = batch_lands.get(t) {
                in_rev_by.entry(*l_idx).or_default().push(idx);
            } else if let Some((_, _, None)) = st.trunk_map.get(t) {
                prior_rev_by.entry(t.clone()).or_default().push(idx);
            }
        }
    }
    for (t, rs) in prior_rev_by {
        if let Some(best) = pick_min_dag(&rs, &ids, &parents, &by_id)
            && let Some(row) = st.trunk_map.get_mut(&t)
        {
            row.2 = Some(ids[best].clone());
        }
    }
    for (l_id, (ch, ver, l_idx)) in batch_lands {
        let rev_by = in_rev_by
            .get(&l_idx)
            .and_then(|rs| pick_min_dag(rs, &ids, &parents, &by_id))
            .map(|r| ids[r].clone());
        st.trunk_map.insert(l_id, (ch, ver, rev_by));
    }
}

/// Parse main's reachable history along first-parent steps using pure commit-level
/// batch semantics matching `aigit_core::store::trunk_step::eval_batch`.
pub fn parse_main_history(lab: &Lab) -> (LandingMap, RevertedMap, BTreeSet<String>) {
    let db = open_db(lab);
    let known: BTreeSet<(String, String)> = db
        .prepare("SELECT change_id, commit_sha FROM versions")
        .unwrap()
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    let fp_raw = lab.git(
        &lab.repo(),
        &["rev-list", "--first-parent", "--reverse", MAIN],
    );
    let mut st = SimHistoryState {
        all_commits: BTreeSet::new(),
        trunk_map: BTreeMap::new(),
    };
    let mut prev: Option<&str> = None;
    for tip in fp_raw.lines().filter(|l| !l.is_empty()) {
        let range = match prev {
            Some(p) => format!("{p}..{tip}"),
            None => tip.to_string(),
        };
        let raw = lab.git(
            &lab.repo(),
            &[
                "log",
                "--topo-order",
                "--reverse",
                "--format=%H %P%x1f%B%x1e",
                &range,
            ],
        );
        step_sim_batch(&mut st, &raw);
        prev = Some(tip);
    }
    let (mut landings, mut reverted) = (LandingMap::new(), RevertedMap::new());
    for (mc, (ch, ver, rev_by)) in st.trunk_map {
        if known.contains(&(ch.clone(), ver.clone())) {
            landings.insert(mc.clone(), (ch, ver));
            if let Some(r) = rev_by {
                reverted.insert(mc, r);
            }
        }
    }
    (landings, reverted, st.all_commits)
}
