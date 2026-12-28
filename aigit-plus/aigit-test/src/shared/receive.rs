//! Receiver-side planning: validates received `Problem` items and builds
//! `RoundPlan` (`block_state` + `failures`) so the receiver reconciles local
//! agent todos using the exact same `deliver::reconcile_tells` path.

use super::{Conclusion, Problem, binding, gone, validate_id};
use crate::config::Config;
use crate::deliver;
use crate::git::Repo;
use crate::item::Item as FailureItem;
use crate::round_commit::{self, RoundPlan};
use crate::state::{BlockRecord, FailureRow, StateDb, derive_block_summary};
use crate::status::FailureItemInfo;
use crate::{Result, err, notify};
use std::collections::BTreeMap;

pub(super) fn plan_result(
    repo: &Repo,
    db: &StateDb,
    config: &Config,
    result: Conclusion,
    blob: &str,
) -> Result<RoundPlan> {
    let mut plan = RoundPlan {
        config_def: binding(config)?,
        received: Some(gone::changes(
            repo,
            db,
            config,
            &result.commit,
            result.gone,
            blob,
        )?),
        passed: result.problems.is_empty(),
        ..RoundPlan::default()
    };
    let units: BTreeMap<_, _> = config
        .units()
        .into_iter()
        .map(|u| (u.key, u.name))
        .collect();
    let old = db.list_blocks()?;
    let now = crate::now();
    for p in result.problems {
        let Some(name) = units.get(&p.key) else {
            return err("format", "结论引用了未配置的测试块");
        };
        if !matches!(p.state.as_str(), "failing" | "flaky") || plan.upserts.contains_key(&p.key) {
            return err("format", "测试块重复或结论无效");
        }
        let mut rec = BlockRecord::new_ok(p.key.clone(), name.clone());
        rec.state = p.state.clone();
        rec.first_failed_commit = p.since.clone();
        rec.last_good_commit = p.last_good.clone();
        rec.last_tested_commit = Some(result.commit.clone());
        rec.subsequent_failures = p.count;

        let rows = received_failure_rows(repo, &result.commit, &p, now)?;
        let derived = derive_block_summary(Some(repo), &rows);
        round_commit::maybe_set_alarm(
            &mut rec,
            derived.culprit_commit.as_deref(),
            config.alarm_after,
        );
        plan.received_failures.insert(p.key.clone(), rows);
        plan.upserts.insert(p.key, rec);
    }
    plan.pruned_keys = old
        .into_iter()
        .map(|b| b.block_key)
        .filter(|k| !plan.upserts.contains_key(k))
        .collect();
    plan.note_text = Some(notify::build_note_with_failures(
        &[],
        &plan.upserts.values().collect::<Vec<_>>(),
        &plan.received_failures,
        &BTreeMap::new(),
    ));
    Ok(plan)
}

fn received_failure_rows(
    repo: &Repo,
    main: &str,
    p: &Problem,
    now: i64,
) -> Result<Vec<FailureRow>> {
    let mut rows = Vec::new();
    if !p.items.is_empty() {
        for item_info in &p.items {
            if let Some(c) = item_info.culprit.as_deref() {
                validate_id(c)?;
                if !repo.is_ancestor(c, main)? {
                    return err("format", "归因提交不属于该主干");
                }
            }
            for cand in &item_info.candidates {
                validate_id(cand)?;
                if !repo.is_ancestor(cand, main)? {
                    return err("format", "候选提交不属于该主干");
                }
            }
            let item = shared_info_to_item(item_info);
            let owner = item_info
                .culprit
                .as_deref()
                .map(|c| deliver::resolve_culprit_owner(repo, c));
            let source = if item_info.source == "fast" {
                "fast".to_string()
            } else {
                "full".to_string()
            };
            rows.push(FailureRow {
                source,
                block_key: p.key.clone(),
                item_key: item.key(),
                item,
                state: item_info.state.clone(),
                since_commit: item_info.since_commit.clone(),
                last_good_commit: p.last_good.clone(),
                culprit_commit: item_info.culprit.clone(),
                culprit_change: owner.as_ref().and_then(|o| o.change.clone()),
                culprit_dir: owner.as_ref().and_then(|o| o.dir.clone()),
                culprit_external: owner.as_ref().is_some_and(|o| o.external),
                candidates: item_info.candidates.clone(),
                searched: item_info.state != "pending",
                updated_at: now,
            });
        }
        return Ok(rows);
    }
    if let Some(culprit) = p.culprit.as_deref() {
        validate_id(culprit)?;
        if p.state != "failing" || !repo.is_ancestor(culprit, main)? {
            return err("format", "归因提交不属于该主干");
        }
    }
    let owner = p
        .culprit
        .as_deref()
        .map(|c| deliver::resolve_culprit_owner(repo, c));
    let since = p.since.clone().unwrap_or_else(|| main.to_string());
    if !p.tests.is_empty() {
        for (idx, test_name) in p.tests.iter().enumerate() {
            let file = p.files.get(idx).cloned();
            let item = FailureItem::Test {
                class: String::new(),
                name: test_name.clone(),
                file,
            };
            rows.push(FailureRow {
                source: "full".to_string(),
                block_key: p.key.clone(),
                item_key: item.key(),
                item,
                state: p.state.clone(),
                since_commit: since.clone(),
                last_good_commit: p.last_good.clone(),
                culprit_commit: p.culprit.clone(),
                culprit_change: owner.as_ref().and_then(|o| o.change.clone()),
                culprit_dir: owner.as_ref().and_then(|o| o.dir.clone()),
                culprit_external: owner.as_ref().is_some_and(|o| o.external),
                candidates: Vec::new(),
                searched: true,
                updated_at: now,
            });
        }
    } else {
        rows.push(FailureRow {
            source: "full".to_string(),
            block_key: p.key.clone(),
            item_key: FailureItem::Block.key(),
            item: FailureItem::Block,
            state: p.state.clone(),
            since_commit: since,
            last_good_commit: p.last_good.clone(),
            culprit_commit: p.culprit.clone(),
            culprit_change: owner.as_ref().and_then(|o| o.change.clone()),
            culprit_dir: owner.as_ref().and_then(|o| o.dir.clone()),
            culprit_external: owner.as_ref().is_some_and(|o| o.external),
            candidates: Vec::new(),
            searched: true,
            updated_at: now,
        });
    }
    Ok(rows)
}

fn shared_info_to_item(info: &FailureItemInfo) -> FailureItem {
    match info.kind.as_str() {
        "compile" => {
            let (target, code) = match info.name.split_once(':') {
                Some((t, c)) => (t.to_string(), c.to_string()),
                None => (String::new(), info.name.clone()),
            };
            FailureItem::Compile {
                target,
                path: info.path.clone().unwrap_or_default(),
                code,
                message: String::new(),
            }
        }
        "test" => FailureItem::Test {
            class: String::new(),
            name: info.name.clone(),
            file: info.path.clone(),
        },
        _ => FailureItem::Block,
    }
}
