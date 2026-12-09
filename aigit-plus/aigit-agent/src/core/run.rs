//! Running `aigit` and `git`. The core talks to aigit only through its
//! commands and their JSON output; it never links the kernel.

pub use aigit_plugin_kit::git::MAIN_REF;
use serde_json::Value;
use std::path::{Path, PathBuf};

/// Structured error returned by `aigit --json` or `aigit request` (or why
/// `aigit` could not be invoked / parsed). Carries `code` directly so callers
/// never parse `"code: message"` strings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AigitError {
    pub code: String,
    pub message: String,
}

impl AigitError {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
        }
    }

    pub fn is_code(&self, code: &str) -> bool {
        self.code == code
    }
}

impl std::fmt::Display for AigitError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.message.is_empty() {
            f.write_str(&self.code)
        } else if self.code.is_empty() {
            f.write_str(&self.message)
        } else {
            write!(f, "{}: {}", self.code, self.message)
        }
    }
}

/// aigit commands run in one work directory.
#[derive(Clone, Debug)]
pub struct Aigit {
    dir: PathBuf,
    agent: Option<String>,
}

impl Aigit {
    /// The aigit program: `AIGIT_EXE` when aigit started us, else `aigit`
    /// on PATH.
    pub fn new(dir: &Path) -> Aigit {
        Aigit {
            dir: dir.to_path_buf(),
            agent: None,
        }
    }

    /// Set `AIGIT_AGENT` (`<host>/<session>`) passed to `aigit` when recording versions.
    pub fn set_agent(&mut self, agent: Option<String>) {
        self.agent = agent;
    }

    /// `aigit <args…>` in `self.dir`, answering in JSON. `Err` carries aigit's
    /// structured error `code` and `message` (or why it could not run).
    fn run(
        &self,
        args: &[&str],
        paths: &[PathBuf],
        input: Option<&Value>,
    ) -> Result<Value, AigitError> {
        let mut cmd = aigit_plugin_kit::aigit::command(&self.dir);
        cmd.args(args);
        if let Some(agent) = &self.agent {
            cmd.env("AIGIT_AGENT", agent);
        }
        for path in paths {
            cmd.arg("--path").arg(path);
        }
        if input.is_none() {
            cmd.arg("--json");
        }
        let body = input.map(Value::to_string);
        let out = aigit_plugin_kit::aigit::output(&mut cmd, body.as_deref().map(str::as_bytes))
            .ok_or_else(|| AigitError::new("spawn", "没能运行 aigit"))?;
        let text = String::from_utf8_lossy(&out.stdout);
        let value: Value = serde_json::from_str(text.trim()).map_err(|_| {
            let err = String::from_utf8_lossy(&out.stderr);
            AigitError::new("protocol", format!("aigit 的输出不是 JSON：{}", err.trim()))
        })?;
        if value["ok"] == Value::Bool(true) {
            return Ok(value);
        }
        let code = value["error"].as_str().unwrap_or("error");
        let message = value["message"].as_str().unwrap_or("");
        Err(AigitError::new(code, message))
    }

    /// `aigit <args…> --json`.
    pub fn json(&self, args: &[&str]) -> Result<Value, AigitError> {
        self.run(args, &[], None)
    }

    /// `aigit request`: one kernel operation as JSON.
    pub fn request(&self, req: &Value) -> Result<Value, AigitError> {
        self.run(&["request"], &[], Some(req))
    }

    /// Record the directory's current version. `paths` empty: a full scan.
    pub fn publish(&self, paths: &[PathBuf]) -> Result<Value, AigitError> {
        self.run(&["publish"], paths, None)
    }

    pub fn status(&self) -> Result<Value, AigitError> {
        self.json(&["status", "--no-plugins"])
    }

    /// Wait in one `aigit queue wait` process for a landing entry to finish (M-22).
    pub fn queue_wait(
        &self,
        entry: i64,
        timeout: u64,
        settled: bool,
    ) -> Result<(i32, Value), String> {
        aigit_plugin_kit::center::queue_wait(&self.dir, entry, timeout, settled)
            .map_err(|e| e.message)
    }
}

/// `git` in `dir`; the standard output, trimmed at the end.
pub fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    let mut cmd = aigit_plugin_kit::git::command(dir);
    cmd.args(args);
    let out = aigit_plugin_kit::git::output(&mut cmd, None).map_err(|e| e.message)?;
    if out.code != 0 {
        return Err(out.stderr.trim().to_string());
    }
    Ok(out.text())
}

/// The same, for commands whose exit code 1 says something (`merge-tree`
/// found conflicts): the exit code and the standard output.
pub fn git_code(dir: &Path, args: &[&str]) -> Result<(i32, String), String> {
    let mut cmd = aigit_plugin_kit::git::command(dir);
    cmd.args(args);
    let out = aigit_plugin_kit::git::output(&mut cmd, None).map_err(|e| e.message)?;
    match out.code {
        code @ (0 | 1) => Ok((code, out.text())),
        _ => Err(out.stderr.trim().to_string()),
    }
}

/// Seconds since the epoch.
pub fn now() -> u64 {
    u64::try_from(aigit_plugin_kit::now()).unwrap_or(0)
}
