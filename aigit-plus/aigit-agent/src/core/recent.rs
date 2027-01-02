//! Read recent activity in one or more sessions on a single host.

use crate::extension;
use aigit_host_kit::recent::{Activity, MarkerWindow};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::Path;

pub(super) const USAGE: &str = "用法：aigit agent recent <宿主名> <会话号> [--last <条数> | --find <标记> [--after <Unix 毫秒> [--route <投递方式>] [--turn <回合号>]]] [--json]\n      aigit agent recent <宿主名> --batch [--last <条数>] [--json]，从标准输入读取 {\"sessions\":[\"会话号\", …]}";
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
    let Some(session) = session else {
        return batch(cwd, id, last);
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

fn batch(cwd: &Path, id: &str, last: usize) -> Value {
    #[derive(Deserialize)]
    struct Batch {
        sessions: Vec<String>,
        known: Option<BTreeMap<String, String>>,
    }
    let input = std::io::read_to_string(std::io::stdin().lock()).map_err(|e| e.to_string());
    let Ok(Batch { sessions, known }) =
        input.and_then(|s| aigit_host_kit::frame::decode(s.as_bytes()))
    else {
        return json!({"ok":false,"error":"usage","message":USAGE});
    };
    if sessions.is_empty() || sessions.iter().any(|session| session.trim().is_empty()) {
        return json!({"ok":false,"error":"usage","message":USAGE});
    }
    let replies = match extension::recent_batch(cwd, id, &sessions, last, known.as_ref()) {
        Ok(replies) => replies,
        Err(error) => return json!({"ok":false,"error":error.code,"message":error.message}),
    };
    let results: Vec<_> = sessions
        .into_iter()
        .zip(replies)
        .map(|(session, reply)| match reply {
            Ok(Activity::Read { said, revision }) => {
                let mut row = json!({"session":session,"ok":true,"recent":said});
                if let Some(revision) = revision {
                    row["revision"] = Value::String(revision);
                }
                row
            }
            Ok(Activity::Unchanged(revision)) => {
                json!({"session":session,"ok":true,"unchanged":true,"revision":revision})
            }
            Err(error) => {
                json!({"session":session,"ok":false,"error":error.code,"message":error.message})
            }
        })
        .collect();
    let mut value = json!({"ok":true,"agent":id});
    value["results"] = Value::Array(results);
    value
}

struct Request<'a> {
    id: &'a str,
    session: Option<&'a str>,
    last: usize,
    marker: Option<&'a str>,
    window: Option<MarkerWindow>,
}

fn parse(args: &[String]) -> Option<Request<'_>> {
    let mut names = Vec::new();
    let mut batch = false;
    let mut last = None;
    let mut marker = None;
    let mut after = None;
    let mut route = None;
    let mut turn = None;
    let mut args = args.iter().map(String::as_str);
    while let Some(arg) = args.next() {
        match arg {
            "--json" => {}
            "--batch" => batch = true,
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
    let (id, session) = match (batch, names.as_slice()) {
        (false, &[id, session]) => (id, Some(session)),
        (true, &[id]) if marker.is_none() => (id, None),
        _ => return None,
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
    if let Some(results) = value["results"].as_array() {
        return results
            .iter()
            .map(|row| {
                let session = row["session"].as_str().unwrap_or_default();
                let body = row["message"]
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| activity(row));
                format!("{session}\n{body}")
            })
            .collect::<Vec<_>>()
            .join("\n\n");
    }
    if let Some(found) = value["marker_match"].as_str() {
        return match found {
            "found" => "会话记录里有这个标记",
            "missing" => "会话记录里没有这个标记",
            _ => "会话记录无法确认这个标记",
        }
        .into();
    }
    activity(value)
}

fn activity(value: &Value) -> String {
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
