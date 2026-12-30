//! How often a test ran again although nothing it was known to use had changed,
//! and whether it then said the same.

use super::Parts;
use super::store::{self, Run};
use crate::schedule::{self, now_ms};
use crate::{Error, Result};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

type Seen = Run<Rc<Parts>>;

/// These name the session or terminal, not something a test looks at. Left out
/// of the comparison so that two agents can match. `PWD` differs by checkout,
/// the scratch directory by run.
const SESSION: [&str; 17] = [
    "_",
    "AI_AGENT",
    "COLUMNS",
    "DBUS_SESSION_BUS_ADDRESS",
    "INVOCATION_ID",
    "LINES",
    "LS_COLORS",
    "OLDPWD",
    "PWD",
    "SHLVL",
    "TEMP",
    "TERM",
    "TMP",
    "TMPDIR",
    "WINDOWID",
    "XDG_RUNTIME_DIR",
    schedule::PARENT_ENV,
];
const SESSION_PREFIXES: [&str; 7] = [
    "AIGIT_AGENT",
    "AIGIT_CARD",
    "CLAUDE",
    "CODEX",
    "SSH_",
    "TERM_",
    "XDG_SESSION_",
];

#[derive(Default, Serialize)]
pub struct Report {
    ok: bool,
    days: u32,
    runs: usize,
    run_ms: u64,
    /// The files changed during the run, so it says nothing about any state.
    moved: usize,
    /// Same command, files and variables as an earlier run that passed.
    same: Tally,
    /// Of `same`, those started while that earlier run was still going.
    joined: usize,
    /// Same as an earlier run that failed. Reuse never skips these.
    after_failure: usize,
    /// Of `after_failure`, those that then passed.
    recovered: usize,
    /// As `same`, but files outside every package had changed.
    outside_packages: Tally,
    /// Runs that would have matched but for these variables.
    variables: BTreeMap<String, usize>,
    mismatches: Vec<Mismatch>,
}

#[derive(Default, Serialize)]
struct Tally {
    runs: usize,
    /// What the repeats took, less any waiting for a run still going.
    spare_ms: u64,
    /// Predicted to pass, but failed.
    wrong: usize,
}

#[derive(Serialize)]
struct Mismatch {
    command: String,
    passed_at_ms: u64,
    failed_at_ms: u64,
    changed: Vec<String>,
}

impl Tally {
    fn add(&mut self, old: &Seen, new: &Seen) {
        self.runs += 1;
        if new.exit_code == 0 {
            let wait = (old.started_at_ms + old.run_ms).saturating_sub(new.started_at_ms);
            self.spare_ms += new.run_ms.saturating_sub(wait);
        } else {
            self.wrong += 1;
        }
    }
}

pub fn report(days: u32) -> Result<Report> {
    let home = schedule::home().ok_or_else(|| Error::new("home", "找不到用户目录"))?;
    let since = now_ms().saturating_sub(u64::from(days) * 86_400_000);
    Ok(Report {
        ok: true,
        days,
        ..count(&store::load(&home, since)?)
    })
}

fn count(runs: &[Seen]) -> Report {
    let mut report = Report::default();
    let mut earlier: BTreeMap<&str, Vec<&Seen>> = BTreeMap::new();
    for run in runs {
        report.runs += 1;
        report.run_ms += run.run_ms;
        if run.moved {
            report.moved += 1;
            continue;
        }
        let before = earlier.entry(&run.command_key).or_default();
        report.compare(before, run);
        before.push(run);
    }
    report
}

impl Report {
    fn compare(&mut self, before: &[&Seen], run: &Seen) {
        let find = |fits: &dyn Fn(&Seen) -> bool| before.iter().rev().find(|old| fits(old));
        let same_variables = |old: &Seen| variables(old, run).is_empty();

        if let Some(old) = find(&|old| old.files == run.files && same_variables(old)) {
            if old.exit_code != 0 {
                self.after_failure += 1;
                self.recovered += usize::from(run.exit_code == 0);
                return;
            }
            self.same.add(old, run);
            self.joined += usize::from(old.started_at_ms + old.run_ms > run.started_at_ms);
            self.note(old, run, Vec::new());
            return;
        }
        if let Some(old) = find(&|old| old.files == run.files) {
            for name in variables(old, run) {
                *self.variables.entry(name.to_owned()).or_default() += 1;
            }
        }
        let outside = |old: &Seen| {
            old.exit_code == 0
                && same_variables(old)
                && changed(&old.files, &run.files)
                    .iter()
                    .all(|part| part.ends_with('/'))
        };
        if let Some(old) = find(&outside) {
            self.outside_packages.add(old, run);
            let parts = changed(&old.files, &run.files);
            self.note(old, run, parts.into_iter().map(str::to_owned).collect());
        }
    }

    fn note(&mut self, old: &Seen, run: &Seen, changed: Vec<String>) {
        if run.exit_code != 0 {
            self.mismatches.push(Mismatch {
                command: run.command.clone(),
                passed_at_ms: old.started_at_ms,
                failed_at_ms: run.started_at_ms,
                changed,
            });
        }
    }

    pub fn text(&self) -> String {
        let minutes = |ms: u64| format!("{:.1} 分钟", ms as f64 / 60_000.0);
        let share = |ms: u64| 100 * ms / self.run_ms.max(1);
        let tally = |t: &Tally| {
            format!(
                "{} 次，可省 {}（{}%），误判 {} 次",
                t.runs,
                minutes(t.spare_ms),
                share(t.spare_ms),
                t.wrong
            )
        };
        let mut lines = vec![
            format!(
                "最近 {} 天 {} 次，共跑 {}。{} 次途中文件变了，不算",
                self.days,
                self.runs,
                minutes(self.run_ms),
                self.moved
            ),
            format!(
                "什么都没变、上次通过：{}。其中 {} 次开始时前一次还在跑",
                tally(&self.same),
                self.joined
            ),
            format!(
                "什么都没变、上次失败：{} 次，这次有 {} 次通过",
                self.after_failure, self.recovered
            ),
            format!(
                "只有包以外的文件变了、上次通过：{}",
                tally(&self.outside_packages)
            ),
        ];
        if !self.variables.is_empty() {
            let mut names: Vec<_> = self.variables.iter().collect();
            names.sort_by_key(|(_, count)| std::cmp::Reverse(**count));
            let names: Vec<_> = names
                .into_iter()
                .take(5)
                .map(|(name, count)| format!("{name}（{count} 次）"))
                .collect();
            lines.push(format!("只差环境变量而没对上：{}", names.join("、")));
        }
        for wrong in &self.mismatches {
            let changed = match wrong.changed.as_slice() {
                [] => "没有变化".to_owned(),
                parts => format!("变了 {}", parts.join("、")),
            };
            lines.push(format!("  误判：{}  {changed}", wrong.command));
        }
        lines.join("\n")
    }
}

fn changed<'a>(old: &'a Parts, new: &'a Parts) -> BTreeSet<&'a str> {
    let one_way = |a: &'a Parts, b: &'a Parts| {
        a.iter()
            .filter(|(name, digest)| b.get(*name) != Some(digest))
            .map(|(name, _)| name.as_str())
            .collect::<Vec<_>>()
    };
    let mut names: BTreeSet<_> = one_way(old, new).into_iter().collect();
    names.extend(one_way(new, old));
    names
}

fn variables<'a>(old: &'a Seen, new: &'a Seen) -> BTreeSet<&'a str> {
    let mut names = changed(&old.environment, &new.environment);
    names.retain(|name| {
        !SESSION.contains(name) && !SESSION_PREFIXES.iter().any(|p| name.starts_with(p))
    });
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(at: u64, files: &[(&str, &str)], environment: &[(&str, &str)], exit_code: i32) -> Seen {
        let parts = |of: &[(&str, &str)]| {
            let of = of.iter().map(|(k, v)| ((*k).into(), (*v).into()));
            Rc::new(of.collect::<Parts>())
        };
        Run {
            command_key: "k".into(),
            command: "cargo test".into(),
            files: parts(files),
            environment: parts(environment),
            started_at_ms: at,
            run_ms: 100,
            exit_code,
            moved: false,
        }
    }

    #[test]
    fn repeats_are_counted_by_what_changed_and_checked_against_the_result() {
        let a = [("a", "1"), ("docs/", "1")];
        let docs = [("a", "1"), ("docs/", "2")];
        let code = [("a", "2"), ("docs/", "2")];
        let runs = [
            run(0, &a, &[("PWD", "x")], 0),
            // While the first still ran, from another checkout.
            run(40, &a, &[("PWD", "y")], 0),
            run(1000, &docs, &[], 0),
            run(2000, &code, &[], 1),
            run(3000, &code, &[], 0),
            // Passed before on the same files, and now it does not.
            run(4000, &code, &[], 1),
            run(5000, &code, &[("RUSTFLAGS", "z")], 0),
        ];
        let r = count(&runs);
        assert_eq!((r.runs, r.moved, r.joined), (7, 0, 1));
        assert_eq!((r.same.runs, r.same.spare_ms, r.same.wrong), (2, 40, 1));
        assert_eq!((r.after_failure, r.recovered), (1, 1));
        let outside = &r.outside_packages;
        assert_eq!((outside.runs, outside.spare_ms, outside.wrong), (1, 100, 0));
        assert_eq!(r.variables, BTreeMap::from([("RUSTFLAGS".into(), 1)]));
        assert_eq!(r.mismatches.len(), 1);
        assert_eq!(r.mismatches[0].passed_at_ms, 3000);
    }
}
