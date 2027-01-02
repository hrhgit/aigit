//! 随包宿主直接生成配置。额外宿主通过 setup 请求报告安装结果。
pub use crate::native::setup::Notice as HostNotice;
use crate::native::{IdKind, MAX_ID_LEN, Registry, classify_id, path_key};
use crate::{Error, Result, err};
use aigit_plugin_kit::aigit;
use aigit_plugin_kit::git::Git;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// 协议版本（请求与回答都带）。
pub const VERSION: u64 = 1;

/// 一次批量调用要做的事。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Op {
    Plan,
    Install,
    Check,
    RemovePlan,
    Remove,
}

impl Op {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Plan => "plan",
            Self::Install => "install",
            Self::Check => "check",
            Self::RemovePlan => "remove_plan",
            Self::Remove => "remove",
        }
    }

    /// 只读的操作（预演、检查）。
    pub fn read_only(self) -> bool {
        matches!(self, Self::Plan | Self::Check | Self::RemovePlan)
    }
}

/// 原生 hook 的安装范围。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Scope {
    Project,
    Global,
}

impl Scope {
    pub fn of(global: bool) -> Self {
        if global { Self::Global } else { Self::Project }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Project => "project",
            Self::Global => "global",
        }
    }
}

/// 一次要发给 `aigit-agent` 的批量调用。`hosts` 为空表示所有额外登记；`expect` 是本次一定要有结果的宿主。
#[derive(Debug, Clone)]
pub struct Call {
    pub op: Op,
    pub scope: Scope,
    pub dirs: Vec<PathBuf>,
    pub hosts: Vec<String>,
    pub expect: Vec<String>,
    pub cwd: PathBuf,
    pub candidates: BTreeMap<String, PathBuf>,
}

/// 一个目录上的结果（与请求的 `dirs` 一一对应）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostItem {
    pub dir: String,
    pub installed: bool,
    pub changed: bool,
    #[serde(default)]
    pub message: String,
}

/// 一家额外宿主的结果；失败时 `items` 为空，`message` 说明原因与修法。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostResult {
    pub id: String,
    pub ok: bool,
    #[serde(default)]
    pub message: String,
    #[serde(default)]
    pub items: Vec<HostItem>,
    /// 适配器明确声明支持的安装范围（`project` / `global`）；旧 `aigit-agent` 未返回时为 `None`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scopes: Option<Vec<String>>,
    /// 适配器在本次范围下明确声明的受影响路径（可选）；旧包或旧 `aigit-agent` 未返回时为空。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub affects: Vec<String>,
    /// Host-provided actions or manual follow-up instructions.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notices: Vec<HostNotice>,
    /// 失败时由 `aigit-agent` 明确报告是否已开始写入（`Some(false)` 表示预检阶段即拒绝，未改动宿主状态）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub written: Option<bool>,
}

impl HostResult {
    pub(crate) fn failed(id: &str, message: impl Into<String>) -> Self {
        Self {
            id: id.to_string(),
            ok: false,
            message: message.into(),
            items: Vec::new(),
            scopes: None,
            affects: Vec::new(),
            notices: Vec::new(),
            written: None,
        }
    }

    /// 失败且 `aigit-agent` 明确确认尚未开始写入。
    pub(crate) fn failed_before_write(&self) -> bool {
        !self.ok && self.written == Some(false)
    }

    /// 适配器是否支持项目级范围：优先看适配器明确返回的 `scopes`；
    /// 旧 `aigit-agent` 未返回 `scopes` 时，仅当本次以 `project` 范围成功才视作支持。
    pub fn supports_project(&self, requested: Scope) -> bool {
        match &self.scopes {
            Some(scopes) => scopes.iter().any(|s| s == Scope::Project.as_str()),
            None => self.ok && requested == Scope::Project,
        }
    }

    /// 所有目录都已接好（只对成功的结果有意义）。
    pub fn all_installed(&self) -> bool {
        self.ok && self.items.iter().all(|i| i.installed)
    }

    /// 只有成功核对了实际目录，才可能判定仅全局宿主尚未接入。
    pub(crate) fn none_installed(&self) -> bool {
        self.ok && !self.items.is_empty() && self.items.iter().all(|item| !item.installed)
    }

    /// 有目录改了（执行）或将要改（预演）。
    pub fn any_changed(&self) -> bool {
        self.ok && self.items.iter().any(|i| i.changed)
    }
}

/// 核对 `--host <id>`：格式合法、本仓库已登记。
pub fn check_requested(registry: &Registry, id: &str) -> Result<()> {
    validate_id(id)?;
    if registry.ids().iter().any(|x| x == id) {
        return Ok(());
    }
    err(
        "host_not_registered",
        format!(
            "本仓库没有登记额外宿主 {id}：先运行 git config --local {} <适配程序的绝对路径>",
            path_key(id)
        ),
    )
}

/// 宿主 id 采用扩展宿主协议格式。
pub fn validate_id(id: &str) -> Result<()> {
    if valid_id(id) {
        Ok(())
    } else {
        err(
            "usage",
            format!(
                "--host {id:?} 不是合法的宿主名（小写字母开头，只含小写字母、数字和 -，最长 {MAX_ID_LEN} 个字符）"
            ),
        )
    }
}

pub(crate) fn valid_id(id: &str) -> bool {
    classify_id(id) == IdKind::Valid
}

/// `aigit-agent` 的整体回答：各家结果（含本程序补上的“`aigit-agent` 没给结果”），以及整体是否成功。
#[derive(Debug, Clone)]
pub struct Batch {
    pub hosts: Vec<HostResult>,
}

impl Batch {
    pub fn ok(&self) -> bool {
        self.hosts.iter().all(|h| h.ok)
    }

    pub fn failed(&self) -> impl Iterator<Item = &HostResult> {
        self.hosts.iter().filter(|h| !h.ok)
    }
}

pub fn call(c: &Call) -> Result<Batch> {
    call_with_git(c, None)
}

pub fn call_with_git(c: &Call, git: Option<&Git>) -> Result<Batch> {
    let registry = Registry::read(match git {
        Some(g) => g.command(),
        None => aigit_plugin_kit::git::command(&c.cwd),
    })?;
    let dirs: Vec<_> = c.dirs.iter().map(|d| d.display().to_string()).collect();
    let mut hosts = Vec::new();
    for id in &c.expect {
        let host = match c
            .candidates
            .get(id)
            .cloned()
            .map(Ok)
            .unwrap_or_else(|| registry.program(id))
        {
            Ok(path) => {
                if let Some(host) = crate::native::Bundled::named(id) {
                    host.install(c, &path)
                } else {
                    let input = serde_json::to_vec(
                        &serde_json::json!({"version":VERSION,"id":id,"program":path,"op":c.op,"scope":c.scope,"dirs":dirs}),
                    )?;
                    match run_base(&path, &c.cwd, &input).and_then(|out| {
                        let val = parse_answer(&out.stdout, &out.stderr, out.code)?;
                        let result: HostResult = serde_json::from_value(val)?;
                        if result.id != *id || result.ok != (out.code == 0) {
                            return Err(protocol("宿主名或退出码不符"));
                        }
                        Ok(result)
                    }) {
                        Ok(result) => result,
                        Err(e) if c.expect.len() == 1 => return Err(e),
                        Err(e) => HostResult::failed(id, e.to_string()),
                    }
                }
            }
            Err(e) => HostResult::failed(id, e),
        };
        hosts.push(host);
    }
    let ok = hosts.iter().all(|h| h.ok);
    check_answer(
        &serde_json::json!({"hosts":hosts,"ok":ok}),
        if ok { 0 } else { 1 },
        &dirs,
        c,
    )
}

struct BaseOut {
    code: i32,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

fn run_base(program: &Path, cwd: &Path, input: &[u8]) -> Result<BaseOut> {
    let mut cmd = Command::new(program);
    cmd.arg("setup")
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    aigit::clear_detached_env(&mut cmd);
    let mut child = cmd
        .spawn()
        .map_err(|e| Error::new("host_exec", format!("无法运行 {}：{e}", program.display())))?;
    if let Some(mut stdin) = child.stdin.take() {
        // 旧 `aigit-agent` 不读标准输入就退出时会断管，交给退出码和输出判断。
        let _ = stdin.write_all(input);
    }
    let out = child.wait_with_output().map_err(|e| {
        Error::new(
            "host_exec",
            format!("等待 {} 结束失败：{e}", program.display()),
        )
    })?;
    Ok(BaseOut {
        code: out.status.code().unwrap_or(-1),
        stdout: out.stdout,
        stderr: out.stderr,
    })
}

const UPGRADE_HINT: &str = "请更新宿主安装程序后重跑";

/// 只认协议 v1 的一行 JSON；认不出来就当 `aigit-agent` 不支持，绝不当成功。
fn parse_answer(stdout: &[u8], stderr: &[u8], code: i32) -> Result<Value> {
    let text = String::from_utf8_lossy(stdout);
    let val = serde_json::from_str::<Value>(text.trim())
        .ok()
        .filter(|v| v.is_object());
    let Some(val) = val.filter(|v| v.get("version").is_some()) else {
        let why = String::from_utf8_lossy(stderr);
        let why = why.trim().lines().next().unwrap_or("").to_string();
        let detail = if why.is_empty() {
            format!("退出码 {code}，没有协议回答")
        } else {
            format!("退出码 {code}：{why}")
        };
        return err(
            "host_setup_unsupported",
            format!("宿主程序不支持 setup（{detail}）；{UPGRADE_HINT}"),
        );
    };
    if val["version"].as_u64() != Some(VERSION) {
        return err(
            "host_setup_unsupported",
            format!(
                "宿主安装程序回答的协议版本是 {}，本程序只认 {VERSION}；{UPGRADE_HINT}",
                val["version"]
            ),
        );
    }
    Ok(val)
}

fn protocol(msg: impl Into<String>) -> Error {
    Error::new(
        "host_setup_protocol",
        format!("宿主安装程序的回答不合协议：{}", msg.into()),
    )
}

fn check_answer(val: &Value, code: i32, dirs: &[String], c: &Call) -> Result<Batch> {
    let top_ok = val["ok"].as_bool().ok_or_else(|| protocol("缺少 ok"))?;
    let raw_hosts = val["hosts"]
        .as_array()
        .ok_or_else(|| protocol("缺少 hosts"))?;
    let message = val["message"].as_str().unwrap_or("").trim().to_string();
    if top_ok != (code == 0) {
        return Err(protocol(format!("ok 为 {top_ok}，退出码却是 {code}")));
    }
    if !top_ok && raw_hosts.is_empty() {
        let why = if message.is_empty() {
            "宿主程序没有说明原因".into()
        } else {
            message
        };
        return err("host_setup_failed", format!("宿主安装程序失败：{why}"));
    }
    let mut hosts: Vec<HostResult> = Vec::with_capacity(raw_hosts.len());
    for raw in raw_hosts {
        let parsed: HostResult = serde_json::from_value(raw.clone())
            .map_err(|e| protocol(format!("hosts 里有一项读不懂（{e}）")))?;
        if hosts.iter().any(|h| h.id == parsed.id) {
            return Err(protocol(format!("{} 出现了两次", parsed.id)));
        }
        if !c.hosts.is_empty() && !c.hosts.contains(&parsed.id) {
            return Err(protocol(format!("没请求 {} 却返回了它的结果", parsed.id)));
        }
        hosts.push(check_items(parsed, dirs, c.op, c.scope));
    }
    for id in &c.expect {
        if !hosts.iter().any(|h| &h.id == id) {
            hosts.push(HostResult::failed(
                id,
                "aigit-agent 没有返回这家的结果，按失败处理",
            ));
        }
    }
    let batch = Batch { hosts };
    if !top_ok && batch.ok() {
        return Err(protocol("整体报失败，却没有哪一家失败"));
    }
    Ok(batch)
}

/// 成功的一家必须逐个目录给结果、顺序和原路径都对得上；执行后的状态要和操作一致
/// （装完都接上、撤完都不在），若返回了可选能力字段也逐项核对，否则按这一家失败处理。
fn check_items(mut h: HostResult, dirs: &[String], op: Op, scope: Scope) -> HostResult {
    if !h.ok {
        h.items.clear();
        h.scopes = None;
        h.affects.clear();
        h.notices.clear();
        if h.message.trim().is_empty() {
            h.message = "失败，宿主程序没有说明原因".into();
        }
        return h;
    }
    if let Some(scopes) = &h.scopes {
        let valid = scopes
            .iter()
            .all(|s| matches!(s.as_str(), "project" | "global"));
        if !valid || !scopes.iter().any(|s| s == scope.as_str()) {
            return HostResult::failed(
                &h.id,
                format!(
                    "aigit-agent 返回的 scopes 与请求的 {} 范围不符，按失败处理",
                    scope.as_str()
                ),
            );
        }
    }
    if h.affects
        .iter()
        .any(|path| path.trim().is_empty() || path.contains('\0'))
    {
        return HostResult::failed(&h.id, "aigit-agent 返回的 affects 含有无效路径，按失败处理");
    }
    if !h.notices.iter().all(HostNotice::is_valid) {
        return HostResult::failed(&h.id, "aigit-agent 返回的 notices 含有空字段，按失败处理");
    }
    let same = h.items.len() == dirs.len() && h.items.iter().zip(dirs).all(|(i, d)| &i.dir == d);
    if !same {
        let msg = format!(
            "aigit-agent 返回的目录结果与请求的 {} 个目录对不上，按失败处理",
            dirs.len()
        );
        return HostResult::failed(&h.id, msg);
    }
    let wrong: Vec<&str> = h
        .items
        .iter()
        .filter(|i| match op {
            Op::Install => !i.installed,
            Op::Remove => i.installed,
            _ => false,
        })
        .map(|i| i.dir.as_str())
        .collect();
    if !wrong.is_empty() {
        let state = if op == Op::Install {
            "仍未接上"
        } else {
            "仍接着"
        };
        let detail: Vec<String> = h
            .items
            .iter()
            .filter(|i| wrong.contains(&i.dir.as_str()) && !i.message.is_empty())
            .map(|i| i.message.clone())
            .collect();
        let mut msg = format!("报告成功，但 {} {state}", wrong.join("、"));
        if !detail.is_empty() {
            msg.push_str(&format!("（{}）", detail.join("；")));
        }
        return HostResult::failed(&h.id, msg);
    }
    h
}

/// 给人看的一家结果：已接几个目录、改了（或将改）几个，失败时给原因。
pub fn describe(h: &HostResult, op: Op) -> String {
    if !h.ok {
        return format!("{}：失败（{}）", h.id, h.message);
    }
    if h.items.is_empty() {
        return format!("{}：没有工作目录，适配器未返回全局改动明细", h.id);
    }
    let total = h.items.len();
    let installed = h.items.iter().filter(|i| i.installed).count();
    let changed = h.items.iter().filter(|i| i.changed).count();
    let verb = if op.read_only() { "将改" } else { "改动" };
    let state = match op {
        Op::Remove | Op::RemovePlan => format!("仍接着 {installed}/{total} 个目录"),
        _ => format!("已接 {installed}/{total} 个目录"),
    };
    if changed == 0 {
        format!("{}：{state}，无需改动", h.id)
    } else {
        format!("{}：{state}，{verb} {changed} 个目录", h.id)
    }
}

#[cfg(test)]
#[path = "ext_hosts_tests.rs"]
mod tests;
