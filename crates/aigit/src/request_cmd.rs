//! `aigit request`: one JSON request from the standard input, one JSON
//! answer. With `--stream`, one request per line and one answer per line,
//! in order, until the input ends: a program that asks a lot (a server
//! that forwards requests, a batch of reads) starts one aigit for all of
//! them. Still no service: it ends when its input does.
use crate::workdir::{self, tell_gone};
use aigit_core::error::{Error, Result};
use aigit_core::{Store, request};
use serde_json::{Value, json};
use std::io::{BufRead, Write};

/// Read and check one request: refused for how it is written, it has done
/// nothing, not even what every command does first (`center`).
pub fn parse(input: &str) -> Result<Value> {
    let req: Value = serde_json::from_str(input)
        .map_err(|e| Error::new("usage", format!("请求不是合法的 JSON：{e}")))?;
    request::check(&req)?;
    Ok(req)
}

/// The answer to `req`, as `aigit request` gives it.
pub fn answer(store: &Store, req: &Value) -> Result<Value> {
    let mut r = request::handle(store, req)?;
    if req["op"] == "show" {
        tell_gone(store, &mut r);
    }
    if req["op"] == "latest"
        && let Some(items) = r["changes"].as_array_mut()
    {
        items.iter_mut().for_each(|item| tell_gone(store, item));
    }
    // Whoever sends requests from outside learns from any answer which
    // way of writing them this center reads up to.
    if let Some(answer) = r.as_object_mut() {
        answer.insert("protocol".into(), json!(request::PROTOCOL));
    }
    Ok(r)
}

/// A refused request, as the line that says so.
pub fn refused(e: &Error) -> Value {
    let mut said = e.to_json();
    said["protocol"] = json!(request::PROTOCOL);
    said
}

/// Whether `req` may leave work for the queue: then the queue is started
/// after it, not only when the stream ends.
fn queues(req: &Value) -> bool {
    matches!(
        req["op"].as_str(),
        Some("enqueue" | "revert" | "retry" | "cancel")
    )
}

/// `aigit request --stream`. Each line of the input is one request; each
/// is answered with one line, `ok` true or false, before the next is read.
/// A line that is not a request is answered with its error, and the stream
/// goes on. Empty lines are skipped. The center is opened once, at the
/// first request (`center`): what every command does first is done once.
pub fn stream<'a>(center: &dyn Fn() -> Result<&'a Store>) -> Result<()> {
    let stdin = std::io::stdin();
    let mut out = std::io::stdout().lock();
    let mut line = String::new();
    let mut input = stdin.lock();
    loop {
        line.clear();
        if input.read_line(&mut line)? == 0 {
            return Ok(());
        }
        if line.trim().is_empty() {
            continue;
        }
        let said = parse(&line).and_then(|req| {
            let store = center()?;
            let r = answer(store, &req);
            if r.is_ok() && queues(&req) {
                workdir::kick_runner(&store.git.common, Some(store), false);
            }
            // What it left for the plugins told of events goes to them now.
            if !request::reads(req["op"].as_str().unwrap_or("")) {
                crate::plugin::kick(Some(store));
            }
            store.git.rest(); // the next line may be long in coming
            r
        });
        let mut value = match said {
            Ok(value) => value,
            Err(e) => refused(&e),
        };
        if let Some(map) = value.as_object_mut() {
            map.entry("ok").or_insert(json!(true));
        }
        // Nobody reading any more: nothing more to answer.
        if writeln!(out, "{value}").and_then(|_| out.flush()).is_err() {
            return Ok(());
        }
    }
}
