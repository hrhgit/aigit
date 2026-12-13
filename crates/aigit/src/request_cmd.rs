//! `aigit request`: one JSON request from the standard input, one JSON
//! answer. With `--stream`, one request per line and one answer per line,
//! in order, until the input ends: a program that asks a lot (a server
//! that forwards requests, a batch of reads) starts one aigit for all of
//! them. Still no service: it ends when its input does.
use crate::center::Center;
use crate::session::{CenterSession, FinishOpts};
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::center;
    use crate::session::{CenterSession, FinishOpts};
    use std::fs;
    use std::path::PathBuf;
    use std::process::Command;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static SEQ: AtomicUsize = AtomicUsize::new(0);

    struct TempRepo {
        root: PathBuf,
        dir: PathBuf,
    }

    impl TempRepo {
        fn new(tag: &str) -> Self {
            let n = SEQ.fetch_add(1, Ordering::SeqCst);
            let root = std::env::temp_dir().join(format!(
                "aigit-session-unit-{tag}-{}-{n}",
                std::process::id()
            ));
            let dir = root.join("repo");
            let _ = fs::remove_dir_all(&root);
            fs::create_dir_all(&dir).unwrap();
            let cfg = "[user]\n\tname = tester\n\temail = tester@example.invalid\n[init]\n\tdefaultBranch = main\n";
            fs::write(root.join("gitconfig"), cfg).unwrap();
            let repo = Self { root, dir };
            repo.git(&["init", "-q", "-b", "main"]);
            repo.git(&["config", "user.name", "tester"]);
            repo.git(&["config", "user.email", "tester@example.invalid"]);
            repo.git(&["config", "aigit.follow", "false"]);
            repo.git(&["commit", "--allow-empty", "-q", "-m", "init"]);
            repo
        }

        fn git(&self, args: &[&str]) {
            let out = Command::new("git")
                .current_dir(&self.dir)
                .env("HOME", &self.root)
                .env("XDG_CONFIG_HOME", self.root.join(".config"))
                .env("GIT_CONFIG_GLOBAL", self.root.join("gitconfig"))
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .args(args)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
    }

    impl Drop for TempRepo {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn session_uninitialized_fails_and_empty_finish_is_noop() {
        let repo = TempRepo::new("uninit");
        let common = Center::common_dir(&repo.dir).unwrap();
        assert!(!center::is_initialized(&common));

        let mut session = CenterSession::new(repo.dir.clone(), false);
        let err = session
            .open_for_request()
            .err()
            .expect("uninitialized center must fail");
        assert_eq!(err.code, "not_initialized");
        session.finish(FinishOpts::default());
        assert!(!center::is_initialized(&common));
    }

    #[test]
    fn session_reopens_rebuilt_center_and_center_ask_matches_answer() {
        let repo = TempRepo::new("reopen");
        let common = Center::common_dir(&repo.dir).unwrap();
        let center = Center::init(&common, &repo.dir, Some("main")).unwrap();
        assert!(center::is_initialized(&common));
        let id1 = center::kernel_db_identity(&center).expect("state.db identity");

        let mut session = CenterSession::new(repo.dir.clone(), false);
        let opened = session.set_initialized(center);
        let direct = opened
            .ask(json!({"op": "main", "on_disk": true}))
            .expect("Center::ask direct");
        let wrapped = answer(
            opened,
            &json!({"protocol": request::PROTOCOL, "op": "main", "on_disk": true}),
        )
        .expect("request_cmd::answer");
        assert_eq!(direct["main"], wrapped["main"]);
        assert_eq!(direct["machine"], wrapped["machine"]);
        assert_eq!(wrapped["protocol"], json!(request::PROTOCOL));
        let machine1 = direct["machine"].as_str().unwrap().to_string();

        // Subsequent open_for_request reuses the existing center while DB identity matches.
        let reused = session.open_for_request().unwrap();
        assert_eq!(center::kernel_db_identity(reused), Some(id1));
        let data_dir = reused.dir.clone();

        // Rebuild center while session still holds the old handle; next open_for_request reopens.
        fs::remove_dir_all(&data_dir).unwrap();
        let fresh = Center::init(&common, &repo.dir, Some("main")).unwrap();
        let machine2 = fresh.ask(json!({"op": "main", "on_disk": true})).unwrap()["machine"]
            .as_str()
            .unwrap()
            .to_string();
        assert_ne!(machine2, machine1);
        drop(fresh);

        let reopened = session.open_for_request().unwrap();
        let seen = reopened
            .ask(json!({"op": "main", "on_disk": true}))
            .unwrap();
        assert_eq!(seen["machine"].as_str(), Some(machine2.as_str()));

        session.finish(FinishOpts {
            queue_run: true,
            handing_events: true,
            ..FinishOpts::default()
        });
        session.done();
    }
}
