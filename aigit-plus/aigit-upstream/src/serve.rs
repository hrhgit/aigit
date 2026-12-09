//! `aigit-upstream serve <仓库>`：经 ssh 叫起，跟着连接活着。
//!
//! 标准输入一行一个请求，标准输出一行一个回答；另有一个线程看着中心的事件
//! 和信箱，一有与本连接有关的新东西就推一行轻量提示下去（`{"push":"events","next":…}`、
//! `{"push":"mail","count":…}`）。标准输入关了就退出。

use crate::Result;
use crate::mail::MailBox;
use crate::server::{ConnSession, Server};
use serde_json::{Value, json};
use std::ffi::OsString;
use std::io::{BufRead, Read, Write};
use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, SystemTime};

type StopGate = (Mutex<bool>, Condvar);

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
    let conn = Arc::new(Mutex::new(ConnSession::default()));
    let stop = Arc::new(AtomicBool::new(false));
    let stop_gate = Arc::new((Mutex::new(false), Condvar::new()));
    let running: Arc<Mutex<Option<u32>>> = Arc::new(Mutex::new(None));
    let (hello_tx, hello_rx) = mpsc::channel::<()>();
    let events_handle = {
        let (server, out, conn, stop, stop_gate, running) = (
            server.clone(),
            out.clone(),
            conn.clone(),
            stop.clone(),
            stop_gate.clone(),
            running.clone(),
        );
        std::thread::spawn(move || {
            watch_events(&server, &out, &conn, &stop, &stop_gate, &running, hello_rx)
        })
    };
    let mail_handle = {
        let (server, out, conn, stop_gate) =
            (server.clone(), out.clone(), conn.clone(), stop_gate.clone());
        std::thread::spawn(move || watch_mail(&server, &out, &conn, &stop_gate))
    };
    let mut hello_tx = Some(hello_tx);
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
            let (mut answer, has_session) = {
                let mut guard = conn.lock().unwrap_or_else(|e| e.into_inner());
                let ans = server.handle_in_session(&mut guard, &req);
                (ans, guard.has_session())
            };
            if has_session && let Some(tx) = hello_tx.take() {
                let _ = tx.send(());
            }
            answer["re"] = req["call"].clone();
            write_line(&out, &answer);
        }
        Ok(())
    })();
    drop(hello_tx);
    {
        let mut guard = running.lock().unwrap_or_else(|e| e.into_inner());
        stop.store(true, Ordering::SeqCst);
        if let Some(pid) = guard.take() {
            crate::platform::kill_pid(pid);
        }
    }
    {
        let mut stopped = stop_gate.0.lock().unwrap_or_else(|e| e.into_inner());
        *stopped = true;
        stop_gate.1.notify_all();
    }
    let _ = events_handle.join();
    let _ = mail_handle.join();
    server.close_stream();
    res
}

fn sleep_unless_stopped(gate: &StopGate, wait: Duration) -> bool {
    let guard = gate.0.lock().unwrap_or_else(|e| e.into_inner());
    if *guard {
        return true;
    }
    let (guard, _) = gate
        .1
        .wait_timeout(guard, wait)
        .unwrap_or_else(|e| e.into_inner());
    *guard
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
    let mut args = vec!["events", "--since", &since_text, "--wait", "30", "--json"];
    crate::events::push_kind_args(&mut args, crate::events::SERVER_WATCH_KINDS);
    let mut cmd = server.run.aigit_command(&args);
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

/// 看着中心的事件，有新的就推下去（长等 30 秒，带 `--kind` 正向过滤；收到首次 `hello` 前经通道阻塞）。
fn watch_events(
    server: &Server,
    out: &Mutex<std::io::Stdout>,
    conn: &Mutex<ConnSession>,
    stop: &AtomicBool,
    stop_gate: &StopGate,
    running: &Mutex<Option<u32>>,
    hello_rx: Receiver<()>,
) {
    if hello_rx.recv().is_err() {
        return;
    }
    while !stop.load(Ordering::SeqCst) {
        let (since, machine) = {
            let s = conn.lock().unwrap_or_else(|e| e.into_inner());
            (s.since, s.machine.clone())
        };
        let Some(since) = since else {
            if sleep_unless_stopped(stop_gate, Duration::from_millis(50)) {
                return;
            }
            continue;
        };
        let Some(got) = wait_events_once(server, since, stop, running) else {
            if stop.load(Ordering::SeqCst)
                || sleep_unless_stopped(stop_gate, Duration::from_secs(1))
            {
                return;
            }
            continue;
        };
        let events = got["events"].as_array().cloned().unwrap_or_default();
        if !events.is_empty() {
            let next = got["next"].as_i64().unwrap_or(since);
            let should_push = {
                let mut s = conn.lock().unwrap_or_else(|e| e.into_inner());
                let cur = s.since.unwrap_or(0);
                let ahead = next > cur;
                if ahead {
                    s.since = Some(next);
                }
                ahead
                    && events
                        .iter()
                        .any(|e| crate::events::server_event_wakes(e, &machine))
            };
            if should_push {
                write_line(out, &json!({"push": "events", "next": next}));
            }
        } else if got["ok"] != true && sleep_unless_stopped(stop_gate, Duration::from_secs(1)) {
            return;
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct FileStamp {
    len: u64,
    modified: Option<SystemTime>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct MailDbStamp {
    db: FileStamp,
    wal: Option<FileStamp>,
}

fn file_stamp(path: &Path) -> Option<FileStamp> {
    let meta = std::fs::metadata(path).ok()?;
    meta.is_file().then(|| FileStamp {
        len: meta.len(),
        modified: meta.modified().ok(),
    })
}

fn mail_db_stamp(db_path: &Path) -> Option<MailDbStamp> {
    let db = file_stamp(db_path)?;
    let mut wal_path = OsString::from(db_path.as_os_str());
    wal_path.push("-wal");
    let wal = file_stamp(Path::new(&wal_path));
    Some(MailDbStamp { db, wal })
}

/// 先看 `mail.db`（及 `-wal`）的大小与修改时间，变了才只读打开查新信，不动 SQLite 句柄也不空转读库。
fn watch_mail(
    server: &Server,
    out: &Mutex<std::io::Stdout>,
    conn: &Mutex<ConnSession>,
    stop_gate: &StopGate,
) {
    let db_path = server.git.data_dir.join("upstream").join("mail.db");
    let mut last_checked: Option<(String, Option<String>, MailDbStamp)> = None;
    loop {
        let (machine, mail_box) = {
            let s = conn.lock().unwrap_or_else(|e| e.into_inner());
            (s.machine.clone(), s.mail_box.clone())
        };
        if !machine.is_empty() {
            match mail_db_stamp(&db_path) {
                None => last_checked = None,
                Some(stamp) => {
                    let key = (machine.clone(), mail_box, stamp);
                    if last_checked.as_ref() != Some(&key) {
                        let pending = MailBox::open_readonly(&server.git.data_dir)
                            .ok()
                            .flatten()
                            .and_then(|mb| mb.pending(&machine).ok());
                        if let Some(pending) = pending {
                            let mut s = conn.lock().unwrap_or_else(|e| e.into_inner());
                            let mut new_count = 0usize;
                            let mut max_id = 0i64;
                            for m in &pending {
                                if s.told_mail.insert(m.id) {
                                    new_count += 1;
                                    max_id = max_id.max(m.id);
                                }
                            }
                            drop(s);
                            if new_count > 0 {
                                write_line(
                                    out,
                                    &json!({"push": "mail", "count": new_count, "max_id": max_id}),
                                );
                            }
                            last_checked = Some(key);
                        }
                    }
                }
            }
        }
        if sleep_unless_stopped(stop_gate, Duration::from_millis(250)) {
            return;
        }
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

    /// 回归 F-08：`mail_db_stamp` 在无变更时保持一致，投信写 `-wal` 时立即感知变化。
    #[test]
    fn mail_db_stamp_tracks_wal_writes() {
        let root = std::env::temp_dir().join(format!(
            "aigit-up-mail-stamp-{}-{}",
            std::process::id(),
            aigit_plugin_kit::now()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let data_dir = root.join("aigit");
        let db_path = data_dir.join("upstream").join("mail.db");
        assert_eq!(mail_db_stamp(&db_path), None);

        let mb = MailBox::open(&data_dir).unwrap();
        let s1 = mail_db_stamp(&db_path).expect("建库后应拿到 stamp");
        let s2 = mail_db_stamp(&db_path).expect("无变更时应保持一致");
        assert_eq!(s1, s2);

        mb.put_with_stdin("m1", "/work/a", "agent", &["tell".into()], None)
            .unwrap();
        let s3 = mail_db_stamp(&db_path).expect("写信后应拿到新 stamp");
        assert_ne!(s2, s3, "投信写入 WAL 后 stamp 必须变化");
        drop(mb);
        let _ = std::fs::remove_dir_all(&root);
    }
}
