//! Optional queries use the existing hook pipe only when the session needs
//! more facts. The session layer releases its lock before either query.
use super::{ExchangeError, HookIo};
use crate::contract::{CONTRACT_VERSION, HookResolvers, HostBinding, Lineage};
use aigit_host_kit::wire::Lookup;
use serde::Deserialize;
use serde_json::{Value, json};
use std::cell::Cell;

#[derive(Deserialize)]
struct Answer {
    version: u32,
    lookup: Lookup,
    // Required even when explicitly null. A bare ACK is never a lookup result.
    result: Value,
}

pub(super) struct Resolvers<'a> {
    binding: HostBinding,
    offered: &'a [Lookup],
    io: &'a HookIo,
    output_failed: Cell<bool>,
}

impl<'a> Resolvers<'a> {
    pub(super) fn new(binding: HostBinding, offered: &'a [Lookup], io: &'a HookIo) -> Self {
        Self {
            binding,
            offered,
            io,
            output_failed: Cell::new(false),
        }
    }

    pub(super) fn output_failed(&self) -> bool {
        self.output_failed.get()
    }

    /// `query` carries the arguments of this kind of lookup, if any.
    fn ask(&self, lookup: Lookup, mut query: Value) -> Result<Value, String> {
        query["version"] = json!(CONTRACT_VERSION);
        query["ok"] = json!(true);
        query["lookup"] = json!(lookup);
        self.io.write(query).map_err(|e| match e {
            ExchangeError::Report(why) => why,
            ExchangeError::StdoutFailed => {
                self.output_failed.set(true);
                "写入宿主查询失败".into()
            }
        })?;
        let answer: Answer = self.io.read("读取宿主查询答复")?;
        if answer.version != CONTRACT_VERSION || answer.lookup != lookup {
            return Err("宿主查询答复的版本或类别不匹配".into());
        }
        Ok(answer.result)
    }
}

fn valid_id(value: &str) -> bool {
    !value.trim().is_empty() && !value.contains(['\r', '\n', '\0'])
}

impl HookResolvers for Resolvers<'_> {
    fn binding(&self) -> Option<&HostBinding> {
        Some(&self.binding)
    }

    fn can_resolve_lineage(&self) -> bool {
        self.offered.contains(&Lookup::Lineage)
    }

    fn try_resolve_lineage(&self) -> Result<Option<Lineage>, String> {
        let result = self.ask(Lookup::Lineage, json!({}))?;
        if result.is_null() {
            return Ok(None);
        }
        if !result.is_object() {
            return Err("lineage 查询需要父子关系对象或 null".into());
        }
        let lineage: Lineage =
            serde_json::from_value(result).map_err(|e| format!("无效的父子关系：{e}"))?;
        match (&lineage.parent, lineage.parent_is_root) {
            (Some(id), false) if valid_id(id) => Ok(Some(lineage)),
            (None, true) => Ok(Some(lineage)),
            _ => Err("lineage 查询应给出有效 parent 或 parent_is_root=true，未知用 null".into()),
        }
    }

    fn can_tell_ended_tools(&self) -> bool {
        self.offered.contains(&Lookup::EndedTools)
    }

    fn try_ended_tools(&self, ids: &[String], since: u64) -> Result<Vec<String>, String> {
        let result = self.ask(Lookup::EndedTools, json!({"tool_ids":ids, "since":since}))?;
        serde_json::from_value::<Option<Vec<String>>>(result)
            .map(Option::unwrap_or_default)
            .map_err(|e| format!("ended_tools 查询需要调用号数组或 null：{e}"))
    }

    fn needs_wake_resolve(&self, _previous: Option<&str>) -> bool {
        // Deferred witnesses without this capability are rejected before admission.
        true
    }

    fn try_resolve_wake_address(&self, previous: Option<&str>) -> Result<Option<String>, String> {
        match self.ask(Lookup::WakeAddress, json!({"previous":previous}))? {
            Value::Null => Ok(None),
            Value::String(addr) if valid_id(&addr) => Ok(Some(addr)),
            _ => Err("wake_address 查询需要非空地址或 null".into()),
        }
    }
}
