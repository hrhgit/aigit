//! `aigit bigfile task <文件>`：一份拆分任务，交给哪个 agent 都行。插件自己不拆。

use crate::config::Config;
use crate::files::{count_lines, is_regular, skipped_path};
use crate::git::Repo;
use crate::status::{active_changes, kind_words, row};
use crate::{Result, err, list, outline, state, text};
use serde_json::{Value, json};

const REQUIRE: &str = "按事情把它拆成几个文件，怎么分由你定。只挪代码不改行为，对外的路径不变，测试数不变，每个文件都不超过上限，测试放到单独的文件里。拆文件单独做一次改动、单独提交，不夹带别的修改。";

pub fn collect(repo: &Repo, path: &str) -> Result<Value> {
    let cfg = Config::load(repo)?;
    let state = state::read(repo)?;
    let Some(main) = repo.main_or_head()? else {
        return err("no_main", "还没有主干");
    };
    let path = path.trim_start_matches("./");
    let no_file = || {
        err(
            "no_file",
            format!(
                "主干上没有 {path}，或者它是跳过的文件（二进制、链接、子模块、锁文件、exclude 里的）"
            ),
        )
    };
    let Some(entry) = repo.entry(&main, path)? else {
        return no_file();
    };
    if !is_regular(&entry.mode) || skipped_path(&cfg, path) {
        return no_file();
    }
    let Some(text) = repo.blobs(&[entry.oid])?.pop().flatten() else {
        return no_file();
    };
    let Some(lines) = count_lines(&text) else {
        return no_file();
    };
    let active = active_changes(repo, &state);
    let Value::Object(mut t) = row(&cfg, &state, &active, path, Some(lines), cfg.since_day())
    else {
        unreachable!("一行是一个 JSON 对象");
    };
    // 拆分任务不分和主干撞的、两边都只插了几行的次数。
    t.remove("with_main");
    t.remove("inserts");
    let items: Vec<Value> = outline::outline(&String::from_utf8_lossy(&text), t["doc"] == true)
        .into_iter()
        .map(|(line, text)| json!({"line": line, "text": text}))
        .collect();
    let more =
        json!({"ok": true, "main": main, "days": cfg.days, "outline": items, "require": REQUIRE});
    t.extend(more.as_object().cloned().unwrap_or_default());
    Ok(Value::Object(t))
}

pub fn render(t: &Value) -> String {
    let mut out = vec![format!("# 拆分任务：`{}`", text(&t["path"])), String::new()];
    let mut why = format!("现在 {} 行", t["lines"]);
    if t["max"].as_u64().unwrap_or(0) > 0 {
        why.push_str(&format!("，上限 {} 行", t["max"]));
    }
    let (days, busy, conflicts) = (&t["days"], &t["busy"], &t["conflicts"]);
    why.push_str(&format!(
        "。最近 {days} 天同时在改它的最多 {busy} 个，撞上 {conflicts} 次"
    ));
    if let Some(k) = t["kind"].as_str() {
        why.push_str(&format!("，多半{}", kind_words(k)));
    }
    why.push('。');
    out.push(why);
    out.push(format!("建议：{}", text(&t["advice"])));
    let touching = list(&t["touching"]).len();
    if touching > 0 {
        let note = "拆完它们要跟着改；最好等它们落地再拆";
        out.push(format!("注意：现在还有 {touching} 个改动在改它，{note}。"));
    }
    let regions = list(&t["regions"]);
    if !regions.is_empty() {
        out.extend([String::new(), "撞得多的段落：".into()]);
        for r in regions {
            out.push(format!("- {}：{} 次", text(&r["region"]), r["conflicts"]));
        }
    }
    out.extend([String::new(), "提纲（第几行：内容）：".into()]);
    for item in list(&t["outline"]) {
        out.push(format!("- {}：{}", item["line"], text(&item["text"])));
    }
    out.extend([String::new(), format!("要求：{}", text(&t["require"]))]);
    out.join(
        "
",
    )
}
