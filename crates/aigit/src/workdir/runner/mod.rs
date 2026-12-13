//! CLI-side queue runner loop (`aigit queue run`).
//!
//! A run has two phases, each under its own lock taken without waiting:
//! asking `pre-land` checks under `runner.lock` (`checks`), then aligning the
//! branch `main` and spreading main to idle work directories under
//! `spread.lock` (`walk`). A phase whose lock is held is left to its holder,
//! which looks at the real state again after letting go; so is this run's.
//! A new check is therefore asked while another process sits in a slow
//! `followCommand`, and no wakeup is lost in either exit window.
mod checks;
mod walk;

use super::kick::has_queue_work_with;
use crate::center::Center;
use crate::mirror::AlignResult;
use aigit_core::error::Result;
use serde_json::{Value, json};
use walk::{Gathered, Recheck};

fn finish_run_reply(running: bool, processed: u64, all: Vec<String>) -> (Value, String) {
    let more = match all.len() {
        0 => String::new(),
        n => format!("，把主干并进了 {n} 个工作目录"),
    };
    let r = json!({"running": running, "processed": processed, "brought": all});
    let text = if running && processed == 0 && more.is_empty() {
        "已经有一个处理程序在跑".to_string()
    } else {
        format!("处理了 {processed} 个请求{more}")
    };
    (r, text)
}

/// Which phases the next round tries.
struct Want {
    checks: bool,
    walk: bool,
}

/// `aigit queue run`: ask `pre-land` checks and write their verdicts, then
/// align `aigit.main`, spread main to idle work directories, and run auto git
/// maintenance after a batch of checks.
///
/// Each phase is retried in-process after its lock is released whenever the
/// real state (queue work, `spread`, alignment of the branch `main`, freed
/// transient locks) says so, so a concurrent landing, enqueue, `connect`, or
/// workdir unlock never loses its wakeup. `running` in the reply says another
/// process held a lock this run wanted.
pub fn run_queue(
    center: &Center,
    initial: AlignResult,
    after_batch: &dyn Fn(&Center) -> AlignResult,
) -> Result<(Value, String)> {
    let mut got = Gathered::default();
    got.initial_busy = got.record_align(initial);
    let mut reasked = checks::Reasked::new();
    let (mut processed, mut running) = (0u64, false);
    let mut busy_reloops = 0u8;
    let mut want = Want {
        checks: true,
        walk: true,
    };
    for round in 0.. {
        if round > 0 {
            got.skip.clear();
        }
        let asked = if want.checks {
            checks::dispatch(center, &mut reasked)?
        } else {
            None
        };
        running |= want.checks && asked.is_none();
        center.done();
        let pass = if want.walk {
            walk::walk(center, round == 0, after_batch, &mut got)?
        } else {
            None
        };
        running |= want.walk && pass.is_none();
        let asked_now = asked.unwrap_or(0);
        processed += asked_now;
        if asked_now > 0 {
            run_maintenance(center);
        }
        if asked.is_none() && pass.is_none() {
            break;
        }
        if asked_now > 0 || pass.as_ref().is_some_and(|p| p.brought_any) {
            busy_reloops = 0;
        }
        center.done();
        let walk_next = match walk::recheck(center, pass.as_ref(), busy_reloops) {
            Recheck::Done => false,
            Recheck::Work => {
                busy_reloops = 0;
                true
            }
            Recheck::BusyFreed => {
                busy_reloops += 1;
                true
            }
        };
        want = Want {
            checks: has_queue_work_with(center, &reasked)?,
            walk: walk_next,
        };
        if !want.checks && !want.walk {
            break;
        }
    }
    Ok(finish_run_reply(running, processed, got.all))
}

/// Run `git maintenance run --auto` once after a batch of work has finished.
fn run_maintenance(center: &Center) {
    center.done();
    let mut lines = Vec::new();
    match center
        .git
        .exec(&["maintenance", "run", "--auto"], &[], None)
    {
        Ok(out) => {
            if out.code != 0 {
                lines.push(format!(
                    "aigit: git maintenance run --auto 退出码 {}",
                    out.code
                ));
            }
            for text in [out.stdout.trim(), out.stderr.trim()] {
                if !text.is_empty() {
                    lines.push(text.to_string());
                }
            }
        }
        Err(e) => {
            lines.push(format!(
                "aigit: 没能运行 git maintenance run --auto：{}",
                e.message
            ));
        }
    }
    if lines.is_empty() {
        return;
    }
    let log = center.dir.join("queue.log");
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log)
    {
        use std::io::Write;
        for line in lines {
            let _ = writeln!(f, "{line}");
        }
    }
}
