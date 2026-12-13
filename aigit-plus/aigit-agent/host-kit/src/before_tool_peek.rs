//! Fast-path `BeforeTool` peek using `serde` to borrow only the hook name, tool
//! name, and host-declared `background_bool_keys` while skipping all other
//! fields via `IgnoredAny` (no `Value` tree allocation, single `ToolHoldSpec`
//! table, same hook-name conflict rule).

use crate::contract::{Host, ToolHoldSpec};
use crate::fields::{USAGE_ERR_PREFIX, resolve_hook_name};
use serde::de::{self, DeserializeSeed, IgnoredAny, MapAccess, Visitor};
use std::borrow::Cow;
use std::fmt;

#[derive(Debug, PartialEq, Eq)]
pub enum Peek {
    /// Confirmed non-hold `BeforeTool` call with its resolved hook name.
    Skip(String),
    /// CLI and payload hook names disagree (usage error, exit 2).
    UsageError(String),
    /// Needs full `Value` parse (matched hold spec, non-`BeforeTool`, or malformed).
    FullParse,
}

pub fn check(host: &dyn Host, cli_hook: Option<&str>, raw: &[u8]) -> Peek {
    let mut de = serde_json::Deserializer::from_slice(raw);
    let Ok(info) = RootSeed {
        hook_keys: host.hook_field_keys(),
        spec: host.before_tool_spec(),
    }
    .deserialize(&mut de) else {
        return Peek::FullParse;
    };
    if de.end().is_err() {
        return Peek::FullParse;
    }
    let body_hook = info.hook_name.as_deref().map(str::trim);
    if body_hook == Some("") {
        return Peek::FullParse;
    }
    let resolved = match resolve_hook_name(cli_hook, body_hook, |a, b| host.same_hook_name(a, b)) {
        Ok(name) => name,
        Err(e) if e.starts_with(USAGE_ERR_PREFIX) => return Peek::UsageError(e),
        Err(_) => return Peek::FullParse,
    };
    if !host.is_before_tool_hook(resolved) {
        return Peek::FullParse;
    }
    if info.needs_full || !info.saw_tool_name {
        Peek::FullParse
    } else {
        Peek::Skip(resolved.to_string())
    }
}

#[derive(Default)]
struct RootInfo {
    hook_name: Option<String>,
    hook_prio: usize,
    saw_tool_name: bool,
    needs_full: bool,
}

struct RootSeed {
    hook_keys: &'static [&'static str],
    spec: ToolHoldSpec,
}

impl<'de> DeserializeSeed<'de> for RootSeed {
    type Value = RootInfo;

    fn deserialize<D: de::Deserializer<'de>>(self, deserializer: D) -> Result<RootInfo, D::Error> {
        deserializer.deserialize_map(self)
    }
}

impl<'de> Visitor<'de> for RootSeed {
    type Value = RootInfo;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a JSON object")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<RootInfo, A::Error> {
        let mut info = RootInfo {
            hook_prio: usize::MAX,
            ..RootInfo::default()
        };
        while let Some(key) = map.next_key::<Cow<'de, str>>()? {
            if let Some(prio) = self.hook_keys.iter().position(|k| *k == key.as_ref()) {
                let val: Option<Cow<'de, str>> = map.next_value()?;
                if let Some(s) = val
                    && prio < info.hook_prio
                {
                    info.hook_prio = prio;
                    info.hook_name = Some(s.into_owned());
                }
                continue;
            }
            match key.as_ref() {
                "tool_name" | "name" => {
                    let val: Option<Cow<'de, str>> = map.next_value()?;
                    if let Some(s) = val {
                        let trimmed = s.trim();
                        if !trimmed.is_empty() {
                            info.saw_tool_name = true;
                            if self.spec.matches_tool_name(trimmed) {
                                info.needs_full = true;
                            }
                        }
                    }
                }
                "toolCall" => {
                    let tc = map.next_value_seed(ToolCallSeed { spec: self.spec })?;
                    info.saw_tool_name |= tc.saw_tool_name;
                    info.needs_full |= tc.needs_full;
                }
                "tool_input" | "arguments" => {
                    info.needs_full |= map.next_value_seed(BgArgsSeed { spec: self.spec })?;
                }
                _ => {
                    let _: IgnoredAny = map.next_value()?;
                }
            }
        }
        Ok(info)
    }
}

struct ToolCallSeed {
    spec: ToolHoldSpec,
}

#[derive(Default)]
struct ToolCallInfo {
    saw_tool_name: bool,
    needs_full: bool,
}

impl<'de> DeserializeSeed<'de> for ToolCallSeed {
    type Value = ToolCallInfo;

    fn deserialize<D: de::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<ToolCallInfo, D::Error> {
        deserializer.deserialize_map(self)
    }
}

impl<'de> Visitor<'de> for ToolCallSeed {
    type Value = ToolCallInfo;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a toolCall JSON object")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<ToolCallInfo, A::Error> {
        let mut info = ToolCallInfo::default();
        while let Some(key) = map.next_key::<Cow<'de, str>>()? {
            match key.as_ref() {
                "name" => {
                    let val: Option<Cow<'de, str>> = map.next_value()?;
                    if let Some(s) = val {
                        let trimmed = s.trim();
                        if !trimmed.is_empty() {
                            info.saw_tool_name = true;
                            if self.spec.matches_tool_name(trimmed) {
                                info.needs_full = true;
                            }
                        }
                    }
                }
                "args" => {
                    info.needs_full |= map.next_value_seed(BgArgsSeed { spec: self.spec })?;
                }
                _ => {
                    let _: IgnoredAny = map.next_value()?;
                }
            }
        }
        Ok(info)
    }
}

struct BgArgsSeed {
    spec: ToolHoldSpec,
}

impl<'de> DeserializeSeed<'de> for BgArgsSeed {
    type Value = bool;

    fn deserialize<D: de::Deserializer<'de>>(self, deserializer: D) -> Result<bool, D::Error> {
        deserializer.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for BgArgsSeed {
    type Value = bool;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a tool arguments object or null")
    }

    fn visit_unit<E: de::Error>(self) -> Result<bool, E> {
        Ok(false)
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<bool, A::Error> {
        let mut matched = false;
        while let Some(key) = map.next_key::<Cow<'de, str>>()? {
            if self.spec.background_bool_keys.contains(&key.as_ref()) {
                // Only `false` and `null` are guaranteed non-background;
                // `true` or an unexpected type falls back to full parse.
                let val: Option<bool> = map.next_value()?;
                if val == Some(true) {
                    matched = true;
                }
            } else {
                let _: IgnoredAny = map.next_value()?;
            }
        }
        Ok(matched)
    }
}
