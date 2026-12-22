//! A scripted peer for protocols where an incomplete reply must not trigger a retry.
use crate::common::{Scene, undelivered};
use serde_json::Value;
use std::collections::VecDeque;
use std::io::{BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::Duration;

pub enum ReplyAction {
    /// Read the full request, write `bytes` (empty = EOF without reply), then close.
    Bytes(Vec<u8>),
    /// Read the full request, signal `arrived`, wait on `release`, then write `bytes`.
    Paused {
        arrived: mpsc::Sender<()>,
        release: mpsc::Receiver<()>,
        bytes: Vec<u8>,
    },
}

pub struct ScriptedServer<T> {
    pub port: u16,
    requests: Arc<Mutex<Vec<T>>>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl<T: Send + Clone + 'static> ScriptedServer<T> {
    pub fn start(read: fn(&mut BufReader<TcpStream>) -> T, actions: Vec<ReplyAction>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind scripted host");
        let port = listener.local_addr().unwrap().port();
        listener.set_nonblocking(true).unwrap();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let reqs_bg = Arc::clone(&requests);
        let stop_bg = Arc::clone(&stop);
        let mut queue: VecDeque<ReplyAction> = actions.into();

        let handle = std::thread::spawn(move || {
            while !stop_bg.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        // On macOS/BSD an accepted socket can inherit the
                        // listener's nonblocking mode. Request reads need to
                        // wait for the client line after accept.
                        stream.set_nonblocking(false).unwrap();
                        let action = queue
                            .pop_front()
                            .unwrap_or_else(|| ReplyAction::Bytes(Vec::new()));
                        stream
                            .set_read_timeout(Some(Duration::from_secs(5)))
                            .unwrap();
                        stream
                            .set_write_timeout(Some(Duration::from_secs(5)))
                            .unwrap();
                        let mut reader = BufReader::new(stream);
                        let body = read(&mut reader);
                        reqs_bg.lock().unwrap().push(body);
                        respond(reader.into_inner(), action);
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });

        Self {
            port,
            requests,
            stop,
            handle: Some(handle),
        }
    }

    pub fn requests(&self) -> Vec<T> {
        self.requests.lock().unwrap().clone()
    }
}

impl<T> Drop for ScriptedServer<T> {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let result = h.join();
            if !std::thread::panicking() {
                result.unwrap();
            }
        }
    }
}

fn respond(mut stream: TcpStream, action: ReplyAction) {
    let bytes = match action {
        ReplyAction::Bytes(bytes) => bytes,
        ReplyAction::Paused {
            arrived,
            release,
            bytes,
        } => {
            let _ = arrived.send(());
            let _ = release.recv_timeout(Duration::from_secs(12));
            bytes
        }
    };
    if !bytes.is_empty() {
        let _ = stream.write_all(&bytes);
        let _ = stream.flush();
    }
}

#[allow(dead_code)]
fn raw_note(scene: &Scene, key: &str) -> Value {
    scene.state("a")["inbox"]["notes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["key"] == key)
        .cloned()
        .expect("expected raw note")
}

#[allow(dead_code)]
pub fn assert_unconfirmed(scene: &Scene, key: &str, label: &str) {
    let held = undelivered(scene, "a");
    let note = held
        .iter()
        .find(|n| n["key"] == key)
        .unwrap_or_else(|| panic!("{label}: todo must remain held: {held:?}"));
    assert_eq!(note["wake_unconfirmed"], true, "{label}: {note}");
    let raw = raw_note(scene, key);
    assert_eq!(raw["due_next_turn"], true, "{label}: {raw}");
    assert!(raw["waking_until"].is_null(), "{label}: {raw}");
    assert!(raw["said"].is_null(), "{label}: {raw}");

    let st = scene.agent_status("a");
    assert!(
        st["idle"].is_u64(),
        "{label}: unconfirmed wake must keep idle so newer todos can still wake: {st}"
    );
    assert_eq!(st["woken"]["ok"], false, "{label}: {st}");
    let why = st["woken"]["why"].as_str().unwrap_or("");
    assert!(!why.trim().is_empty(), "{label}: empty woken.why: {st}");
}
