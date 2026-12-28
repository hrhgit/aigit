//! Full main tests only. Keep the raw stream open from before spawn until the
//! entire process group has finished. A cache hit points to the original run.
mod diagnostics;
mod logs;
pub use logs::{history, log};

use crate::{Result, runner::RunEnv};
use aigit_plugin_kit::hash::Sha256;
use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::io::{BufReader, Seek};
use std::path::Path;
use std::process::Command;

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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct System {
    pub os: String,
    pub arch: String,
    kernel: Option<String>,
    cargo: Option<String>,
    rustc: Option<String>,
    host: Option<String>,
    target: Option<String>,
    target_source: String,
}

pub(crate) struct Invocation<'a> {
    pub sequence: u64,
    pub main: &'a str,
    pub phase: &'a str,
    pub command: &'a str,
    pub blocks: &'a [&'a str],
}

fn probe(dir: &Path, env: &RunEnv<'_>, tool: &str, arg: &str) -> Option<String> {
    let out = Command::new(tool)
        .arg(arg)
        .current_dir(dir)
        .envs(env.vars.iter().map(|(k, v)| (k, v)))
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8(out.stdout).ok()?.trim().to_owned())
}

fn system(dir: &Path, env: &RunEnv<'_>, command: &str) -> System {
    let mut info = System {
        os: std::env::consts::OS.into(),
        arch: std::env::consts::ARCH.into(),
        kernel: probe(dir, env, "uname", "-sr"),
        cargo: None,
        rustc: None,
        host: None,
        target: None,
        target_source: "unknown".into(),
    };
    let mut words = command.split_whitespace();
    if words.next() != Some("cargo")
        || command.contains([';', '|', '&', '<', '>', '\n', '`', '$', '\'', '"', '\\'])
    {
        return info;
    }
    let toolchain = words.clone().next().filter(|s| s.starts_with('+'));
    let rustc = env
        .vars
        .iter()
        .rev()
        .find(|(key, _)| key == "RUSTC")
        .map(|(_, v)| v.clone())
        .or_else(|| std::env::var("RUSTC").ok())
        .unwrap_or_else(|| "rustc".into());
    let version = |tool: &str, arg: &str| {
        let out = Command::new(tool)
            .args(toolchain)
            .arg(arg)
            .current_dir(dir)
            .envs(env.vars.iter().map(|(k, v)| (k, v)))
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        Some(String::from_utf8(out.stdout).ok()?.trim().to_owned())
    };
    info.cargo = version("cargo", "-V");
    info.rustc = version(&rustc, "-vV");
    info.host = info
        .rustc
        .as_ref()
        .and_then(|s| s.lines().find_map(|l| l.strip_prefix("host: ")))
        .map(str::to_owned);
    let mut targets = Vec::new();
    while let Some(word) = words.next() {
        if word == "--" {
            break;
        }
        if word == "--target" {
            targets.extend(words.next());
        } else if let Some(target) = word.strip_prefix("--target=") {
            targets.push(target);
        }
    }
    if let [target] = targets.as_slice() {
        info.target = Some((*target).to_owned());
        info.target_source = "command".into();
    } else if targets.is_empty() {
        info.target = env
            .vars
            .iter()
            .rev()
            .find(|(k, _)| k == "CARGO_BUILD_TARGET")
            .map(|(_, v)| v.clone())
            .or_else(|| std::env::var("CARGO_BUILD_TARGET").ok());
        if info.target.is_some() {
            info.target_source = "environment".into();
        } else if !command.contains("--config")
            && !has_cargo_config(dir, env)
            && info.host.is_some()
        {
            info.target = info.host.clone();
            info.target_source = "default_host".into();
        }
    }
    info
}

fn has_cargo_config(dir: &Path, env: &RunEnv<'_>) -> bool {
    let has_config =
        |path: &Path| path.join("config").exists() || path.join("config.toml").exists();
    let home = env
        .vars
        .iter()
        .rev()
        .find(|(k, _)| k == "CARGO_HOME")
        .map(|(_, v)| dir.join(v))
        .or_else(|| std::env::var_os("CARGO_HOME").map(|v| dir.join(v)))
        .or_else(|| std::env::home_dir().map(|p| p.join(".cargo")));
    home.is_none_or(|p| has_config(&p)) || dir.ancestors().any(|p| has_config(&p.join(".cargo")))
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
            system: system(dir, env, spec.command),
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
