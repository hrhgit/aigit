//! 统一设置：主干上的 `.aigit/config` 由各机自动采用并盖过本机的同名设置
//! （见 `docs/plus/settings.md`）。

pub mod adopt;
pub mod edit;
mod include;
pub mod list;
pub mod machines;
mod manifest;
pub mod plugins;

use crate::parallel::map_parallel;
use crate::{Result, config, program};
use aigit_plugin_kit::git::Git;
pub use aigit_plugin_kit::settings::MANIFEST;
use aigit_plugin_kit::settings::{Kind, Scope, Setting, parse_answer};
use std::collections::BTreeSet;
use std::path::Path;
use std::process::{Command, Stdio};

/// 看和改设置的程序。
pub const PROGRAM: &str = "aigit-settings";

/// 不是 `aigit` 的键里只收这一个：它决定合并出来的内容，各机要一样。
const MERGE_DEFAULT: &str = "merge.default";

/// `aigit.*` 里不当成设置的：主干分支由 `aigit init` 定，其余是安装时记下的结果。
pub const NOT_SETTINGS: [&str; 8] = [
    "aigit.main",
    "aigit.onEvent",
    "aigit.status",
    "aigit.mainHookChained",
    "aigit.*.program",
    "aigit.*.registered",
    "aigit.*.events",
    "aigit.daemon.*",
];

/// 内核和命令行自己的设置（`docs/plugins/kernel-interface/README.md` 的配置表）。
pub fn builtin() -> Vec<Setting> {
    let of = |scope, kind, key: &str, title: &str| {
        let group = match scope {
            Scope::Repo => "检查与自动化",
            Scope::Machine => "这台机器",
        };
        Setting::new(scope, kind, &format!("aigit.{key}"), group, title)
    };
    let machine = |kind, key, title| of(Scope::Machine, kind, key, title);
    let seconds = |key, default, title| machine(Kind::Number, key, title).default(default);
    vec![
        of(Scope::Repo, Kind::List, "preLand", "落地前要通过的检查"),
        of(Scope::Repo, Kind::Switch, "follow", "自动跟上主干").default("true"),
        machine(Kind::Text, "name", "作者名"),
        machine(Kind::Text, "email", "作者邮箱"),
        machine(Kind::Text, "machineName", "机器名"),
        machine(Kind::List, "pluginPath", "先在哪些目录里找插件"),
        machine(Kind::Switch, "mainHook", "主检出的 git 钩子").default("true"),
        machine(Kind::Text, "followCommand", "代写工作目录的命令"),
        seconds("followTimeout", "120", "代写命令的超时秒数"),
        seconds("hookTimeout", "3600", "落地前检查的超时秒数"),
        seconds("recordAfter", "600", "多久没记就补记，秒"),
        seconds("reaskAfter", "600", "检查没结论时多久重问，秒"),
        seconds("queueAlarm", "1800", "排队多久算太久，秒"),
        seconds("eventTimeout", "60", "送一次事件的超时秒数"),
        seconds("eventRetry", "60", "送事件失败后多久重试，秒"),
        seconds("pluginStatusTimeout", "10", "问一个插件情况的超时秒数"),
    ]
}

/// 内核的加上这台机器上各插件报出来的。没装、或没有 `settings` 命令的插件没有。
pub fn declared(git: &Git, start: &Path) -> Result<Vec<Setting>> {
    let mut all = builtin();
    let names: Vec<String> = programs(git, start)?.into_iter().collect();
    for settings in map_parallel(&names, |name| {
        let found = program::resolve_at(Some(git), name, Some(start)).ok()?;
        let mut said = ask(found.selected().ok()?, start)?;
        said.iter_mut().for_each(|s| s.plugin.clone_from(name));
        Some(said)
    }) {
        all.extend(settings.into_iter().flatten());
    }
    Ok(all)
}

/// 可能有设置的插件：一起装的、单独装的，和这个仓库登记过的。
fn programs(git: &Git, start: &Path) -> Result<BTreeSet<String>> {
    let known = config::available_plugins_at(Some(start))?;
    let mut names: BTreeSet<String> = known.iter().map(|p| p.as_str().into()).collect();
    names.insert(crate::multi::MULTI_NAME.into());
    for (key, _) in git.config_regexp(r"^aigit\..*\.registered$")? {
        let name = key.strip_prefix("aigit.");
        names.extend(
            name.and_then(|n| n.strip_suffix(".registered"))
                .map(str::to_string),
        );
    }
    // 和 git 找 `git-*` 一样看同一个目录里有哪些。名字里还有 `-` 的是别的程序的部件。
    let beside = program::self_bin_dir().and_then(|dir| std::fs::read_dir(dir).ok());
    for entry in beside.into_iter().flatten().flatten() {
        let file = entry.file_name().to_string_lossy().into_owned();
        let stem = file.strip_suffix(std::env::consts::EXE_SUFFIX);
        let name = stem.and_then(|s| s.strip_prefix("aigit-"));
        let plain = |n: &&str| !n.is_empty() && n.bytes().all(|b| b.is_ascii_alphanumeric());
        names.extend(name.filter(plain).map(str::to_string));
    }
    for own in [crate::NAME, "settings"] {
        names.remove(own);
    }
    Ok(names)
}

fn ask(program: &Path, start: &Path) -> Option<Vec<Setting>> {
    let mut cmd = Command::new(program);
    cmd.args(["settings", "--json"])
        .env("AIGIT_SETTINGS_PROBE", "1")
        .current_dir(start)
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    parse_answer(&cmd.output().ok()?.stdout)
}

fn find<'a>(all: &'a [Setting], key: &str) -> Option<&'a Setting> {
    // 写全名字的优先于带 `*` 的。
    let mut hits = all.iter().filter(|s| s.matches(key));
    let first = hits.next()?;
    Some(hits.find(|s| !s.grouped()).unwrap_or(first))
}

fn is_program_record(key: &str) -> bool {
    let of = |pattern| Setting::new(Scope::Machine, Kind::Text, pattern, "", "");
    NOT_SETTINGS.iter().any(|pattern| of(pattern).matches(key))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 内核加一项配置，就要在这里说清它归谁，或者不当成设置。
    #[test]
    fn every_kernel_config_key_is_placed() {
        let doc = include_str!("../../../../docs/plugins/kernel-interface/README.md");
        let keys: Vec<String> = doc
            .lines()
            .filter_map(|line| line.strip_prefix("| `aigit."))
            .filter_map(|rest| rest.split_once('`'))
            .map(|(key, _)| format!("aigit.{}", key.replace("<name>", "x")))
            .collect();
        assert!(keys.len() > 20, "{keys:?}");
        let all = builtin();
        for key in &keys {
            let placed =
                usize::from(is_program_record(key)) + all.iter().filter(|s| s.matches(key)).count();
            assert_eq!(placed, 1, "{key}");
        }
        assert_eq!(keys.len(), all.len() + NOT_SETTINGS.len());
    }
}
