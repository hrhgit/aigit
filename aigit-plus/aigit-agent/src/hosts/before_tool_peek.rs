//! Fast-path `BeforeTool` peek using `serde` to borrow only the hook name, tool
//! name, and host-declared `background_bool_keys` while skipping all other
//! fields via `IgnoredAny` (no `Value` tree allocation, single `ToolHoldSpec`
//! table, same hook-name conflict rule).

use super::{USAGE_ERR_PREFIX, resolve_hook_name};
use crate::contract::{Host, ToolHoldSpec};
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

#[cfg(test)]
mod tests {
    use super::{Peek, check};
    use crate::hosts;

    #[test]
    fn serde_peek_skips_non_hold_and_catches_conflicts_and_escapes() {
        let claude = hosts::by_name("claude").unwrap();
        let big = format!(
            r#"{{"tool_input":{{"file_path":"a.rs","content":"{} \"Bash\" \"run_in_background\": true"}},"tool_name":"Edit"}}"#,
            "x".repeat(64 * 1024)
        );
        assert_eq!(
            check(&*claude, Some("PreToolUse"), big.as_bytes()),
            Peek::Skip("PreToolUse".into())
        );
        assert_eq!(
            check(
                &*claude,
                Some("PreToolUse"),
                br#"{"tool_name":"Edit","tool_input":{"name":"Bash","run_in_background":false}}"#
            ),
            Peek::Skip("PreToolUse".into())
        );
        assert_eq!(
            check(
                &*claude,
                Some("PreToolUse"),
                br#"{"tool_name":"Write","tool_input":{"file_path":"a.rs","content":"hi"}}"#
            ),
            Peek::FullParse
        );
        assert_eq!(
            check(
                &*claude,
                Some("PreToolUse"),
                br#"{"tool_input":{"command":"ls"},"tool_name":"Bash"}"#
            ),
            Peek::FullParse
        );
        assert_eq!(
            check(
                &*claude,
                Some("PreToolUse"),
                br#"{"tool_name":"Agent","tool_input":{"run_in_background":true}}"#
            ),
            Peek::FullParse
        );
        // Unicode escapes are decoded properly by serde.
        assert_eq!(
            check(
                &*claude,
                Some("PreToolUse"),
                br#"{"tool_\u006eame":"Edit","tool_input":{}}"#
            ),
            Peek::Skip("PreToolUse".into())
        );
        assert_eq!(
            check(
                &*claude,
                Some("PreToolUse"),
                br#"{"tool_name":"Ba\u0073h","tool_input":{}}"#
            ),
            Peek::FullParse
        );
        assert_eq!(
            check(&*claude, Some("PreToolUse"), br#"{broken json"#),
            Peek::FullParse
        );
        // Hook-name conflict is caught even on non-hold BeforeTool payloads.
        assert!(matches!(
            check(
                &*claude,
                Some("PreToolUse"),
                br#"{"hook_event_name":"PostToolUse","tool_name":"Read","tool_input":{}}"#
            ),
            Peek::UsageError(_)
        ));
    }

    #[test]
    fn serde_peek_handles_agy_and_dsh_whole_file_and_hold_tools() {
        let agy = hosts::by_name("agy").unwrap();
        assert_eq!(
            check(
                &*agy,
                Some("PreToolUse"),
                br#"{"toolCall":{"name":"edit_file","args":{"Replacement":"run_command IsDaemon: true"}}}"#
            ),
            Peek::Skip("PreToolUse".into())
        );
        assert_eq!(
            check(
                &*agy,
                Some("PreToolUse"),
                br#"{"toolCall":{"name":"write_to_file","args":{"TargetFile":"a.rs"}}}"#
            ),
            Peek::FullParse
        );
        assert_eq!(
            check(
                &*agy,
                Some("PreToolUse"),
                br#"{"toolCall":{"name":"write_file","args":{"Path":"a.rs"}}}"#
            ),
            Peek::FullParse
        );
        assert_eq!(
            check(
                &*agy,
                None,
                br#"{"hookEventName":"PreToolUse","toolCall":{"name":"read_file","args":{"Path":"a.rs"}}}"#
            ),
            Peek::Skip("PreToolUse".into())
        );
        assert_eq!(
            check(
                &*agy,
                Some("PreToolUse"),
                br#"{"toolCall":{"name":"run_command","args":{"CommandLine":"ls"}}}"#
            ),
            Peek::FullParse
        );
        assert_eq!(
            check(
                &*agy,
                Some("PreToolUse"),
                br#"{"toolCall":{"name":"custom","args":{"IsDaemon":true}}}"#
            ),
            Peek::FullParse
        );

        let dsh = hosts::by_name("dsh").unwrap();
        assert_eq!(
            check(
                &*dsh,
                Some("before-tool"),
                br#"{"tool_name":"subagent","tool_input":{"prompt":"hi"}}"#
            ),
            Peek::Skip("before-tool".into())
        );
        assert_eq!(
            check(
                &*dsh,
                Some("before-tool"),
                br#"{"tool_name":"write","tool_input":{"file_path":"a.rs"}}"#
            ),
            Peek::FullParse
        );
        assert_eq!(
            check(
                &*dsh,
                Some("before-tool"),
                br#"{"tool_name":"subagent","tool_input":{"run_in_background":true}}"#
            ),
            Peek::FullParse
        );
    }
}
