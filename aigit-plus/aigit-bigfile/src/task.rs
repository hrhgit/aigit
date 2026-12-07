//! `aigit bigfile task <文件>`：一份拆分任务，交给哪个 agent 都行。插件自己不拆。

use crate::config::Config;
use crate::git::Repo;
use crate::status::{kind_words, lines_on, row};
use crate::{Result, err, now, outline, state};
use serde_json::{Value, json};

const REQUIRE: &str = "按事情把它拆成几个文件，怎么分由你定。只挪代码不改行为，对外的路径不变，测试数不变，每个文件都不超过上限，测试放到单独的文件里。拆文件单独做一次改动、单独提交，不夹带别的修改。";

pub fn collect(repo: &Repo, path: &str) -> Result<Value> {
    let cfg = Config::load(repo)?;
    let state = state::read(repo)?;
    let Some(main) = repo.main_or_head()? else {
        return err("no_main", "还没有主干");
    };
    let path = path.trim_start_matches("./");
    let Some(lines) = lines_on(repo, &cfg, &main, path)? else {
        return err(
            "no_file",
            format!(
                "主干上没有 {path}，或者它是跳过的文件（二进制、链接、子模块、锁文件、exclude 里的）"
            ),
        );
    };
    let since_day = now() / 86_400 - cfg.days as i64 + 1;
    let r = row(&cfg, &state, path, Some(lines), since_day);
    let entry = repo.entry(&main, path)?.expect("lines_on 找到过");
    let text = repo
        .blobs(&[entry.oid])?
        .pop()
        .flatten()
        .unwrap_or_default();
    let items: Vec<Value> = outline::outline(&String::from_utf8_lossy(&text), r.doc)
        .into_iter()
        .map(|(line, text)| json!({"line": line, "text": text}))
        .collect();
    Ok(json!({
        "ok": true,
        "path": path,
        "main": main,
        "lines": lines,
        "doc": r.doc,
        "warn": r.warn,
        "max": r.max,
        "over": r.over,
        "days": cfg.days,
        "busy": r.busy,
        "conflicts": r.conflicts,
        "kind": r.kind,
        "advice": r.advice,
        "regions": r.regions,
        "ready": r.ready,
        "touching": r.touching,
        "outline": items,
        "require": REQUIRE,
    }))
}

pub fn render(t: &Value) -> String {
    let path = t["path"].as_str().unwrap_or("");
    let mut out = vec![format!("# 拆分任务：`{path}`"), String::new()];
    let mut why = format!("现在 {} 行", t["lines"]);
    if t["max"].as_u64().unwrap_or(0) > 0 {
        why.push_str(&format!("，上限 {} 行", t["max"]));
    }
    why.push_str(&format!(
        "。最近 {} 天同时在改它的最多 {} 个，撞上 {} 次",
        t["days"], t["busy"], t["conflicts"]
    ));
    if let Some(k) = t["kind"].as_str() {
        why.push_str(&format!("，多半{}", kind_words(k)));
    }
    why.push('。');
    out.push(why);
    out.push(format!("建议：{}", t["advice"].as_str().unwrap_or("")));
    let touching = t["touching"].as_array().cloned().unwrap_or_default();
    if !touching.is_empty() {
        out.push(format!(
            "注意：现在还有 {} 个改动在改它，拆完它们要跟着改；最好等它们落地再拆。",
            touching.len()
        ));
    }
    let regions = t["regions"].as_array().cloned().unwrap_or_default();
    if !regions.is_empty() {
        out.push(String::new());
        out.push("撞得多的段落：".into());
        for r in regions {
            out.push(format!(
                "- {}：{} 次",
                r["region"].as_str().unwrap_or(""),
                r["conflicts"]
            ));
        }
    }
    out.push(String::new());
    out.push("提纲（第几行：内容）：".into());
    for item in t["outline"].as_array().cloned().unwrap_or_default() {
        out.push(format!(
            "- {}：{}",
            item["line"],
            item["text"].as_str().unwrap_or("")
        ));
    }
    out.push(String::new());
    out.push(format!("要求：{}", t["require"].as_str().unwrap_or("")));
    out.join("\n")
}
