//! `aigit-upstream serve <仓库>`：经 ssh 叫起，跟着连接活着。
//!
//! 标准输入一行一个请求，标准输出一行一个回答；另有一个线程看着中心的事件
//! 和信箱，一有与本连接有关的新东西就推一行轻量提示下去（`{"push":"events","next":…}`、
//! `{"push":"mail","count":…}`）。标准输入关了就退出。

use crate::Result;
use crate::mail::MailBox;
use crate::server::Server;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::io::{BufRead, Read, Write};
use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// 这条连接是谁的、属于第几代会话、从哪个事件读起。`hello` 时定。
#[derive(Default)]
struct Session {
    machine: String,
    epoch: Option<i64>,
    since: Option<i64>,
    told_mail: HashSet<i64>,
}

fn write_line(out: &Mutex<std::io::Stdout>, v: &Value) {
    let Ok(mut buf) = serde_json::to_vec(v) else {
        return;
    };
    buf.push(b'\n');
    let mut out = out.lock().unwrap_or_else(|e| e.into_inner());
    let _ = out.write_all(&buf);
    let _ = out.flush();
}

pub fn serve(path: &Path) -> Result<()> {
    let server = Arc::new(Server::open(path)?);
    let out = Arc::new(Mutex::new(std::io::stdout()));
    let session = Arc::new(Mutex::new(Session::default()));
    let stop = Arc::new(AtomicBool::new(false));
    let running: Arc<Mutex<Option<u32>>> = Arc::new(Mutex::new(None));
    {
        let (server, out, session, stop, running) = (
            server.clone(),
            out.clone(),
            session.clone(),
            stop.clone(),
            running.clone(),
        );
        std::thread::spawn(move || watch_events(&server, &out, &session, &stop, &running));
    }
    {
        let (server, out, session, stop) =
            (server.clone(), out.clone(), session.clone(), stop.clone());
        std::thread::spawn(move || watch_mail(&server, &out, &session, &stop));
    }
    let stdin = std::io::stdin();
    let res: Result<()> = (|| {
        for line in stdin.lock().lines() {
            let line = line?;
            if line.trim().is_empty() {
                continue;
            }
            let mut req: Value = match serde_json::from_str(&line) {
                Ok(v) => v,
                Err(e) => {
                    let v = json!({"ok": false, "error": "usage", "message": format!("不是 JSON：{e}"), "re": null});
                    write_line(&out, &v);
                    continue;
                }
            };
            attach_session(&session, &mut req);
            let mut answer = server.handle(&req);
            update_session(&session, &req, &answer);
            answer["re"] = req["call"].clone();
            write_line(&out, &answer);
        }
        Ok(())
    })();
    {
        let mut guard = running.lock().unwrap_or_else(|e| e.into_inner());
        stop.store(true, Ordering::SeqCst);
        if let Some(pid) = guard.take() {
            crate::platform::kill_pid(pid);
        }
    }
    server.close_stream();
    res
}

/// 按本条连接在 `hello` 时获得的会话代数给写请求盖章：旧 `serve` 连接上的写不会绕过代数校验。
fn attach_session(session: &Mutex<Session>, req: &mut Value) {
    let op = req["op"].as_str().unwrap_or("");
    if !crate::server::is_write_op(op) {
        return;
    }
    let (machine, epoch) = {
        let s = session.lock().unwrap_or_else(|e| e.into_inner());
        (s.machine.clone(), s.epoch)
    };
    if let (Some(epoch), Some(obj)) = (epoch, req.as_object_mut())
        && !machine.is_empty()
    {
        obj.insert("session".into(), json!(epoch));
        obj.insert("session_machine".into(), json!(machine));
    }
}

/// 按刚处理完的请求更新连接状态：推进 `events` 游标、清理已回报的信件号，避免重复推送与自回声。
fn update_session(session: &Mutex<Session>, req: &Value, answer: &Value) {
    match req["op"].as_str() {
        Some("hello") if answer["ok"] == true => {
            let mut s = session.lock().unwrap_or_else(|e| e.into_inner());
            s.machine = req["machine"].as_str().unwrap_or("").to_string();
            s.epoch = answer["session"].as_i64();
            let since = req["since"]
                .as_i64()
                .or_else(|| answer["last_event"].as_i64())
                .unwrap_or(0);
            s.since = Some(since);
            s.told_mail.clear();
        }
        Some("events") if answer["ok"] == true && req.get("change").is_none() => {
            if let Some(next) = answer["next"].as_i64() {
                let mut s = session.lock().unwrap_or_else(|e| e.into_inner());
                s.since = Some(s.since.map_or(next, |cur| cur.max(next)));
            }
        }
        Some("mail_done") if answer["ok"] == true => {
            if let Some(id) = req["mail"].as_i64() {
                let mut s = session.lock().unwrap_or_else(|e| e.into_inner());
                s.told_mail.remove(&id);
            }
        }
        _ => {}
    }
}

/// 服务器上的一条事件是否需要叫醒机器 `machine` 跑一次同步。
/// 过滤掉 `machine` 自己刚写入的版本/关闭事件以及与远端无关的冲突/中间态事件，避免自回声。
pub(crate) fn event_wakes_machine(e: &Value, machine: &str) -> bool {
    let kind = e["kind"].as_str().unwrap_or("");
    let by = e["data"]["who"]["machine_id"].as_str();
    match kind {
        "opened" | "version" | "closed" => machine.is_empty() || by != Some(machine),
        "rejected" | "noop" | "canceled" => {
            machine.is_empty() || by.is_none() || by == Some(machine)
        }
        "main_advanced" | "landed" | "reverted" | "landings_dropped" => true,
        "enqueued" | "candidate" | "waiting" | "conflict_found" | "conflict_cleared"
        | "queue_alarm" => false,
        _ => true,
    }
}

fn spawn_while_active<T>(
    stop: &AtomicBool,
    running: &Mutex<Option<u32>>,
    spawn: impl FnOnce() -> std::io::Result<(u32, T)>,
) -> Option<T> {
    let mut guard = running.lock().unwrap_or_else(|e| e.into_inner());
    if stop.load(Ordering::SeqCst) {
        return None;
    }
    let (pid, handle) = spawn().ok()?;
    *guard = Some(pid);
    Some(handle)
}

fn wait_events_once(
    server: &Server,
    since: i64,
    stop: &AtomicBool,
    running: &Mutex<Option<u32>>,
) -> Option<Value> {
    let since_text = since.to_string();
    let mut cmd =
        server
            .run
            .aigit_command(&["events", "--since", &since_text, "--wait", "30", "--json"]);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = spawn_while_active(stop, running, || {
        let child = cmd.spawn()?;
        Ok((child.id(), child))
    })?;
    let mut buf = Vec::new();
    if let Some(mut stdout) = child.stdout.take() {
        let _ = stdout.read_to_end(&mut buf);
    }
    {
        let mut guard = running.lock().unwrap_or_else(|e| e.into_inner());
        *guard = None;
    }
    let _ = child.wait();
    serde_json::from_slice(&buf).ok()
}

/// 看着中心的事件，有新的就推下去（长等 30 秒，减少空转起进程）。
fn watch_events(
    server: &Server,
    out: &Mutex<std::io::Stdout>,
    session: &Mutex<Session>,
    stop: &AtomicBool,
    running: &Mutex<Option<u32>>,
) {
    while !stop.load(Ordering::SeqCst) {
        let (since, machine) = {
            let s = session.lock().unwrap_or_else(|e| e.into_inner());
            (s.since, s.machine.clone())
        };
        let Some(since) = since else {
            std::thread::sleep(Duration::from_millis(50));
            continue;
        };
        let Some(got) = wait_events_once(server, since, stop, running) else {
            if stop.load(Ordering::SeqCst) {
                return;
            }
            std::thread::sleep(Duration::from_secs(1));
            continue;
        };
        let events = got["events"].as_array().cloned().unwrap_or_default();
        if !events.is_empty() {
            let next = got["next"].as_i64().unwrap_or(since);
            let should_push = {
                let mut s = session.lock().unwrap_or_else(|e| e.into_inner());
                let cur = s.since.unwrap_or(0);
                let ahead = next > cur;
                if ahead {
                    s.since = Some(next);
                }
                ahead && events.iter().any(|e| event_wakes_machine(e, &machine))
            };
            if should_push {
                write_line(out, &json!({"push": "events", "next": next}));
            }
        } else if got["ok"] != true {
            std::thread::sleep(Duration::from_secs(1));
        }
    }
}

/// 进程内直接看信箱数据库，不起子进程，有新信立刻推下去。
fn watch_mail(
    server: &Server,
    out: &Mutex<std::io::Stdout>,
    session: &Mutex<Session>,
    stop: &AtomicBool,
) {
    let db_path = server.git.data_dir.join("upstream").join("mail.db");
    let mut mailbox: Option<MailBox> = None;
    while !stop.load(Ordering::SeqCst) {
        let machine = session
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .machine
            .clone();
        if !machine.is_empty() && db_path.is_file() {
            if mailbox.is_none() {
                mailbox = MailBox::open_readonly(&server.git.data_dir).ok().flatten();
            }
            if let Some(mb) = mailbox.as_ref() {
                match mb.pending(&machine) {
                    Ok(pending) => {
                        let mut s = session.lock().unwrap_or_else(|e| e.into_inner());
                        let new_count = pending.iter().filter(|m| s.told_mail.insert(m.id)).count();
                        drop(s);
                        if new_count > 0 {
                            write_line(out, &json!({"push": "mail", "count": new_count}));
                        }
                    }
                    Err(_) => {
                        mailbox = None;
                    }
                }
            }
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 回归 #37：关停路径持 `running` 锁并置 `stop = true` 时，绝不能在锁外启动子进程。
    #[test]
    fn spawn_while_active_waits_for_lock_and_skips_when_stopped() {
        let stop = Arc::new(AtomicBool::new(false));
        let running = Arc::new(Mutex::new(None));
        let spawned = Arc::new(AtomicBool::new(false));

        let guard = running.lock().unwrap();
        let worker = {
            let (stop, running, spawned) = (stop.clone(), running.clone(), spawned.clone());
            std::thread::spawn(move || {
                spawn_while_active(&stop, &running, || {
                    spawned.store(true, Ordering::SeqCst);
                    Ok((42, ()))
                })
            })
        };
        std::thread::sleep(Duration::from_millis(40));
        assert!(
            !spawned.load(Ordering::SeqCst),
            "持 running 锁期间不得提前启动子进程"
        );
        stop.store(true, Ordering::SeqCst);
        drop(guard);

        assert_eq!(worker.join().unwrap(), None);
        assert!(!spawned.load(Ordering::SeqCst), "stop 后不得再启动子进程");
    }

    /// 回归 #37：子进程已经开始启动时，关停路径必须等到 PID 记进 `running` 才取走并终止，
    /// 避免 `serve()` 提前退出留下孤儿进程。
    #[test]
    fn shutdown_observes_pid_spawned_before_stop() {
        let stop = Arc::new(AtomicBool::new(false));
        let running = Arc::new(Mutex::new(None));
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();

        let worker = {
            let (stop, running) = (stop.clone(), running.clone());
            std::thread::spawn(move || {
                spawn_while_active(&stop, &running, || {
                    let _ = entered_tx.send(());
                    std::thread::sleep(Duration::from_millis(50));
                    Ok((99, ()))
                })
            })
        };
        entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        let killed = {
            let mut guard = running.lock().unwrap();
            stop.store(true, Ordering::SeqCst);
            guard.take()
        };
        assert_eq!(killed, Some(99), "关停路径必须拿到正在启动的子进程 PID");
        assert_eq!(worker.join().unwrap(), Some(()));
    }

    /// 回归 #41：服务端推送过滤本机自身事件，不丢对端事件与自身队列终态。
    #[test]
    fn event_wakes_machine_filters_self_echo_and_keeps_actionable_events() {
        let me = "m-alpha";
        let own_ver = json!({"kind": "version", "data": {"who": {"machine_id": me}}});
        let other_ver = json!({"kind": "version", "data": {"who": {"machine_id": "m-beta"}}});
        let own_close = json!({"kind": "closed", "data": {"who": {"machine_id": me}}});
        let own_reject = json!({"kind": "rejected", "data": {"who": {"machine_id": me}}});
        let other_reject = json!({"kind": "rejected", "data": {"who": {"machine_id": "m-beta"}}});
        let conflict = json!({"kind": "conflict_found", "data": {}});
        let main_adv = json!({"kind": "main_advanced", "data": {}});

        assert!(!event_wakes_machine(&own_ver, me));
        assert!(event_wakes_machine(&other_ver, me));
        assert!(!event_wakes_machine(&own_close, me));
        assert!(event_wakes_machine(&own_reject, me));
        assert!(!event_wakes_machine(&other_reject, me));
        assert!(!event_wakes_machine(&conflict, me));
        assert!(event_wakes_machine(&main_adv, me));
    }

    /// 回归 #41：转发 `events` 推进 `session.since`，`mail_done` 释放 `told_mail`。
    #[test]
    fn update_session_advances_since_and_clears_told_mail() {
        let session = Mutex::new(Session::default());
        update_session(
            &session,
            &json!({"op": "hello", "machine": "m1", "since": null}),
            &json!({"ok": true, "last_event": 42, "session": 3}),
        );
        {
            let mut s = session.lock().unwrap();
            assert_eq!(s.machine, "m1");
            assert_eq!(s.epoch, Some(3));
            assert_eq!(s.since, Some(42));
            s.told_mail.insert(7);
        }
        let mut write_req = json!({"op": "enqueue", "change": "c1", "version": "v1"});
        attach_session(&session, &mut write_req);
        assert_eq!(write_req["session"], 3);
        assert_eq!(write_req["session_machine"], "m1");
        update_session(
            &session,
            &json!({"op": "events", "since": 42, "limit": 1000}),
            &json!({"ok": true, "events": [], "next": 50}),
        );
        update_session(
            &session,
            &json!({"op": "mail_done", "mail": 7, "state": "done"}),
            &json!({"ok": true, "changed": true}),
        );
        let s = session.lock().unwrap();
        assert_eq!(s.since, Some(50));
        assert!(!s.told_mail.contains(&7));
    }
}
