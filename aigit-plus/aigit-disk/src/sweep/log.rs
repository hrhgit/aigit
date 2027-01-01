//! Bounded, one-line summaries of completed sweep attempts.

use crate::remove::{check_optional_regular_file, map_error};
use crate::report::SweepOutcome;
use crate::{Repo, Result};
use aigit_plugin_kit::fsutil;
use serde_json::json;
use std::collections::BTreeMap;
use std::fs::OpenOptions;
use std::io::Write;
use std::time::Duration;

pub(super) fn append(
    repo: &Repo,
    started_at: i64,
    trigger: &str,
    elapsed: Duration,
    result: &Result<SweepOutcome>,
) -> Result<()> {
    let path = repo.sweep_log_path();
    check_optional_regular_file(&path, "disk/sweep.log").map_err(map_error)?;
    let mut kept = BTreeMap::new();
    let mut errors = Vec::new();
    let mut scan = None;
    let (status, cleaned, freed, failed) = match result {
        Ok(SweepOutcome::Done(report) | SweepOutcome::PartialBusy(report)) => {
            scan = report.project.get("scan");
            errors.extend(report.failed.iter().take(5).map(|entry| json!(entry)));
            for entry in &report.kept {
                if let Some(reason) = entry.reason {
                    *kept.entry(reason).or_insert(0usize) += 1;
                }
            }
            let status = if matches!(result, Ok(SweepOutcome::PartialBusy(_))) {
                "partial"
            } else {
                "done"
            };
            (
                status,
                report.cleaned.len(),
                report.freed,
                report.failed.len(),
            )
        }
        Ok(SweepOutcome::Busy) => ("busy", 0, 0, 0),
        Err(error) => {
            errors.push(json!({"error": error.message}));
            ("failed", 0, 0, 0)
        }
    };
    let mut line = json!({
        "time": started_at, "trigger": trigger, "status": status,
        "cleaned": cleaned, "freed": freed, "kept": kept, "failed": failed,
        "elapsed_ms": elapsed.as_millis(), "errors": errors,
    });
    if let Some(stats) = scan {
        line["scan"] = stats.clone();
    }
    let mut log = OpenOptions::new().create(true).append(true).open(&path)?;
    log.write_all(format!("{line}\n").as_bytes())?;
    fsutil::trim_log_if_large(&path, fsutil::DEFAULT_LOG_MAX, fsutil::DEFAULT_LOG_KEEP);
    Ok(())
}
