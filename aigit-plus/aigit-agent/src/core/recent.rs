//! `aigit agent recent`: the latest things said and done in one session.

use crate::extension;
use serde_json::{Value, json};
use std::path::Path;

pub(super) const USAGE: &str = "用法：aigit agent recent <宿主名> <会话号> [--last <条数> | --find <标记>] [--json]";
const LAST: usize = 5;

pub(super) fn command(cwd: &Path, args: &[String]) -> Value {
    let Some((id, session, last, marker)) = parse(args) else {
        return json!({"ok":false,"error":"usage","message":USAGE});
    };
    if let Some(marker) = marker {
        return match extension::recent_marker(cwd, id, session, marker) {
            Ok(found) => json!({"ok":true,"agent":id,"session":session,"marker_match":found}),
            Err(error) => json!({"ok":false,"error":error.code,"message":error.message}),
        };
    }
    match extension::recent(cwd, id, session, last) {
        Ok(said) => json!({"ok":true,"agent":id,"session":session,"recent":said}),
        Err(error) => json!({"ok":false,"error":error.code,"message":error.message}),
    }
}

fn parse(args: &[String]) -> Option<(&str, &str, usize, Option<&str>)> {
    let mut names = Vec::new();
    let mut last = None;
    let mut marker = None;
    let mut args = args.iter().map(String::as_str);
    while let Some(arg) = args.next() {
        match arg {
            "--json" => {}
            "--last" => last = Some(args.next()?.parse().ok().filter(|n| *n > 0)?),
            "--find" => marker = args.next().filter(|s| !s.trim().is_empty()),
            _ if arg.starts_with('-') => return None,
            _ => names.push(arg),
        }
    }
    let [id, session] = names[..] else {
        return None;
    };
    if last.is_some() && marker.is_some() {
        return None;
    }
    Some((id, session, last.unwrap_or(LAST), marker))
}

pub(super) fn text(value: &Value) -> String {
    if let Some(found) = value["marker_match"].as_str() {
        return match found {
            "found" => "会话记录里有这个标记",
            "missing" => "会话记录里没有这个标记",
            _ => "会话记录无法确认这个标记",
        }
        .into();
    }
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
