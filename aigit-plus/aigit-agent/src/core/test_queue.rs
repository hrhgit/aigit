//! Admission for direct shell checks. Cache configuration with the agent's
//! other settings, but check the actual executables only on a matching call.

use super::config::{Config, parse_bool};
use super::{check_cmd, place::Place};
use crate::contract::{Reply, ReplyCapabilities, ShellAction, Tool};
use aigit_plugin_kit::aigit::{Point, check_points_from_pairs};
use aigit_plugin_kit::platform;
use aigit_plugin_kit::plugin_path::{PluginLocator, parse_plugin_paths};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct TestQueue {
    enabled: bool,
    program: Option<PathBuf>,
    plugin_paths: Vec<String>,
}

impl TestQueue {
    pub(super) fn uses_key(key: &str) -> bool {
        matches!(
            key,
            "aigit.onevent"
                | "aigit.status"
                | "aigit.pluginpath"
                | "aigit.test.program"
                | "aigit.test.registered"
                | "aigit-setup.test.enabled"
                | "aigit-test.mode"
        )
    }

    pub(super) fn from_pairs(pairs: &[(String, Option<String>)]) -> Self {
        let value = |key: &str| {
            let (_, value) = pairs.iter().rev().find(|(k, _)| k == key)?;
            value.as_deref().map(str::trim)
        };
        let enabled = |key| value(key).is_none_or(|v| parse_bool(v) == Some(true));
        let points = [Point::OnEvent, Point::Status];
        if !enabled("aigit-agent.testqueue")
            || !enabled("aigit-setup.test.enabled")
            || value("aigit-test.mode").is_some_and(|v| {
                !v.eq_ignore_ascii_case("part") && !v.eq_ignore_ascii_case("all")
            })
            || !check_points_from_pairs("test", &points, "aigit test install", pairs).complete
        {
            return Self::default();
        }
        Self {
            enabled: true,
            program: value("aigit.test.program")
                .or_else(|| value("aigit.test.registered"))
                .map(PathBuf::from),
            plugin_paths: pairs
                .iter()
                .filter(|(key, _)| key == "aigit.pluginpath")
                .filter_map(|(_, path)| path.clone())
                .collect(),
        }
    }

    fn available(&self) -> bool {
        if platform::on_path("aigit").is_none() {
            return false;
        }
        let programs = self
            .program
            .iter()
            .map(|p| ("test".into(), p.clone()))
            .collect();
        let locator = PluginLocator::from_parts(parse_plugin_paths(&self.plugin_paths), programs);
        locator
            .find("test")
            .and_then(|path| platform::find_in_dir(path.parent()?, path.file_name()?.to_str()?))
            .is_some()
    }
}

pub(super) fn before(place: &Place, replies: ReplyCapabilities, tool: &Tool) -> Option<Reply> {
    let action = replies.shell?;
    let queue = &Config::load_for(place).test_queue;
    if !queue.enabled
        || tool.background == Some(true)
        || tool.has_write_paths()
        || std::env::var_os("AIGIT_TEST_PARENT_JOB").is_some_and(|v| !v.is_empty())
    {
        return None;
    }
    let command = check_cmd::queued_command(tool.command.as_deref()?)?;
    if !queue.available() {
        return None;
    }
    match action {
        ShellAction::Rewrite => Some(Reply::Rewrite { command }),
        ShellAction::Retry if replies.deny => Some(Reply::Deny {
            reason: format!("请在同一工作目录用本机测试队列重跑这条命令：\n{command}"),
        }),
        ShellAction::Retry => None,
    }
}
