//! Repository-wide queue execution (`aigit queue run`), check dispatch,
//! background wakeup, `queue retry`, and `queue_alarms`.
//!
//! `queue run` runs two phases, each under its own lock taken without waiting:
//! asking `pre-land` checks under `runner.lock` ([`checks`]), then releasing
//! that lock before aligning `aigit.main` and walking connected work
//! directories under `spread.lock` ([`crate::follow::Walker`]). Git
//! maintenance runs outside both locks after any round that asked checks.
//! A phase whose lock is held is left to its holder, which re-checks real
//! state after releasing its lock; so does this run.
mod checks;
mod kick;
mod ops;

pub(crate) use checks::{RUNNER_LOCK, has_work};
pub(crate) use kick::{kick, kick_with, probe_work};
pub(crate) use ops::{alarms, retry_entry};

use crate::center::Center;
use crate::follow::Walker;
use crate::mirror::AlignResult;
use aigit_core::error::Result;
use serde_json::{Value, json};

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
pub(crate) fn run(center: &Center, initial: AlignResult) -> Result<(Value, String)> {
    let mut walker = Walker::new(initial);
    let mut reasked = checks::Reasked::new();
    let (mut processed, mut running) = (0u64, false);
    let mut want = Want {
        checks: true,
        walk: true,
    };
    loop {
        let asked = if want.checks {
            checks::dispatch(center, &mut reasked)?
        } else {
            None
        };
        running |= want.checks && asked.is_none();
        center.done();
        let pass = if want.walk {
            walker.step(center)?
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
        center.done();
        want = Want {
            checks: checks::has_work_with(center, &reasked)?,
            walk: walker.recheck(center, pass.as_ref(), asked_now > 0),
        };
        if !want.checks && !want.walk {
            break;
        }
    }
    Ok(finish_run_reply(running, processed, walker.into_brought()))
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

#[cfg(test)]
mod tests {
    use super::finish_run_reply;
    use serde_json::json;

    #[test]
    fn finish_run_reply_formats_busy_idle_and_progress_cases() {
        let (val, text) = finish_run_reply(true, 0, vec![]);
        assert_eq!(val, json!({"running": true, "processed": 0, "brought": []}));
        assert_eq!(text, "已经有一个处理程序在跑");

        let (val, text) = finish_run_reply(false, 2, vec!["/w1".into(), "/w2".into()]);
        assert_eq!(
            val,
            json!({"running": false, "processed": 2, "brought": ["/w1", "/w2"]})
        );
        assert_eq!(text, "处理了 2 个请求，把主干并进了 2 个工作目录");

        let (val, text) = finish_run_reply(true, 0, vec!["/w1".into()]);
        assert_eq!(
            val,
            json!({"running": true, "processed": 0, "brought": ["/w1"]})
        );
        assert_eq!(text, "处理了 0 个请求，把主干并进了 1 个工作目录");
    }
}
