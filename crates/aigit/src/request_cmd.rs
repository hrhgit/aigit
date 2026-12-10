//! `aigit request`: one JSON request from the standard input, one JSON
//! answer. With `--stream`, one request per line and one answer per line,
//! in order, until the input ends: a program that asks a lot (a server
//! that forwards requests, a batch of reads) starts one aigit for all of
//! them. Still no service: it ends when its input does.
use crate::center::{Center, CenterSession, FinishOpts};
use crate::workdir::tell_gone;
use aigit_core::error::{Error, Result};
use aigit_core::request;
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
/// Augments only the two work-directory facts unknown to the kernel:
/// `mirror` on `op: "main"` and `dir.gone` on `op: "changes"`.
pub fn answer(center: &Center, req: &Value) -> Result<Value> {
    let mut r = center.request(req)?;
    if req["op"] == "main" {
        let main = r["main"].as_str().map(str::to_string);
        r["mirror"] = crate::mirror::state_at(center, main.as_deref())?;
    }
    if req["op"] == "changes"
        && let Some(items) = r["changes"].as_array_mut()
    {
        items.iter_mut().for_each(|item| tell_gone(center, item));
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

/// `aigit request --stream`. Each line of the input is one request; each
/// is answered with one line, `ok` true or false, before the next is read.
/// A line that is not a request is answered with its error (without running
/// `finish()`), and the stream goes on. Empty lines are skipped. Valid lines
/// match single-shot `aigit request` order: open center, forward request, write
/// and flush the JSON line, run `finish()`, then clear per-line caches (`done()`).
pub fn stream(session: &mut CenterSession) -> Result<()> {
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
        let (said, ran_request) = match parse(&line) {
            Err(e) => (Err(e), false),
            Ok(req) => {
                let r = session
                    .open_for_request()
                    .and_then(|center| answer(center, &req));
                (r, true)
            }
        };
        let mut value = match said {
            Ok(value) => value,
            Err(e) => refused(&e),
        };
        if let Some(map) = value.as_object_mut() {
            map.entry("ok").or_insert(json!(true));
        }
        // Write and flush the answer BEFORE finish() so callers don't wait for
        // runner/plugin kicks. If nobody is reading any more, still finish what
        // this request already did, then stop.
        let broken = writeln!(out, "{value}").and_then(|_| out.flush()).is_err();
        if ran_request {
            session.finish(FinishOpts::default());
            session.done();
        }
        if broken {
            return Ok(());
        }
    }
}
