//! `aigit agent recent`: the latest things said and done in one session.

use crate::extension;
use aigit_host_kit::recent::MarkerWindow;
use serde_json::{Value, json};
use std::path::Path;

pub(super) const USAGE: &str = "用法：aigit agent recent <宿主名> <会话号> [--last <条数> | --find <标记> [--after <Unix 毫秒> [--route <投递方式>] [--turn <回合号>]]] [--json]";
const LAST: usize = 5;

pub(super) fn command(cwd: &Path, args: &[String]) -> Value {
    let Some(Request {
        id,
        session,
        last,
        marker,
        window,
    }) = parse(args)
    else {
        return json!({"ok":false,"error":"usage","message":USAGE});
    };
    if let Some(marker) = marker {
        return match extension::recent_marker(cwd, id, session, marker, window) {
            Ok(found) => json!({"ok":true,"agent":id,"session":session,"marker_match":found}),
            Err(error) => json!({"ok":false,"error":error.code,"message":error.message}),
        };
    }
    match extension::recent(cwd, id, session, last) {
        Ok(said) => json!({"ok":true,"agent":id,"session":session,"recent":said}),
        Err(error) => json!({"ok":false,"error":error.code,"message":error.message}),
    }
}

struct Request<'a> {
    id: &'a str,
    session: &'a str,
    last: usize,
    marker: Option<&'a str>,
    window: Option<MarkerWindow>,
}

fn parse(args: &[String]) -> Option<Request<'_>> {
    let mut names = Vec::new();
    let mut last = None;
    let mut marker = None;
    let mut after = None;
    let mut route = None;
    let mut turn = None;
    let mut args = args.iter().map(String::as_str);
    while let Some(arg) = args.next() {
        match arg {
            "--json" => {}
            "--last" => last = Some(args.next()?.parse().ok().filter(|n| *n > 0)?),
            "--find" => {
                marker = Some(
                    args.next()
                        .filter(|s| !s.trim().is_empty() && !s.contains(['\n', '\r']))?,
                )
            }
            "--after" => after = Some(args.next()?.parse().ok().filter(|t| *t >= 0)?),
            "--route" => route = Some(args.next()?.parse().ok()?),
            "--turn" => turn = Some(args.next().filter(|id| !id.trim().is_empty())?.to_owned()),
            _ if arg.starts_with('-') => return None,
            _ => names.push(arg),
        }
    }
    let [id, session] = names[..] else {
        return None;
    };
    if last.is_some() && marker.is_some()
        || after.is_some() && marker.is_none()
        || (route.is_some() || turn.is_some()) && after.is_none()
    {
        return None;
    }
    Some(Request {
        id,
        session,
        last: last.unwrap_or(LAST),
        marker,
        window: after.map(|after| MarkerWindow { after, route, turn }),
    })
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
