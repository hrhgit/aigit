//! Work-directory binding alignment (`changes.attached`), revert-rebind rules,
//! `close_gone`, orphan ref cleanup, and split origin columns
//! (W03 #1/#4/#5; migrated from `workdir_attached.rs` and
//! `workdir_revert_rebind.rs`).
mod common;

use common::{Lab, landed};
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

/// W03 #1: idempotent `op:"publish"` with `dir` on an already-closed change must
/// return `closed` without resetting `changes.attached = 1`; idempotent
/// `op:"close"` (when `UPDATE changes` touches 0 rows) must still detach.
#[test]
fn closed_change_idempotent_publish_rejects_and_close_idempotently_detaches() {
    let lab = Lab::new("bind-w03-1-closed");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    lab.set_line(&w1, "f.txt", 2, "two-a");
    let pub1 = lab.ok(&w1, &["publish"]);
    let c1 = lab.change(&w1);
    let v1 = pub1["published"].as_str().unwrap().to_string();
    let shown_dir = lab.ok(&repo, &["show", &c1])["dir"].clone();
    let dir_obj = json!({
        "machine": shown_dir["machine"],
        "path": shown_dir["path"],
        "git_dir": shown_dir["git_dir"],
        "id": shown_dir["id"],
    });

    let closed = lab.request(json!({"op": "close", "change": c1, "reason": "abandoned"}));
    assert_eq!(closed.code, 0, "{}", closed.out);
    let attached = |lab: &Lab| -> i64 {
        db(lab)
            .query_row("SELECT attached FROM changes WHERE id=?1", [&c1], |r| {
                r.get(0)
            })
            .unwrap()
    };
    assert_eq!(attached(&lab), 0);

    let repub = lab.request(json!({
        "op": "publish", "change": c1, "commit": v1, "dir": dir_obj,
    }));
    assert_eq!(repub.code, 1, "{}", repub.out);
    assert_eq!(repub.json["error"], "closed", "{}", repub.out);
    assert_eq!(
        attached(&lab),
        0,
        "closed republish must not set attached=1"
    );

    // Simulate stale attached=1 on a closed change: idempotent close clears it.
    db(&lab)
        .execute("UPDATE changes SET attached=1 WHERE id=?1", [&c1])
        .unwrap();
    let close2 = lab.request(json!({"op": "close", "change": c1, "reason": "abandoned"}));
    assert_eq!(close2.code, 0, "{}", close2.out);
    assert_eq!(attached(&lab), 0, "idempotent close must clear attached=0");
}

/// W03 #4: publishing from a directory whose change was closed externally leaves
/// no orphan `refs/aigit/v/<old>/<sha>` ref behind.
#[test]
fn closed_publish_leaves_no_orphan_version_ref() {
    let lab = Lab::new("bind-w03-4-orphan-ref");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    lab.set_line(&w1, "f.txt", 2, "v1");
    lab.ok(&w1, &["publish"]);
    let c1 = lab.change(&w1);
    let refs_before = lab.git(
        &repo,
        &[
            "for-each-ref",
            "--format=%(refname)",
            &format!("refs/aigit/v/{c1}/"),
        ],
    );

    lab.ok(&repo, &["close", &c1]);
    lab.set_line(&w1, "f.txt", 3, "v2-after-close");
    let pub2 = lab.ok(&w1, &["publish"]);
    let c2 = pub2["status"]["change"]["id"].as_str().unwrap();
    assert_ne!(c2, c1);
    let refs_after = lab.git(
        &repo,
        &[
            "for-each-ref",
            "--format=%(refname)",
            &format!("refs/aigit/v/{c1}/"),
        ],
    );
    assert_eq!(
        refs_after, refs_before,
        "must not leave orphan ref under closed change {c1}"
    );
}

/// W03 #5: `changes` stores split origin columns (`machine`, `path`, `git_dir`, `dir_id`)
/// with no separate `origins` table or `dir` JSON column; `show` and `changes` read from them.
#[test]
fn changes_stores_split_dir_columns_without_origins_table() {
    let lab = Lab::new("bind-w03-5-split-cols");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    lab.set_line(&w1, "f.txt", 2, "v1");
    lab.ok(&w1, &["publish"]);
    let c1 = lab.change(&w1);

    let conn = db(&lab);
    let has_origins: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='origins')",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(!has_origins, "origins table must be merged into changes");
    let mut stmt = conn.prepare("PRAGMA table_info(changes)").unwrap();
    let cols: Vec<String> = stmt
        .query_map([], |r| r.get::<_, String>(1))
        .unwrap()
        .map(|r| r.unwrap())
        .collect();
    assert!(
        !cols.iter().any(|c| c == "dir"),
        "changes.dir JSON column must not exist: {cols:?}"
    );
    for col in ["time", "machine", "path", "dir_id", "git_dir", "attached"] {
        assert!(
            cols.iter().any(|c| c == col),
            "changes must carry merged origin column {col}: {cols:?}"
        );
    }

    let shown = lab.ok(&repo, &["show", &c1]);
    assert!(shown["dir"]["machine"].is_string(), "{shown}");
    assert!(shown["dir"]["path"].is_string(), "{shown}");
    let latest = lab
        .request(json!({"op": "changes", "open": true, "with": ["dir"]}))
        .json;
    assert_eq!(
        latest["changes"][0]["dir"]["machine"],
        shown["dir"]["machine"]
    );
    assert_eq!(latest["changes"][0]["dir"]["path"], shown["dir"]["path"]);
}

#[test]
fn reopened_multi_version_change_rebinds_and_syncs_cleanly() {
    let lab = Lab::new("bind-revert-v2");
    let repo = lab.repo();
    let w1 = lab.connect("w1");

    lab.set_line(&w1, "f.txt", 2, "two-v1");
    lab.ok(&w1, &["publish"]);
    let c1 = lab.change(&w1);
    lab.set_line(&w1, "f.txt", 4, "four-v2");
    lab.ok(&w1, &["publish"]);
    assert!(landed(&lab.ok(&w1, &["land"])));
    lab.settle();
    assert!(lab.ok(&w1, &["status"])["status"].is_null());

    assert!(landed(&lab.ok(&repo, &["revert", &c1])));
    lab.settle();
    // Reverted content stays in w1 and the reopened change rebinds cleanly.
    let expected = lab.read(&w1, "f.txt");
    assert!(
        expected.contains("two-v1") && expected.contains("four-v2"),
        "{expected}"
    );

    assert_eq!(
        lab.ok(&w1, &["status"])["status"]["change"]["id"],
        c1.as_str()
    );
    let synced = lab.ok(&w1, &["sync"]);
    assert_eq!(synced["status"]["change"]["id"], c1.as_str(), "{synced}");
    assert!(synced["closed"].is_null(), "{synced}");
    assert!(synced["published"].is_string(), "{synced}");
    assert_eq!(lab.read(&w1, "f.txt"), expected);

    assert_eq!(lab.ok(&repo, &["show", &c1])["change"]["state"], "open");
    lab.write(&w1, "fresh.txt", "brand new\n");
    let pub_r = lab.ok(&w1, &["publish"]);
    assert_eq!(pub_r["status"]["change"]["id"], c1.as_str(), "{pub_r}");
    let shown = lab.ok(&repo, &["show", &c1]);
    assert_eq!(shown["versions"], 4, "{shown}");
    assert_eq!(shown["dir"]["attached"], true, "{shown}");
}

#[test]
fn reopened_single_version_rebinds_recovers_lost_state_and_closes_when_gone() {
    let lab = Lab::new("bind-revert-v1-lost");
    let repo = lab.repo();
    let w1 = lab.connect("w1");

    lab.set_line(&w1, "f.txt", 2, "two-v1");
    let c1 = lab.ok(&w1, &["land"])["entry"]["change"]
        .as_str()
        .unwrap()
        .to_string();
    lab.settle();
    assert!(landed(&lab.ok(&repo, &["revert", &c1])));
    lab.settle();

    assert!(lab.read(&w1, "f.txt").contains("two-v1"));
    let synced = lab.ok(&w1, &["sync"]);
    assert!(synced["closed"].is_null(), "{synced}");
    assert_eq!(synced["status"]["change"]["id"], c1.as_str(), "{synced}");

    // Even if aigit-work.json is lost, read-only `status` still finds the reopened change
    // without recreating the local state file.
    let _ = fs::remove_file(state_file(&lab, &w1));
    let st = lab.ok(&w1, &["status"]);
    assert_eq!(st["status"]["change"]["id"], c1.as_str(), "{st}");
    assert!(!state_file(&lab, &w1).exists());

    // Removing the origin worktree closes the reopened (detached) change as `gone`.
    lab.git(
        &repo,
        &["worktree", "remove", "--force", w1.to_str().unwrap()],
    );
    let shown = lab.ok(&repo, &["show", &c1]);
    assert_eq!(shown["change"]["state"], "closed", "{shown}");
    assert_eq!(shown["change"]["close_reason"], "gone", "{shown}");
}

#[test]
fn reopened_change_taken_up_again_is_found_after_lost_state_file() {
    let lab = Lab::new("bind-takeover");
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
    let closed = lab.request(json!({"op": "close", "change": c1, "reason": "landed"}));
    assert_eq!(closed.json["state"], "closed", "{}", closed.out);
    quiet(&repo, &["revert", &c1, "--no-wait"]);
    quiet(&repo, &["queue", "run"]);
    assert_eq!(quiet(&repo, &["show", &c1])["change"]["state"], "open");

    lab.set_line(&w1, "f.txt", 4, "four-v2");
    assert_eq!(
        quiet(&w1, &["publish"])["status"]["change"]["id"],
        c1.as_str()
    );

    fs::remove_file(state_file(&lab, &w1)).unwrap();
    let st = quiet(&w1, &["status"]);
    assert_eq!(st["status"]["change"]["id"], c1.as_str(), "{st}");
    assert!(
        !state_file(&lab, &w1).exists(),
        "status must not recreate aigit-work.json"
    );
    lab.set_line(&w1, "f.txt", 6, "six-v3");
    // Under W03 #3's safe recall rule, sync 3-way merges v2 and publishes v3 on c1.
    let again = quiet(&w1, &["sync"]);
    assert_eq!(again["status"]["change"]["id"], c1.as_str(), "{again}");
    assert_eq!(
        quiet(&repo, &["ls"])["changes"].as_array().unwrap().len(),
        1
    );
}

#[test]
fn reopened_and_finished_changes_work_without_events_and_odd_origins_refused() {
    let lab = Lab::new("bind-no-events-odd");
    let repo = lab.repo();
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
    lab.set_line(&w1, "f.txt", 2, "two-v1");
    lab.ok(&w1, &["publish"]);
    let c1 = lab.change(&w1);
    assert!(landed(&lab.ok(&w1, &["land"])));
    lab.settle();
    // Finished (landed) change stays unbound even if events table is cleared.
    db(&lab).execute("DELETE FROM events", []).unwrap();
    let synced_done = lab.ok(&w1, &["sync"]);
    assert!(synced_done["status"].is_null(), "{synced_done}");

    // Reverted reopened change rebinds and keeps its content even without events.
    assert!(landed(&lab.ok(&repo, &["revert", &c1])));
    lab.settle();
    db(&lab).execute("DELETE FROM events", []).unwrap();
    let synced = lab.ok(&w1, &["sync"]);
    assert_eq!(synced["status"]["change"]["id"], c1.as_str(), "{synced}");
    assert!(lab.read(&w1, "f.txt").contains("two-v1"));
    assert_eq!(lab.ok(&repo, &["show", &c1])["change"]["state"], "open");
}

#[test]
fn gone_directory_with_queued_landing_and_stream_once() {
    let lab = Lab::new("bind-gone-queued-stream");
    lab.hook("cat > /dev/null; exit 0");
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
    for _ in 0..3 {
        assert_eq!(lab.run(&w2, &["hold", "--list"], QUIET, None).code, 0);
    }
    assert_eq!(meta(&lab, "events_durable"), durable);
    assert_eq!(lab.quiet(&repo, &["show", &c1])["change"]["state"], "open");

    let c2 = lab.change(&w2);
    let mut child = Command::new(env!("CARGO_BIN_EXE_aigit"))
        .args(["request", "--stream"])
        .current_dir(&repo)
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
        ask(
            &mut input,
            json!({"protocol": 2, "op": "changes", "ids": [c2]})
        )["changes"][0]["state"],
        "open"
    );
    lab.git(
        &repo,
        &["worktree", "remove", "--force", w2.to_str().unwrap()],
    );
    // Raw `aigit request --stream` does not close gone worktree changes; it only reports `dir.gone`.
    let after = ask(
        &mut input,
        json!({"protocol": 2, "op": "changes", "ids": [c2], "with": ["dir"]}),
    );
    assert_eq!(after["changes"][0]["state"], "open", "{after}");
    assert_eq!(after["changes"][0]["dir"]["gone"], true, "{after}");
    drop(input);
    assert!(child.wait().unwrap().success());
    // A normal command (`show`) runs `close_gone` and closes the gone change.
    assert_eq!(
        lab.quiet(&repo, &["show", &c2])["change"]["close_reason"],
        "gone"
    );
}
