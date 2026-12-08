//! 把拿到的原始数据整理成页面要的样子：`GET /api/state` 的回答。纯计算，不跑命令。
//!
//! 字段固定，只加不改。拿不到的那一块是 `null`（页面上写“没有数据”），不让整个回答出错；
//! 出错的命令列在 `errors` 里。

mod alerts;
mod dirs;
mod main_line;

use crate::fetch::{Fetched, PluginState, Raw};
use serde_json::{Value, json};

/// 整理一遍。`now` 是现在的 Unix 秒，判断会话忙闲用。
pub fn build(raw: &Raw, now: i64) -> Value {
    let mut errors = vec![];
    let mut take = |what: &str, f: &Option<Fetched>| -> Option<Value> {
        match f {
            Some(Ok(v)) => Some(v.clone()),
            Some(Err(e)) => {
                errors.push(json!({"what": what, "message": e}));
                None
            }
            None => None,
        }
    };
    let changes = take("ls", &raw.changes);
    let dirs = take("dirs", &raw.dirs);
    let queue = take("queue", &raw.queue);
    let landings = take("landings", &raw.landings);
    for (id, show) in &raw.shows {
        if let Err(e) = show {
            errors.push(json!({"what": format!("show {}", crate::short_id(id)), "message": e}));
        }
    }
    let mut plugins = vec![];
    for (name, state) in &raw.plugins {
        let (state, error) = match state {
            PluginState::Missing => ("missing", Value::Null),
            PluginState::Failed(e) => {
                errors.push(json!({"what": format!("{name} status"), "message": e}));
                ("failed", json!(e))
            }
            PluginState::Ok(_) => ("ok", Value::Null),
        };
        plugins.push(json!({"name": name, "state": state, "error": error}));
    }

    let ctx = Ctx {
        raw,
        now,
        changes: changes.as_ref(),
    };
    let (machines, conflicts) = dirs::build(&ctx, dirs.as_ref());
    let main = main_line::build(&ctx, queue.as_ref(), landings.as_ref());
    let alerts = alerts::build(&ctx, &main);
    json!({
        "ok": true,
        "time": now,
        "machines": machines,
        "conflicts": conflicts,
        "crosscheck": dirs::crosscheck(&ctx),
        "main": main,
        "alarms": alerts.alarms,
        "held": alerts.held,
        "decisions": alerts.decisions,
        "plugins": plugins,
        "errors": errors,
    })
}

/// 整理时大家都要看的东西。
pub(crate) struct Ctx<'a> {
    pub raw: &'a Raw,
    pub now: i64,
    pub changes: Option<&'a Value>,
}

impl Ctx<'_> {
    /// 插件问到的 `status --json`；没装或没成是 `None`。
    pub fn plugin(&self, name: &str) -> Option<&Value> {
        match self.raw.plugins.get(name) {
            Some(PluginState::Ok(v)) => Some(v),
            _ => None,
        }
    }

    /// 一个改动的 `show`。
    pub fn show(&self, change: &str) -> Option<&Value> {
        self.raw.shows.get(change).and_then(|s| s.as_ref().ok())
    }

    /// `ls` 里的一个改动。
    pub fn change(&self, change: &str) -> Option<&Value> {
        let list = self.changes?["changes"].as_array()?;
        list.iter().find(|c| c["id"] == change)
    }

    /// 一个改动是谁：有三段名字就用 `who`，没有退回 `name`。
    pub fn who(&self, change: &str) -> (Value, String) {
        let from_show = self.show(change).map(|s| &s["change"]);
        let c = from_show.or_else(|| self.change(change));
        let who = c.map(|c| c["who"].clone()).unwrap_or(Value::Null);
        let name = c.and_then(|c| c["name"].as_str()).unwrap_or("");
        let text = who_text(&who, name);
        (who, text)
    }

    /// 一个改动的标题。
    pub fn title(&self, change: &str) -> Value {
        let c = self
            .show(change)
            .map(|s| &s["change"])
            .or_else(|| self.change(change));
        c.map(|c| c["title"].clone()).unwrap_or(Value::Null)
    }

    /// 一个改动是从哪个目录交上来的。
    pub fn dir_of(&self, change: &str) -> Value {
        self.show(change)
            .map(|s| s["dir"]["path"].clone())
            .unwrap_or(Value::Null)
    }

    /// 改动的简短样子：号、标题、谁、目录。
    pub fn brief(&self, change: &str) -> Value {
        let (who, text) = self.who(change);
        json!({
            "change": change, "title": self.title(change), "who": who, "who_text": text,
            "dir": self.dir_of(change),
        })
    }
}

/// 三段名字给人看的写法：`alice@laptop/claude#5f3a`，没有 agent 时 `alice@laptop`
/// （见 `docs/core/names.md`）。没有 `who` 时就是 `name`。
pub fn who_text(who: &Value, name: &str) -> String {
    let Some(n) = who["name"].as_str().filter(|s| !s.is_empty()) else {
        return name.to_string();
    };
    let mut text = n.to_string();
    if let Some(m) = who["machine"].as_str().filter(|s| !s.is_empty()) {
        text.push('@');
        text.push_str(m);
    }
    if let Some(agent) = who["agent"].as_str().filter(|s| !s.is_empty()) {
        let (host, session) = agent.split_once('/').unwrap_or((agent, ""));
        text.push('/');
        text.push_str(host);
        if !session.is_empty() {
            text.push('#');
            text.extend(session.chars().take(4));
        }
    }
    text
}

#[cfg(test)]
mod tests;
