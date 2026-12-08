//! `aigit-upstream serve <仓库>`：经 ssh 叫起，跟着连接活着。
//!
//! 标准输入一行一个请求，标准输出一行一个回答；另有一个线程看着中心的事件
//! 和信箱，一有新的就推一行下来（`{"push":"events",…}`、`{"push":"mail",…}`）。
//! 标准输入关了就退出。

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
    })();
    {
        let mut guard = running.lock().unwrap_or_else(|e| e.into_inner());
        stop.store(true, Ordering::SeqCst);
        if let Some(pid) = guard.take() {
            crate::platform::kill_pid(pid);
        }
    }
    res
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
        let since = session.lock().unwrap_or_else(|e| e.into_inner()).since;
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
                mailbox = server.mailbox().ok();
            }
            if let Some(mb) = mailbox.as_ref() {
                match mb.pending(&machine) {
                    Ok(pending) => {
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
}
