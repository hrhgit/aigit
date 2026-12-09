//! `aigit request`: one JSON request from the standard input, one JSON
//! answer. With `--stream`, one request per line and one answer per line,
//! in order, until the input ends: a program that asks a lot (a server
//! that forwards requests, a batch of reads) starts one aigit for all of
//! them. Still no service: it ends when its input does.
use crate::center::{CenterSession, FinishOpts};
use crate::workdir::tell_gone;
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

/// Whether `req` is a non-fast-forward `advance` (`rewind: true`), which skips
/// pre-command `mirror::align` and calls `sync_seen_if_level` afterward.
fn is_rewind_advance(req: &Value) -> bool {
    req["op"] == "advance" && req["rewind"] == true
}

/// Prepare `session` for `req`, skipping `mirror::align` on `advance` with `rewind: true`.
pub fn prepare_for<'a>(session: &'a mut CenterSession, req: &Value) -> Result<&'a Store> {
    if is_rewind_advance(req) {
        session.prepare_without_align()
    } else {
        session.prepare()
    }
}

/// The answer to `req`, as `aigit request` gives it.
/// When `op: "advance"` moved `refs/aigit/main`, aligns the mirrored branch
/// (or syncs `branch_seen` when `rewind: true` and the branch is already level).
pub fn answer(store: &Store, req: &Value) -> Result<Value> {
    let mut r = request::handle(store, req)?;
    if is_rewind_advance(req) {
        if let Some(new_main) = r["main"].as_str()
            && let Err(e) = crate::mirror::sync_seen_if_level(store, new_main)
        {
            let name = &store.main_branch;
            eprintln!("aigit: 没能更新分支 {name} 的对齐记录：{}", e.message);
        }
    } else if req["op"] == "advance"
        && r["advanced"] == true
        && let Err(e) = crate::mirror::align(store, false)
    {
        let name = &store.main_branch;
        eprintln!("aigit: 没能对齐分支 {name} 和主干：{}", e.message);
    }
    if req["op"] == "main" {
        let main = r["main"].as_str().map(str::to_string);
        r["mirror"] = crate::mirror::state_at(store, main.as_deref())?;
    }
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

/// `aigit request --stream`. Each line of the input is one request; each
/// is answered with one line, `ok` true or false, before the next is read.
/// A line that is not a request is answered with its error, and the stream
/// goes on. Empty lines are skipped. Each line prepares the center via the
/// same stamped `CenterSession` and finishes via the same `finish()` path as a
/// standalone command.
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
        let said = parse(&line).and_then(|req| {
            let store = prepare_for(session, &req)?;
            let r = answer(store, &req);
            store.clear_reconcile_cache();
            r
        });
        session.finish(FinishOpts::default());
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
