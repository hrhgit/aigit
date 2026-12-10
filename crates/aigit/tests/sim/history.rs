//! Independent first-parent batch history parser for simulation invariants.

use crate::common::{Lab, MAIN};
use rusqlite::Connection;
use std::collections::{BTreeMap, BTreeSet};

pub type LandingMap = BTreeMap<String, (String, String)>;
pub type RevertedMap = BTreeMap<String, String>;
type VerKey = (String, String);
type VerRevMap = BTreeMap<VerKey, Vec<(usize, String, bool)>>;

fn open_db(lab: &Lab) -> Connection {
    Connection::open(lab.data().join("state.db")).expect("open state.db")
}

fn trailers(message: &str, key: &str) -> Vec<String> {
    let trimmed = message.trim_end();
    if trimmed.is_empty() {
        return vec![];
    }
    let last_para = trimmed.rsplit("\n\n").next().unwrap_or(trimmed);
    let prefix = format!("{key}:");
    last_para
        .lines()
        .filter_map(|line| {
            line.strip_prefix(&prefix)
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
        })
        .collect()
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
    known: BTreeSet<(String, String)>,
    landings: LandingMap,
    reverted: RevertedMap,
    all_commits: BTreeSet<String>,
    trunk_map: BTreeMap<String, (String, String, Option<String>)>,
    live_by_ver: BTreeMap<(String, String), String>,
}

fn step_sim_batch(st: &mut SimHistoryState, raw: &str) {
    let (mut ids, mut parents, mut msgs, mut by_id) =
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
        msgs.push(msg.to_string());
    }
    let mut batch_lands: BTreeMap<String, (VerKey, usize)> = BTreeMap::new();
    let mut ver_lands: BTreeMap<VerKey, Vec<usize>> = BTreeMap::new();
    let mut ver_revs: VerRevMap = BTreeMap::new();
    let mut prior_rev_by: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    let mut in_rev_by: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    let mut touched: BTreeSet<VerKey> = BTreeSet::new();

    for (idx, msg) in msgs.iter().enumerate() {
        let rollback = !trailers(msg, "Aigit-Rollback").is_empty();
        let reverts = trailers(msg, "Aigit-Revert");
        if rollback || !reverts.is_empty() {
            continue;
        }
        if let (Some(ch), Some(ver)) = (
            trailers(msg, "Aigit-Change").pop(),
            trailers(msg, "Aigit-Version").pop(),
        ) {
            let key = (ch, ver);
            batch_lands.insert(ids[idx].clone(), (key.clone(), idx));
            ver_lands.entry(key.clone()).or_default().push(idx);
            touched.insert(key);
        }
    }
    for (idx, msg) in msgs.iter().enumerate() {
        for t in trailers(msg, "Aigit-Revert") {
            if let Some((key, l_idx)) = batch_lands.get(&t) {
                in_rev_by.entry(*l_idx).or_default().push(idx);
                ver_revs
                    .entry(key.clone())
                    .or_default()
                    .push((idx, t, true));
                touched.insert(key.clone());
            } else if let Some((ch, ver, None)) = st.trunk_map.get(&t) {
                let key = (ch.clone(), ver.clone());
                prior_rev_by.entry(t.clone()).or_default().push(idx);
                ver_revs
                    .entry(key.clone())
                    .or_default()
                    .push((idx, t, false));
                touched.insert(key);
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
    for (l_id, (key, l_idx)) in &batch_lands {
        let rev_by = in_rev_by
            .get(l_idx)
            .and_then(|rs| pick_min_dag(rs, &ids, &parents, &by_id))
            .map(|r| ids[r].clone());
        st.trunk_map
            .insert(l_id.clone(), (key.0.clone(), key.1.clone(), rev_by));
    }
    apply_sim_spells(st, touched, &ver_lands, &ver_revs, &ids, &parents, &by_id);
}

fn apply_sim_spells(
    st: &mut SimHistoryState,
    touched: BTreeSet<VerKey>,
    ver_lands: &BTreeMap<VerKey, Vec<usize>>,
    ver_revs: &VerRevMap,
    ids: &[String],
    parents: &[Vec<String>],
    by_id: &BTreeMap<String, usize>,
) {
    for key in touched {
        let lands = ver_lands.get(&key).map(Vec::as_slice).unwrap_or(&[]);
        let revs = ver_revs.get(&key).map(Vec::as_slice).unwrap_or(&[]);
        let surviving: Vec<usize> = lands
            .iter()
            .copied()
            .filter(|&l_idx| {
                !revs.iter().any(|(r_idx, t, _)| {
                    t == &ids[l_idx] || in_batch_ancestors(*r_idx, parents, by_id).contains(&l_idx)
                })
            })
            .collect();
        let net_live = pick_min_dag(&surviving, ids, parents, by_id);
        let prior_revs: Vec<usize> = revs
            .iter()
            .filter(|(_, _, ib)| !ib)
            .map(|(r, _, _)| *r)
            .collect();
        let prior_rev = pick_min_dag(&prior_revs, ids, parents, by_id);
        let prior_spell = st.live_by_ver.get(&key).cloned();
        let is_known = st.known.contains(&key);
        match (prior_spell, prior_rev, net_live) {
            (Some(old), Some(r), None) => {
                st.live_by_ver.remove(&key);
                if is_known {
                    st.reverted.entry(old).or_insert_with(|| ids[r].clone());
                }
            }
            (Some(old), Some(r), Some(l)) => {
                if is_known {
                    st.reverted.entry(old).or_insert_with(|| ids[r].clone());
                    st.landings.insert(ids[l].clone(), key.clone());
                }
                st.live_by_ver.insert(key, ids[l].clone());
            }
            (None, _, Some(l)) => {
                if is_known {
                    st.landings.insert(ids[l].clone(), key.clone());
                }
                st.live_by_ver.insert(key, ids[l].clone());
            }
            _ => {}
        }
    }
}

/// Parse main's reachable history along first-parent steps using the exact same
/// order-independent rules as `aigit_core::store::trunk_step::eval_batch`.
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
        known,
        landings: BTreeMap::new(),
        reverted: BTreeMap::new(),
        all_commits: BTreeSet::new(),
        trunk_map: BTreeMap::new(),
        live_by_ver: BTreeMap::new(),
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
    (st.landings, st.reverted, st.all_commits)
}
