//! Resolve a foreground compiler failure without changing the foreground result.
use super::{configured, environment, observe, origin_path, save_origin};
use crate::bisect::{BisectResult, EvalCtx, bisect_unit, compiler_command};
use crate::config::{Config, Mode, TestUnit};
use crate::git::{Repo, trailers};
use crate::{Result, notify, records, worker};
use aigit_plugin_kit::diagnostics::{
    Check,
    review::{Origin, Reply, Request, Retry},
};
use aigit_plugin_kit::fsutil::write_private_atomic;
use aigit_plugin_kit::hash::sha256_hex;
use serde_json::json;
use std::fs;

pub fn review(repo: &Repo, request: &Request) -> Result<Reply> {
    let config = Config::load(repo)?;
    if config.mode == Mode::Off
        || config.fingerprint != request.definition
        || request.diagnostics.is_empty()
        || !request.system.is_known()
    {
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
    let Some(main) = repo.main_commit()? else {
        return Ok(Reply::default());
    };
    if !exact_commit(repo, &request.base)?
        || !exact_commit(repo, &request.version)?
        || !repo.is_ancestor(&request.base, &main)?
    {
        return Ok(Reply::default());
    }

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
        let overlap = check
            .diagnostics
            .iter()
            .any(|d| request.diagnostics.contains(d));
        let Some(culprit) = check.culprit.as_deref().filter(|_| overlap) else {
            return Ok(Reply::default());
        };
        let dir = owner(repo, culprit)?;
        let mut reply = Reply {
            origin: Some(Origin {
                commit: culprit.into(),
                dir,
                source: source.into(),
                all_errors: check.diagnostics == request.diagnostics,
            }),
            retry: None,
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
                && let Some(dir) = reply.origin.as_ref().and_then(|o| o.dir.as_deref())
            {
                notify_owner(repo, &config, &unit, &check, culprit, dir, main)?;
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
        && seen
            .system
            .as_ref()
            .is_some_and(|s| request.system.matches(s)))
    .then_some(&seen.check)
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
    if check.passed
        || !check
            .diagnostics
            .iter()
            .any(|d| request.diagnostics.contains(d))
    {
        return Ok(None);
    }
    let path = origin_path(ctx, unit, &request.base)?;
    if let Ok(bytes) = fs::read(&path) {
        check.culprit = serde_json::from_slice(&bytes)?;
        return Ok(Some(check));
    }
    check.culprit = locate_boundary(ctx, unit, request, &check)?;
    save_origin(&path, check.culprit.as_deref())?;
    Ok(Some(check))
}

fn notify_owner(
    repo: &Repo,
    config: &Config,
    unit: &TestUnit,
    check: &Check,
    culprit: &str,
    dir: &str,
    main: &str,
) -> Result<()> {
    if repo.main_commit()?.as_deref() != Some(main)
        || aigit_plugin_kit::diagnostics::definition(&repo.common_dir)? != config.fingerprint
    {
        return Ok(());
    }
    let namespace = if config.fast_commands.get(&unit.key) == Some(&unit.cmd) {
        "aigit-test-fast"
    } else {
        "aigit-test"
    };
    let key = format!("{namespace}:{}:{culprit}", unit.key);
    if notify::confirm_tell(repo, dir, &key, main) {
        return Ok(());
    }
    let mut paths = repo.commit_paths(culprit)?;
    crate::deliver::narrow_to_block(config, &unit.key, &mut paths);
    let errors = check
        .diagnostics
        .iter()
        .map(|d| format!("{} {}", d.path, d.code))
        .collect::<Vec<_>>()
        .join(
            "
",
        );
    let message = format!(
        "主干 {} 开始出现编译错误，请检查 {}。
{errors}",
        crate::git::short_id(culprit),
        unit.cmd
    );
    let _ = notify::send_tell(repo, dir, &key, &message, &paths, main);
    Ok(())
}

fn locate_boundary(
    ctx: &mut EvalCtx<'_>,
    unit: &TestUnit,
    request: &Request,
    check: &Check,
) -> Result<Option<String>> {
    let mut bad = request.base.clone();
    while let Some(parent) = ctx.repo.commit(&format!("{bad}^1"))? {
        let observation = observe(ctx, unit, &parent)?;
        let Some(previous) = compatible(&observation, request) else {
            break;
        };
        if previous.passed {
            if let BisectResult::Culprit { commit, outcome } =
                bisect_unit(ctx, unit, &parent, &bad)?
                && !outcome.timed_out
                && outcome.diagnostics == check.diagnostics
                && outcome
                    .system
                    .as_ref()
                    .is_some_and(|s| request.system.matches(s))
            {
                return Ok(Some(commit));
            }
            break;
        }
        if previous.diagnostics != check.diagnostics {
            break;
        }
        bad = parent;
    }
    Ok(None)
}

fn retry(ctx: &mut EvalCtx<'_>, unit: &TestUnit, request: &Request, main: &str) -> Result<Retry> {
    let mut retry = Retry {
        version: request.version.clone(),
        main: main.into(),
        state: "conflict".into(),
        exit_code: None,
        log: None,
    };
    let tree = ctx.repo.tree_of(&request.version)?;
    let merged = aigit_plugin_kit::center::request(
        &ctx.repo.common_dir,
        &json!({"op":"merge", "base": request.base, "tree": tree, "theirs": main}),
    )?;
    if !merged["conflicts"].as_array().is_some_and(Vec::is_empty) {
        return Ok(retry);
    }
    let Some(tree) = merged["tree"].as_str() else {
        return crate::err("merge", "没有读到补测合并的树");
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
    // A detached commit gives the test runner exactly the merged tree. No
    // worktree or branch points to it, and it never enters the landing queue.
    let candidate = ctx.repo.ok(&[
        "-c",
        "user.name=aigit-test",
        "-c",
        "user.email=aigit-test@local",
        "commit-tree",
        tree,
        "-p",
        main,
        "-m",
        "aigit-test: isolated retry",
    ])?;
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
