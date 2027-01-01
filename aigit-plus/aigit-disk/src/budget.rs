//! Write credit for optional build outputs. Publishers debit before copying and
//! hold a shared lock until publication. Only the two observations are exclusive.

use crate::remove::{check_optional_real_dir, check_optional_regular_file, map_error};
use crate::{Result, err};
use aigit_plugin_kit::fsutil;
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::ErrorKind;
use std::path::Path;

const FILE: &str = "build-budget.json";
const GATE: &str = "build-budget.lock";
const DEBIT: &str = "build-debit.lock";

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub(crate) struct Credit {
    version: u32,
    limit: u64,
    remaining: u64,
}

pub(crate) fn read(state: &Path) -> Result<Option<Credit>> {
    let path = state.join(FILE);
    check_optional_regular_file(&path, FILE).map_err(map_error)?;
    let data = match fs::read(path) {
        Ok(data) => data,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let credit: Credit = serde_json::from_slice(&data)?;
    if credit.version != 1 || credit.remaining > credit.limit {
        return err("state", "共享编译额度记录格式或余额无效");
    }
    Ok(Some(credit))
}

pub(crate) fn available(state: &Path, limit: u64) -> Result<Option<u64>> {
    Ok(read(state)?
        .filter(|c| c.limit == limit)
        .map(|c| c.remaining))
}

pub(crate) fn before_scan(state: &Path) -> Result<Option<Credit>> {
    check_optional_real_dir(state, "disk").map_err(map_error)?;
    if !state.join(FILE).try_exists()? {
        return Ok(None);
    }
    check_optional_regular_file(&state.join(GATE), GATE).map_err(map_error)?;
    let _gate = fsutil::lock_exclusive_checked(&state.join(GATE))?;
    read(state)
}

fn balance(used: u64, limit: u64, before: Option<Credit>, after: Option<Credit>) -> u64 {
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
    let remaining = balance(used, limit, before, read(state)?);
    // Publishers use this shorter lock only to make concurrent debits atomic.
    drop(fsutil::lock_exclusive_checked(&state.join(DEBIT))?);
    let credit = Credit {
        version: 1,
        limit,
        remaining,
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
        };
        let end = Credit {
            remaining: 4,
            ..start
        };
        assert_eq!(balance(70, 80, Some(start), Some(end)), 4);
        assert_eq!(balance(65, 80, Some(start), Some(end)), 9);
        assert_eq!(balance(76, 80, Some(start), Some(end)), 0);
        assert_eq!(balance(76, 80, Some(end), Some(end)), 4);
        assert_eq!(balance(70, 80, None, Some(end)), 0);
        assert_eq!(balance(90, 80, None, None), 0);
    }
}
