//! Work-directory binding alignment (`origins.attached`), revert-rebind rules,
//! `close_gone`, orphan ref cleanup, split origin columns, and legacy compat
//! migration (W03 #1/#4/#5, W20 #1; migrated from `workdir_attached.rs` and
//! `workdir_revert_rebind.rs`).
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

/// W03 #1: idempotent `op:"publish"` with `dir` on an already-closed change must
/// return `closed` without resetting `origins.attached = 1`; idempotent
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
    let dir_obj = lab.ok(&repo, &["show", &c1])["dir"].clone();

    let closed = lab.request(json!({"op": "close", "change": c1, "reason": "abandoned"}));
    assert_eq!(closed.code, 0, "{}", closed.out);
    let attached = |lab: &Lab| -> i64 {
        db(lab)
            .query_row(
                "SELECT attached FROM origins WHERE change_id=?1",
                [&c1],
                |r| r.get(0),
            )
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
        .execute("UPDATE origins SET attached=1 WHERE change_id=?1", [&c1])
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

/// W03 #5: `origins.dir` is no longer written (`""`); `show` and `latest` read
/// exclusively from split columns (`machine`, `path`, `git_dir`, `dir_id`).
#[test]
fn origins_reads_split_columns_and_leaves_dir_column_empty() {
    let lab = Lab::new("bind-w03-5-origins-cols");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    lab.set_line(&w1, "f.txt", 2, "v1");
    lab.ok(&w1, &["publish"]);
    let c1 = lab.change(&w1);

    let dir_col: String = db(&lab)
        .query_row("SELECT dir FROM origins WHERE change_id=?1", [&c1], |r| {
            r.get(0)
        })
        .unwrap();
    assert!(
        dir_col.is_empty(),
        "origins.dir must stay empty: {dir_col:?}"
    );

    db(&lab)
        .execute(
            "UPDATE origins SET dir='{\"machine\":\"BOGUS\",\"path\":\"/bogus\",\"git_dir\":\"/bogus\",\"id\":\"bogus\"}' WHERE change_id=?1",
            [&c1],
        )
        .unwrap();
    let shown = lab.ok(&repo, &["show", &c1]);
    assert_ne!(shown["dir"]["machine"], "BOGUS", "{shown}");
    assert_ne!(shown["dir"]["path"], "/bogus", "{shown}");
    let latest = lab.request(json!({"op": "latest", "open": true})).json;
    assert_eq!(
        latest["changes"][0]["dir"]["machine"],
        shown["dir"]["machine"]
    );
    assert_eq!(latest["changes"][0]["dir"]["path"], shown["dir"]["path"]);
}

/// W20 #1: schema backfill and legacy `meta["dir:*"]` migration both unify
/// `origins.attached = 1` for a reverted-and-reopened open change.
#[test]
fn reverted_open_change_compat_migration_unifies_attached_to_one() {
    let lab = Lab::new("bind-w20-1-reverted");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    lab.set_line(&w1, "f.txt", 2, "v1");
    lab.ok(&w1, &["publish"]);
    let c1 = lab.change(&w1);
    let gd1 = lab.git(&w1, &["rev-parse", "--absolute-git-dir"]);
    let id1: String = db(&lab)
        .query_row(
            "SELECT dir_id FROM origins WHERE change_id=?1",
            [&c1],
            |r| r.get(0),
        )
        .unwrap();

    // Path A: legacy `origins` table without `attached` or `path` columns.
    {
        let conn = db(&lab);
        let legacy_json =
            json!({"machine": "m", "path": w1.to_string_lossy(), "git_dir": gd1, "id": id1})
                .to_string();
        conn.execute("DROP TABLE origins", []).unwrap();
        conn.execute("CREATE TABLE origins(change_id TEXT PRIMARY KEY, dir TEXT NOT NULL, time INTEGER NOT NULL)", []).unwrap();
        conn.execute(
            "INSERT INTO origins VALUES(?1, ?2, 10)",
            rusqlite::params![c1, legacy_json],
        )
        .unwrap();
        conn.execute("INSERT INTO landings(main_commit, change_id, version, created) VALUES('L1', ?1, 'V1', 15)", [&c1]).unwrap();
        conn.execute(
            "INSERT INTO reverted(landing, main_commit, created) VALUES('L1', 'R1', 20)",
            [],
        )
        .unwrap();
        conn.execute("PRAGMA user_version = 0", []).unwrap();
    }
    lab.ok(&repo, &["ls"]);
    let att_schema: i64 = db(&lab)
        .query_row(
            "SELECT attached FROM origins WHERE change_id=?1",
            [&c1],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        att_schema, 1,
        "schema migration must backfill attached=1 for reverted open change"
    );

    // Path B: legacy `meta["dir:<c>"]` migration.
    {
        let conn = db(&lab);
        conn.execute("DELETE FROM origins WHERE change_id=?1", [&c1])
            .unwrap();
        conn.execute("DELETE FROM meta WHERE key='dir_meta_migrated'", [])
            .unwrap();
        conn.execute(
            "INSERT OR REPLACE INTO meta(key, value) VALUES(?1, ?2)",
            rusqlite::params![
                format!("dir:{c1}"),
                json!({"dir": gd1, "id": id1}).to_string()
            ],
        )
        .unwrap();
    }
    lab.ok(&repo, &["dirs"]);
    let att_meta: i64 = db(&lab)
        .query_row(
            "SELECT attached FROM origins WHERE change_id=?1",
            [&c1],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        att_meta, 1,
        "legacy dir:* migration must set attached=1 for reverted open change"
    );
    assert_eq!(meta(&lab, "dir_meta_migrated").as_deref(), Some("1"));
}

#[test]
fn reopened_multi_version_change_is_not_rebound_or_corrupted_on_sync() {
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
    assert_eq!(lab.read(&w1, "f.txt"), LINES);

    assert!(lab.ok(&w1, &["status"])["status"].is_null());
    let synced = lab.ok(&w1, &["sync"]);
    assert!(synced["status"].is_null(), "{synced}");
    assert!(synced["published"].is_null(), "{synced}");
    assert!(synced["closed"].is_null(), "{synced}");
    assert_eq!(lab.read(&w1, "f.txt"), LINES);

    assert_eq!(lab.ok(&repo, &["show", &c1])["change"]["state"], "open");
    lab.write(&w1, "fresh.txt", "brand new\n");
    let c2 = lab.ok(&w1, &["publish"])["status"]["change"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_ne!(c2, c1);
}

#[test]
fn reopened_single_version_and_lost_state_stay_unbound_after_close() {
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

    let synced = lab.ok(&w1, &["sync"]);
    assert!(synced["closed"].is_null(), "{synced}");
    assert!(synced["status"].is_null(), "{synced}");

    let _ = fs::remove_file(state_file(&lab, &w1));
    assert!(lab.ok(&w1, &["status"])["status"].is_null());
    lab.git(
        &repo,
        &["worktree", "remove", "--force", w1.to_str().unwrap()],
    );
    assert_eq!(lab.ok(&repo, &["show", &c1])["change"]["state"], "open");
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
    assert_eq!(closed.json["change"]["state"], "closed", "{}", closed.out);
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
fn finished_changes_stay_unbound_without_events_and_odd_origins_refused() {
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
    assert!(landed(&lab.ok(&repo, &["revert", &c1])));
    lab.settle();
    db(&lab).execute("DELETE FROM events", []).unwrap();
    let synced = lab.ok(&w1, &["sync"]);
    assert!(synced["status"].is_null(), "{synced}");
    assert_eq!(lab.read(&w1, "f.txt"), LINES);
    assert_eq!(lab.ok(&repo, &["show", &c1])["change"]["state"], "open");
}

#[test]
fn gone_directory_with_queued_landing_and_stream_once() {
    let lab = Lab::new("bind-gone-queued-stream");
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
        ask(&mut input, json!({"op": "status", "change": c2}))["change"]["state"],
        "open"
    );
    lab.git(
        &repo,
        &["worktree", "remove", "--force", w2.to_str().unwrap()],
    );
    // W16 stamped stream session detects worktree removal immediately on the next line.
    let after = ask(&mut input, json!({"op": "status", "change": c2}));
    assert_eq!(after["change"]["state"], "closed", "{after}");
    assert_eq!(after["change"]["close_reason"], "gone", "{after}");
    drop(input);
    assert!(child.wait().unwrap().success());
    assert_eq!(
        lab.quiet(&repo, &["show", &c2])["change"]["close_reason"],
        "gone"
    );
}
