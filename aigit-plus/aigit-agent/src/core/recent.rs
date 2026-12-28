//! `aigit agent recent`: the latest things said and done in one session.

use crate::extension;
use serde_json::{Value, json};
use std::path::Path;

pub(super) const USAGE: &str = "用法：aigit agent recent <宿主名> <会话号> [--last <条数>] [--json]：看一个会话最近的几句话和几次工具调用，默认各 5 条";
const LAST: usize = 5;

pub(super) fn command(cwd: &Path, args: &[String]) -> Value {
    let Some((id, session, last)) = parse(args) else {
        return json!({"ok":false,"error":"usage","message":USAGE});
    };
    match extension::recent(cwd, id, session, last) {
        Ok(said) => json!({"ok":true,"agent":id,"session":session,"recent":said}),
        Err(error) => json!({"ok":false,"error":error.code,"message":error.message}),
    }
}

fn parse(args: &[String]) -> Option<(&str, &str, usize)> {
    let mut names = Vec::new();
    let mut last = LAST;
    let mut args = args.iter().map(String::as_str);
    while let Some(arg) = args.next() {
        match arg {
            "--json" => {}
            "--last" => last = args.next()?.parse().ok().filter(|n| *n > 0)?,
            _ if arg.starts_with('-') => return None,
            _ => names.push(arg),
        }
    }
    let [id, session] = names[..] else {
        return None;
    };
    Some((id, session, last))
}

pub(super) fn text(value: &Value) -> String {
    let said = value["recent"].as_array().into_iter().flatten();
    let lines: Vec<String> = said
        .map(|said| {
            let who = match said["who"].as_str() {
                Some("user") => "用户",
                Some("tool") => "工具",
                _ => "agent",
            };
            format!("{who}：{}", said["text"].as_str().unwrap_or_default())
        })
        .collect();
    if lines.is_empty() {
        return "还没有内容".into();
    }
    lines.join("\n")
}
