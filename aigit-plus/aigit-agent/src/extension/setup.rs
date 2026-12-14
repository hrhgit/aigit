//! Host setup v1. One batch per host and operation, including the read-only
//! preflight that authorizes each install or removal.

use super::{Registry, invoke, process, selected};
use crate::contract::{CONTRACT_VERSION as VERSION, WakeCapabilities};
use aigit_host_kit::Bundled;
use aigit_host_kit::setup::Notice;
use aigit_plugin_kit::{fsutil, git, platform, util::for_each_parallel};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::Path;
use std::sync::OnceLock;
use std::time::Duration;

#[derive(Deserialize)]
struct Request {
    version: u32,
    op: String,
    scope: String,
    dirs: Vec<String>,
    hosts: Vec<String>,
    #[serde(default)]
    candidates: BTreeMap<String, std::path::PathBuf>,
}

#[derive(Deserialize, Serialize)]
struct Item {
    dir: String,
    installed: bool,
    changed: bool,
    message: String,
}

#[derive(Deserialize)]
struct Reply {
    version: u32,
    id: String,
    ok: bool,
    message: String,
    items: Vec<Item>,
    scopes: BTreeSet<String>,
    wake: WakeCapabilities,
    #[serde(default)]
    affects: Vec<String>,
    #[serde(default)]
    notices: Vec<Notice>,
}

/// The CLI always emits a single v1 envelope, including for malformed requests.
pub fn setup(input: impl Read, args: &[String]) -> Value {
    dispatch(input, args).unwrap_or_else(
        |message| json!({"version":VERSION, "ok":false, "message":message, "hosts":[]}),
    )
}

fn read_request(input: impl Read) -> Result<Request, String> {
    // Serde also deserializes structs from positional arrays. v1 requires
    // named fields, and parsing directly into Request rejects duplicate keys.
    let text = process::read_frame(input).map_err(|e| format!("无法读取宿主请求：{e}"))?;
    if !text.trim_start().starts_with('{') {
        return Err("请向 host setup 传入一个 JSON 对象".into());
    }
    let req: Request = serde_json::from_str(&text)
        .map_err(|e| format!("宿主 setup 请求无效，请检查 v1 JSON：{e}"))?;
    if req.version != VERSION {
        return Err(format!(
            "不支持宿主协议版本 {}，请使用 v{VERSION}",
            req.version
        ));
    }
    if !matches!(
        req.op.as_str(),
        "plan" | "install" | "check" | "remove_plan" | "remove"
    ) {
        return Err("op 请使用 plan、install、check、remove_plan 或 remove".into());
    }
    if !matches!(req.scope.as_str(), "project" | "global") {
        return Err("scope 请使用 project 或 global".into());
    }
    if req
        .dirs
        .iter()
        .any(|dir| dir.contains('\0') || !Path::new(dir).is_absolute())
        || req.dirs.iter().collect::<BTreeSet<_>>().len() != req.dirs.len()
    {
        return Err("dirs 必须逐项给出不重复的绝对路径".into());
    }
    if req.hosts.iter().collect::<BTreeSet<_>>().len() != req.hosts.len() {
        return Err("hosts 含有重复的宿主名，请每家只列一次".into());
    }
    if req.candidates.keys().any(|id| {
        req.op != "plan"
            || !req.hosts.contains(id)
            || aigit_host_kit::classify_id(id) != aigit_host_kit::IdKind::Valid
    }) {
        return Err("只允许在 plan 中预演明确指定的未登记宿主".into());
    }
    Ok(req)
}

fn dispatch(input: impl Read, args: &[String]) -> Result<Value, String> {
    process::check_nested("setup")?;
    if !args.is_empty() {
        return Err("请通过标准输入向 aigit-agent host setup 传入 JSON 请求".into());
    }
    let req = read_request(input)?;
    let cwd = std::env::current_dir().map_err(|e| format!("无法定位当前仓库：{e}"))?;
    let registry = Registry::read(git::command(&cwd)).map_err(|e| e.message)?;
    let ids: Vec<_> = if req.hosts.is_empty() {
        registry.sorted_ids().collect()
    } else {
        req.hosts.iter().collect()
    };
    let slots: Vec<_> = ids.into_iter().map(|id| (id, OnceLock::new())).collect();
    for_each_parallel(&slots, |(id, slot)| {
        let result = host_entry(id, req.run(&cwd, &registry, id));
        slot.set(result).expect("one result per host");
    });
    let hosts: Vec<_> = slots
        .into_iter()
        .map(|(_, slot)| slot.into_inner().expect("host result"))
        .collect();
    let ok = hosts.iter().all(|host| host["ok"] == true);
    Ok(json!({"version":VERSION, "ok":ok, "hosts":hosts}))
}

fn host_entry(id: &str, result: Result<Reply, String>) -> Value {
    match result {
        Ok(reply) => {
            let mut entry = json!({
                "id": id,
                "ok": true,
                "message": reply.message,
                "items": reply.items,
                "scopes": reply.scopes,
            });
            if !reply.affects.is_empty() {
                entry["affects"] = json!(reply.affects);
            }
            if !reply.notices.is_empty() {
                entry["notices"] = json!(reply.notices);
            }
            entry
        }
        Err(message) => json!({"id": id, "ok": false, "message": message, "items": []}),
    }
}

impl Request {
    fn run(&self, cwd: &Path, registry: &Registry, id: &str) -> Result<Reply, String> {
        let program = if let Some(candidate) = self.candidates.get(id) {
            if registry.ids().iter().any(|registered| registered == id) {
                return Err(format!("{id} 已有登记，不能用候选路径覆盖，请重新预演"));
            }
            let invalid = || format!("{id} 的预演路径必须是底座同目录的随包宿主");
            let bundled = Bundled::named(id).ok_or_else(invalid)?.program()?;
            if bundled.as_os_str() != candidate.as_os_str() {
                return Err(invalid());
            }
            bundled
        } else {
            registry.program(id)?
        };
        let call = |op: &str| {
            let input = json!({
                "version":VERSION, "op":op, "scope":self.scope, "dirs":self.dirs,
                "id":id, "program":program,
            });
            invoke(&program, "setup", cwd, &input)
                .and_then(|value| self.validate(id, value))
                .map_err(|e| format!("{id} {op} 失败：{e}。请检查该宿主包后重试"))
        };
        let (plan, target) = match self.op.as_str() {
            "install" => ("plan", true),
            "remove" => ("remove_plan", false),
            op => return call(op),
        };
        // An on-event install and an explicit setup can target the same
        // worktree. Take a host-specific lock before observing ownership so
        // neither operation can roll back the other's evidence or excludes.
        let common = git::discover_dirs(cwd, false)
            .map_err(|e| e.message)?
            .common_dir;
        let path = common.join(format!("aigit-agent-host-{id}.lock"));
        let _guard = fsutil::try_lock_exclusive_checked_within(&path, Duration::from_secs(10))
            .map_err(|e| format!("无法锁定 {id} 的装卸操作：{e}"))?
            .ok_or_else(|| format!("{id} 的另一项装卸仍在进行，请稍后重试"))?;
        if selected(cwd, id)?.as_os_str() != program.as_os_str() {
            return Err(format!("{id} 的登记在等待装卸时发生变化，请重试"));
        }
        let stamp = platform::file_stamp(&program)
            .ok_or_else(|| format!("无法确认程序身份，请检查 {}", program.display()))?;
        let before = call(plan)?;
        if selected(cwd, id)?.as_os_str() != program.as_os_str()
            || platform::file_stamp(&program) != Some(stamp)
        {
            return Err(format!(
                "{id} 的登记或程序在预演后发生变化，请确认路径并重新预演"
            ));
        }
        let after = call(&self.op)?;
        if before.scopes != after.scopes || before.wake != after.wake {
            return Err(format!(
                "{id} 的能力声明与预演不一致，请检查程序和实际安装状态"
            ));
        }
        if let Some(item) = after.items.iter().find(|item| item.installed != target) {
            return Err(format!(
                "{id} 执行后 {} 的 installed 应为 {target}，请检查宿主配置",
                item.dir
            ));
        }
        Ok(after)
    }

    fn validate(&self, id: &str, value: Value) -> Result<Reply, String> {
        if value["ok"] == false {
            return Err(value["message"]
                .as_str()
                .unwrap_or("宿主拒绝请求")
                .to_string());
        }
        // Setup requires both flags even when false. The shared hook type
        // supplies defaults for missing flags, so check presence first.
        if !value["wake"]["can_wake"].is_boolean() || !value["wake"]["checks_idle"].is_boolean() {
            return Err("wake 必须声明 can_wake 和 checks_idle 两个布尔值".into());
        }
        if value["items"]
            .as_array()
            .is_some_and(|items| items.iter().any(|i| !i.is_object()))
        {
            return Err("items 中每项必须是 JSON 对象".into());
        }
        let mut reply: Reply =
            serde_json::from_value(value).map_err(|e| format!("宿主响应不符合 v1 协议：{e}"))?;
        if !reply.ok || reply.version != VERSION || reply.id != id {
            return Err(format!(
                "宿主响应的 version 或 id 不匹配，期望 v{VERSION} 和 {id}"
            ));
        }
        if !reply
            .scopes
            .iter()
            .all(|s| matches!(s.as_str(), "project" | "global"))
        {
            return Err("scopes 只允许包含 project 或 global".into());
        }
        if !reply.scopes.contains(&self.scope) {
            return Err(format!("宿主未声明支持 {} 范围", self.scope));
        }
        if reply
            .affects
            .iter()
            .any(|entry| entry.trim().is_empty() || entry.contains('\0'))
        {
            return Err("affects 中每项必须是非空字符串且不含空字节".into());
        }
        let mut seen_affects = BTreeSet::new();
        reply
            .affects
            .retain(|entry| seen_affects.insert(entry.clone()));
        if reply
            .notices
            .iter()
            .any(|notice| notice.code.trim().is_empty() || notice.message.trim().is_empty())
        {
            return Err("notices 中每项必须包含非空 code 和 message".into());
        }
        if reply.items.len() != self.dirs.len() {
            return Err("宿主返回的 items 数量与 dirs 不符".into());
        }
        let mut by_dir: BTreeMap<_, _> = reply
            .items
            .into_iter()
            .map(|item| (item.dir.clone(), item))
            .collect();
        reply.items = self
            .dirs
            .iter()
            .map(|dir| {
                by_dir
                    .remove(dir)
                    .ok_or_else(|| format!("items 缺少请求中的原路径 {dir}"))
            })
            .collect::<Result<_, _>>()?;
        Ok(reply)
    }
}
