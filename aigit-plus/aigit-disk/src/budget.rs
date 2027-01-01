//! Write credit for optional build outputs. Publishers debit before copying and
//! hold a shared lock until publication. Only the two observations are exclusive.

use crate::config::Config;
use crate::find::CacheScope;
use crate::measure::MeasuredCache;
use crate::remove::{
    check_optional_real_dir, check_optional_regular_file, ensure_real_dir, map_error,
};
use crate::{Repo, Result, err, inuse};
use aigit_plugin_kit::fsutil;
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::ErrorKind;
use std::path::Path;

const FILE: &str = "build-budget.json";
const GATE: &str = "build-budget.lock";
const DEBIT: &str = "build-debit.lock";

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
struct Request {
    entry: String,
    bytes: u64,
    repeated: bool,
    #[serde(default)]
    carried: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Credit {
    version: u32,
    limit: u64,
    remaining: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    request: Option<Request>,
}

pub(crate) fn read(state: &Path) -> Result<Option<Credit>> {
    let path = state.join(FILE);
    check_optional_regular_file(&path, FILE).map_err(map_error)?;
    let data = match fs::read(path) {
        Ok(data) => data,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    // Interrupted or damaged observations grant nothing. Only a complete new
    // scan may rebuild the account. Preserve unknown protocol versions.
    let Ok(record) = serde_json::from_slice::<serde_json::Value>(&data) else {
        return Ok(None);
    };
    if record.get("version").is_some_and(|v| v != 1) {
        return err("state", "共享编译额度版本不受支持");
    }
    Ok(serde_json::from_value::<Credit>(record)
        .ok()
        .filter(|c| c.remaining <= c.limit))
}

pub(crate) fn available(state: &Path, limit: u64) -> Result<Option<u64>> {
    Ok(read(state)?
        .filter(|c| c.limit == limit)
        .map(|c| c.remaining))
}

pub(crate) fn before_scan(state: &Path, enabled: bool) -> Result<Option<Credit>> {
    check_optional_real_dir(state, "disk").map_err(map_error)?;
    if !enabled && !state.join(FILE).try_exists()? {
        return Ok(None);
    }
    ensure_real_dir(state, "disk").map_err(map_error)?;
    check_optional_regular_file(&state.join(GATE), GATE).map_err(map_error)?;
    let _gate = fsutil::lock_exclusive_checked(&state.join(GATE))?;
    // Finish pre-activation publications before taking the first sample. From
    // now on, publishers need valid credit even if the ledger disappears.
    check_optional_regular_file(&state.join(DEBIT), DEBIT).map_err(map_error)?;
    if enabled && !state.join(DEBIT).try_exists()? {
        drop(fsutil::lock_exclusive_checked(&state.join(DEBIT))?);
    }
    read(state)
}

/// A denied output has no directory to score. After two attempts, make room
/// only from eligible shared builds and only if their *exclusive* bytes suffice.
pub(crate) fn goal<'a>(
    repo: &Repo,
    cfg: &Config,
    credit: Option<&Credit>,
    project: Option<&crate::project::Usage>,
    builds: impl Iterator<Item = &'a MeasuredCache>,
) -> Option<u64> {
    let limit = cfg.max_project_size?;
    let credit = credit.filter(|c| c.limit == limit)?;
    let request = credit.request.as_ref().filter(|r| r.repeated)?;
    let target = limit.checked_sub(request.bytes)?;
    let usage = project.filter(|u| u.bytes > target)?;
    let wanted = crate::build::root(&repo.common_dir).join(&request.entry);
    let mut available = 0;
    let now = crate::now();
    for m in builds.filter(|m| matches!(m.candidate.scope, CacheScope::Build { .. })) {
        if m.candidate.path == wanted {
            return None;
        }
        if inuse::decide(m, false, true, false, cfg.idle, now).is_clean()
            && crate::build::acquire(&m.candidate).is_ok()
        {
            available += usage.exclusive(&m.candidate.path);
        }
    }
    (available >= usage.bytes - target).then_some(target)
}

fn balance(used: u64, limit: u64, before: Option<&Credit>, after: Option<&Credit>) -> u64 {
    // New grants may have escaped this scan, even if the writer is done now.
    // Count them conservatively until the next scan can see the final files.
    let concurrent = match (before, after) {
        (None, None) => 0,
        (Some(start), Some(end))
            if start.limit == end.limit && start.remaining >= end.remaining =>
        {
            start.remaining - end.remaining
        }
        _ => return 0,
    };
    limit.saturating_sub(used).saturating_sub(concurrent)
}

/// Only a complete sweep may replace the credit. Sweepers already hold disk/lock.
pub(crate) fn reconcile(
    state: &Path,
    before: Option<Credit>,
    project: Option<(u64, u64)>,
) -> Result<()> {
    if project.is_none() && before.is_none() {
        return Ok(());
    }
    for name in [GATE, DEBIT, FILE] {
        check_optional_regular_file(&state.join(name), name).map_err(map_error)?;
    }
    let _gate = fsutil::lock_exclusive_checked(&state.join(GATE))?;
    let Some((used, limit)) = project else {
        fs::remove_file(state.join(FILE))?;
        return Ok(());
    };
    let after = read(state)?;
    let remaining = balance(used, limit, before.as_ref(), after.as_ref());
    let mut request = after
        .filter(|c| c.limit == limit)
        .and_then(|c| c.request)
        .filter(|r| r.bytes > remaining);
    if let Some(pending) = &mut request
        && before.as_ref().and_then(|c| c.request.as_ref()) == Some(pending)
    {
        // Retain the first refusal for one more sweep, so interleaved builds
        // can signal reuse without a growing list of past failures.
        if pending.repeated || pending.carried {
            request = None;
        } else {
            pending.carried = true;
        }
    }
    let credit = Credit {
        version: 1,
        limit,
        remaining,
        request,
    };
    fsutil::write_atomic(
        &state.join(FILE),
        &serde_json::to_vec(&credit)?,
        true,
        false,
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn concurrent_debits_cannot_be_issued_twice() {
        let start = Credit {
            version: 1,
            limit: 80,
            remaining: 10,
            request: None,
        };
        let end = Credit {
            remaining: 4,
            ..start.clone()
        };
        assert_eq!(balance(70, 80, Some(&start), Some(&end)), 4);
        assert_eq!(balance(65, 80, Some(&start), Some(&end)), 9);
        assert_eq!(balance(76, 80, Some(&start), Some(&end)), 0);
        assert_eq!(balance(76, 80, Some(&end), Some(&end)), 4);
        assert_eq!(balance(70, 80, None, Some(&end)), 0);
        assert_eq!(balance(90, 80, None, None), 0);
    }
}
