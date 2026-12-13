//! Optional queries use the existing hook pipe only when the session needs
//! more facts. The session layer releases its lock before either query.
use super::{ExchangeError, read, selected, write};
use crate::contract::{CONTRACT_VERSION, HookResolvers, HostBinding, Lineage};
use aigit_host_kit::wire::Lookup;
use aigit_plugin_kit::platform;
use serde::Deserialize;
use serde_json::{Value, json};
use std::cell::Cell;
use std::path::Path;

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
    host: &'a str,
    cwd: &'a Path,
    output_failed: Cell<bool>,
}

impl<'a> Resolvers<'a> {
    pub(super) fn new(
        binding: HostBinding,
        offered: &'a [Lookup],
        host: &'a str,
        cwd: &'a Path,
    ) -> Self {
        Self {
            binding,
            offered,
            host,
            cwd,
            output_failed: Cell::new(false),
        }
    }

    pub(super) fn output_failed(&self) -> bool {
        self.output_failed.get()
    }

    fn check_binding(&self, message: &str) -> Result<(), String> {
        let program = selected(self.cwd, self.host)?;
        if program.as_os_str() != self.binding.program.as_os_str()
            || platform::file_stamp(&program) != Some(self.binding.stamp)
        {
            return Err(message.into());
        }
        Ok(())
    }

    fn ask(&self, lookup: Lookup, previous: Option<&str>) -> Result<Value, String> {
        let mut query = json!({"version":CONTRACT_VERSION, "ok":true, "lookup":lookup});
        if lookup == Lookup::WakeAddress {
            query["previous"] = json!(previous);
        }
        write(query).map_err(|e| match e {
            ExchangeError::Report(why) => why,
            ExchangeError::StdoutFailed => {
                self.output_failed.set(true);
                "写入宿主查询失败".into()
            }
        })?;
        let answer: Answer = read("读取宿主查询答复")?;
        if answer.version != CONTRACT_VERSION || answer.lookup != lookup {
            return Err("宿主查询答复的版本或类别不匹配".into());
        }
        self.check_binding("宿主查询期间登记或程序已更换，请重新开始会话")?;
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
        let result = self.ask(Lookup::Lineage, None)?;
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

    fn needs_wake_resolve(&self, _previous: Option<&str>) -> bool {
        // Deferred witnesses without this capability are rejected before admission.
        true
    }

    fn try_resolve_wake_address(&self, previous: Option<&str>) -> Result<Option<String>, String> {
        match self.ask(Lookup::WakeAddress, previous)? {
            Value::Null => Ok(None),
            Value::String(addr) if valid_id(&addr) => Ok(Some(addr)),
            _ => Err("wake_address 查询需要非空地址或 null".into()),
        }
    }

    fn verify_binding(&self) -> Result<(), String> {
        self.check_binding("宿主开场等待期间登记或程序已更换，请重新开始会话")
    }
}
