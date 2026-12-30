//! 快捷词只在发卡时展开，任务卡和自动派工规则保存完整配置。
use crate::card::Plan;
use aigit_plugin_kit::{Global, Result, err, git::Git};
use serde::Serialize;
use serde_json::json;
use std::collections::BTreeSet;

pub const KEY: &str = "aigit-card.modelAlias";

#[derive(Serialize)]
struct Alias {
    name: String,
    to: String,
    model: String,
    effort: String,
}

fn read(git: &Git) -> Result<Vec<Alias>> {
    let mut names = BTreeSet::new();
    let mut aliases = Vec::new();
    for value in git.config_all(KEY)? {
        let fields: Vec<_> = value.split_whitespace().collect();
        let [name, to, model, effort] = fields.as_slice() else {
            return err(
                "config",
                format!("{KEY} 要写成「快捷词 宿主 完整模型名 强度」，收到 {value:?}"),
            );
        };
        if !names.insert(name.to_string()) {
            return err("config", format!("{KEY} 重复定义了快捷词 {name}"));
        }
        aliases.push(Alias {
            name: name.to_string(),
            to: to.to_string(),
            model: model.to_string(),
            effort: effort.to_string(),
        });
    }
    Ok(aliases)
}

pub fn list(global: &Global, git: &Git) -> Result<()> {
    let aliases = read(git)?;
    let mut lines = Vec::new();
    for alias in &aliases {
        lines.push(format!(
            "{} → {} / {} / {}",
            alias.name, alias.to, alias.model, alias.effort
        ));
    }
    if lines.is_empty() {
        lines.push(format!(
            "还没有模型快捷词。用 aigit settings set {KEY} '快捷词 宿主 完整模型名 强度' 设置"
        ));
    }
    global.say(json!({"ok":true,"aliases":aliases}), lines.join("\n"));
    Ok(())
}

pub fn expand(git: &Git, plan: &mut Plan) -> Result<()> {
    let (None, Some(name)) = (&plan.to, &plan.model) else {
        return Ok(());
    };
    let Some(alias) = read(git)?.into_iter().find(|alias| alias.name == *name) else {
        return err(
            "usage",
            format!("没有约定模型快捷词 {name}。用 aigit card aliases 查看，或加 --to 指定宿主"),
        );
    };
    plan.to = Some(alias.to);
    plan.model = Some(alias.model);
    plan.effort.get_or_insert(alias.effort);
    Ok(())
}
