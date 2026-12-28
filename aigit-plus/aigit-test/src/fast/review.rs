//! Resolve a foreground check failure without changing the foreground result.
mod junit;

use super::{
    configured, environment, item_origin_path, load_origin, observe, observe_cached, save_origin,
};
use crate::bisect::{
    BisectOpts, BisectResult, EvalCtx, ItemProbe, ProbeOutcome, bisect_item, compiler_command,
    merge_detached,
};
use crate::config::{Config, Mode, TestUnit};
use crate::git::{Repo, trailers};
use crate::item::{Item, Verdict};
use crate::state::{FailureRow, StateDb};
use crate::{Result, deliver, notify, records, worker};
use aigit_plugin_kit::diagnostics::{
    Check, Diagnostic,
    review::{Origin, Reply, Request, Retry},
};
use aigit_plugin_kit::fsutil::write_private_atomic;
use aigit_plugin_kit::hash::sha256_hex;
use std::fs;

pub fn review(repo: &Repo, request: &Request) -> Result<Reply> {
    let config = Config::load(repo)?;
    if config.mode == Mode::Off
        || config.fingerprint != request.definition
        || request.diagnostics.is_empty() == request.tests.is_empty()
    {
        return Ok(Reply::default());
    }
    let Some(main) = repo.main_commit()? else {
        return Ok(Reply::default());
    };
    if !exact_commit(repo, &request.base)?
        || !exact_commit(repo, &request.version)?
        || !repo.is_ancestor(&request.base, &main)?
    {
        return Ok(Reply::default());
    }
    if !request.tests.is_empty() {
        return junit::review(repo, &config, request);
    }
    if !request.system.is_known() {
        return Ok(Reply::default());
    }
    let (_, fast_units) = configured(repo, config.clone())?;
    let ordinary = config.units();
    let shared = config.runner.is_some();
    let mut candidates: Vec<_> = ordinary
        .iter()
        .cloned()
        .map(|mut unit| {
            unit.cmd = compiler_command(&unit.cmd, shared).to_owned();
            unit
        })
        .collect();
    candidates.extend(fast_units);
    let Some(unit) = select(request, candidates.iter()) else {
        return Ok(Reply::default());
    };
    let ordinary = ordinary
        .iter()
        .find(|u| u.key == unit.key && compiler_command(&u.cmd, shared) == unit.cmd);
    let remote = |commit: &str| -> Result<Option<Check>> {
        let Some(configured) = ordinary else {
            return Ok(None);
        };
        let check = records::rounds(repo, &config, Some(commit))?
            .pop()
            .and_then(|round| round.comparison(&config, configured, &unit.cmd, &request.system));
        if let Some(culprit) = check.as_ref().and_then(|c| c.culprit.as_deref())
            && (!exact_commit(repo, culprit)? || !repo.is_ancestor(culprit, commit)?)
        {
            return Ok(None);
        }
        Ok(check)
    };
    let baseline = remote(&request.base)?;
    if baseline.as_ref().is_some_and(|check| check.passed) {
        return Ok(Reply::default());
    }
    // The expensive fallback and supplement share the existing isolated
    // checkout. A second request reads the first one's observations.
    let mut reply = worker::fast_round(repo, |fast, db, loaded, main| {
        if loaded.fingerprint != request.definition {
            return Ok(Reply::default());
        }
        let (local, _) = configured(fast, loaded)?;
        let mut unit = unit.clone();
        unit.report.clear();
        unit.rerun = None;
        unit.whole_tree = true;
        let mut ctx = EvalCtx::new(fast, db, &local, main);
        ctx.fast_environment = Some(environment::fingerprint(&local));
        let (check, source) = match baseline {
            Some(check) => (check, if config.receives() { "remote" } else { "suite" }),
            None => {
                let Some(check) = inspect_base(&mut ctx, &unit, request)? else {
                    return Ok(Reply::default());
                };
                (check, "local")
            }
        };
        let overlap = request
            .diagnostics
            .iter()
            .any(|d| check.diagnostics.contains(d));
        let Some(culprit) = check.culprit.as_deref().filter(|_| overlap) else {
            return Ok(Reply::default());
        };
        let dir = owner(repo, culprit)?;
        let mut reply = Reply {
            origin: Some(Origin {
                commit: culprit.into(),
                dir,
                source: source.into(),
                all_errors: request
                    .diagnostics
                    .iter()
                    .all(|d| check.diagnostics.contains(d)),
            }),
            ..Reply::default()
        };
        let current = if main == request.base {
            Some(check.clone())
        } else if let Some(check) = remote(main)? {
            Some(check)
        } else {
            compatible(&observe(&mut ctx, &unit, main)?, request).cloned()
        };
        if let Some(current) = current {
            if current.passed {
                reply.retry = Some(retry(&mut ctx, &unit, request, main)?);
            } else if source == "local"
                && current.diagnostics == check.diagnostics
                && reply
                    .origin
                    .as_ref()
                    .and_then(|o| o.dir.as_deref())
                    .is_some()
            {
                record_and_reconcile_owner(repo, &config, &unit, &check, culprit, main)?;
            }
        }
        Ok(reply)
    })?;
    if let Some(retry) = &reply.retry
        && (repo.main_commit()?.as_deref() != Some(&retry.main)
            || Config::load(repo)?.fingerprint != request.definition)
    {
        reply.retry = None;
    }
    Ok(reply)
}

fn select<'a>(
    request: &Request,
    units: impl Iterator<Item = &'a TestUnit>,
) -> Option<&'a TestUnit> {
    let mut found = None;
    let mut ambiguous = false;
    for unit in units.filter(|u| {
        request.block.as_ref().is_none_or(|b| *b == u.key)
            && request.command_hash == sha256_hex(u.cmd.as_bytes())
    }) {
        if unit.key == "@all" {
            return Some(unit);
        }
        ambiguous |= found.is_some_and(|old: &TestUnit| old.key != unit.key);
        found = Some(unit);
    }
    found.filter(|_| !ambiguous)
}

fn exact_commit(repo: &Repo, commit: &str) -> Result<bool> {
    Ok(matches!(commit.len(), 40 | 64)
        && commit.bytes().all(|b| b.is_ascii_hexdigit())
        && repo.commit(commit)?.as_deref() == Some(commit))
}

fn owner(repo: &Repo, commit: &str) -> Result<Option<String>> {
    let msg = repo.commit_message(commit)?;
    Ok(trailers(&msg, "Aigit-Change")
        .pop()
        .and_then(|change| notify::dir_of(repo, &change).ok()))
}

fn compatible<'a>(seen: &'a super::Observation, request: &Request) -> Option<&'a Check> {
    (!seen.timed_out
        && !seen.not_run
        && seen
            .system
            .as_ref()
            .is_some_and(|s| request.system.matches(s)))
    .then_some(&seen.check)
}

struct ReviewProbe<'a, 'b> {
    ctx: &'a mut EvalCtx<'b>,
    unit: &'a TestUnit,
    request: &'a Request,
}

impl ItemProbe for ReviewProbe<'_, '_> {
    fn repo(&self) -> &Repo {
        self.ctx.repo
    }

    fn eval(
        &mut self,
        item: &Item,
        commit: &str,
        _phase: &str,
        _use_cache: bool,
    ) -> Result<ProbeOutcome> {
        let (obs, cached) = observe_cached(self.ctx, self.unit, commit)?;
        if compatible(&obs, self.request).is_none() {
            return Ok(ProbeOutcome {
                verdict: Verdict::Unknown,
                cached,
                outcome: None,
            });
        }
        let outcome = obs.into_run_outcome();
        let verdict = item.judge(&outcome);
        Ok(ProbeOutcome {
            verdict,
            cached,
            outcome: Some(outcome),
        })
    }

    fn cache_id(&mut self, _item: &Item, _commit: &str) -> Result<Option<String>> {
        Ok(None)
    }

    fn purge_cache(&mut self, _item: &Item, _commit: &str, _cache_id: &str) {}
}

fn inspect_base(
    ctx: &mut EvalCtx<'_>,
    unit: &TestUnit,
    request: &Request,
) -> Result<Option<Check>> {
    let seen = observe(ctx, unit, &request.base)?;
    let Some(check) = compatible(&seen, request) else {
        return Ok(None);
    };
    let mut check = check.clone();
    if check.passed {
        return Ok(None);
    }
    let matched: Vec<&Diagnostic> = request
        .diagnostics
        .iter()
        .filter(|d| check.diagnostics.contains(d))
        .collect();
    if matched.is_empty() {
        return Ok(None);
    }
    check.culprit = locate_boundary(ctx, unit, request, &matched)?;
    Ok(Some(check))
}

fn locate_boundary(
    ctx: &mut EvalCtx<'_>,
    unit: &TestUnit,
    request: &Request,
    matched: &[&Diagnostic],
) -> Result<Option<String>> {
    let mut first_culprit: Option<String> = None;
    for diag in matched {
        let item = Item::from_diagnostic(diag);
        let path = item_origin_path(ctx, unit, &request.base, &item.key())?;
        let origin = if let Some(cached) = load_origin(&path)? {
            cached
        } else {
            let mut probe = ReviewProbe { ctx, unit, request };
            let found = match bisect_item(
                &mut probe,
                &item,
                &request.base,
                BisectOpts {
                    hint_good: None,
                    hint_confirmed_good: false,
                    floor_good: None,
                    require_baseline: false,
                    check_latest_main: false,
                    ..BisectOpts::default()
                },
            )? {
                BisectResult::Culprit { commit, .. } => Some(commit),
                _ => None,
            };
            save_origin(&path, found.as_deref())?;
            found
        };
        if first_culprit.is_none() && origin.is_some() {
            first_culprit = origin;
        }
    }
    Ok(first_culprit)
}

fn record_and_reconcile_owner(
    repo: &Repo,
    config: &Config,
    unit: &TestUnit,
    check: &Check,
    culprit: &str,
    main: &str,
) -> Result<()> {
    if repo.main_commit()?.as_deref() != Some(main)
        || aigit_plugin_kit::diagnostics::definition(&repo.common_dir)? != config.fingerprint
    {
        return Ok(());
    }
    let main_db = StateDb::open(&repo.state_dir)?;
    let owner = deliver::resolve_culprit_owner(repo, culprit);
    let now = crate::now();
    let mut rows = Vec::new();
    for diag in &check.diagnostics {
        let item = Item::from_diagnostic(diag);
        rows.push(FailureRow {
            source: "fast".to_string(),
            block_key: unit.key.clone(),
            item_key: item.key(),
            item,
            state: "failing".to_string(),
            since_commit: culprit.to_string(),
            last_good_commit: None,
            culprit_commit: Some(culprit.to_string()),
            culprit_change: owner.change.clone(),
            culprit_dir: owner.dir.clone(),
            culprit_external: owner.external,
            candidates: Vec::new(),
            searched: true,
            updated_at: now,
        });
    }
    if !rows.is_empty() {
        main_db.replace_source_failures(repo, "fast", &unit.key, &rows)?;
    }
    let unverified = crate::evidence::unverified(&main_db)?;
    deliver::reconcile_tells(repo, &main_db, config, main, &unverified)?;
    Ok(())
}

fn retry(ctx: &mut EvalCtx<'_>, unit: &TestUnit, request: &Request, main: &str) -> Result<Retry> {
    let mut retry = Retry {
        version: request.version.clone(),
        main: main.into(),
        state: "conflict".into(),
        exit_code: None,
        log: None,
    };
    let key = sha256_hex(&serde_json::to_vec(&(
        request,
        main,
        &ctx.fast_environment,
    ))?);
    let dir = ctx.repo.state_dir.join("retries");
    let path = dir.join(format!("{key}.json"));
    if let Ok(bytes) = fs::read(&path) {
        return Ok(serde_json::from_slice(&bytes)?);
    }
    let tree = ctx.repo.tree_of(&request.version)?;
    // A detached commit gives the test runner exactly the merged tree. No
    // worktree or branch points to it, and it never enters the landing queue.
    let Some(candidate) = merge_detached(
        ctx.repo,
        &request.base,
        &tree,
        main,
        main,
        "aigit-test: isolated retry",
    )?
    else {
        return Ok(retry);
    };
    ctx.review_retry = true;
    let result = ctx.eval(unit, &candidate, "retry", false)?.outcome;
    if let Some(attempt) = result.attempt {
        retry.state = if request.system.matches(&attempt.system) {
            attempt.state.clone()
        } else {
            "different_environment".into()
        };
        retry.exit_code = attempt.exit_code;
        retry.log = Some(
            ctx.repo
                .state_dir
                .join("attempts")
                .join(&attempt.id)
                .join("output.log"),
        );
    }
    fs::create_dir_all(dir)?;
    write_private_atomic(&path, &serde_json::to_vec(&retry)?, false, false)?;
    Ok(retry)
}
