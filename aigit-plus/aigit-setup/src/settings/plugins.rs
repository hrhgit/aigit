//! 插件清单：仓库定装哪些，本机照着装上或撤掉登记。只影响本机的插件不在里面。

use super::{adopt, declared, manifest};
use crate::config::{self, Plugin, Role, SavedConfig};
use crate::repo::RepoContext;
use crate::{Result, follow, on_event, program};
use aigit_plugin_kit::git::Git;
use aigit_plugin_kit::settings::{Setting, enabled_key, normalize_key};
use manifest::Values;
use std::path::Path;

/// 仓库定的插件清单，和这台机器对得上多少。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RepoPlugins {
    pub wanted: Vec<Plugin>,
    /// 由仓库关着、这台机器上还登记着的。
    pub extra: Vec<Plugin>,
    /// 要装、这台机器上却没有程序的。
    pub missing: Vec<String>,
    /// 由仓库定的全部，开的关的都算。
    pub governed: Vec<String>,
}

/// 主干上没有仓库设置时是 `None`，各机照旧自己定。
pub fn read(git: &Git, start: &Path, revision: &str) -> Result<Option<RepoPlugins>> {
    let sources = manifest::sources(git, revision)?;
    let Some(blob) = sources.get(super::MANIFEST) else {
        return Ok(None);
    };
    let values = manifest::read(git, blob)?;
    let mut found = RepoPlugins::default();
    for (name, on) in choices(&declared(git, start)?, &values) {
        let plugin = config::known_plugin(&name, Some(start))?;
        found.governed.push(name.clone());
        if !on {
            if registered_here(git, &name)? {
                found.extra.push(plugin);
            }
        } else if program::resolve_at(Some(git), &name, Some(start))?.can_run() {
            found.wanted.push(plugin);
        } else {
            found.missing.push(name);
        }
    }
    Ok(Some(found))
}

/// 由仓库定装不装、这台机器上却没有程序来报的：默认装的那几个，和仓库里写着的。
pub fn undeclared(all: &[Setting], values: &Values) -> Vec<Setting> {
    let any = Setting::enabled("*", false, "");
    let written = values.keys().filter(|key| any.matches(key));
    let written = written.filter_map(|key| key.split_once('.')?.1.rsplit_once('.'));
    let defaults = Role::Local.default_plugins();
    let mut found: Vec<Setting> = Vec::new();
    for (name, on) in defaults
        .iter()
        .map(|plugin| (plugin.as_str(), true))
        .chain(written.map(|(name, _)| (name, false)))
    {
        let key = enabled_key(name);
        if !all.iter().chain(&found).any(|s| s.key == key) {
            let mut switch = Setting::enabled(name, on, "这台机器没有它的程序");
            switch.plugin = name.into();
            found.push(switch);
        }
    }
    found
}

/// 每个由仓库定的插件开不开：默认那几个在前，其余按名字排。
pub fn choices(all: &[Setting], values: &Values) -> Vec<(String, bool)> {
    let more = undeclared(all, values);
    let switches = all.iter().chain(&more);
    let mut found: Vec<(String, bool)> = switches
        .filter(|s| s.key == enabled_key(&s.plugin))
        .map(|s| {
            let written = values.get(&normalize_key(&s.key)).and_then(|v| v.last());
            let value = written.or(s.default.as_ref());
            let on = value.and_then(|v| s.is_on(v)).unwrap_or(false);
            (s.plugin.clone(), on)
        })
        .collect();
    let defaults = Role::Local.default_plugins();
    let place = |name: &str| defaults.iter().position(|p| p.as_str() == name);
    found.sort_by_key(|(name, _)| (place(name).unwrap_or(usize::MAX), name.clone()));
    found
}

/// 本机装着、和默认不一样的。第一次建仓库设置时带上，免得一建就把正在用的撤掉。
pub fn used_here(git: &Git, all: &[Setting]) -> Result<Values> {
    let mut used = Values::new();
    // 没跑过 `aigit setup` 的机器什么都没登记，不能当成全关着。
    if !on_event::is_registered_any(git)? {
        return Ok(used);
    }
    // 没装上的可能只是这台机器装不了，说过不要的才算关。
    let saved = SavedConfig::load(Some(git))?;
    let listed = |list: &Option<Vec<Plugin>>, name: &str| {
        list.as_ref()
            .map(|list| list.iter().any(|p| p.as_str() == name))
    };
    for (name, default) in choices(all, &Values::new()) {
        let refused =
            listed(&saved.skip, &name) == Some(true) || listed(&saved.only, &name) == Some(false);
        let here = if default {
            !refused
        } else {
            registered_here(git, &name)?
        };
        if here != default {
            let key = normalize_key(&enabled_key(&name));
            used.insert(key, vec![here.to_string()]);
        }
    }
    Ok(used)
}

/// 缺程序时给人看的一句话。
pub fn missing_text(missing: &[String]) -> Option<String> {
    (!missing.is_empty()).then(|| {
        let names = missing.join("、");
        format!("这台机器没有这些插件的程序：{names}。仓库的其他设置照常生效，装上程序后会自动登记")
    })
}

fn registered_here(git: &Git, name: &str) -> Result<bool> {
    for key in ["aigit.onEvent", "aigit.status"] {
        if git.config_all(key)?.iter().any(|v| v.trim() == name) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// 照仓库的清单装上、撤掉，返回动没动和缺哪些程序。没跑过 `aigit setup` 的机器不动。
pub(super) fn sync(git: &Git, start: &Path) -> Result<(bool, Vec<String>)> {
    if !adopt::is_registered(git)? || !on_event::is_registered_any(git)? {
        return Ok((false, Vec::new()));
    }
    let ctx = RepoContext::inspect(start)?;
    let saved = SavedConfig::load_repo(&ctx, None)?;
    if saved.repo.is_none() {
        return Ok((false, Vec::new()));
    }
    let resolved = config::resolve_at(
        &saved,
        None,
        config::FilterArgs::default(),
        Some(&ctx.start),
    )?;
    let changed = follow::run(ctx, &resolved)?;
    Ok((changed, resolved.missing))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_repository_decides_over_defaults_and_unknown_plugins_are_kept() {
        let mut card = Setting::enabled("card", true, "");
        card.plugin = "card".into();
        let mut dispatch = Setting::enabled("dispatch", false, "");
        dispatch.plugin = "dispatch".into();
        let values = Values::from([
            ("aigit-setup.card.enabled".into(), vec!["false".into()]),
            ("aigit-setup.my-own.enabled".into(), vec!["true".into()]),
            ("aigit-setup.role".into(), vec!["local".into()]),
        ]);
        let got = choices(&[card, dispatch], &values);
        let of = |name: &str| got.iter().find(|(n, _)| n == name).map(|(_, on)| *on);
        assert_eq!(of("card"), Some(false));
        assert_eq!(of("dispatch"), Some(false));
        assert_eq!(of("my-own"), Some(true));
        assert_eq!(of("test"), Some(true));
        assert_eq!(of("role"), None);
    }
}
