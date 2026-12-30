//! How often a test ran again although nothing it was known to use had changed,
//! and whether it then said the same.

use super::Parts;
use super::store::{self, Run};
use crate::schedule::{self, now_ms};
use crate::{Error, Result};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::rc::Rc;

type Seen = Run<Rc<Parts>>;
type Named<'a> = Vec<(&'a str, &'a str)>;
/// The packages, the variables compared and the files outside of any package.
/// What is `None` may be anything.
type Key<'a> = (Named<'a>, Option<Named<'a>>, Option<Named<'a>>);

/// The earlier runs of one command, found by what they saw: comparing each run
/// with every one before it takes minutes for a few thousand.
#[derive(Default)]
struct Earlier<'a> {
    last: Option<&'a Seen>,
    alike: HashMap<Key<'a>, Past<'a>>,
}

#[derive(Clone, Copy)]
struct Past<'a> {
    latest: &'a Seen,
    failed: bool,
}

impl<'a> Earlier<'a> {
    fn add(&mut self, keys: [Key<'a>; 3], run: &'a Seen) {
        self.last = Some(run);
        for key in keys {
            let past = self.alike.entry(key).or_insert(Past {
                latest: run,
                failed: false,
            });
            past.latest = run;
            past.failed |= run.exit_code != 0;
        }
    }
}

/// From the loosest to the exact one.
fn keys(run: &Seen) -> [Key<'_>; 3] {
    let named = |(name, digest)| (String::as_str(name), String::as_str(digest));
    let (packages, outside): (Named, Named) = run
        .files
        .iter()
        .map(named)
        .partition(|(name, _)| is_package(name));
    let mut variables: Named = run.environment.iter().map(named).collect();
    variables.retain(|(name, _)| !of_session(name));
    [
        (packages.clone(), None, None),
        (packages.clone(), Some(variables.clone()), None),
        (packages, Some(variables), Some(outside)),
    ]
}

/// These name the session or terminal, not something a test looks at. Left out
/// of the comparison so that two agents can match. `PWD` differs by checkout,
/// the scratch directory by run. A variable of our own is compared unless it is
/// named here: some of them choose the program that runs.
const SESSION: [&str; 20] = [
    "_",
    "AIGIT_AGENT",
    "AIGIT_CARD_EXECUTION",
    "AIGIT_CARD_ID",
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
/// Other programs add names of their own at any time, nearly all of them for
/// the session.
const SESSION_PREFIXES: [&str; 5] = ["CLAUDE", "CODEX", "SSH_", "TERM_", "XDG_SESSION_"];
/// Those that do change what our programs do.
const HOST_SETTINGS: [&str; 2] = ["CLAUDE_CONFIG_DIR", "CODEX_HOME"];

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
    /// As one of the two kinds of repeat, but some earlier run of it failed.
    /// Reuse never skips these: a pass after a failure may be luck.
    after_failure: usize,
    /// Of `after_failure`, those that then passed.
    recovered: usize,
    /// As `same`, but files outside every package had changed.
    outside_packages: Tally,
    /// No earlier run of the command. This and the next two are what no
    /// earlier result could speak for; each run is counted in one place only.
    first: Cost,
    /// Would have been a repeat but for the environment.
    other_variables: Cost,
    /// The variables that differed there.
    variables: BTreeMap<String, usize>,
    /// Some package had changed since every earlier run.
    packages_changed: Cost,
    /// The packages that differed from the run before.
    packages: BTreeMap<String, usize>,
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

#[derive(Default, Serialize)]
struct Cost {
    runs: usize,
    run_ms: u64,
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

impl Cost {
    fn add(&mut self, run: &Seen) {
        self.runs += 1;
        self.run_ms += run.run_ms;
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
    let mut earlier: HashMap<&str, Earlier> = HashMap::new();
    for run in runs {
        report.runs += 1;
        report.run_ms += run.run_ms;
        if run.moved {
            report.moved += 1;
            continue;
        }
        let before = earlier.entry(&run.command_key).or_default();
        let keys = keys(run);
        report.compare(before, &keys, run);
        before.add(keys, run);
    }
    report
}

impl Report {
    fn compare(&mut self, earlier: &Earlier, keys: &[Key; 3], run: &Seen) {
        let Some(last) = earlier.last else {
            return self.first.add(run);
        };
        let [alike, repeat, same] = keys.each_ref().map(|key| earlier.alike.get(key).copied());
        if let Some(past) = same.or(repeat) {
            // Whatever it says now, it had to be run.
            if past.failed {
                self.after_failure += 1;
                self.recovered += usize::from(run.exit_code == 0);
                return;
            }
            let old = past.latest;
            if same.is_some() {
                self.same.add(old, run);
                self.joined += usize::from(old.started_at_ms + old.run_ms > run.started_at_ms);
            } else {
                self.outside_packages.add(old, run);
            }
            self.note(old, run);
        } else if let Some(past) = alike {
            self.other_variables.add(run);
            let mut names = changed(&past.latest.environment, &run.environment);
            names.retain(|name| !of_session(name));
            tick(&mut self.variables, names);
        } else {
            self.packages_changed.add(run);
            let mut names = changed(&last.files, &run.files);
            names.retain(|name| is_package(name));
            tick(&mut self.packages, names);
        }
    }

    fn note(&mut self, old: &Seen, run: &Seen) {
        if run.exit_code != 0 {
            let changed = changed(&old.files, &run.files);
            self.mismatches.push(Mismatch {
                command: run.command.clone(),
                passed_at_ms: old.started_at_ms,
                failed_at_ms: run.started_at_ms,
                changed: changed.into_iter().map(str::to_owned).collect(),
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
                "什么都没变、以前都通过：{}。其中 {} 次开始时前一次还在跑",
                tally(&self.same),
                self.joined
            ),
            format!(
                "没有相关变化、但以前失败过：{} 次，这次有 {} 次通过",
                self.after_failure, self.recovered
            ),
            format!(
                "只有包以外的文件变了、以前都通过：{}",
                tally(&self.outside_packages)
            ),
        ];
        for (why, cost, names) in [
            ("第一次跑", &self.first, None),
            ("包的内容变了", &self.packages_changed, Some(&self.packages)),
            ("只差环境变量", &self.other_variables, Some(&self.variables)),
        ] {
            if cost.runs > 0 {
                let most = names.map(most).unwrap_or_default();
                let (runs, took) = (cost.runs, minutes(cost.run_ms));
                lines.push(format!("没有结论可用，{why}：{runs} 次，共 {took}{most}"));
            }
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

fn tick(counts: &mut BTreeMap<String, usize>, names: BTreeSet<&str>) {
    for name in names {
        *counts.entry(name.to_owned()).or_default() += 1;
    }
}

fn most(counts: &BTreeMap<String, usize>) -> String {
    let mut names: Vec<_> = counts.iter().collect();
    names.sort_by_key(|(_, count)| std::cmp::Reverse(**count));
    let names: Vec<_> = names
        .into_iter()
        .take(5)
        .map(|(name, count)| format!("{name}（{count} 次）"))
        .collect();
    format!("。最多的是 {}", names.join("、"))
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

fn of_session(name: &str) -> bool {
    SESSION.contains(&name)
        || SESSION_PREFIXES.iter().any(|p| name.starts_with(p)) && !HOST_SETTINGS.contains(&name)
}

/// The rest are top directories, marked with a trailing slash.
fn is_package(part: &str) -> bool {
    !part.ends_with('/')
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
            // Passed before on the same files, and now it does not.
            run(2000, &docs, &[], 1),
            run(3000, &code, &[], 0),
            run(4000, &code, &[("RUSTFLAGS", "z")], 0),
        ];
        let r = count(&runs);
        assert_eq!((r.runs, r.moved, r.joined), (6, 0, 1));
        assert_eq!((r.same.runs, r.same.spare_ms, r.same.wrong), (2, 40, 1));
        let outside = &r.outside_packages;
        assert_eq!((outside.runs, outside.spare_ms, outside.wrong), (1, 100, 0));
        assert_eq!((r.first.runs, r.other_variables.runs), (1, 1));
        assert_eq!(r.variables, BTreeMap::from([("RUSTFLAGS".into(), 1)]));
        assert_eq!(
            (r.packages_changed.runs, r.packages_changed.run_ms),
            (1, 100)
        );
        assert_eq!(r.packages, BTreeMap::from([("a".into(), 1)]));
        assert_eq!(r.mismatches.len(), 1);
        assert_eq!(r.mismatches[0].passed_at_ms, 1000);
    }

    #[test]
    fn a_pass_after_a_failure_is_not_relied_on() {
        let a = [("a", "1"), ("docs/", "1")];
        let docs = [("a", "1"), ("docs/", "2")];
        let runs = [
            run(0, &a, &[], 1),
            run(1000, &a, &[], 0),
            run(2000, &a, &[], 1),
            run(3000, &docs, &[], 0),
        ];
        let r = count(&runs);
        assert_eq!((r.after_failure, r.recovered), (3, 2));
        assert_eq!((r.same.runs, r.outside_packages.runs), (0, 0));
        assert!(r.mismatches.is_empty());
    }

    #[test]
    fn only_names_that_tell_sessions_apart_are_left_out() {
        for name in ["AIGIT_AGENT", "AIGIT_CARD_ID", "CODEX_THREAD_ID", "SSH_TTY"] {
            assert!(of_session(name), "{name}");
        }
        for name in ["AIGIT_AGENT_BIN", "AIGIT_EXE", "CODEX_HOME", "PATH"] {
            assert!(!of_session(name), "{name}");
        }
    }

    /// The names of the hosts are left out by prefix. One that our code starts
    /// to read has to be looked at: put it in `HOST_SETTINGS` if it changes
    /// what a program does, or here if it only tells the session.
    #[test]
    fn every_host_variable_our_code_reads_has_been_looked_at() {
        const TELLS_THE_SESSION: [&str; 11] = [
            "CLAUDE_CODE_MESSAGING_SOCKET",
            "CLAUDE_CODE_MESSAGING_TOKEN",
            "CLAUDE_CODE_SESSION_ID",
            "CLAUDE_SESSION_ID",
            "CODEX_APP_TOOLS_PIPE_PATH",
            "CODEX_MCP_PARENT_BINDING",
            "CODEX_MCP_PARENT_PID",
            "CODEX_SESSION_ID",
            "CODEX_TASK_WORKSPACE_VERIFYING_IDENTITY",
            "CODEX_THREAD_ID",
            "CODEX_TOOL_CALL_ID",
        ];
        let mut dirs: Vec<_> = ["crates", "aigit-plus", "aigit-pro", "aigit-integrations"]
            .map(|top| aigit_test_kit::workspace_root().join(top))
            .into();
        let mut found = BTreeSet::new();
        while let Some(dir) = dirs.pop() {
            for entry in std::fs::read_dir(&dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    if !path.ends_with("tests") && !path.ends_with("target") {
                        dirs.push(path);
                    }
                } else if path.extension().is_some_and(|ext| ext == "rs") {
                    let code = std::fs::read_to_string(&path).unwrap();
                    let names = code.split('"').filter(|text| {
                        (text.starts_with("CLAUDE_") || text.starts_with("CODEX_"))
                            && !text.ends_with('_')
                            && text.bytes().all(|b| b == b'_' || b.is_ascii_uppercase())
                    });
                    found.extend(names.map(str::to_owned));
                }
            }
        }
        for name in HOST_SETTINGS {
            assert!(found.remove(name), "{name} 已经没有代码在读");
        }
        found.retain(|name| !TELLS_THE_SESSION.contains(&name.as_str()));
        assert!(found.is_empty(), "还没定要不要比较：{found:?}");
    }
}
