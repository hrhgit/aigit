//! 只调用 github.com 的 API，认证交给当前用户的 gh 配置。HTTP 状态和 JSON 分开处理。
use aigit_plugin_kit::{Error, Result, aigit, err};
use serde_json::Value;
use std::process::Command;

fn command(method: &str, path: &str) -> Command {
    let mut gh = Command::new("gh");
    gh.args(["api", "--hostname", "github.com", "--method", method, path])
        .env("GH_PROMPT_DISABLED", "1");
    gh
}

fn failure(path: &str, code: &str, stderr: &[u8]) -> Error {
    Error::new(
        "github",
        format!(
            "GitHub API {path}（{code}）：{}",
            String::from_utf8_lossy(stderr).trim()
        ),
    )
}

pub fn one(method: &str, path: &str, body: Option<&Value>) -> Result<Option<Value>> {
    let mut cmd = command(method, path);
    cmd.arg("--include");
    let bytes = body.map(serde_json::to_vec).transpose()?;
    if bytes.is_some() {
        cmd.args(["--input", "-"]);
    }
    let out = aigit::output(&mut cmd, bytes.as_deref())
        .ok_or_else(|| Error::new("github", "无法运行 gh，请先安装 GitHub CLI 并登录"))?;
    let response = String::from_utf8_lossy(&out.stdout);
    let status = response
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .unwrap_or("unknown");
    if status == "404" && method == "GET" {
        return Ok(None);
    }
    if !out.status.success() || !status.starts_with('2') {
        return Err(failure(path, status, &out.stderr));
    }
    let Some((_, data)) = response
        .split_once("\r\n\r\n")
        .or_else(|| response.split_once("\n\n"))
    else {
        return err("github", format!("GitHub API {path} 缺少响应头"));
    };
    Ok(Some(serde_json::from_str(data)?))
}

pub fn get(path: &str) -> Result<Value> {
    one("GET", path, None)?.ok_or_else(|| {
        Error::new(
            "github",
            format!("GitHub API {path} 返回 404，请核对仓库名和访问权限"),
        )
    })
}

pub fn pages(path: &str) -> Result<Vec<Value>> {
    let out = command("GET", path)
        .args(["--paginate", "--slurp"])
        .output()?;
    if !out.status.success() {
        return Err(failure(path, "GET", &out.stderr));
    }
    Ok(serde_json::from_slice(&out.stdout)?)
}
