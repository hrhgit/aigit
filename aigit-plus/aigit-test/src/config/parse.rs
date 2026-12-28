//! Parsing and validation helpers for `aigit-test.*` git config keys.

use crate::config::{BlockConfig, Mode};
use crate::{Result, err};
use std::collections::BTreeMap;

pub(super) fn parse_block_entry(
    rest: &str,
    val: &str,
    blocks: &mut BTreeMap<String, BlockConfig>,
    block_paths: &mut BTreeMap<String, Vec<String>>,
    block_reports: &mut BTreeMap<String, Vec<String>>,
    block_reruns: &mut BTreeMap<String, String>,
    block_merges: &mut BTreeMap<String, String>,
) -> Result<()> {
    let Some((name, raw_field)) = rest.rsplit_once('.') else {
        return Ok(());
    };
    let field = raw_field.to_ascii_lowercase();
    if !matches!(
        field.as_str(),
        "cmd" | "paths" | "report" | "rerun" | "merge"
    ) {
        return Ok(());
    }
    if name.is_empty() {
        return err("config", "配置错误：块名不能为空");
    }
    if val.is_empty() {
        return Ok(());
    }
    let (name, val) = (name.to_string(), val.to_string());
    match field.as_str() {
        "cmd" => {
            blocks.insert(
                name.clone(),
                BlockConfig {
                    name,
                    cmd: val,
                    paths: vec![],
                    report: vec![],
                    rerun: None,
                    merge: None,
                },
            );
        }
        "paths" => block_paths.entry(name).or_default().push(val),
        "rerun" => {
            block_reruns.insert(name, val);
        }
        "merge" => {
            block_merges.insert(name, val);
        }
        _ => block_reports.entry(name).or_default().push(val),
    }
    Ok(())
}

pub(super) fn attach_block_reruns(
    blocks: &mut BTreeMap<String, BlockConfig>,
    reruns: BTreeMap<String, String>,
) -> Result<()> {
    for (name, cmd) in reruns {
        let Some(block) = blocks.get_mut(&name) else {
            return err(
                "config",
                format!("配置错误：块 {name} 配了 rerun，但没有配 aigit-test.block.{name}.cmd"),
            );
        };
        if block.report.is_empty() {
            return err(
                "config",
                format!("配置错误：块 {name} 配了 rerun，但没有配 aigit-test.block.{name}.report"),
            );
        }
        block.rerun = Some(cmd);
    }
    Ok(())
}

pub(super) fn attach_block_merges(
    blocks: &mut BTreeMap<String, BlockConfig>,
    merges: BTreeMap<String, String>,
) -> Result<()> {
    for (name, prefix) in merges {
        let Some(block) = blocks.get_mut(&name) else {
            return err(
                "config",
                format!("配置错误：块 {name} 配了 merge，但没有配 aigit-test.block.{name}.cmd"),
            );
        };
        let tail = block
            .cmd
            .strip_prefix(prefix.as_str())
            .and_then(|s| s.strip_prefix(|c: char| c.is_ascii_whitespace()))
            .map(str::trim)
            .filter(|t| !t.is_empty());
        let Some(tail) = tail else {
            return err(
                "config",
                format!(
                    "配置错误：块 {name} 的 cmd（{:?}）必须以 merge（{prefix:?}）开头并带参数",
                    block.cmd
                ),
            );
        };
        if tail.contains([';', '|', '&', '>', '<', '`', '\n', '\r']) || tail.contains("$(") {
            return err(
                "config",
                format!(
                    "配置错误：块 {name} 的 cmd 参数含 shell 组合符号，不能用于 merge：{tail:?}"
                ),
            );
        }
        block.merge = Some(prefix);
    }
    Ok(())
}

pub(super) fn attach_block_lists(
    blocks: &mut BTreeMap<String, BlockConfig>,
    lists: BTreeMap<String, Vec<String>>,
    field: &str,
) -> Result<()> {
    for (name, items) in lists {
        let Some(block) = blocks.get_mut(&name) else {
            return err(
                "config",
                format!("配置错误：块 {name} 配了 {field}，但没有配 aigit-test.block.{name}.cmd"),
            );
        };
        if field == "paths" {
            block.paths = items;
        } else {
            block.report = items;
        }
    }
    Ok(())
}

pub(super) fn parse_u64(key: &str, val: &str, positive_only: bool) -> Result<u64> {
    match val.parse::<u64>() {
        Ok(v) if !positive_only || v > 0 => Ok(v),
        _ => {
            let kind = if positive_only {
                "正整数"
            } else {
                "非负整数"
            };
            err(
                "config",
                format!("配置错误：{key} 必须是{kind}（当前：{val:?}）"),
            )
        }
    }
}

/// A git config boolean (`git config --type=bool` reads the same words).
pub(super) fn parse_bool(key: &str, raw: &str) -> Result<bool> {
    match raw.to_ascii_lowercase().as_str() {
        "true" | "yes" | "on" | "1" => Ok(true),
        "false" | "no" | "off" | "0" => Ok(false),
        _ => err(
            "config",
            format!("配置错误：{key} 要写 true 或 false（当前：{raw:?}）"),
        ),
    }
}

pub(super) fn parse_mode(raw: &str) -> Result<Mode> {
    match raw.to_ascii_lowercase().as_str() {
        "off" => Ok(Mode::Off),
        "part" => Ok(Mode::Part),
        "all" => Ok(Mode::All),
        other => err(
            "config",
            format!("配置错误：aigit-test.mode 不能是 {other:?}（只支持 off、part、all）"),
        ),
    }
}
