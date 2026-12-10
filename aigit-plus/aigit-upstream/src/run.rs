//! 跑 aigit 和 git：在一个目录里、带上一些环境变量（测试用来关掉后台的处理程序）。

use crate::Result;
use aigit_plugin_kit::git::{self, Out};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;

/// 在某个目录里跑 aigit 和 git。
#[derive(Debug, Clone)]
pub struct Runner {
    pub cwd: PathBuf,
    pub envs: Vec<(String, String)>,
    /// 要跑的 aigit；`None` 是 `AIGIT_EXE` 或 PATH 上的那个。
    pub exe: Option<std::ffi::OsString>,
}

impl Runner {
    /// 同样的设置，换一个目录。
    pub fn at(&self, cwd: &Path) -> Self {
        Self {
            cwd: cwd.to_path_buf(),
            ..self.clone()
        }
    }

    pub fn new(cwd: &Path) -> Self {
        Self {
            cwd: cwd.to_path_buf(),
            envs: vec![],
            exe: None,
        }
    }

    fn with_envs(&self, mut cmd: Command) -> Command {
        for (k, v) in &self.envs {
            cmd.env(k, v);
        }
        cmd
    }

    /// 构造运行 aigit 的 `Command`（走 kit：清仓库定位变量，保留 `AIGIT_HOOK`）。
    pub fn aigit_command(&self, args: &[&str]) -> Command {
        let mut cmd = aigit_plugin_kit::aigit::command_with(&self.cwd, self.exe.as_deref());
        cmd.args(args);
        self.with_envs(cmd)
    }

    /// 一条 aigit，`input` 写进标准输入。启动失败时按 `"aigit"` 错误码报告实际程序名。
    pub fn aigit_out(&self, args: &[&str], input: Option<&[u8]>) -> Result<Out> {
        let mut cmd = self.aigit_command(args);
        aigit_plugin_kit::aigit::output_result(&mut cmd, input)
    }

    /// 一条 aigit 的 JSON 回答。没能运行或者答的不是 JSON 时，自己写一个出错的回答。
    pub fn aigit(&self, args: &[&str]) -> Value {
        match self.aigit_out(args, None) {
            Ok(out) => parse(&out),
            Err(e) => e.to_json(),
        }
    }

    /// `aigit request`：把请求原样交给中心。
    pub fn request(&self, req: &Value) -> Value {
        match self.aigit_out(&["request"], Some(req.to_string().as_bytes())) {
            Ok(out) => parse(&out),
            Err(e) => e.to_json(),
        }
    }

    /// 构造运行 git 的 `Command`（带附加环境变量）。
    pub fn git_command(&self, args: &[&str]) -> Command {
        let mut cmd = git::command(&self.cwd);
        cmd.args(args);
        self.with_envs(cmd)
    }

    /// 一条 git。
    pub fn git(&self, args: &[&str]) -> Result<Out> {
        let mut cmd = self.git_command(args);
        git::output(&mut cmd, None)
    }

    /// 一条 git，失败算出错，输出去掉末尾空白。
    pub fn git_ok(&self, args: &[&str]) -> Result<String> {
        Ok(self
            .git(args)?
            .checked(|| format!("git {}", args.join(" ")))?
            .text())
    }

    /// 认得出就给提交号。
    pub fn rev(&self, name: &str) -> Result<Option<String>> {
        let spec = format!("{name}^{{commit}}");
        let out = self.git(&["rev-parse", "--verify", "--quiet", &spec])?;
        Ok((out.code == 0)
            .then(|| out.text())
            .filter(|s| !s.is_empty()))
    }

    /// 一次 `git cat-file --batch-check` 批量查询多个对象是否为仓库里存在的提交，
    /// 返回与 `specs` 一一对应的完整提交号（不存在或非提交为 `None`）。
    pub fn existing_commits(&self, specs: &[String]) -> Result<Vec<Option<String>>> {
        if specs.is_empty() {
            return Ok(vec![]);
        }
        let mut results = vec![None; specs.len()];
        let mut query_indices = Vec::with_capacity(specs.len());
        let mut input = Vec::new();
        for (idx, spec) in specs.iter().enumerate() {
            if spec.is_empty() || spec.contains(['\n', '\r', '\0']) {
                continue;
            }
            query_indices.push(idx);
            input.extend_from_slice(spec.as_bytes());
            input.extend_from_slice(b"^{commit}\n");
        }
        if query_indices.is_empty() {
            return Ok(results);
        }
        let mut cmd = self.git_command(&["cat-file", "--batch-check"]);
        let out =
            git::output(&mut cmd, Some(&input))?.checked(|| "git cat-file --batch-check".into())?;
        let text = String::from_utf8_lossy(&out.stdout);
        let lines: Vec<&str> = text.lines().collect();
        if lines.len() != query_indices.len() {
            return crate::err(
                "git",
                format!(
                    "git cat-file --batch-check 输出行数不符（期望 {}，得到 {}）",
                    query_indices.len(),
                    lines.len()
                ),
            );
        }
        for (idx, line) in query_indices.into_iter().zip(lines) {
            if line.ends_with(" missing") || line.ends_with(" ambiguous") {
                continue;
            }
            let mut parts = line.split_whitespace();
            if let (Some(oid), Some("commit"), Some(_size)) =
                (parts.next(), parts.next(), parts.next())
            {
                results[idx] = Some(oid.to_string());
            }
        }
        Ok(results)
    }

    /// `a` 在不在 `b` 的历史里（`a` 是 `b` 也算）。
    pub fn is_ancestor(&self, a: &str, b: &str) -> Result<bool> {
        let out = self.git(&["merge-base", "--is-ancestor", a, b])?;
        match out.code {
            0 => Ok(true),
            1 => Ok(false),
            _ => crate::err("git", format!("git merge-base 失败：{}", out.stderr.trim())),
        }
    }
}

/// aigit 的输出读成 JSON；读不出来时说出它的标准错误。
fn parse(out: &Out) -> Value {
    match serde_json::from_slice::<Value>(&out.stdout) {
        Ok(v) if v.is_object() => v,
        _ => json!({
            "ok": false, "error": "aigit",
            "message": format!("aigit 没有给出 JSON（退出码 {}）：{}", out.code, out.stderr.trim()),
            "data": null,
        }),
    }
}
