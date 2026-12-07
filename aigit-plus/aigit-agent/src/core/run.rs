//! Running `aigit` and `git`. The core talks to aigit only through its
//! commands and their JSON output; it never links the kernel.

use serde_json::Value;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// The aigit program: `AIGIT_EXE` when aigit started us, else `aigit` on PATH.
pub fn aigit_exe() -> OsString {
    std::env::var_os("AIGIT_EXE")
        .filter(|exe| !exe.is_empty())
        .unwrap_or_else(|| OsString::from("aigit"))
}

/// aigit commands run in one work directory.
#[derive(Clone, Debug)]
pub struct Aigit {
    exe: OsString,
    dir: PathBuf,
}

impl Aigit {
    pub fn new(dir: &Path) -> Aigit {
        Aigit {
            exe: aigit_exe(),
            dir: dir.to_path_buf(),
        }
    }

    /// `aigit -C <dir> <args…> --json`. `Err` carries aigit's error code and
    /// message (or why it could not run).
    pub fn json(&self, args: &[&str]) -> Result<Value, String> {
        let mut cmd = Command::new(&self.exe);
        cmd.arg("-C").arg(&self.dir).args(args).arg("--json");
        answer(cmd, None)
    }

    /// `aigit request`: one kernel operation as JSON.
    pub fn request(&self, req: &Value) -> Result<Value, String> {
        let mut cmd = Command::new(&self.exe);
        cmd.arg("-C").arg(&self.dir).arg("request");
        answer(cmd, Some(req.to_string()))
    }

    /// Record the directory's current version. `paths` empty: a full scan.
    pub fn publish(&self, paths: &[PathBuf]) -> Result<Value, String> {
        let mut cmd = Command::new(&self.exe);
        cmd.arg("-C").arg(&self.dir).arg("publish");
        for path in paths {
            cmd.arg("--path").arg(path);
        }
        cmd.arg("--json");
        answer(cmd, None)
    }

    pub fn status(&self) -> Result<Value, String> {
        self.json(&["status"])
    }
}

fn answer(mut cmd: Command, input: Option<String>) -> Result<Value, String> {
    cmd.stdin(if input.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    })
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| format!("没能运行 aigit：{e}"))?;
    if let Some(text) = input
        && let Some(mut stdin) = child.stdin.take()
    {
        use std::io::Write;
        let _ = stdin.write_all(text.as_bytes());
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
        Ok(value)
    } else {
        Err(format!(
            "{}: {}",
            value["error"].as_str().unwrap_or("error"),
            value["message"].as_str().unwrap_or("")
        ))
    }
}

/// `git -C <dir> <args…>`; the trimmed standard output.
pub fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| format!("没能运行 git：{e}"))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim_end().to_string())
}

/// Lines of `git` output, empty lines dropped.
pub fn git_lines(dir: &Path, args: &[&str]) -> Result<Vec<String>, String> {
    Ok(git(dir, args)?
        .lines()
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect())
}

/// Seconds since the epoch.
pub fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// A string field of a JSON value, when it is one.
pub fn text(value: &Value) -> Option<String> {
    value.as_str().map(str::to_string)
}
