//! Execute a single test command in the persistent test directory with timeout,
//! process-tree termination, `AIGIT_TEST_JOBS`, and bounded tail capture.

use crate::junit::TestCase;
use crate::launch::{self, End, Request};
use crate::records::{Attempt, Invocation};
use crate::{Error, Result, platform};
use aigit_diagnostics_kit::build::{self, BuildEnv, System};
use serde_json::Value;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Keep at most this many lines from the tail of test command output.
const TAIL_LINES: usize = 40;
/// Read at most this many bytes from the end of the output file (64 KiB).
const TAIL_READ_BYTES: u64 = 64 * 1024;
/// Cap stored output tail at this many UTF-8 characters.
const TAIL_MAX_CHARS: usize = 4000;

#[derive(Debug, Clone)]
pub struct RunOutcome {
    pub(crate) attempt: Option<Arc<Attempt>>,
    pub(crate) system: Option<Box<aigit_diagnostics_kit::build::System>>,
    pub passed: bool,
    pub diagnostics: Vec<aigit_diagnostics_kit::Diagnostic>,
    /// Targets that finished building (`compiler-artifact`) during this run.
    pub built_targets: Vec<String>,
    pub timed_out: bool,
    /// True when the command could not start (spawn failed, or exit code 126/127).
    pub not_run: bool,
    pub output_tail: String,
    /// Parsed JUnit XML test cases when report globs were configured and parsed cleanly.
    pub test_cases: Option<Vec<TestCase>>,
    /// Reason why JUnit XML report loading/parsing failed (falls back to exit-code-only).
    pub report_error: Option<String>,
    /// Wall-clock command duration in milliseconds (`0` for cache hits).
    pub duration_ms: u64,
    /// User-mode CPU time of reaped child processes in milliseconds (Unix only).
    pub cpu_user_ms: Option<u64>,
    /// Kernel-mode CPU time of reaped child processes in milliseconds (Unix only).
    pub cpu_sys_ms: Option<u64>,
}

/// Per-invocation environment and timeout settings for `execute_command`.
pub struct RunEnv<'a> {
    pub(crate) command: Option<&'a str>,
    pub(crate) invocation: Option<Invocation<'a>>,
    pub commit: &'a str,
    pub block_name: &'a str,
    pub jobs: usize,
    /// `aigit-test.env`
    pub vars: &'a [(String, String)],
    pub(crate) build_env: Option<&'a BuildEnv>,
    pub timeout_secs: u64,
    /// Set `AIGIT_TEST_CLEAN=1` during periodic clean rebuilds.
    pub clean: bool,
    pub diagnostics: bool,
    pub fast: bool,
}

impl RunEnv<'_> {
    pub(crate) fn system(&self, dir: &Path, command: &str) -> System {
        match self.build_env {
            Some(env) => build::system_in(dir, self.vars, command, env),
            None => build::system(dir, self.vars, command),
        }
    }
}

/// Run `cmd` (a test command: `sh -c <script>`, perhaps under
/// `aigit-readfs`) in `test_dir` with `AIGIT_TEST_JOBS` set and a hard
/// timeout. Reports the process group of `aigit-run`, which owns the command,
/// via `on_pgid` for crash recovery.
pub fn execute_command(
    mut cmd: Command,
    test_dir: &Path,
    state_dir: &Path,
    env: &RunEnv<'_>,
    on_pgid: impl FnMut(Option<u32>) -> Result<()>,
) -> Result<RunOutcome> {
    fs::create_dir_all(state_dir)?;
    let (mut attempt, mut output) = match &env.invocation {
        Some(spec) => {
            let (record, file) = Attempt::begin(state_dir, test_dir, env, spec)?;
            (Some(record), file)
        }
        None => (None, tempfile::tempfile()?),
    };
    let system = if env.fast {
        env.command
            .filter(|command| command.starts_with("cargo "))
            .map(|command| {
                Box::new(match &attempt {
                    Some(record) => record.system.clone(),
                    None => env.system(test_dir, command),
                })
            })
    } else {
        None
    };
    if env.build_env.is_none() {
        cmd.envs(env.vars.iter().map(|(k, v)| (k, v)));
    }
    cmd.current_dir(test_dir)
        .env("AIGIT_TEST_JOBS", env.jobs.to_string())
        .env("AIGIT_TEST_COMMIT", env.commit)
        .env("AIGIT_TEST_BLOCK", env.block_name);
    if env.fast {
        cmd.env("CARGO_TARGET_DIR", state_dir.join("target"));
    }
    if env.clean {
        cmd.env("AIGIT_TEST_CLEAN", "1");
    } else {
        cmd.env_remove("AIGIT_TEST_CLEAN");
    }

    aigit_plugin_kit::test_env::isolate_test_env(&mut cmd);

    let environment = match env.build_env {
        // Captured earlier, so nothing of this process but what is set here.
        Some(base) => {
            let mut all = base.clone();
            all.extend(
                cmd.get_envs()
                    .filter_map(|(name, value)| Some((name.to_owned(), value?.to_owned()))),
            );
            all
        }
        None => launch::environment(&cmd),
    };
    let request = Request {
        source: if env.fast { "fast" } else { "trunk" },
        timeout: Some(Duration::from_secs(env.timeout_secs)),
        ..Request::default()
    };
    let started = Instant::now();
    let cpu_before = platform::children_cpu();
    let write = |run: &mut Command| {
        run.stdout(output.try_clone()?).stderr(output.try_clone()?);
        Ok(())
    };
    let end = request
        .run(&cmd, &environment, write, on_pgid)
        .map(|ended| ended.end);
    let is_not_run_code = |code: i32| matches!(code, 126 | 127);
    if let Some(record) = &mut attempt {
        let (state, code) = match &end {
            Ok(End::Exited {
                signal: Some(_), ..
            })
            | Ok(End::Interrupted(_)) => ("interrupted", None),
            Ok(End::Exited { code: 0, .. }) => ("pass", Some(0)),
            Ok(End::Exited { code, .. }) if is_not_run_code(*code) => ("not_run", Some(*code)),
            Ok(End::Exited { code, .. }) => ("fail", Some(*code)),
            Ok(End::Timeout) => ("timeout", None),
            Err(e) if e.is_code("exec") => ("not_run", None),
            Err(_) => ("unfinished", None),
        };
        record.finish(state_dir, &mut output, state, code)?;
    }
    let duration_ms = started.elapsed().as_millis() as u64;
    let (cpu_user_ms, cpu_sys_ms) = platform::cpu_delta(cpu_before, platform::children_cpu());
    let end = match end {
        Ok(end) => end,
        Err(e) if e.is_code("exec") => {
            return Ok(RunOutcome {
                attempt: attempt.map(Arc::new),
                system,
                passed: false,
                diagnostics: Vec::new(),
                built_targets: Vec::new(),
                timed_out: false,
                not_run: true,
                output_tail: e.message,
                test_cases: None,
                report_error: None,
                duration_ms,
                cpu_user_ms,
                cpu_sys_ms,
            });
        }
        Err(e) => return Err(e),
    };
    if let End::Interrupted(signal) = end {
        return Err(Error::new(
            "interrupted",
            format!("测试收到中断信号 {signal}"),
        ));
    }
    let killed = matches!(
        end,
        End::Exited {
            signal: Some(_),
            ..
        }
    );
    if env.invocation.is_some() && killed {
        return Err(Error::new("interrupted", "测试命令被信号终止"));
    }
    let code = match end {
        End::Exited { code, .. } => Some(code),
        _ => None,
    };
    let not_run = !killed && code.is_some_and(is_not_run_code);
    let (diagnostics, built_targets) =
        if env.diagnostics && !not_run && code.is_some_and(|code| code != 0) {
            output.rewind()?;
            let parsed = aigit_diagnostics_kit::cargo_output(std::io::BufReader::new(&output));
            (parsed.diagnostics.unwrap_or_default(), parsed.built_targets)
        } else {
            (Vec::new(), Vec::new())
        };
    if let Some(record) = &mut attempt
        && !diagnostics.is_empty()
        && record.diagnostics.status == "complete"
    {
        record.diagnostics.comparable = Some(diagnostics.clone());
        record.save(state_dir)?;
    }
    let tail = read_tail(output);
    let Some(code) = code else {
        let note = format!("测试命令超时（超过 {} 秒），已终止子进程", env.timeout_secs);
        let output_tail = if tail.is_empty() {
            note
        } else {
            format!("{tail}\n[{note}]")
        };
        return Ok(RunOutcome {
            attempt: attempt.map(Arc::new),
            system,
            passed: false,
            diagnostics,
            built_targets,
            timed_out: true,
            not_run: false,
            output_tail,
            test_cases: None,
            report_error: None,
            duration_ms,
            cpu_user_ms,
            cpu_sys_ms,
        });
    };
    Ok(RunOutcome {
        attempt: attempt.map(Arc::new),
        system,
        passed: code == 0,
        diagnostics,
        built_targets,
        timed_out: false,
        not_run,
        output_tail: tail,
        test_cases: None,
        report_error: None,
        duration_ms,
        cpu_user_ms,
        cpu_sys_ms,
    })
}

fn read_tail(mut file: File) -> String {
    let len = file.metadata().map(|m| m.len()).unwrap_or(0);
    let start = len.saturating_sub(TAIL_READ_BYTES);
    // try_clone shares the writer's file offset even for a short test log.
    if file.seek(SeekFrom::Start(start)).is_err() {
        return String::new();
    }
    let mut buf = Vec::new();
    if file.read_to_end(&mut buf).is_err() {
        return String::new();
    }
    let text = String::from_utf8_lossy(&buf);
    let mut shown = Vec::new();
    // Reading from the middle leaves half a line in front.
    for line in text.lines().skip(usize::from(start > 0)) {
        match cargo_message(line) {
            Some(rendered) => shown.extend(rendered.lines().map(str::to_owned)),
            None => shown.push(line.to_owned()),
        }
    }
    let joined = shown[shown.len().saturating_sub(TAIL_LINES)..].join("\n");
    let skip = joined.chars().count().saturating_sub(TAIL_MAX_CHARS);
    joined
        .chars()
        .skip(skip)
        .collect::<String>()
        .trim_end()
        .to_string()
}

/// People and agents read the tail, so a Cargo JSON line is replaced by the
/// compiler's own text for an error and by nothing for any other record.
/// `None` means the line is ordinary output.
fn cargo_message(line: &str) -> Option<String> {
    let item: Value = serde_json::from_str(line).ok()?;
    item["reason"].as_str()?;
    let body = &item["message"];
    Some(match body["level"].as_str() {
        Some("error") => body["rendered"].as_str().unwrap_or_default().to_owned(),
        _ => String::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn tail(text: &str) -> String {
        let mut file = tempfile::tempfile().unwrap();
        std::io::Write::write_all(&mut file, text.as_bytes()).unwrap();
        read_tail(file)
    }

    #[test]
    fn cargo_json_is_shown_as_the_compiler_text() {
        let error = json!({"reason":"compiler-message","message":{
            "level":"error","rendered":"error[E0425]: cannot find value\n --> a.rs:1\n",
            "code":{"code":"E0425","explanation":"Erroneous code examples"}}});
        let warning = json!({"reason":"compiler-message","message":{
            "level":"warning","rendered":"warning: unused\n"}});
        let log = format!(
            "    Checking a\n{}\n{warning}\n{error}\nerror: could not compile `a`\n{}\n",
            json!({"reason":"compiler-artifact","target":{"name":"c"}}),
            json!({"reason":"build-finished","success":false}),
        );
        assert_eq!(
            tail(&log),
            "    Checking a\nerror[E0425]: cannot find value\n --> a.rs:1\nerror: could not compile `a`"
        );
    }

    #[test]
    fn other_output_is_kept_and_half_a_line_is_dropped() {
        assert_eq!(
            tail("{\"level\":\"error\"}\n{ x\n"),
            "{\"level\":\"error\"}\n{ x"
        );
        let long = format!("{{\"reason\":\"{}\"}}\nlast\n", "x".repeat(70_000));
        assert_eq!(tail(&long), "last");
    }
}
