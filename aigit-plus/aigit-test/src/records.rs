//! Full main tests only. Keep the raw stream open from before spawn until the
//! entire process group has finished. A cache hit points to the original run.
mod diagnostics;
mod logs;
pub(crate) use logs::rounds;
pub use logs::{history, log};

use crate::{Result, runner::RunEnv};
use aigit_plugin_kit::diagnostics::build::{System, system};
use aigit_plugin_kit::hash::Sha256;
use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::io::{BufReader, Seek};
use std::path::Path;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Attempt {
    pub sequence: u64,
    pub id: String,
    pub commit: String,
    pub main: String,
    pub blocks: Vec<String>,
    pub phase: String,
    pub command: String,
    pub started_at: i64,
    pub state: String,
    pub exit_code: Option<i32>,
    pub complete: bool,
    pub log_sha256: Option<String>,
    pub log_bytes: Option<u64>,
    pub system: System,
    pub clean: bool,
    pub diagnostics: diagnostics::Diagnostics,
    pub failed_tests: Vec<String>,
    pub tests_status: String,
    pub report_error: Option<String>,
}

pub(crate) struct Invocation<'a> {
    pub sequence: u64,
    pub main: &'a str,
    pub phase: &'a str,
    pub command: &'a str,
    pub blocks: &'a [&'a str],
}

impl Attempt {
    pub(crate) fn begin(
        state: &Path,
        dir: &Path,
        env: &RunEnv<'_>,
        spec: &Invocation<'_>,
    ) -> Result<(Self, File)> {
        let root = state.join("attempts");
        fs::create_dir_all(&root)?;
        let path = tempfile::Builder::new()
            .prefix("")
            .rand_bytes(32)
            .tempdir_in(&root)?
            .keep();
        let id = path.file_name().unwrap().to_string_lossy().into_owned();
        let file = File::options()
            .read(true)
            .write(true)
            .create_new(true)
            .open(path.join("output.log"))?;
        let record = Self {
            sequence: spec.sequence,
            id,
            commit: env.commit.into(),
            main: spec.main.into(),
            blocks: spec.blocks.iter().map(|s| (*s).to_owned()).collect(),
            phase: spec.phase.into(),
            command: spec.command.into(),
            started_at: crate::now(),
            state: "unfinished".into(),
            exit_code: None,
            complete: false,
            log_sha256: None,
            log_bytes: None,
            system: system(dir, env.vars, spec.command),
            clean: env.clean,
            diagnostics: Default::default(),
            failed_tests: Vec::new(),
            tests_status: "unknown".into(),
            report_error: None,
        };
        record.save(state)?;
        Ok((record, file))
    }

    pub(crate) fn save(&self, state: &Path) -> Result<()> {
        let path = state.join("attempts").join(&self.id).join("record.json");
        aigit_plugin_kit::fsutil::write_private_atomic(
            &path,
            &serde_json::to_vec(self)?,
            false,
            false,
        )?;
        Ok(())
    }

    pub(crate) fn finish(
        &mut self,
        state: &Path,
        file: &mut File,
        outcome: &str,
        code: Option<i32>,
    ) -> Result<()> {
        self.state = outcome.into();
        self.diagnostics = Default::default();
        self.failed_tests.clear();
        self.exit_code = code;
        self.complete = matches!(outcome, "pass" | "fail");
        self.log_bytes = Some(file.metadata()?.len());
        file.rewind()?;
        let mut reader = BufReader::new(file);
        let mut hash = Sha256::new();
        diagnostics::scan(&mut reader, &mut hash, self)?;
        self.log_sha256 = Some(hash.finish_hex());
        self.save(state)
    }

    pub(crate) fn report(&mut self, cases: Option<&[crate::junit::TestCase]>, error: Option<&str>) {
        if let Some(cases) = cases {
            self.failed_tests = cases
                .iter()
                .filter(|c| c.status == crate::junit::CaseStatus::Fail)
                .map(|c| c.name.clone())
                .collect();
            self.tests_status = "junit".into();
            if !self.failed_tests.is_empty() {
                self.state = "fail".into();
            }
        } else if let Some(error) = error {
            self.report_error = Some(error.into());
            self.tests_status = "incomplete".into();
        }
    }
}

pub(crate) fn valid_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| b.is_ascii_alphanumeric())
}

pub(crate) fn local_attempts(repo: &crate::git::Repo, main: Option<&str>) -> Result<Vec<Attempt>> {
    let root = repo.state_dir.join("attempts");
    let mut records = Vec::new();
    if root.is_dir() {
        for entry in fs::read_dir(root)? {
            let path = entry?.path().join("record.json");
            if !path.is_file() {
                continue;
            }
            let record: Attempt = serde_json::from_slice(&fs::read(path)?)?;
            if main.is_none_or(|m| m == record.main || m == record.commit) {
                records.push(record);
            }
        }
    }
    records.sort_by_key(|a| (a.sequence, a.started_at));
    Ok(records)
}
