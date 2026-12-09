//! Which change a work directory is at work on, as the center records it
//! (`origins.attached`): set by `publish` with `dir`, cleared by every close
//! in the same write, read alike by `worked_here` (a lost `aigit-work.json`)
//! and `close_gone` (a directory that is gone). Review wdreview M1–M5, M17, M18.
mod common;

use common::{LINES, Lab, landed};
use serde_json::{Value, json};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const QUIET: &[(&str, &str)] = &[("AIGIT_NO_RUNNER", "1")];

fn state_file(lab: &Lab, dir: &Path) -> PathBuf {
    let gitdir = lab.git(dir, &["rev-parse", "--absolute-git-dir"]);
    Path::new(&gitdir).join("aigit-work.json")
}

fn db(lab: &Lab) -> rusqlite::Connection {
    rusqlite::Connection::open(lab.data().join("state.db")).unwrap()
}

fn meta(lab: &Lab, key: &str) -> Option<String> {
    db(lab)
        .query_row("SELECT value FROM meta WHERE key=?1", [key], |r| r.get(0))
        .ok()
}

/// M3: a change a revert opened again is taken up by the directory that
/// publishes it again; that directory losing `aigit-work.json` then finds it
/// again, and goes on with it instead of opening a second change.
#[test]
fn a_reopened_change_taken_up_again_is_found_after_a_lost_state_file() {
    let lab = Lab::new("attached-takeover");
    lab.no_follow();
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    let quiet = |dir: &Path, args: &[&str]| {
        let r = lab.run(dir, args, QUIET, None);
        assert_eq!(r.code, 0, "{args:?}: {} {}", r.out, r.err);
        r.json
    };
    lab.set_line(&w1, "f.txt", 2, "two-v1");
    let c1 = quiet(&w1, &["land", "--no-wait"])["entry"]["change"]
        .as_str()
        .unwrap()
        .to_string();
    quiet(&repo, &["queue", "run"]);
    // Closed as landed elsewhere while w1 still notes it, then opened again.
    let closed = lab.request(json!({"op": "close", "change": c1, "reason": "landed"}));
    assert_eq!(closed.json["change"]["state"], "closed", "{}", closed.out);
    quiet(&repo, &["revert", &c1, "--no-wait"]);
    quiet(&repo, &["queue", "run"]);
    assert_eq!(quiet(&repo, &["show", &c1])["change"]["state"], "open");

    // w1 never caught up (no follow) and still notes c1: its next version
    // takes c1 up again.
    lab.set_line(&w1, "f.txt", 4, "four-v2");
    let published = quiet(&w1, &["publish"]);
    assert_eq!(
        published["status"]["change"]["id"],
        c1.as_str(),
        "{published}"
    );

    fs::remove_file(state_file(&lab, &w1)).unwrap();
    let st = quiet(&w1, &["status"]);
    assert_eq!(st["status"]["change"]["id"], c1.as_str(), "{st}");
    lab.set_line(&w1, "f.txt", 6, "six-v3");
    let again = quiet(&w1, &["publish"]);
    assert_eq!(again["status"]["change"]["id"], c1.as_str(), "{again}");
    assert!(
        again["status"]["conflicts"].as_array().unwrap().is_empty(),
        "{again}"
    );
    assert_eq!(
        quiet(&repo, &["ls"])["changes"].as_array().unwrap().len(),
        1
    );
}

/// M4: whether a directory is at work on a change is not worked out from
/// the events: with them all gone, a finished change opened again by a
/// revert is still not bound to the directory, nor its files touched.
#[test]
fn finished_changes_stay_unbound_without_events() {
    let lab = Lab::new("attached-no-events");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    lab.set_line(&w1, "f.txt", 2, "two-v1");
    lab.ok(&w1, &["publish"]);
    let c1 = lab.change(&w1);
    lab.set_line(&w1, "f.txt", 4, "four-v2");
    assert!(landed(&lab.ok(&w1, &["land"])));
    lab.settle();
    assert!(landed(&lab.ok(&repo, &["revert", &c1])));
    lab.settle();
    assert_eq!(lab.read(&w1, "f.txt"), LINES);

    db(&lab).execute("DELETE FROM events", []).unwrap();
    let synced = lab.ok(&w1, &["sync"]);
    assert!(synced["status"].is_null(), "{synced}");
    assert!(synced["published"].is_null(), "{synced}");
    assert_eq!(lab.read(&w1, "f.txt"), LINES);
    assert_eq!(lab.ok(&repo, &["show", &c1])["change"]["state"], "open");
}

/// M1: the fields of `dir` the kernel reads itself are text, or refused;
/// a record that is not JSON at all stops nobody's command.
#[test]
fn odd_origins_are_refused_or_passed_over() {
    let lab = Lab::new("attached-odd");
    for dir in [
        json!({"git_dir": 123}),
        json!({"id": {}}),
        json!({"machine": []}),
        json!({"path": true}),
    ] {
        let r = lab.request(json!({
            "op": "publish", "change": "0123456789abcdef", "commit": "HEAD", "dir": dir
        }));
        assert_eq!(r.json["error"], "usage", "{dir}: {}", r.out);
    }

    let w1 = lab.connect("w1");
    let w2 = lab.connect("w2");
    lab.set_line(&w1, "f.txt", 2, "two");
    lab.ok(&w1, &["publish"]);
    lab.set_line(&w2, "f.txt", 6, "six");
    lab.ok(&w2, &["publish"]);
    let c2 = lab.change(&w2);
    db(&lab)
        .execute("UPDATE origins SET dir='{broken' WHERE change_id=?1", [&c2])
        .unwrap();
    // w1 goes: its change is closed, w2's (whose record is broken) is not.
    let c1 = lab.change(&w1);
    lab.git(
        &lab.repo(),
        &["worktree", "remove", "--force", w1.to_str().unwrap()],
    );
    let r = lab.run(&lab.repo(), &["ls"], QUIET, None);
    assert_eq!(r.code, 0, "{}", r.err);
    assert!(r.err.is_empty(), "{}", r.err);
    let open: Vec<&str> = r.json["changes"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|c| c["id"].as_str())
        .collect();
    assert_eq!(open, vec![c2.as_str()], "{} closed {c1}", r.out);
}

/// M18: a gone directory whose change has a landing in line is not closed
/// (that landing says how it ends), and finding it so writes nothing: a
/// command that only reads waits on no disk for it.
#[test]
fn a_gone_directory_with_a_landing_in_line_costs_readers_no_write() {
    let lab = Lab::new("attached-queued-gone");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    let w2 = lab.connect("w2");
    lab.set_line(&w1, "f.txt", 2, "two");
    lab.run(&w1, &["land", "--no-wait"], QUIET, None);
    let c1 = lab.change(&w1);
    lab.git(
        &repo,
        &["worktree", "remove", "--force", w1.to_str().unwrap()],
    );
    lab.set_line(&w2, "f.txt", 6, "six");
    lab.run(&w2, &["publish"], QUIET, None);
    let durable = meta(&lab, "events_durable");
    let newest: i64 = db(&lab)
        .query_row("SELECT MAX(seq) FROM events", [], |r| r.get(0))
        .unwrap();
    assert!(
        durable.as_deref().and_then(|d| d.parse::<i64>().ok()) < Some(newest),
        "the publish leaves events not yet on the disk"
    );
    for _ in 0..3 {
        let r = lab.run(&w2, &["hold", "--list"], QUIET, None);
        assert_eq!(r.code, 0, "{}", r.err);
    }
    assert_eq!(meta(&lab, "events_durable"), durable);
    let shown = lab.ok(&repo, &["show", &c1]);
    assert_eq!(shown["change"]["state"], "open", "{shown}");
}

/// M17: what every command does first (open the center, align the branch,
/// end the changes of gone directories) is done once for a whole stream.
#[test]
fn a_stream_looks_at_gone_directories_once() {
    let lab = Lab::new("attached-stream");
    let w1 = lab.connect("w1");
    lab.set_line(&w1, "f.txt", 2, "two");
    lab.ok(&w1, &["publish"]);
    let c1 = lab.change(&w1);
    let mut child = Command::new(env!("CARGO_BIN_EXE_aigit"))
        .args(["request", "--stream"])
        .current_dir(lab.repo())
        .env("HOME", &lab.root)
        .env("GIT_CONFIG_GLOBAL", lab.root.join("gitconfig"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("AIGIT_NO_RUNNER", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = std::io::BufReader::new(child.stdout.take().unwrap());
    let mut ask = |input: &mut std::process::ChildStdin, req: Value| -> Value {
        use std::io::BufRead;
        writeln!(input, "{req}").unwrap();
        input.flush().unwrap();
        let mut line = String::new();
        output.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    };
    assert_eq!(
        ask(&mut input, json!({"op": "status", "change": c1}))["change"]["state"],
        "open"
    );
    lab.git(
        &lab.repo(),
        &["worktree", "remove", "--force", w1.to_str().unwrap()],
    );
    // Not looked at again within the stream: still open.
    assert_eq!(
        ask(&mut input, json!({"op": "status", "change": c1}))["change"]["state"],
        "open"
    );
    drop(input);
    assert!(child.wait().unwrap().success());
    // The next command does look.
    let shown = lab.ok(&lab.repo(), &["show", &c1]);
    assert_eq!(shown["change"]["close_reason"], "gone", "{shown}");
}
