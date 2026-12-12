//! `aigit-multi`：多机同步插件（aigit-pro 系列）。
//!
//! 只通过普通的 git 远端搬提交与引用，对本机中心只发内核请求，不依赖内核代码。

pub mod alarms;
pub mod branch_check;
pub mod config;
pub mod control;
pub mod daemon;
mod daemon_support;
pub mod events;
pub mod forget;
pub mod identity;
pub mod install;
mod install_report;
pub mod landed;
pub mod manifest;
pub mod own;
pub mod peer_sync;
pub mod recent_yields;
pub mod refs;
pub mod remote;
mod remote_fault;
pub mod remote_parse;
pub mod round;
mod round_fetch;
mod round_outcome;
pub mod round_push;
pub mod state;
pub mod status;
mod status_render;
pub mod sweep;
pub mod theirs;
pub mod theirs_receive;
pub mod trunk;
pub mod trunk_segment;
pub mod uninstall;
pub mod yield_msg;

pub use aigit_plugin_kit::aigit::Point;
use aigit_plugin_kit::center::{self, CHANGES_BATCH_SIZE, Refused, Stream, StreamBreak};
use aigit_plugin_kit::fsutil::{self, FileLock};
use aigit_plugin_kit::git::{Git, normalize_repo_path};
use aigit_plugin_kit::platform;
pub use aigit_plugin_kit::{Error, Result, err, now, short_id};
use serde_json::{Value, json};
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// 本插件在 aigit 里的名字。
pub const NAME: &str = "multi";

/// 当前程序版本串（与 `aigit-multi --version` 输出一致）。
pub fn current_version() -> String {
    aigit_plugin_kit::version::Info::current(env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION"))
        .text()
}

/// 现状单格式号。
pub const MANIFEST_FORMAT: u32 = 1;

/// `round.lock` 的最长等待时间（秒）。
pub const ROUND_LOCK_WAIT_SECS: u64 = 30;

/// `install` / `uninstall` 登记的钩子点清单。
pub const REGISTER_POINTS: &[Point] = &[Point::OnEvent, Point::Status];

/// 订阅的本机内核事件种类（见 `docs/plugins/kernel-interface/events.md`）。
pub const SUBSCRIBED_EVENTS: &[&str] = &[
    "opened",
    "version",
    "closed",
    "landed",
    "reverted",
    "main_advanced",
];

/// 一个改动归哪台机器：全包唯一一处归属判定，只看中心返回的 `dir.machine`
/// （`dir` 为 `null`、缺少 `machine`、空串或等于本机机器号都归本机；别的号归那台机器）。
/// 从不查看提交上的 `Aigit-Machine`。
pub fn change_owner<'a>(ch: &'a Value, self_machine: &'a str) -> &'a str {
    match ch["dir"]["machine"].as_str() {
        None | Some("") => self_machine,
        Some(m) => m,
    }
}

/// 判断中心返回的改动是否归本机。
pub fn is_own_change(ch: &Value, self_machine: &str) -> bool {
    change_owner(ch, self_machine) == self_machine
}

/// 拿 `round.lock`（最多等 30 秒，拿不到显式报 `busy`）。
pub fn acquire_round_lock(repo: &Repo) -> Result<FileLock> {
    let wait = Duration::from_secs(ROUND_LOCK_WAIT_SECS);
    match fsutil::try_lock_exclusive_checked_within(&repo.round_lock_path(), wait)? {
        Some(lock) => Ok(lock),
        None => err(
            "busy",
            format!("等待正在进行的多机操作释放锁超过 {ROUND_LOCK_WAIT_SECS} 秒，请稍后重试"),
        ),
    }
}

/// 仓库以及插件自己的目录 `<git 公共目录>/aigit/multi`。
#[derive(Debug, Clone)]
pub struct Repo {
    git: Git,
    pub state_dir: PathBuf,
}

impl Deref for Repo {
    type Target = Git;

    fn deref(&self) -> &Git {
        &self.git
    }
}

impl Repo {
    /// 从 `start` 往上找仓库（免子进程快路径优先）。
    pub fn discover(start: &Path) -> Result<Self> {
        let git = Git::discover(start, false)?;
        let state_dir = git.data_dir.join(NAME);
        Ok(Self { git, state_dir })
    }

    pub fn daemon_lock_path(&self) -> PathBuf {
        self.state_dir.join("daemon.lock")
    }

    pub fn round_lock_path(&self) -> PathBuf {
        self.state_dir.join("round.lock")
    }

    pub fn state_path(&self) -> PathBuf {
        self.state_dir.join("state.json")
    }

    pub fn daemon_log_path(&self) -> PathBuf {
        self.state_dir.join("daemon.log")
    }

    /// 仓库位置标识 `<主机名>:<仓库路径>`（同仓库所有工作目录算出来一致）。
    pub fn site(&self) -> String {
        let host = platform::hostname().unwrap_or_else(|| "unknown".to_string());
        let repo_root = if self.common_dir.file_name().is_some_and(|n| n == ".git") {
            self.common_dir
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| self.common_dir.clone())
        } else {
            self.common_dir.clone()
        };
        let norm = normalize_repo_path(repo_root);
        format!("{host}:{}", norm.to_string_lossy())
    }

    /// 列出以 `prefix` 开头的所有本地引用 `(完整引用名, 对象号)`。
    pub fn list_refs(&self, prefix: &str) -> Result<std::collections::BTreeMap<String, String>> {
        let out = self.run(&["for-each-ref", "--format=%(refname)\t%(objectname)", prefix])?;
        if out.code != 0 {
            return err(
                "git",
                format!("列本地引用 {prefix} 失败：{}", out.stderr.trim()),
            );
        }
        let mut map = std::collections::BTreeMap::new();
        for line in out.text().lines() {
            if let Some((name, oid)) = line.split_once('\t')
                && !name.is_empty()
                && !oid.is_empty()
            {
                map.insert(name.to_string(), oid.to_string());
            }
        }
        Ok(map)
    }

    /// 读一个本地引用指向的对象号：退出码 1 是不存在（`Ok(None)`），其它非 0 是错。
    pub fn read_ref(&self, refname: &str) -> Result<Option<String>> {
        let out = self.run(&["rev-parse", "--verify", "--quiet", refname])?;
        match out.code {
            0 => {
                let text = out.text();
                if text.is_empty() {
                    err("git", format!("读引用 {refname} 返回空输出"))
                } else {
                    Ok(Some(text))
                }
            }
            1 => Ok(None),
            _ => err(
                "git",
                format!("读引用 {refname} 失败：{}", out.stderr.trim()),
            ),
        }
    }

    /// 写本地引用到指定对象号。
    pub fn update_ref(&self, refname: &str, oid: &str) -> Result<()> {
        self.checked(&["update-ref", refname, oid])?;
        Ok(())
    }

    /// 删除本地引用：`git update-ref -d` 对不存在引用返回 0；任何非 0（含锁冲突）都是错。
    pub fn delete_ref(&self, refname: &str) -> Result<()> {
        let out = self.run(&["update-ref", "-d", refname])?;
        if out.code != 0 {
            return err(
                "git",
                format!("删引用 {refname} 失败：{}", out.stderr.trim()),
            );
        }
        Ok(())
    }

    /// 判断 `ancestor` 是否是 `descendant` 的祖先：退出码 0 是，1 否，其它（含 128）是错。
    pub fn is_ancestor(&self, ancestor: &str, descendant: &str) -> Result<bool> {
        if ancestor == descendant {
            return Ok(true);
        }
        let out = self.run(&["merge-base", "--is-ancestor", ancestor, descendant])?;
        match out.code {
            0 => Ok(true),
            1 => Ok(false),
            _ => err(
                "git",
                format!("git merge-base --is-ancestor 失败：{}", out.stderr.trim()),
            ),
        }
    }

    /// 返回两个提交的共同祖先；退出码 0 返回 `Some(sha)`，1 无共同历史返回 `None`，其它是错。
    pub fn merge_base(&self, a: &str, b: &str) -> Result<Option<String>> {
        let out = self.run(&["merge-base", a, b])?;
        match out.code {
            0 => {
                let sha = out.text();
                if sha.is_empty() {
                    err("git", "git merge-base 返回空输出")
                } else {
                    Ok(Some(sha))
                }
            }
            1 => Ok(None),
            _ => err("git", format!("git merge-base 失败：{}", out.stderr.trim())),
        }
    }

    /// 判断两个提交是否有共同祖先：退出码 0 有，1 无共同历史，其它是错。
    pub fn merge_base_exists(&self, a: &str, b: &str) -> Result<bool> {
        Ok(self.merge_base(a, b)?.is_some())
    }

    /// 读一个提交对象的树号。
    pub fn tree_of(&self, commit: &str) -> Result<String> {
        let spec = format!("{commit}^{{tree}}");
        self.ok(&["rev-parse", "--verify", &spec])
    }

    /// 按内核约定解析本机提交身份 `(name, email)`（`aigit.name`/`user.name`、`aigit.email`/`user.email`）。
    pub fn local_ident(&self) -> Result<(String, String)> {
        let pairs = self.config_regexp_opt(r"^(aigit|user)\.(name|email)$")?;
        let mut aigit_name: Option<String> = None;
        let mut user_name: Option<String> = None;
        let mut aigit_email: Option<String> = None;
        let mut user_email: Option<String> = None;
        for (k, v) in pairs {
            let val = v
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty() && !s.contains(['\n', '\r', '\0']))
                .map(str::to_string);
            match k.as_str() {
                "aigit.name" => aigit_name = val,
                "user.name" => user_name = val,
                "aigit.email" => aigit_email = val,
                "user.email" => user_email = val,
                _ => {}
            }
        }
        let name = aigit_name
            .or(user_name)
            .or_else(|| {
                std::env::var("USER")
                    .or_else(|_| std::env::var("USERNAME"))
                    .ok()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty() && !s.contains(['\n', '\r', '\0']))
            })
            .unwrap_or_else(|| "aigit".to_string());
        let email = aigit_email
            .or(user_email)
            .unwrap_or_else(|| format!("{name}@aigit.local"));
        Ok((name, email))
    }

    /// 检查本地对象库里有没有这个提交对象（经 `cat-file --batch-check`，不把仓库错误折成 false）。
    pub fn has_commit(&self, oid: &str) -> Result<bool> {
        Ok(self.missing_commits(&[oid.to_string()])?.is_empty())
    }

    /// 批量检查本地有没有这些提交对象，返回缺失的那一部分。
    pub fn missing_commits(&self, oids: &[String]) -> Result<Vec<String>> {
        if oids.is_empty() {
            return Ok(Vec::new());
        }
        let mut input = String::new();
        for oid in oids {
            input.push_str(oid);
            input.push('\n');
        }
        let out = self.run_input(
            &["cat-file", "--batch-check=%(objecttype)"],
            Some(input.as_bytes()),
        )?;
        if out.code != 0 {
            return err(
                "git",
                format!("git cat-file --batch-check 失败：{}", out.stderr.trim()),
            );
        }
        let mut missing = Vec::new();
        let text = out.text();
        let lines: Vec<&str> = text.lines().collect();
        for (idx, oid) in oids.iter().enumerate() {
            let line = lines.get(idx).copied().unwrap_or("");
            if line.trim() != "commit" {
                missing.push(oid.clone());
            }
        }
        Ok(missing)
    }

    /// 读取提交的父提交列表（直接读提交头，哪怕父提交对象不在本机库里也能拿到 SHA）。
    pub fn commit_parents(&self, oid: &str) -> Result<Vec<String>> {
        let out = self.run(&["cat-file", "commit", oid])?;
        if out.code != 0 {
            return err("git", format!("读提交 {oid} 失败：{}", out.stderr.trim()));
        }
        let text = String::from_utf8_lossy(&out.stdout);
        let mut parents = Vec::new();
        for line in text.lines() {
            if line.is_empty() {
                break;
            }
            if let Some(p) = line.strip_prefix("parent ") {
                parents.push(p.trim().to_string());
            }
        }
        Ok(parents)
    }

    /// 提交者时间戳（Unix 秒）。
    pub fn commit_time(&self, oid: &str) -> Result<i64> {
        let out = self.ok(&["show", "-s", "--format=%ct", oid])?;
        out.trim()
            .parse::<i64>()
            .map_err(|_| Error::new("git", format!("无法解析提交 {oid} 的时间：{out}")))
    }
}

/// 解析后的 `op: "main"` 回答。
#[derive(Debug, Clone)]
pub struct MainInfo {
    pub main: String,
    pub branch: String,
    pub machine: String,
    pub merge_rules: String,
    pub last_event: i64,
    pub wanted: i64,
}

/// 复用同一条 `aigit request --stream` 和本机中心来往；断流时按 kit 幂等规则自动重开一次。
pub struct CenterConn {
    cwd: PathBuf,
    no_runner: bool,
    stream: Option<Stream>,
}

impl CenterConn {
    pub fn new(cwd: &Path) -> Self {
        Self {
            cwd: cwd.to_path_buf(),
            no_runner: false,
            stream: None,
        }
    }

    /// 构造不触发后台 runner / 事件投递的只读查询连接（设置 `AIGIT_NO_RUNNER=1`），
    /// 供常驻循环等待期间轮询 `main` 而不让长驻 `aigit request --stream` 派生未回收子进程。
    pub fn new_no_runner(cwd: &Path) -> Self {
        Self {
            cwd: cwd.to_path_buf(),
            no_runner: true,
            stream: None,
        }
    }

    /// 显式关闭底层流并回收 `aigit request --stream` 子进程。
    pub fn close(&mut self) {
        self.stream = None;
    }

    fn open_stream(&self) -> Result<Stream> {
        if self.no_runner {
            Stream::open_with(
                &self.cwd,
                None,
                &[("AIGIT_NO_RUNNER", std::ffi::OsStr::new("1"))],
            )
        } else {
            Stream::open(&self.cwd)
        }
    }

    /// 发一个请求，保留中心业务拒绝（`Refused`）。
    pub fn answer(&mut self, req: &Value) -> Result<std::result::Result<Value, Refused>> {
        for attempt in 0..2 {
            if self.stream.is_none() {
                self.stream = Some(self.open_stream()?);
            }
            let raw = self.stream.as_mut().expect("opened").raw_ask(req);
            match raw {
                Ok(said) => {
                    if said["ok"] == Value::Bool(false) && said["error"].is_string() {
                        return Ok(Err(Refused {
                            code: said["error"].as_str().unwrap_or("").to_string(),
                            message: said["message"].as_str().unwrap_or("").to_string(),
                            data: said["data"].clone(),
                        }));
                    }
                    return center::checked(said, "aigit request --stream", &[]).map(Ok);
                }
                Err(StreamBreak::BeforeSend(why)) => {
                    self.stream = None;
                    if attempt == 1 {
                        return err("aigit", why);
                    }
                }
                Err(StreamBreak::AfterSend(why)) => {
                    self.stream = None;
                    if attempt == 0 && center::can_retry_after_send(req) {
                        continue;
                    }
                    return err("aigit", why);
                }
            }
        }
        err("aigit", "aigit request --stream 重开后仍中断")
    }

    /// 发一个请求，中心拒绝折成 `Error`。
    pub fn ask(&mut self, req: &Value) -> Result<Value> {
        match self.answer(req)? {
            Ok(v) => Ok(v),
            Err(r) => {
                let code = if r.code.is_empty() {
                    "aigit".to_string()
                } else {
                    r.code
                };
                Err(Error::new(code, r.message))
            }
        }
    }

    /// 发 `op: "main"` 并解析出结构化摘要。
    pub fn main_info(&mut self, on_disk: bool) -> Result<MainInfo> {
        let req = if on_disk {
            json!({"op": "main", "on_disk": true})
        } else {
            json!({"op": "main"})
        };
        let ans = self.ask(&req)?;
        let main = ans["main"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| Error::new("no_main", "本机中心还没有主干提交"))?
            .to_string();
        let branch = ans["branch"].as_str().unwrap_or("main").to_string();
        let machine = ans["machine"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| Error::new("aigit", "中心回答里缺少 machine"))?
            .to_string();
        let merge_rules = ans["merge_rules"].as_str().unwrap_or("").to_string();
        let last_event = ans["last_event"].as_i64().unwrap_or(0);
        let wanted = ans["wanted"].as_i64().unwrap_or(0);
        Ok(MainInfo {
            main,
            branch,
            machine,
            merge_rules,
            last_event,
            wanted,
        })
    }

    /// 一次读出全部开着的改动。
    pub fn open_changes(
        &mut self,
        with: &[&str],
        on_disk: bool,
    ) -> Result<(String, i64, Vec<Value>)> {
        let mut req = json!({"op": "changes", "open": true, "with": with});
        if on_disk {
            req["on_disk"] = json!(true);
        }
        let ans = self.ask(&req)?;
        let main = ans["main"].as_str().unwrap_or("").to_string();
        let last_event = ans["last_event"].as_i64().unwrap_or(0);
        let changes = ans["changes"].as_array().cloned().unwrap_or_default();
        Ok((main, last_event, changes))
    }

    /// 分批按改动号读改动（每批最多 200 个）。
    pub fn changes_by_ids(
        &mut self,
        ids: &[String],
        with: &[&str],
        on_disk: bool,
    ) -> Result<Vec<Value>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut out = Vec::with_capacity(ids.len());
        for chunk in ids.chunks(CHANGES_BATCH_SIZE) {
            let mut req = json!({"op": "changes", "ids": chunk, "with": with});
            if on_disk {
                req["on_disk"] = json!(true);
            }
            let ans = self.ask(&req)?;
            if let Some(arr) = ans["changes"].as_array() {
                out.extend(arr.iter().cloned());
            }
        }
        Ok(out)
    }
}

/// 给人看的时间差（多久之前，如 `2 秒前`、`3 分钟前`）。
pub fn format_age(now_secs: i64, ts: i64) -> String {
    let diff = now_secs.saturating_sub(ts);
    format!("{}前", format_duration(diff))
}

/// 给人看的持续时长（如 `5 秒`、`12 分钟`、`2 小时`、`3 天`）。
pub fn format_duration(secs: i64) -> String {
    let secs = secs.max(0);
    if secs < 60 {
        format!("{secs} 秒")
    } else if secs < 3600 {
        format!("{} 分钟", secs / 60)
    } else if secs < 86_400 {
        format!("{} 小时", secs / 3600)
    } else {
        format!("{} 天", secs / 86_400)
    }
}
