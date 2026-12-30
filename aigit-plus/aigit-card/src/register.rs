//! 登记任务卡，以及它归仓库管的设置。

use aigit_plugin_kit::aigit::{
    Point, RegistrationItem, RegistrationReport, RegistrationSpec, check_registration,
};
use aigit_plugin_kit::settings::{self, Kind, Scope, Setting, shared, shared_refresh};
use aigit_plugin_kit::{Global, Result, git::Git};
use serde_json::json;

/// 前三项只是本机登记。后两项是共享，仓库统一管设置时由仓库定，不写本机。
const KEYS: [(&str, &str); 5] = [
    ("aigit-agent.turnstart.card", "v1"),
    ("aigit-agent.onwrite.card", "v1"),
    ("aigit-agent.origin.card", "v1"),
    ("aigit-multi.fact.card", "v1:both"),
    ("aigit-multi.factRefresh.card", "60"),
];

pub fn declared() -> Vec<Setting> {
    vec![
        Setting::enabled("card", true, "开工前写任务卡，看别人在做什么"),
        Setting::new(
            Scope::Repo,
            Kind::List,
            crate::aliases::KEY,
            "任务卡",
            "派卡快捷词，每条写「快捷词 宿主 完整模型名 强度」",
        ),
        shared("card", true, "任务卡"),
        shared_refresh("card", KEYS[4].1, "隔多少秒整理一次任务卡"),
    ]
}

/// 由这台机器自己写的那几项。
fn own_keys(git: &Git) -> Result<&'static [(&'static str, &'static str)]> {
    Ok(if settings::managed(git)? {
        &KEYS[..3]
    } else {
        &KEYS
    })
}

pub fn register(global: &Global, git: &Git, on: bool) -> Result<()> {
    let result = git.set_registered_points("card", &[Point::Status], on)?;
    let mut changed = false;
    let keys = if on { own_keys(git)? } else { &KEYS };
    for &(key, value) in keys {
        if on {
            if git.config_local(key)?.as_deref() != Some(value) {
                git.set_local_config(key, value)?;
                changed = true;
            }
        } else {
            changed |= git.unset_local_config(key)?;
        }
    }
    global.say(
        json!({"ok":true,"installed":on,"changed":changed||result["changed"]==true}),
        if on {
            "已登记任务卡"
        } else {
            "已撤掉任务卡登记"
        },
    );
    Ok(())
}

pub fn check(git: &Git) -> Result<RegistrationReport> {
    let mut items = vec![RegistrationItem::Point(Point::Status)];
    let keys = own_keys(git)?.iter();
    items.extend(keys.map(|&(key, value)| RegistrationItem::ConfigEquals { key, value }));
    check_registration(
        git,
        &RegistrationSpec {
            plugin: "card",
            items: &items,
            fix: "aigit card install",
        },
    )
}
