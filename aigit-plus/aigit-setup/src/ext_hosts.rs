//! 额外宿主（用户在 `aigit-agent.host.<id>.path` 登记的宿主子插件）：`setup` 只读登记看有没有，
//! 再经 `aigit-agent host setup` 一次批量调用底座（协议 v1），并逐条核对底座的回答。
//!
//! 选程序、调适配器、文件归属都归底座和子插件；这里只负责“传哪些目录、哪些宿主”和“回答可不可信”。
//! 没有登记时不起底座进程，原有流程和开销不变。

use crate::config::Plugin;
use crate::hosts::Host;
use crate::{Error, Result, err, platform};
use aigit_plugin_kit::aigit;
use aigit_plugin_kit::git::Git;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// 协议版本（请求与回答都带）。
pub const VERSION: u64 = 1;
const KEY_PREFIX: &str = "aigit-agent.host.";
const KEY_SUFFIX: &str = ".path";
const MAX_ID_LEN: usize = 48;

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

/// 一次要发给底座的批量调用。`hosts` 为空表示所有额外登记；`expect` 是本次一定要有结果的宿主。
#[derive(Debug, Clone)]
pub struct Call {
    pub op: Op,
    pub scope: Scope,
    pub dirs: Vec<PathBuf>,
    pub hosts: Vec<String>,
    pub expect: Vec<String>,
    pub cwd: PathBuf,
}

#[derive(Serialize)]
struct Request<'a> {
    version: u64,
    op: Op,
    scope: Scope,
    dirs: Vec<String>,
    hosts: &'a [String],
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
}

impl HostResult {
    fn failed(id: &str, message: impl Into<String>) -> Self {
        Self {
            id: id.to_string(),
            ok: false,
            message: message.into(),
            items: Vec::new(),
        }
    }

    /// 所有目录都已接好（只对成功的结果有意义）。
    pub fn all_installed(&self) -> bool {
        self.ok && self.items.iter().all(|i| i.installed)
    }

    /// 有目录改了（执行）或将要改（预演）。
    pub fn any_changed(&self) -> bool {
        self.ok && self.items.iter().any(|i| i.changed)
    }
}

/// 本仓库 `--local` 登记的额外宿主 id（按配置顺序去重）。只读一次 git 配置，不起底座。
pub fn registered(git: &Git) -> Result<Vec<String>> {
    let pattern = r"^aigit-agent\.host\..*\.path$";
    let mut ids: Vec<String> = Vec::new();
    for (key, _) in git.config_local_regexp(pattern)? {
        let Some(id) = key
            .strip_prefix(KEY_PREFIX)
            .and_then(|rest| rest.strip_suffix(KEY_SUFFIX))
        else {
            continue;
        };
        if !ids.iter().any(|x| x == id) {
            ids.push(id.to_string());
        }
    }
    Ok(ids)
}

/// 核对 `--host <id>`：格式合法、不是内置宿主、本仓库已登记。
pub fn check_requested(git: &Git, id: &str) -> Result<()> {
    validate_id(id)?;
    if registered(git)?.iter().any(|x| x == id) {
        return Ok(());
    }
    err(
        "host_not_registered",
        format!(
            "本仓库没有登记额外宿主 {id}：先运行 git config --local {KEY_PREFIX}{id}{KEY_SUFFIX} <适配程序的绝对路径>"
        ),
    )
}

/// 额外宿主 id 分类：`--host` 参数校验与失败/检查提示共用，避免为非法或内置 id 拼出不可执行的 `--host` 命令。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdKind {
    Valid,
    Builtin,
    Invalid,
}

/// 按协议规则判断宿主 id 属于合法额外宿主、随包内置宿主还是非法名。
pub fn classify_id(id: &str) -> IdKind {
    let mut chars = id.chars();
    let head_ok = chars.next().is_some_and(|c| c.is_ascii_lowercase());
    let rest_ok = chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    if !head_ok || !rest_ok || id.len() > MAX_ID_LEN {
        return IdKind::Invalid;
    }
    if Host::ALL.iter().any(|h| h.as_str() == id) {
        return IdKind::Builtin;
    }
    IdKind::Valid
}

/// 额外宿主 id：小写 `[a-z][a-z0-9-]{0,47}`，且不与内置宿主同名。
pub fn validate_id(id: &str) -> Result<()> {
    match classify_id(id) {
        IdKind::Valid => Ok(()),
        IdKind::Invalid => err(
            "usage",
            format!(
                "--host {id:?} 不是合法的宿主名（小写字母开头，只含小写字母、数字和 -，最长 {MAX_ID_LEN} 个字符）"
            ),
        ),
        IdKind::Builtin => err(
            "usage",
            format!("{id} 是随包的内置宿主，不用 --host；去掉 --host 运行 aigit setup 即可"),
        ),
    }
}

/// 底座的整体回答：各家结果（含本程序补上的“底座没给结果”），以及整体是否成功。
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

/// 调一次底座。底座整体出错（找不到、旧版不支持、回答不合协议）返回 `Err`；
/// 某家失败只记在那家的结果里，其他家的结果照样返回。
pub fn call(c: &Call) -> Result<Batch> {
    let program = platform::find_program(Plugin::Agent.program_name()).ok_or_else(|| {
        Error::new(
            "plugin_not_found",
            "PATH 上找不到程序 aigit-agent，无法接入额外宿主",
        )
    })?;
    let dirs: Vec<String> = c.dirs.iter().map(|d| d.display().to_string()).collect();
    let input = serde_json::to_vec(&Request {
        version: VERSION,
        op: c.op,
        scope: c.scope,
        dirs: dirs.clone(),
        hosts: &c.hosts,
    })?;
    let out = run_base(&program, &c.cwd, &input)?;
    let val = parse_answer(&out.stdout, &out.stderr, out.code)?;
    check_answer(&val, out.code, &dirs, c)
}

struct BaseOut {
    code: i32,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

fn run_base(program: &Path, cwd: &Path, input: &[u8]) -> Result<BaseOut> {
    let mut cmd = Command::new(program);
    cmd.args(["host", "setup"])
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    aigit::clear_detached_env(&mut cmd);
    let mut child = cmd
        .spawn()
        .map_err(|e| Error::new("host_exec", format!("无法运行 {}：{e}", program.display())))?;
    if let Some(mut stdin) = child.stdin.take() {
        // 旧底座不读标准输入就退出时会断管，交给退出码和输出判断。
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

const UPGRADE_HINT: &str =
    "升级到支持额外宿主（aigit-agent host setup 协议 v1）的 aigit-agent 后重跑";

/// 只认协议 v1 的一行 JSON；认不出来就当底座不支持，绝不当成功。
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
            format!("aigit-agent 不支持 host setup（{detail}）；{UPGRADE_HINT}"),
        );
    };
    if val["version"].as_u64() != Some(VERSION) {
        return err(
            "host_setup_unsupported",
            format!(
                "aigit-agent host setup 回答的协议版本是 {}，本程序只认 {VERSION}；{UPGRADE_HINT}",
                val["version"]
            ),
        );
    }
    Ok(val)
}

fn protocol(msg: impl Into<String>) -> Error {
    Error::new(
        "host_setup_protocol",
        format!("aigit-agent host setup 的回答不合协议：{}", msg.into()),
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
            "底座没有说明原因".into()
        } else {
            message
        };
        return err(
            "host_setup_failed",
            format!("aigit-agent host setup 失败：{why}"),
        );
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
        hosts.push(check_items(parsed, dirs, c.op));
    }
    for id in &c.expect {
        if !hosts.iter().any(|h| &h.id == id) {
            hosts.push(HostResult::failed(id, "底座没有返回这家的结果，按失败处理"));
        }
    }
    let batch = Batch { hosts };
    if !top_ok && batch.ok() {
        return Err(protocol("整体报失败，却没有哪一家失败"));
    }
    Ok(batch)
}

/// 成功的一家必须逐个目录给结果、顺序和原路径都对得上；执行后的状态要和操作一致
/// （装完都接上、撤完都不在），否则按这一家失败处理，不当成功。
fn check_items(mut h: HostResult, dirs: &[String], op: Op) -> HostResult {
    if !h.ok {
        h.items.clear();
        if h.message.trim().is_empty() {
            h.message = "失败，底座没有说明原因".into();
        }
        return h;
    }
    let same = h.items.len() == dirs.len() && h.items.iter().zip(dirs).all(|(i, d)| &i.dir == d);
    if !same {
        let msg = format!(
            "底座返回的目录结果与请求的 {} 个目录对不上，按失败处理",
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
mod tests {
    use super::*;
    use serde_json::json;

    fn call(op: Op, hosts: &[&str], expect: &[&str]) -> Call {
        Call {
            op,
            scope: Scope::Project,
            dirs: vec![PathBuf::from("/w/a"), PathBuf::from("/w/b")],
            hosts: hosts.iter().map(|s| s.to_string()).collect(),
            expect: expect.iter().map(|s| s.to_string()).collect(),
            cwd: PathBuf::from("/w/a"),
        }
    }

    fn dirs() -> Vec<String> {
        vec!["/w/a".into(), "/w/b".into()]
    }

    fn item(dir: &str, installed: bool, changed: bool) -> Value {
        json!({"dir": dir, "installed": installed, "changed": changed, "message": ""})
    }

    fn host(id: &str, items: Vec<Value>) -> Value {
        json!({"id": id, "ok": true, "message": "", "items": items})
    }

    #[test]
    fn ids_follow_the_protocol_and_skip_builtin_names() {
        assert!(validate_id("demo").is_ok());
        assert!(validate_id("a1-b").is_ok());
        assert!(validate_id(&format!("a{}", "b".repeat(47))).is_ok());
        for bad in ["", "Demo", "1a", "-a", "a_b", "a.b", "claude", "dsh"] {
            assert!(validate_id(bad).is_err(), "{bad}");
        }
        assert!(validate_id(&format!("a{}", "b".repeat(48))).is_err());
    }

    #[test]
    fn old_or_foreign_output_is_unsupported() {
        for out in [&b""[..], b"usage: aigit-agent", b"[]", b"{\"ok\":true}"] {
            let e = parse_answer(out, b"error: unrecognized subcommand", 2).unwrap_err();
            assert_eq!(e.code, "host_setup_unsupported", "{out:?}");
        }
        let e = parse_answer(br#"{"version":2,"ok":true,"hosts":[]}"#, b"", 0).unwrap_err();
        assert_eq!(e.code, "host_setup_unsupported");
    }

    #[test]
    fn exit_code_must_match_ok() {
        let c = call(Op::Install, &[], &[]);
        let ok = json!({"version": 1, "ok": true, "hosts": []});
        assert_eq!(
            check_answer(&ok, 1, &dirs(), &c).unwrap_err().code,
            "host_setup_protocol"
        );
        let failed = json!({"version": 1, "ok": false, "message": "no repo", "hosts": []});
        let e = check_answer(&failed, 1, &dirs(), &c).unwrap_err();
        assert_eq!(e.code, "host_setup_failed");
        assert!(e.message.contains("no repo"));
        let silent = json!({"version": 1, "ok": false,
            "hosts": [host("demo", vec![item("/w/a", true, false), item("/w/b", true, false)])]});
        assert_eq!(
            check_answer(&silent, 1, &dirs(), &c).unwrap_err().code,
            "host_setup_protocol"
        );
    }

    #[test]
    fn per_host_problems_fail_only_that_host() {
        let c = call(Op::Install, &[], &["demo", "gone", "short", "half"]);
        let val = json!({"version": 1, "ok": true, "hosts": [
            host("demo", vec![item("/w/a", true, true), item("/w/b", true, false)]),
            host("short", vec![item("/w/a", true, true)]),
            host("half", vec![item("/w/a", true, true), item("/w/b", false, false)]),
        ]});
        let batch = check_answer(&val, 0, &dirs(), &c).unwrap();
        let by = |id: &str| batch.hosts.iter().find(|h| h.id == id).unwrap();
        assert!(by("demo").ok && by("demo").any_changed());
        assert!(!by("gone").ok, "missing expected host is a failure");
        assert!(!by("short").ok && by("short").items.is_empty());
        assert!(!by("half").ok && by("half").message.contains("/w/b"));
        assert!(!batch.ok());
    }

    #[test]
    fn duplicate_or_unrequested_hosts_are_protocol_errors() {
        let both = vec![item("/w/a", true, false), item("/w/b", true, false)];
        let dup = json!({"version": 1, "ok": true,
            "hosts": [host("demo", both.clone()), host("demo", both.clone())]});
        let c = call(Op::Check, &[], &[]);
        assert_eq!(
            check_answer(&dup, 0, &dirs(), &c).unwrap_err().code,
            "host_setup_protocol"
        );
        let extra = json!({"version": 1, "ok": true,
            "hosts": [host("demo", both.clone()), host("other", both)]});
        let only = call(Op::Check, &["demo"], &["demo"]);
        assert_eq!(
            check_answer(&extra, 0, &dirs(), &only).unwrap_err().code,
            "host_setup_protocol"
        );
    }

    #[test]
    fn remove_must_leave_nothing_installed() {
        let c = call(Op::Remove, &["demo"], &["demo"]);
        let val = json!({"version": 1, "ok": true,
            "hosts": [host("demo", vec![item("/w/a", false, true), item("/w/b", true, false)])]});
        let batch = check_answer(&val, 0, &dirs(), &c).unwrap();
        assert!(!batch.ok());
        let plan = call(Op::RemovePlan, &["demo"], &["demo"]);
        assert!(check_answer(&val, 0, &dirs(), &plan).unwrap().ok());
    }
}
