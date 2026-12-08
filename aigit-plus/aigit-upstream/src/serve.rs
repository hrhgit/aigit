//! `aigit-upstream serve <仓库>`：经 ssh 叫起，跟着连接活着。
//!
//! 标准输入一行一个请求，标准输出一行一个回答；另有一个线程看着中心的事件
//! 和信箱，一有新的就推一行下来（`{"push":"events",…}`、`{"push":"mail",…}`）。
//! 标准输入关了就退出。

use crate::Result;
use crate::server::Server;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::io::{BufRead, Write};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// 这条连接是谁的、从哪个事件读起。`hello` 时定。
#[derive(Default)]
struct Session {
    machine: String,
    since: Option<i64>,
    told_mail: HashSet<i64>,
}

fn write_line(out: &Mutex<std::io::Stdout>, v: &Value) {
    let mut out = out.lock().unwrap_or_else(|e| e.into_inner());
    let _ = writeln!(out, "{v}");
    let _ = out.flush();
}

pub fn serve(path: &Path) -> Result<()> {
    let server = Arc::new(Server::open(path)?);
    let out = Arc::new(Mutex::new(std::io::stdout()));
    let session = Arc::new(Mutex::new(Session::default()));
    {
        let (server, out, session) = (server.clone(), out.clone(), session.clone());
        std::thread::spawn(move || watch(&server, &out, &session));
    }
    let stdin = std::io::stdin();
    for line in stdin.lock().lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let req: Value = match serde_json::from_str(&line) {
            Ok(v) => v,
            Err(e) => {
                let v = json!({"ok": false, "error": "usage", "message": format!("不是 JSON：{e}"), "re": null});
                write_line(&out, &v);
                continue;
            }
        };
        if req["op"] == "hello" {
            let mut s = session.lock().unwrap_or_else(|e| e.into_inner());
            s.machine = req["machine"].as_str().unwrap_or("").to_string();
            s.since = Some(req["since"].as_i64().unwrap_or(0));
            s.told_mail.clear();
        }
        let mut answer = server.handle(&req);
        answer["re"] = req["call"].clone();
        write_line(&out, &answer);
    }
    Ok(())
}

/// 看着中心的事件和信箱，有新的就推下去。
fn watch(server: &Server, out: &Mutex<std::io::Stdout>, session: &Mutex<Session>) {
    loop {
        let (since, machine) = {
            let s = session.lock().unwrap_or_else(|e| e.into_inner());
            (s.since, s.machine.clone())
        };
        let Some(since) = since else {
            std::thread::sleep(Duration::from_millis(100));
            continue;
        };
        let since_text = since.to_string();
        let got = server
            .run
            .aigit(&["events", "--since", &since_text, "--wait", "1", "--json"]);
        let events = got["events"].as_array().cloned().unwrap_or_default();
        if !events.is_empty() {
            let next = got["next"].as_i64().unwrap_or(since);
            write_line(
                out,
                &json!({"push": "events", "events": events, "next": next}),
            );
            let mut s = session.lock().unwrap_or_else(|e| e.into_inner());
            if s.since == Some(since) {
                s.since = Some(next);
            }
        } else if got["ok"] != true {
            std::thread::sleep(Duration::from_secs(1));
        }
        if machine.is_empty() {
            continue;
        }
        let Ok(pending) = server.mailbox().and_then(|m| m.pending(&machine)) else {
            continue;
        };
        let mut s = session.lock().unwrap_or_else(|e| e.into_inner());
        let new: Vec<Value> = pending
            .iter()
            .filter(|m| s.told_mail.insert(m.id))
            .map(|m| m.to_json())
            .collect();
        drop(s);
        if !new.is_empty() {
            write_line(out, &json!({"push": "mail", "mail": new}));
        }
    }
}
