//! 报警、没送出的话、要人决定的事。
//!
//! 报警和话照插件的约定读：`status --json` 的 `alarms`、`held`（`aigit-agent` 的在每个目录
//! 下面）。要人决定的事用一条规则：从这些报警、队列和改动里挑出光靠 agent 办不了的，
//! 每件给出几个选项和各自的后果。第一版只列出来，不能在页面上点。

use super::Ctx;
use crate::fetch::PluginState;
use serde_json::{Value, json};

pub struct Alerts {
    pub alarms: Value,
    pub held: Value,
    pub decisions: Value,
}

pub fn build(ctx: &Ctx, queue: Option<&Value>, main: &Value) -> Alerts {
    // 坏了的落地前检查不拦落地，靠这里让人看见。
    let broken = queue.and_then(|q| q["alarms"].as_array());
    let mut alarms: Vec<Value> = (broken.into_iter().flatten())
        .map(|a| {
            json!({"kind": a["alarm"], "plugin": a["by"], "text": a["text"],
                   "since": a["first_seen"]})
        })
        .collect();
    let mut held = vec![];
    for (name, state) in &ctx.raw.plugins {
        let PluginState::Ok(v) = state else { continue };
        let mut take = |v: &Value, dir: &Value| {
            for a in v["alarms"].as_array().into_iter().flatten() {
                let mut a = a.clone();
                a["plugin"] = json!(name);
                if a["dir"].is_null() && !dir.is_null() {
                    a["dir"] = dir.clone();
                }
                alarms.push(a);
            }
            for h in v["held"].as_array().into_iter().flatten() {
                let mut h = h.clone();
                h["plugin"] = json!(name);
                held.push(h);
            }
        };
        // `aigit-agent` 的顶层 `alarms` 包含各目录汇总（带 `dir`）和仓库级警报（不带 `dir`，
        // 如 `corrupt_state`）。有 `dirs` 时从各目录收目录级警报与 `held`（不重复收汇总），
        // 同时仍收顶层不带 `dir` 的仓库级警报。
        match v["dirs"].as_array() {
            Some(dirs) => {
                dirs.iter().for_each(|d| take(d, &d["dir"]));
                for a in v["alarms"].as_array().into_iter().flatten() {
                    if a["dir"].is_null() {
                        let mut a = a.clone();
                        a["plugin"] = json!(name);
                        alarms.push(a);
                    }
                }
            }
            None => take(v, &Value::Null),
        }
    }
    let by_since = |a: &Value, b: &Value| b["since"].as_i64().cmp(&a["since"].as_i64());
    alarms.sort_by(by_since);
    held.sort_by(by_since);
    let decisions = decisions(ctx, &alarms, main);
    Alerts {
        alarms: Value::Array(alarms),
        held: Value::Array(held),
        decisions: Value::Array(decisions),
    }
}

fn option(label: &str, effect: &str) -> Value {
    json!({"label": label, "effect": effect})
}

fn decision(kind: &str, title: String, detail: Value, since: &Value, options: Vec<Value>) -> Value {
    json!({"kind": kind, "title": title, "detail": detail, "since": since, "options": options})
}

fn decisions(ctx: &Ctx, alarms: &[Value], main: &Value) -> Vec<Value> {
    let mut out = vec![];
    // 会话结束了，目录里还有没办完的事：没人接着做就一直挂着。
    for a in alarms.iter().filter(|a| a["kind"] == "session_ended") {
        let dir = a["dir"].as_str().unwrap_or("?");
        out.push(decision(
            "session_ended",
            format!("{dir} 的会话结束了，还有没办完的事"),
            a["text"].clone(),
            &a["since"],
            vec![
                option(
                    "开一个会话接着做",
                    "话和没落地的修改都还在，新会话改到有关的文件时会看到",
                ),
                option(
                    "丢掉这些修改（aigit abandon）",
                    "主干没有的内容先留备份再丢，改动关掉",
                ),
                option("先不管", "一直挂在这个目录上，报警不会消失"),
            ],
        ));
    }
    // 落地在等一个插件的回答。
    let entries = main["queue"].as_array().into_iter().flatten();
    for e in entries.filter(|e| e["state"] == "waiting") {
        let title = e["change"]["title"]
            .as_str()
            .or(e["message"].as_str())
            .unwrap_or("");
        out.push(decision(
            "waiting",
            format!("落地请求 {} 在等：{title}", e["entry"]),
            e["detail"].clone(),
            &e["updated"],
            vec![
                option("等着", "等的那件事办完，插件会让它重问"),
                option(
                    "重问一次（aigit queue retry）",
                    "撤掉“还要等”的结论，让检查程序重新看一次",
                ),
                option("取消（aigit queue cancel）", "这次不落了，改动照旧开着"),
            ],
        ));
    }
    // 主干测坏了，又找不到是哪次落地、或者那个改动已经没人在做了。时好时坏（flaky）不怪某次落地，不报此决策卡。
    let tests = &main["tests"];
    for f in tests["failures"].as_array().into_iter().flatten() {
        if f["state"] == "flaky" || !f["culprit_landing"]["fixer"].is_null() {
            continue;
        }
        let block = f["block"].as_str().unwrap_or("?");
        let culprit = &f["culprit_landing"]["commit"];
        let external = f["culprit_landing"]["external"] == true;
        let what = match culprit.as_str() {
            Some(c) if external => format!("坏在非落地提交 {}", crate::short_id(c)),
            Some(c) => format!("坏在 {}，那个改动已经没人在做", crate::short_id(c)),
            None => "还没找到是哪次落地".to_string(),
        };
        out.push(decision(
            "tests_failing",
            format!("主干的测试 {block} 坏了，{what}"),
            json!(format!("连续 {} 次没修好", f["subsequent_failures"])),
            &f["updated_at"],
            vec![
                option("派一个人修", "在一个目录里修好后落地，测试过了报警自己消失"),
                option(
                    "撤回那次落地（aigit revert）",
                    "主干加一个撤回提交，各工作目录照常跟随主干",
                ),
                option("先不管", "后面的落地照常进主干，测试一直是坏的"),
            ],
        ));
    }
    // 改动还开着，交上它的目录已经没了。
    let open = ctx.changes.and_then(|c| c["changes"].as_array());
    for c in open.into_iter().flatten().filter(|c| c["state"] == "open") {
        let id = c["id"].as_str().unwrap_or("");
        let Some(show) = ctx.show(id) else { continue };
        if show["dir"]["gone"] != true {
            continue;
        }
        out.push(decision(
            "dir_gone",
            format!(
                "改动 {} 的目录没了",
                c["title"].as_str().unwrap_or(crate::short_id(id))
            ),
            show["dir"]["path"].clone(),
            &show["version"]["created"],
            vec![
                option("关掉（aigit close）", "不再和别人算冲突，记过的版本还在"),
                option("落地它最新的一版", "在一个目录里取回这一版再 aigit land"),
                option("先留着", "它照样和别的改动算冲突"),
            ],
        ));
    }
    out
}
