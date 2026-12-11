//! Unit and randomized independent-oracle tests for `trunk_step::eval_batch` (R-37).
use super::*;
use crate::git::{Ident, StepCommit};
use std::collections::BTreeMap;

fn sc(id: &str, parents: &[&str], msg: &str) -> StepCommit {
    StepCommit {
        id: id.to_string(),
        parents: parents.iter().map(|s| s.to_string()).collect(),
        author: Ident::default(),
        message: msg.to_string(),
    }
}

fn land_msg(ch: &str, ver: &str) -> String {
    format!("land\n\nAigit-Change: {ch}\nAigit-Version: {ver}\n")
}

fn rev_msg(target: &str, intent: Option<&str>) -> String {
    let mut s = format!("rev\n\nAigit-Revert: {target}\n");
    if let Some(i) = intent {
        s.push_str(&format!("Aigit-Intent: {i}\n"));
    }
    s
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct RowSnap {
    change_id: String,
    version: String,
    step_no: i64,
    batch_ord: i64,
    reverted_by: Option<String>,
    reverted_step: Option<i64>,
    reverted_ord: Option<i64>,
    reverted_intent: Option<String>,
}

#[derive(Clone, Default)]
struct MemTrunk {
    rows: BTreeMap<String, RowSnap>,
    known: HashSet<(String, String)>,
}

impl PriorTrunk for MemTrunk {
    fn commit_info(&self, commit: &str) -> Result<Option<PriorCommit>> {
        Ok(self.rows.get(commit).map(|r| PriorCommit {
            change_id: r.change_id.clone(),
            version: r.version.clone(),
            reverted_by: r.reverted_by.clone(),
        }))
    }

    fn has_version(&self, change: &str, version: &str) -> Result<bool> {
        Ok(self
            .known
            .contains(&(version.to_string(), change.to_string())))
    }
}

impl MemTrunk {
    fn apply(&mut self, batch: &StepBatch, step_no: i64) -> BatchPlan {
        let plan = eval_batch(self, batch, step_no, None).unwrap();
        for ins in &plan.inserts {
            self.rows.insert(
                ins.main_commit.clone(),
                RowSnap {
                    change_id: ins.change_id.clone(),
                    version: ins.version.clone(),
                    step_no: ins.step_no,
                    batch_ord: ins.batch_ord,
                    reverted_by: ins.reverted_by.clone(),
                    reverted_step: ins.reverted_step,
                    reverted_ord: ins.reverted_ord,
                    reverted_intent: ins.reverted_intent.clone(),
                },
            );
        }
        for pr in &plan.prior_commit_reverts {
            let row = self.rows.get_mut(&pr.target).unwrap();
            if row.reverted_by.is_none() {
                row.reverted_by = Some(pr.reverted_by.clone());
                row.reverted_step = Some(pr.reverted_step);
                row.reverted_ord = Some(pr.reverted_ord);
                row.reverted_intent = pr.reverted_intent.clone();
            }
        }
        plan
    }
}

/// Independent reference implementation (R-37): computes reachability directly
/// via BFS per commit and evaluates commit-level liveness without sharing
/// `eval_batch`'s data structures.
fn oracle_eval_step(
    state: &mut BTreeMap<String, (String, String, Option<String>, Option<String>)>,
    known: &HashSet<(String, String)>,
    batch: &StepBatch,
) -> usize {
    let ids: HashSet<&str> = batch.commits.iter().map(|c| c.id.as_str()).collect();
    let parents_of: HashMap<&str, Vec<&str>> = batch
        .commits
        .iter()
        .map(|c| {
            let ps = c
                .parents
                .iter()
                .map(String::as_str)
                .filter(|p| ids.contains(p))
                .collect();
            (c.id.as_str(), ps)
        })
        .collect();
    let is_anc = |anc: &str, desc: &str| -> bool {
        let mut seen = HashSet::from([desc]);
        let mut q = vec![desc];
        while let Some(cur) = q.pop() {
            if cur == anc {
                return true;
            }
            if let Some(ps) = parents_of.get(cur) {
                for &p in ps {
                    if seen.insert(p) {
                        q.push(p);
                    }
                }
            }
        }
        false
    };
    let pick_best = |cands: &BTreeSet<String>| -> Option<String> {
        cands
            .iter()
            .filter(|c| !cands.iter().any(|o| o != *c && is_anc(o, c)))
            .min()
            .cloned()
    };

    let mut batch_lands: BTreeMap<String, (String, String)> = BTreeMap::new();
    let mut rev_by_target: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut intent_of_commit: HashMap<String, Option<String>> = HashMap::new();
    let mut external = 0usize;

    for c in &batch.commits {
        if let CommitKind::Landing { change, version } =
            CommitTrailers::parse(&c.message).into_kind()
        {
            batch_lands.insert(c.id.clone(), (change, version));
        }
    }
    for c in &batch.commits {
        match CommitTrailers::parse(&c.message).into_kind() {
            CommitKind::Outside => external += 1,
            CommitKind::Landing { change, version } => {
                if !known.contains(&(version, change)) {
                    external += 1;
                }
            }
            CommitKind::Rollback {
                reverts, intent, ..
            } => {
                intent_of_commit.insert(c.id.clone(), intent);
                for t in reverts {
                    let live_prior = state.get(&t).is_some_and(|r| r.2.is_none());
                    if batch_lands.contains_key(&t) || live_prior {
                        rev_by_target.entry(t).or_default().insert(c.id.clone());
                    }
                }
            }
            CommitKind::Revert { reverts, intent } => {
                intent_of_commit.insert(c.id.clone(), intent);
                let mut any_valid = false;
                for t in reverts {
                    let live_prior = state.get(&t).is_some_and(|r| r.2.is_none());
                    if batch_lands.contains_key(&t) || live_prior {
                        rev_by_target.entry(t).or_default().insert(c.id.clone());
                        any_valid = true;
                    }
                }
                if !any_valid {
                    external += 1;
                }
            }
        }
    }
    for (l_id, (ch, ver)) in batch_lands {
        let rev = rev_by_target.get(&l_id).and_then(pick_best);
        let intent = rev
            .as_ref()
            .and_then(|r| intent_of_commit.get(r).cloned().flatten());
        state.insert(l_id, (ch, ver, rev, intent));
    }
    for (t, revs) in rev_by_target {
        if let Some(entry) = state.get_mut(&t)
            && entry.2.is_none()
            && let Some(best) = pick_best(&revs)
        {
            entry.2 = Some(best.clone());
            entry.3 = intent_of_commit.get(&best).cloned().flatten();
        }
    }
    external
}

#[test]
fn parent_swap_invariance_in_pure_commit_level_state_machine() {
    let ch = "11111111";
    let ver = "vvvvvvvv";
    let known: HashSet<(String, String)> = [(ver.into(), ch.into())].into_iter().collect();
    let b1 = StepBatch {
        tip_id: "l_old".into(),
        first_parent: None,
        commits: vec![sc("l_old", &[], &land_msg(ch, ver))],
    };

    for swap in [false, true] {
        let mut st = MemTrunk {
            rows: BTreeMap::new(),
            known: known.clone(),
        };
        st.apply(&b1, 1);
        let s_parents = if swap {
            ["r_old", "l_new"]
        } else {
            ["l_new", "r_old"]
        };
        let b2 = StepBatch {
            tip_id: "m".into(),
            first_parent: Some("l_old".into()),
            commits: vec![
                sc("l_new", &["l_old"], &land_msg(ch, ver)),
                sc("r_old", &["l_old"], &rev_msg("l_old", Some("retry"))),
                sc("s", &s_parents, "s"),
                sc("m", &["l_old", "s"], "m"),
            ],
        };
        st.apply(&b2, 2);
        assert_eq!(st.rows["l_old"].reverted_by.as_deref(), Some("r_old"));
        assert_eq!(st.rows["l_old"].reverted_intent.as_deref(), Some("retry"));
        assert_eq!(st.rows["l_new"].reverted_by, None);
    }

    // Two concurrent reverts R1 and R2 targeting l_old: deterministic DAG-minimal SHA winner.
    for swap in [false, true] {
        let mut st = MemTrunk {
            rows: BTreeMap::new(),
            known: known.clone(),
        };
        st.apply(&b1, 1);
        let s_parents = if swap { ["r2", "r1"] } else { ["r1", "r2"] };
        let b2 = StepBatch {
            tip_id: "m".into(),
            first_parent: Some("l_old".into()),
            commits: vec![
                sc("r1", &["l_old"], &rev_msg("l_old", None)),
                sc("l_new", &["l_old"], &land_msg(ch, ver)),
                sc("r2", &["l_new"], &rev_msg("l_old", Some("retry"))),
                sc("s", &s_parents, "s"),
                sc("m", &["l_old", "s"], "m"),
            ],
        };
        st.apply(&b2, 2);
        assert_eq!(st.rows["l_old"].reverted_by.as_deref(), Some("r1"));
        assert_eq!(st.rows["l_new"].reverted_by, None);
    }
}

#[test]
fn r37_eval_batch_matches_independent_oracle_on_random_dags() {
    let mut seed = 0x5eed_cafe_1234_5678u64;
    let mut next_u64 = || -> u64 {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };

    for trial in 0..200 {
        let mut known = HashSet::new();
        for c in 0..3 {
            for v in 0..3 {
                if (next_u64() & 1) == 0 {
                    known.insert((format!("v{c}_{v}"), format!("c{c}")));
                }
            }
        }
        let mut mem = MemTrunk {
            rows: BTreeMap::new(),
            known: known.clone(),
        };
        let mut oracle: BTreeMap<String, (String, String, Option<String>, Option<String>)> =
            BTreeMap::new();
        let mut all_ids: Vec<String> = Vec::new();
        let mut prev_tip: Option<String> = None;

        for step in 1..=8i64 {
            let n_commits = 1 + (next_u64() as usize % 6);
            let mut commits = Vec::with_capacity(n_commits);
            let mut in_step_ids: Vec<String> = Vec::new();
            for j in 0..n_commits {
                let id = format!("t{trial:03}_s{step:02}_c{j:02}_{:04x}", next_u64() & 0xffff);
                let mut parents = Vec::new();
                if j == n_commits - 1 {
                    if let Some(pt) = &prev_tip {
                        parents.push(pt.clone());
                    }
                    if let Some(last) = in_step_ids.last() {
                        parents.push(last.clone());
                    }
                } else {
                    let k = 1 + (next_u64() as usize % 2);
                    for _ in 0..k {
                        if !in_step_ids.is_empty() && (next_u64() % 3) != 0 {
                            let pick = &in_step_ids[next_u64() as usize % in_step_ids.len()];
                            if !parents.contains(pick) {
                                parents.push(pick.clone());
                            }
                        } else if let Some(pt) = &prev_tip
                            && !parents.contains(pt)
                        {
                            parents.push(pt.clone());
                        }
                    }
                }
                let kind_roll = next_u64() % 10;
                let msg = match kind_roll {
                    0..=3 => {
                        let c = next_u64() % 3;
                        let v = next_u64() % 3;
                        land_msg(&format!("c{c}"), &format!("v{c}_{v}"))
                    }
                    4..=5 if !all_ids.is_empty() => {
                        let target = &all_ids[next_u64() as usize % all_ids.len()];
                        let intent = ((next_u64() & 1) == 0).then_some("retry");
                        rev_msg(target, intent)
                    }
                    6 if !all_ids.is_empty() => {
                        let t1 = &all_ids[next_u64() as usize % all_ids.len()];
                        let t2 = &all_ids[next_u64() as usize % all_ids.len()];
                        let intent = if (next_u64() & 1) == 0 {
                            "Aigit-Intent: retry\n"
                        } else {
                            ""
                        };
                        format!(
                            "rb\n\nAigit-Rollback: {t1}\nAigit-Rollback-Upto: {t2}\nAigit-Revert: {t1}\nAigit-Revert: {t2}\n{intent}"
                        )
                    }
                    7 => format!(
                        "mixed\n\nAigit-Change: c0\nAigit-Version: v0_0\nAigit-Revert: fake\n"
                    ),
                    8 => format!("empty\n\nAigit-Change: c0\nAigit-Version: \n"),
                    _ => "plain commit\n".to_string(),
                };
                in_step_ids.push(id.clone());
                all_ids.push(id.clone());
                commits.push(StepCommit {
                    id,
                    parents,
                    author: Ident::default(),
                    message: msg,
                });
            }
            let tip_id = in_step_ids.last().unwrap().clone();
            let batch = StepBatch {
                tip_id: tip_id.clone(),
                first_parent: prev_tip.clone(),
                commits,
            };
            let plan = mem.apply(&batch, step);
            let oracle_ext = oracle_eval_step(&mut oracle, &known, &batch);
            assert_eq!(
                plan.external, oracle_ext,
                "trial={trial} step={step} external"
            );

            let actual_map: BTreeMap<String, (String, String, Option<String>, Option<String>)> =
                mem.rows
                    .iter()
                    .map(|(k, r)| {
                        (
                            k.clone(),
                            (
                                r.change_id.clone(),
                                r.version.clone(),
                                r.reverted_by.clone(),
                                r.reverted_intent.clone(),
                            ),
                        )
                    })
                    .collect();
            assert_eq!(
                actual_map, oracle,
                "trial={trial} step={step} state mismatch"
            );
            prev_tip = Some(tip_id);
        }
    }
}
