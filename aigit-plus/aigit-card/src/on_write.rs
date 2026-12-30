//! 写文件前/后的自动兜底建卡（`aigit-agent.onWrite.card = v1`）。
//!
//! 当前会话或目录的卡号提示核对成功时直接返回；
//! 还没有卡时自动生成并落盘一张 `auto: true` 的任务卡，并把卡号与重合提醒带回上下文。

use crate::{
    card::{Card, Cards, Plan},
    facts,
    history::History,
    related,
};
use aigit_plugin_kit::{
    Result, err, fsutil,
    git::{self, Git},
};
use serde::Deserialize;
use serde_json::json;
use std::{fs, path::Path};

#[derive(Deserialize)]
struct WriteHook {
    protocol: u32,
    #[allow(dead_code)]
    phase: String,
    agent: String,
    session: Option<String>,
    dir: String,
    at: i64,
    #[serde(default)]
    paths: Vec<String>,
}

pub fn run(git: &Git, root: &Path, work: &Path) -> Result<()> {
    let hook: WriteHook = serde_json::from_reader(std::io::stdin().lock())?;
    if hook.protocol != 1 {
        return err("protocol", "不支持的写文件协议");
    }
    let who = hook
        .session
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| format!("{}/{s}", hook.agent));
    if Cards::current_confirmed(root, who.as_deref(), &hook.dir) {
        println!("{}", json!({"ok":true,"protocol":1,"text":null}));
        return Ok(());
    }

    let history = History::read(git, work);
    fs::create_dir_all(root)?;
    let _lock = fsutil::lock_exclusive(&root.join("write.lock"))?;
    let mut cards = Cards::load(root)?;
    if let Some(index) = cards.current(who.as_deref(), &hook.dir) {
        cards.items[index].remember_current(root);
        println!("{}", json!({"ok":true,"protocol":1,"text":null}));
        return Ok(());
    }

    let active_turn = history.turns.iter().rev().find(|t| {
        t.start <= hook.at
            && t.end.is_none_or(|end| hook.at <= end)
            && who
                .as_deref()
                .map_or(t.dir == hook.dir, |id| t.identity() == id)
    });
    let paths = clean_paths(&hook.paths);
    let goal = active_turn
        .and_then(|t| t.text.as_deref())
        .and_then(first_line)
        .unwrap_or_else(|| fallback_goal(&paths));
    let start = active_turn.map_or(hook.at, |t| t.start.min(hook.at));
    let id = cards.id()?;
    let main = git.ok(&["rev-parse", git::MAIN_REF])?;
    let mut card = Card::new(
        id.clone(),
        Plan {
            goal: Some(goal.clone()),
            files: paths,
            ..Plan::default()
        },
        who,
        hook.dir,
        main,
        start,
    );
    card.auto = true;
    card.save(root)?;
    cards.items.insert(0, card);
    facts::load(root, &mut cards)?;
    if let Err(error) = history
        .collect(git, work, &mut cards)
        .and_then(|()| facts::publish(git, &cards, &history))
    {
        aigit_plugin_kit::warn!(code = error.code, "更新任务卡事实失败：{error}");
    }

    let (rows, more) = related::related(&cards, 0, false);
    let mut lines = vec![format!(
        "已自动开任务卡 {id}（{goal}）；需要补充目标或边界可用 aigit card edit {id} …，做完用 aigit card done --result …。"
    )];
    lines.extend(rows.iter().map(related::Related::display));
    if more > 0 {
        lines.push(format!(
            "另有 {more} 张相关任务卡，查看用 aigit card ls --related {id}"
        ));
    }
    println!(
        "{}",
        json!({"ok":true,"protocol":1,"text":lines.join("\n")})
    );
    Ok(())
}

fn clean_paths(paths: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for raw in paths {
        let p = raw.trim().trim_start_matches("./");
        if !p.is_empty() && !out.iter().any(|x| x == p) {
            out.push(p.to_owned());
        }
    }
    out
}

fn first_line(text: &str) -> Option<String> {
    let line = text
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())?
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if line.is_empty() {
        return None;
    }
    let mut out = line;
    if let Some((end, _)) = out.char_indices().nth(120) {
        out.truncate(end);
        out.push('…');
    }
    Some(out)
}

fn fallback_goal(paths: &[String]) -> String {
    match paths {
        [] => "修改代码".into(),
        [only] => format!("修改 {only}"),
        [first, rest @ ..] => format!("修改 {first} 等 {} 个文件", rest.len() + 1),
    }
}
