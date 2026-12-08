//! Running `aigit` and `git`. The core talks to aigit only through its
//! commands and their JSON output; it never links the kernel.

use serde_json::Value;
use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Main, as a ref every work directory of the repository sees.
pub const MAIN_REF: &str = "refs/aigit/main";

/// aigit commands run in one work directory.
#[derive(Clone, Debug)]
pub struct Aigit {
    exe: OsString,
    dir: PathBuf,
    agent: Option<String>,
}

impl Aigit {
    /// The aigit program: `AIGIT_EXE` when aigit started us, else `aigit`
    /// on PATH.
    pub fn new(dir: &Path) -> Aigit {
        let exe = std::env::var_os("AIGIT_EXE").filter(|exe| !exe.is_empty());
        Aigit {
            exe: exe.unwrap_or_else(|| OsString::from("aigit")),
            dir: dir.to_path_buf(),
            agent: None,
        }
    }

    /// Set `AIGIT_AGENT` (`<host>/<session>`) passed to `aigit` when recording versions.
    pub fn set_agent(&mut self, agent: Option<String>) {
        self.agent = agent;
    }

    /// `aigit -C <dir> <args…>`, answering in JSON. `Err` carries aigit's
    /// error code and message (or why it could not run).
    fn run(
        &self,
        args: &[&str],
        paths: &[PathBuf],
        input: Option<&Value>,
    ) -> Result<Value, String> {
        let mut cmd = Command::new(&self.exe);
        cmd.arg("-C").arg(&self.dir).args(args);
        if let Some(agent) = &self.agent {
            cmd.env("AIGIT_AGENT", agent);
        }
        for path in paths {
            cmd.arg("--path").arg(path);
        }
        if input.is_none() {
            cmd.arg("--json");
        }
        cmd.stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
        let mut child = cmd.spawn().map_err(|e| format!("没能运行 aigit：{e}"))?;
        if let (Some(input), Some(mut stdin)) = (input, child.stdin.take()) {
            let _ = stdin.write_all(input.to_string().as_bytes());
        }
        let out = child
            .wait_with_output()
            .map_err(|e| format!("aigit 没有正常结束：{e}"))?;
        let text = String::from_utf8_lossy(&out.stdout);
        let value: Value = serde_json::from_str(text.trim()).map_err(|_| {
            let err = String::from_utf8_lossy(&out.stderr);
            format!("aigit 的输出不是 JSON：{}", err.trim())
        })?;
        if value["ok"] == Value::Bool(true) {
            return Ok(value);
        }
        let code = value["error"].as_str().unwrap_or("error");
        Err(format!(
            "{code}: {}",
            value["message"].as_str().unwrap_or("")
        ))
    }

    /// `aigit -C <dir> <args…> --json`.
    pub fn json(&self, args: &[&str]) -> Result<Value, String> {
        self.run(args, &[], None)
    }

    /// `aigit request`: one kernel operation as JSON.
    pub fn request(&self, req: &Value) -> Result<Value, String> {
        self.run(&["request"], &[], Some(req))
    }

    /// Record the directory's current version. `paths` empty: a full scan.
    pub fn publish(&self, paths: &[PathBuf]) -> Result<Value, String> {
        self.run(&["publish"], paths, None)
    }

    pub fn status(&self) -> Result<Value, String> {
        self.json(&["status", "--no-plugins"])
    }
}

/// `git -C <dir> <args…>`; the standard output, trimmed at the end.
pub fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    let out = git_output(dir, args)?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim_end().to_string())
}

/// The same, for commands whose exit code 1 says something (`merge-tree`
/// found conflicts): the exit code and the standard output.
pub fn git_code(dir: &Path, args: &[&str]) -> Result<(i32, String), String> {
    let out = git_output(dir, args)?;
    match out.status.code() {
        Some(code @ (0 | 1)) => {
            let text = String::from_utf8_lossy(&out.stdout).trim_end().to_string();
            Ok((code, text))
        }
        _ => Err(String::from_utf8_lossy(&out.stderr).trim().to_string()),
    }
}

fn git_output(dir: &Path, args: &[&str]) -> Result<std::process::Output, String> {
    Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| format!("没能运行 git：{e}"))
}

/// Seconds since the epoch.
pub fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}
