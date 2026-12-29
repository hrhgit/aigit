//! 页面连接时核对插件快照。依据变化或到了常规刷新时间，
//! 快照用不上才运行插件命令。

use super::{Fetched, KNOWN_PLUGINS, PluginState, Ran, Source, run_aigit};
use aigit_plugin_kit::aigit::PluginLocator;
use aigit_plugin_kit::snapshot::{self, Inspection};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::OnceLock;

#[derive(Default)]
pub(super) struct PluginCache(BTreeMap<String, CachedPlugin>);

struct CachedPlugin {
    executable: Option<PathBuf>,
    inspection: Option<Inspection>,
    state: PluginState,
}

impl PluginCache {
    pub(super) fn states(&self) -> BTreeMap<String, PluginState> {
        self.0
            .iter()
            .map(|(name, plugin)| (name.clone(), plugin.state.clone()))
            .collect()
    }

    fn store(&mut self, name: String, plugin: CachedPlugin) -> bool {
        let changed = self
            .0
            .get(&name)
            .is_none_or(|old| old.state != plugin.state);
        self.0.insert(name, plugin);
        changed
    }
}

impl Source {
    /// 只问登记了 status 的插件和已知支持 status 的程序。
    fn plugin_names(&self) -> BTreeSet<String> {
        let mut names: BTreeSet<String> = KNOWN_PLUGINS.iter().map(|s| s.to_string()).collect();
        if let Ok(listed) = self.json(&["plugin", "ls"]) {
            for p in listed["plugins"].as_array().into_iter().flatten() {
                if p["point"] == "status"
                    && let Some(name) = p["name"].as_str().filter(|n| !n.is_empty())
                {
                    names.insert(name.to_string());
                }
            }
        }
        names.remove(crate::NAME);
        names
    }

    pub(super) fn refresh_plugins(&self, cache: &mut PluginCache, full: bool) -> bool {
        let mut changed = false;
        let names = if full {
            let names = self.plugin_names();
            cache.0.retain(|name, _| {
                let keep = names.contains(name);
                changed |= !keep;
                keep
            });
            names
        } else {
            // 定时核对只看已知插件。插件登记和无快照插件的状态走常规刷新。
            cache
                .0
                .iter()
                .filter(|(name, plugin)| {
                    accepts_snapshot(name)
                        && (plugin.inspection.is_some()
                            || self.git.data_dir.join(name).join(snapshot::FILE).is_file())
                })
                .map(|(name, _)| name.clone())
                .collect()
        };
        if names.is_empty() {
            return changed;
        }
        let locator = PluginLocator::load(&self.git);
        // 两个并行查询只取一次任务卡。派工只需等这份回答，无需等其他插件。
        let cards = OnceLock::new();
        let share = full && names.contains("card") && locator.find("card").is_some();
        std::thread::scope(|scope| {
            let mut pending = Vec::new();
            for name in names {
                let executable = locator.find(&name);
                let inspection = executable
                    .as_ref()
                    .filter(|_| accepts_snapshot(&name))
                    .and_then(|exe| {
                        snapshot::inspect(&self.git, &self.git.data_dir.join(&name), exe)
                    });
                if !full
                    && cache.0.get(&name).is_some_and(|old| {
                        old.executable == executable && old.inspection == inspection
                    })
                {
                    continue;
                }
                let state = if executable.is_none() {
                    Some(PluginState::Missing)
                } else {
                    inspection
                        .as_ref()
                        .and_then(|i| i.answer.clone())
                        .map(|value| {
                            let ran = Ran {
                                what: format!("aigit {name} status"),
                                ok: true,
                                value,
                                stderr: String::new(),
                            };
                            plugin_state(ran.into_json())
                        })
                };
                if let Some(state) = state {
                    changed |= cache.store(
                        name,
                        CachedPlugin {
                            executable,
                            inspection,
                            state,
                        },
                    );
                } else {
                    let cards = share.then_some(&cards);
                    pending.push(scope.spawn(move || {
                        let state = self.plugin_command(&name, cards);
                        (
                            name,
                            CachedPlugin {
                                executable,
                                inspection,
                                state,
                            },
                        )
                    }));
                }
            }
            for handle in pending {
                if let Ok((name, plugin)) = handle.join() {
                    changed |= cache.store(name, plugin);
                }
            }
        });
        changed
    }

    fn plugin_command(&self, name: &str, cards: Option<&OnceLock<Fetched>>) -> PluginState {
        let query = || self.json(&["card", "status", "--all-machines"]);
        let status = match name {
            "agent" | "bigfile" => self.json(&[name, "status", "--summary"]),
            "card" => cards.map_or_else(query, |c| c.get_or_init(query).clone()),
            "dispatch" => match cards.and_then(|c| c.get_or_init(query).as_ref().ok()) {
                Some(answer) if answer["installed"] != false && answer["sent"].is_array() => {
                    let input = answer.to_string();
                    run_aigit(
                        &self.cwd,
                        &["dispatch", "status", "--from-card"],
                        Some(input.as_bytes()),
                        self.timeout,
                    )
                    .and_then(Ran::into_json)
                }
                _ => self.json(&["dispatch", "status"]),
            },
            _ => self.json(&[name, "status"]),
        };
        plugin_state(status)
    }
}

/// 这两条命令有额外字段，普通 status 的回答不适用。
fn accepts_snapshot(name: &str) -> bool {
    !matches!(name, "agent" | "card")
}

fn plugin_state(status: Fetched) -> PluginState {
    match status {
        Ok(answer) if answer["installed"] == false && !plugin_has_live_state(&answer) => {
            PluginState::Missing
        }
        Ok(answer) => PluginState::Ok(answer),
        Err(e) => PluginState::Failed(e),
    }
}

/// 插件虽然回报 installed: false，只要它有活跃警报或留存话，就不按 Missing 丢弃。
fn plugin_has_live_state(v: &Value) -> bool {
    let non_empty = |k: &str| v[k].as_array().is_some_and(|a| !a.is_empty());
    non_empty("alarms") || non_empty("held")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn installed_false_with_live_alarms_or_held_is_not_treated_as_missing() {
        assert!(!plugin_has_live_state(&json!({
            "ok": true, "installed": false, "alarms": [], "held": []
        })));
        assert!(plugin_has_live_state(&json!({
            "ok": true, "installed": false,
            "alarms": [{"kind": "failing", "text": "x", "since": 1}],
            "held": []
        })));
        assert!(plugin_has_live_state(&json!({
            "ok": true, "installed": false,
            "alarms": [],
            "held": [{"key": "k", "dir": "/w", "reason": "no_agent", "since": 1}]
        })));
    }
}
