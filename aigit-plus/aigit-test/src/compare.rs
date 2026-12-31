//! A comparison is evidence about commands that actually ran. Its records are
//! separate from the trunk verdicts and are never consulted to decide execution.

mod inputs;

use crate::junit::{CaseStatus, TestCase, xml::parse_junit_xml};
use crate::launch::{self, End, Request};
use crate::{Error, Result};
use inputs::{Inputs, Scope};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

/// 在 `aigit run jobs` 里显示的来源。
pub(crate) const SOURCE: &str = "compare";
const FORMAT: &str = "aigit-test-exec-compare-v2";

pub struct Options<'a> {
    pub baseline: &'a Path,
    pub block: Option<&'a str>,
    pub inputs: &'a [PathBuf],
    pub report: Option<&'a Path>,
}

#[derive(Serialize, Deserialize)]
struct Baseline {
    format: String,
    inputs: Inputs,
    exit_code: i32,
    cases: Vec<TestCase>,
}

struct Observation<'a> {
    options: Options<'a>,
    dir: &'a Path,
    argv: &'a [OsString],
    before: Option<(Scope, Inputs, Option<Baseline>)>,
    report: Report,
}

#[derive(Serialize)]
struct Report {
    status: &'static str,
    reason: Option<String>,
    command_candidate: bool,
    command_mismatch: Option<bool>,
    cases: Vec<CaseComparison>,
    case_mismatches: Option<usize>,
    new_cases: usize,
    run_ms: Option<u64>,
    candidate_run_ms: Option<u64>,
    observe_ms: u64,
}

#[derive(Serialize)]
struct CaseComparison {
    class: String,
    name: String,
    actual: &'static str,
}

/// Run `argv` as it is, and compare what it says with the baseline.
pub fn run(dir: &Path, argv: &[OsString], json: bool, options: Options<'_>) -> Result<i32> {
    let mut cmd = Command::new(&argv[0]);
    cmd.args(&argv[1..]).current_dir(dir);
    aigit_plugin_kit::test_env::isolate_test_env(&mut cmd);
    let mut observation = Observation::new(dir, argv, options);
    observation.begin(&cmd);
    let request = Request {
        source: SOURCE,
        agent: launch::agent(dir),
        ..Request::default()
    };
    let output = |run: &mut Command| {
        if json {
            run.stdout(io::stderr());
        }
        Ok(())
    };
    let ended = request.run(&cmd, &launch::environment(&cmd), output, |_| Ok(()))?;
    let code = match ended.end {
        End::Exited { code, .. } => code,
        End::Interrupted(signal) => 128 + signal,
        End::Timeout => unreachable!("a comparison has no deadline"),
    };
    if matches!(ended.end, End::Exited { .. }) {
        observation.finish(code, ended.run_ms);
    }
    if json {
        aigit_plugin_kit::out::line(serde_json::json!({
            "ok": true,
            "passed": code == 0,
            "exit_code": code,
            "comparison": observation.report,
        }));
    } else {
        observation.report.show();
    }
    Ok(code)
}

impl<'a> Observation<'a> {
    fn new(dir: &'a Path, argv: &'a [OsString], options: Options<'a>) -> Self {
        Self {
            options,
            dir,
            argv,
            before: None,
            report: Report {
                status: "unavailable",
                reason: None,
                command_candidate: false,
                command_mismatch: None,
                cases: Vec::new(),
                case_mismatches: None,
                new_cases: 0,
                run_ms: None,
                candidate_run_ms: None,
                observe_ms: 0,
            },
        }
    }

    fn begin(&mut self, cmd: &Command) {
        let started = Instant::now();
        match self.prepare(cmd) {
            Ok((scope, inputs, old)) => {
                self.report.status = match old.as_ref() {
                    None => "no_baseline",
                    Some(old) if old.inputs != inputs => "inputs_changed",
                    Some(old) => {
                        self.report.command_candidate = old.passed();
                        if self.report.command_candidate
                            || old.cases.iter().any(|case| case.status == CaseStatus::Pass)
                        {
                            "compared"
                        } else {
                            "baseline_failed"
                        }
                    }
                };
                self.before = Some((scope, inputs, old));
            }
            Err(e) => self.report.reason = Some(e.message),
        }
        self.report.observe_ms = millis(started.elapsed());
    }

    fn prepare(&self, cmd: &Command) -> Result<(Scope, Inputs, Option<Baseline>)> {
        if let Some(path) = self.options.report {
            match self.dir.join(path).symlink_metadata() {
                Ok(_) => {
                    return crate::err("compare_report", "运行前报告路径已有文件，请先移走旧报告");
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => (),
                Err(e) => return Err(e.into()),
            }
        }
        let old = match File::open(self.dir.join(self.options.baseline)) {
            Ok(file) => {
                let old: Baseline = serde_json::from_reader(io::BufReader::new(file))?;
                if old.format != FORMAT {
                    return crate::err("compare_format", "基线文件格式不受支持");
                }
                Some(old)
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e.into()),
        };
        let scope = Scope::new(self.dir, self.argv, cmd, &self.options)?;
        let inputs = scope.read()?;
        Ok((scope, inputs, old))
    }

    fn finish(&mut self, code: i32, run_ms: Option<u64>) {
        let started = Instant::now();
        self.report.run_ms = run_ms;
        if let Some((scope, inputs, old)) = self.before.take()
            && let Err(e) = self.complete(&scope, code, inputs, old)
        {
            self.report.reason = Some(e.message);
        }
        self.report.observe_ms += millis(started.elapsed());
    }

    fn complete(
        &mut self,
        scope: &Scope,
        code: i32,
        inputs: Inputs,
        old: Option<Baseline>,
    ) -> Result<()> {
        if scope.read()? != inputs {
            self.report.status = "inputs_moved";
            return Ok(());
        }
        let cases = self.options.report.map_or_else(
            || Ok(Vec::new()),
            |path| {
                let xml = fs::read_to_string(self.dir.join(path))?;
                parse_junit_xml(&xml, Some(self.dir)).map_err(|e| Error::new("compare_report", e))
            },
        );
        if self.report.status == "compared"
            && let Some(old) = old.as_ref()
        {
            self.report.command_mismatch = self
                .report
                .command_candidate
                .then_some(code != old.exit_code);
            if self.options.report.is_some() {
                compare_cases(&mut self.report, &old.cases, cases.as_deref().ok());
            }
        }
        let current = Baseline {
            format: FORMAT.into(),
            inputs,
            exit_code: code,
            cases: cases?,
        };
        if self.report.command_candidate
            && current.passed()
            && (self.options.report.is_none()
                || (self.report.case_mismatches == Some(0)
                    && self.report.new_cases == 0
                    && !self.report.cases.is_empty()))
        {
            self.report.candidate_run_ms = self.report.run_ms;
        }
        self.save(&current, old.is_some())
    }

    fn save(&self, current: &Baseline, replace: bool) -> Result<()> {
        let path = self.dir.join(self.options.baseline);
        let mut file = tempfile::NamedTempFile::new_in(path.parent().unwrap_or(self.dir))?;
        serde_json::to_writer(file.as_file_mut(), current)?;
        if replace {
            file.persist(path).map_err(|e| e.error)?;
        } else {
            file.persist_noclobber(path).map_err(|e| e.error)?;
        }
        Ok(())
    }
}

impl Report {
    fn show(&self) {
        if let Some(reason) = &self.reason {
            eprintln!("测试对照：{reason}");
        } else if self.status == "compared" {
            eprintln!(
                "测试对照：命令候选 {} 次、误判 {} 次，用例候选 {} 条、误判 {} 条，整条命令预计可省 {} 毫秒，记录与核对花了 {} 毫秒",
                usize::from(self.command_candidate),
                usize::from(self.command_mismatch == Some(true)),
                self.cases.len(),
                self.case_mismatches.unwrap_or(0),
                self.candidate_run_ms.unwrap_or(0),
                self.observe_ms,
            );
            for case in self.cases.iter().filter(|case| case.actual != "pass") {
                eprintln!("  {} / {}：{}", case.class, case.name, case.actual);
            }
        } else {
            let message = match self.status {
                "no_baseline" => "首次记录基线",
                "baseline_failed" => "上次未通过，已核对本次结果",
                "inputs_changed" => "两次输入不同，已记录本次结果",
                "inputs_moved" => "本次运行前后输入不同，无法核对",
                _ => "未取得这次的对照结果",
            };
            eprintln!("测试对照：{message}");
        }
    }
}

impl Baseline {
    fn passed(&self) -> bool {
        self.exit_code == 0
            && self
                .cases
                .iter()
                .all(|case| case.status != CaseStatus::Fail)
    }
}

fn compare_cases(report: &mut Report, old: &[TestCase], actual: Option<&[TestCase]>) {
    let id = |case: &TestCase| (case.class().to_owned(), case.raw_name().to_owned());
    let mut actual_by_id: BTreeMap<_, _> = actual
        .into_iter()
        .flatten()
        .map(|case| (id(case), case.status))
        .collect();
    for case in old {
        let (class, name) = id(case);
        let status = actual_by_id.remove(&(class.clone(), name.clone()));
        if case.status == CaseStatus::Pass {
            report.cases.push(CaseComparison {
                class,
                name,
                actual: if actual.is_some() {
                    status.map_or("missing", CaseStatus::as_str)
                } else {
                    "unverified"
                },
            });
        } else if case.status == CaseStatus::Skip
            && matches!(status, Some(CaseStatus::Pass | CaseStatus::Fail))
        {
            report.new_cases += 1;
        }
    }
    if actual.is_some() {
        report.new_cases += actual_by_id
            .values()
            .filter(|&&status| status != CaseStatus::Skip)
            .count();
        report.case_mismatches = Some(
            report
                .cases
                .iter()
                .filter(|case| case.actual != "pass")
                .count(),
        );
    }
}

fn millis(elapsed: Duration) -> u64 {
    elapsed.as_millis().try_into().unwrap_or(u64::MAX)
}
