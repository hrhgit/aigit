//! Read-only `aigit status` guarantees (`aigit-work.json` and `state.db`
//! unchanged), computed `catch_up_error` & `last_landed`, single `main`
//! snapshot per command, status/events consistency under concurrent writes,
//! and own commits beneath catch-up merge reporting (W03 #6, W04 #2/#3,
//! followups 81②; migrated from `workdir_status_consistency.rs`).
mod common;

#[cfg(unix)]
use common::AIGIT;
use common::{Lab, landed};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};

fn db(lab: &Lab) -> rusqlite::Connection {
    rusqlite::Connection::open(lab.data().join("state.db")).unwrap()
}

fn work_json_path(lab: &Lab, dir: &Path) -> PathBuf {
    PathBuf::from(lab.git(dir, &["rev-parse", "--absolute-git-dir"])).join("aigit-work.json")
}

fn data_version(conn: &rusqlite::Connection) -> i64 {
    conn.query_row("PRAGMA data_version", [], |r| r.get(0))
        .unwrap()
}

fn durable_events(conn: &rusqlite::Connection) -> i64 {
    conn.query_row(
        "SELECT value FROM meta WHERE key='events_durable'",
        [],
        |r| r.get::<_, String>(0),
    )
    .ok()
    .and_then(|v| v.parse().ok())
    .unwrap_or(0)
}

fn max_event(conn: &rusqlite::Connection) -> i64 {
    conn.query_row("SELECT COALESCE(MAX(seq), 0) FROM events", [], |r| r.get(0))
        .unwrap()
}

/// W04 #3: `aigit status` never writes `aigit-work.json` across `last_landed`,
/// center rebind, or stale `merging`/`unresolved`; writing commands clear/persist them.
#[test]
fn status_never_mutates_work_json_for_last_landed_rebind_or_stale_merging() {
    let lab = Lab::new("status-ro-workjson");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    let wf = work_json_path(&lab, &w1);

    // (a) `last_landed` stays across repeated `status` until next writing command.
    lab.set_line(&w1, "f.txt", 2, "land-me");
    lab.quiet(&w1, &["land", "--no-wait"]);
    lab.ok(&repo, &["queue", "run"]);
    let before_a = fs::read(&wf).unwrap();
    let st1 = lab.quiet(&w1, &["status", "--no-plugins"]);
    let st2 = lab.quiet(&w1, &["status", "--no-plugins"]);
    assert_eq!(
        fs::read(&wf).unwrap(),
        before_a,
        "status must not clear last_landed on disk"
    );
    assert!(st1["last_landed"].is_object(), "{st1}");
    assert_eq!(st1["last_landed"], st2["last_landed"]);
    // No-op background `publish` keeps `last_landed`; `sync` consumes it.
    let pub_clean = lab.quiet(&w1, &["publish"]);
    assert_eq!(pub_clean["last_landed"], st1["last_landed"]);
    assert_eq!(
        lab.quiet(&w1, &["status", "--no-plugins"])["last_landed"],
        st1["last_landed"]
    );
    let synced = lab.quiet(&w1, &["sync"]);
    assert_eq!(synced["last_landed"], st1["last_landed"]);
    assert!(lab.quiet(&w1, &["status", "--no-plugins"])["last_landed"].is_null());

    // (b) Center rebind in `status` stays in memory only.
    lab.set_line(&w1, "f.txt", 3, "open-b");
    lab.quiet(&w1, &["publish"]);
    let mut raw: Value = serde_json::from_slice(&fs::read(&wf).unwrap()).unwrap();
    raw["change"] = Value::Null;
    raw["last_version"] = Value::Null;
    fs::write(&wf, serde_json::to_vec_pretty(&raw).unwrap()).unwrap();
    let before_b = fs::read(&wf).unwrap();
    let st_b = lab.quiet(&w1, &["status", "--no-plugins"]);
    assert!(
        st_b["status"].is_object(),
        "status must report rebound change: {st_b}"
    );
    assert_eq!(
        fs::read(&wf).unwrap(),
        before_b,
        "status rebind must not write aigit-work.json"
    );

    // (c) Stale `merging`/`unresolved` cleared in memory during `status` without writing disk.
    let head = lab.git(&w1, &["rev-parse", "HEAD"]);
    let tree = lab.git(&w1, &["rev-parse", "HEAD^{tree}"]);
    let other = lab.git(&repo, &["commit-tree", &tree, "-m", "other"]);
    raw["merging"] = json!({"main": head, "head": other});
    raw["unresolved"] = json!(["f.txt"]);
    fs::write(&wf, serde_json::to_vec_pretty(&raw).unwrap()).unwrap();
    let before_c = fs::read(&wf).unwrap();
    let st_c = lab.quiet(&w1, &["status", "--no-plugins"]);
    assert!(st_c["merging"].is_null(), "{st_c}");
    assert_eq!(st_c["unresolved"], json!([]), "{st_c}");
    assert_eq!(
        fs::read(&wf).unwrap(),
        before_c,
        "status base() must not write aigit-work.json"
    );
}

/// W03 #6: `catch_up_error` is shown only when `main` still matches the failing
/// main AND the directory has not reached `main`; never cleared by `status`.
#[test]
fn catch_up_error_displays_by_main_and_is_not_cleared_by_status() {
    let lab = Lab::new("status-ro-catchup-err");
    lab.no_follow();
    let repo = lab.repo();
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    let wf = work_json_path(&lab, &w1);

    // Advance main to M1 so w1 is behind M1.
    lab.set_line(&w2, "f.txt", 6, "m1");
    assert!(landed(&lab.ok(&w2, &["land"])));
    lab.settle();
    let m1 = lab.main();

    // Record catch_up_error at M1.
    let mut raw: Value = serde_json::from_slice(&fs::read(&wf).unwrap()).unwrap();
    raw["catch_up_error"] = json!("blocked at M1");
    raw["catch_up_error_main"] = json!(m1);
    fs::write(&wf, serde_json::to_vec_pretty(&raw).unwrap()).unwrap();
    let bytes_before = fs::read(&wf).unwrap();

    // Repeated `status` keeps showing it and does NOT modify aigit-work.json.
    for _ in 0..2 {
        let st = lab.quiet(&w1, &["status", "--no-plugins"]);
        assert_eq!(st["catch_up_error"], "blocked at M1", "{st}");
        assert_eq!(fs::read(&wf).unwrap(), bytes_before);
    }

    // Advance main to M2: `status` stops showing stale M1 error without writing disk.
    lab.set_line(&w2, "f.txt", 7, "m2");
    assert!(landed(&lab.ok(&w2, &["land"])));
    lab.settle();
    let st_m2 = lab.quiet(&w1, &["status", "--no-plugins"]);
    assert!(
        st_m2["catch_up_error"].is_null(),
        "stale error must hide on M2: {st_m2}"
    );
    assert_eq!(
        fs::read(&wf).unwrap(),
        bytes_before,
        "status must not rewrite aigit-work.json"
    );

    // Writing command (`sync`) clears it from disk.
    lab.quiet(&w1, &["sync"]);
    let after: Value = serde_json::from_slice(&fs::read(&wf).unwrap()).unwrap();
    assert!(after.get("catch_up_error").is_none(), "{after}");
    assert!(after.get("catch_up_error_main").is_none(), "{after}");
    assert_eq!(
        lab.ok(&repo, &["ls"])["changes"].as_array().unwrap().len(),
        0
    );
}

/// W04 #2 & #3: `aigit status` leaves both `state.db` and `aigit-work.json`
/// unchanged when no unflushed visible events exist, and uses one `main` snapshot.
#[test]
fn status_does_not_write_db_or_work_json_when_no_unflushed_visible_events() {
    let lab = Lab::new("status-no-write");
    lab.no_follow();
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    let wf1 = work_json_path(&lab, &w1);

    lab.set_line(&w1, "f.txt", 2, "w1-two");
    lab.quiet(&w1, &["sync"]);
    let conn = db(&lab);
    assert_eq!(durable_events(&conn), max_event(&conn));

    lab.set_line(&w2, "g.txt", 1, "w2-g");
    let first = lab.quiet(&w2, &["publish"]);
    let opened = first["status"]["change"]["opened_seq"].as_i64().unwrap();
    let dur0 = durable_events(&conn);
    assert!(dur0 >= opened, "{first}");
    lab.set_line(&w2, "g.txt", 1, "w2-g2");
    lab.quiet(&w2, &["publish"]);
    let dur1 = durable_events(&conn);
    assert_eq!(dur1, max_event(&conn));
    assert!(dur1 > dur0);
    let dv1 = data_version(&conn);
    let wf_bytes = fs::read(&wf1).unwrap();

    // Case A: 0 visible events and all events already durable -> neither state.db nor aigit-work.json changes.
    let st1 = lab.quiet(&w1, &["status", "--no-plugins"]);
    assert_eq!(st1["events"].as_array().unwrap().len(), 0, "{st1}");
    assert_eq!(st1["main"], st1["status"]["main"]);
    assert_eq!(durable_events(&conn), dur1);
    assert_eq!(data_version(&conn), dv1);
    assert_eq!(fs::read(&wf1).unwrap(), wf_bytes);

    // Case B: rewound cursor with only already-durable events -> no DB or work.json write.
    let mut state: Value = serde_json::from_slice(&fs::read(&wf1).unwrap()).unwrap();
    state["cursor"] = json!(0);
    fs::write(&wf1, serde_json::to_vec_pretty(&state).unwrap()).unwrap();
    let wf_bytes_b = fs::read(&wf1).unwrap();
    let dv2 = data_version(&conn);
    let st2 = lab.quiet(&w1, &["status", "--no-plugins"]);
    assert!(!st2["events"].as_array().unwrap().is_empty(), "{st2}");
    assert_eq!(durable_events(&conn), dur1);
    assert_eq!(data_version(&conn), dv2);
    assert_eq!(fs::read(&wf1).unwrap(), wf_bytes_b);

    // Case C: unflushed events in DB -> `status` (non-`on_disk`) flushes `events_durable` to `MAX(seq)`.
    let c1 = lab.change(&w1);
    let v1 = st2["status"]["version"]["commit"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        lab.request(json!({"op": "enqueue", "change": c1, "version": v1}))
            .code,
        0
    );
    lab.quiet(&lab.repo(), &["queue", "run"]);
    lab.set_line(&w2, "g.txt", 1, "w2-g-later");
    lab.quiet(&w2, &["publish"]);
    let max_after_w2 = max_event(&conn);
    assert_eq!(durable_events(&conn), max_after_w2);

    // Rewind `events_durable` to simulate unflushed events prior to `status`.
    conn.execute(
        "UPDATE meta SET value=?1 WHERE key='events_durable'",
        [dur1.to_string()],
    )
    .unwrap();
    let st3 = lab.quiet(&w1, &["status", "--no-plugins"]);
    let landed_seq = st3["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["kind"] == "landed")
        .and_then(|e| e["seq"].as_i64())
        .unwrap_or_else(|| panic!("expected landed event: {st3}"));
    let dur3 = durable_events(&conn);
    assert!(dur3 >= landed_seq && dur3 == max_after_w2);
}

#[cfg(unix)]
fn setup_driver_repo(lab: &Lab, driver_script: &str) -> (PathBuf, PathBuf) {
    let repo = lab.repo();
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    let driver = lab.root.join("drv.sh");
    common::write_exec(&driver, driver_script);
    lab.git(
        &repo,
        &[
            "config",
            "merge.drv.driver",
            &format!("'{}' %O %A %B", driver.display()),
        ],
    );
    lab.write(&repo, ".gitattributes", "f.txt merge=drv\n");
    lab.git(&repo, &["add", ".gitattributes"]);
    lab.git(&repo, &["commit", "-q", "-m", "attrs"]);
    lab.ok(&repo, &["ls"]);
    lab.settle();
    lab.ok(&w1, &["sync"]);
    lab.ok(&w2, &["sync"]);
    (w1, w2)
}

#[cfg(unix)]
#[test]
fn sync_and_publish_do_not_reuse_stale_status_on_concurrent_close_or_enqueue() {
    // Scenario A: concurrent close during `sync`'s `after_publish`.
    let lab = Lab::new("reuse-stale-close");
    let trigger = lab.root.join("trigger-close");
    let fired = lab.root.join("fired-close");
    let script = format!(
        "#!/bin/sh\nif [ -f '{t}' ] && [ ! -f '{f}' ]; then\n  touch '{f}'\n  cid=$(cat '{t}')\n  env -u AIGIT_NESTED '{AIGIT}' -C '{r}' --json close \"$cid\" >/dev/null 2>&1 || true\nfi\ngit merge-file \"$2\" \"$1\" \"$3\"\n",
        t = trigger.display(),
        f = fired.display(),
        r = lab.repo().display(),
    );
    let (w1, w2) = setup_driver_repo(&lab, &script);
    lab.set_line(&w2, "f.txt", 2, "w2-two");
    lab.quiet(&w2, &["publish"]);
    lab.set_line(&w1, "f.txt", 2, "w1-two-v1");
    lab.quiet(&w1, &["publish"]);
    fs::write(&trigger, lab.change(&w1)).unwrap();
    lab.set_line(&w1, "f.txt", 2, "w1-two-v2");
    let synced = lab.quiet(&w1, &["sync"]);
    assert!(fired.exists());
    assert!(
        synced["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["kind"] == "closed")
    );
    assert_eq!(synced["status"]["change"]["state"], "closed");
    assert_eq!(synced["status"]["conflicts"].as_array().unwrap().len(), 0);

    // Scenario B: concurrent enqueue during `publish`'s `after_publish`.
    let lab2 = Lab::new("reuse-stale-enqueue");
    let trigger2 = lab2.root.join("trigger-enq");
    let fired2 = lab2.root.join("fired-enq");
    let script2 = format!(
        "#!/bin/sh\nif [ -f '{t}' ] && [ ! -f '{f}' ]; then\n  touch '{f}'\n  cid=$(cat '{t}')\n  ver=$(env -u AIGIT_NESTED '{AIGIT}' -C '{r}' --json show \"$cid\" | sed -n 's/.*\"commit\":\"\\([0-9a-f]\\{{40\\}}\\)\".*/\\1/p' | head -n1)\n  printf '{{\"protocol\":2,\"op\":\"enqueue\",\"change\":\"%s\",\"version\":\"%s\"}}\\n' \"$cid\" \"$ver\" | env -u AIGIT_NESTED AIGIT_NO_RUNNER=1 '{AIGIT}' -C '{r}' request >/dev/null 2>&1 || true\nfi\ngit merge-file \"$2\" \"$1\" \"$3\"\n",
        t = trigger2.display(),
        f = fired2.display(),
        r = lab2.repo().display(),
    );
    let (w1b, w2b) = setup_driver_repo(&lab2, &script2);
    lab2.hook("cat > /dev/null; exit 0");
    lab2.set_line(&w2b, "f.txt", 2, "w2-two");
    lab2.quiet(&w2b, &["publish"]);
    lab2.set_line(&w1b, "f.txt", 2, "w1-two-v1");
    lab2.quiet(&w1b, &["publish"]);
    fs::write(&trigger2, lab2.change(&w1b)).unwrap();
    lab2.set_line(&w1b, "f.txt", 2, "w1-two-v2");
    let published = lab2.quiet(&w1b, &["publish"]);
    assert!(fired2.exists());
    assert_eq!(published["status"]["queue"]["state"], "queued");
}

#[test]
fn superseded_rejection_is_not_shown_in_status() {
    let lab = Lab::new("status-old-rejection");
    lab.no_follow();
    let w1 = lab.connect("w1");
    lab.set_line(&w1, "f.txt", 2, "two");
    lab.hook("cat > /dev/null; echo no >&2; exit 1");
    assert_eq!(lab.run(&w1, &["land"], &[], None).json["error"], "rejected");
    let kinds = |st: &Value| -> Vec<String> {
        st["events"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|e| e["kind"].as_str().map(str::to_string))
            .collect()
    };
    assert!(kinds(&lab.quiet(&w1, &["status", "--no-plugins"])).contains(&"rejected".into()));
    lab.settle();
    fs::remove_file(lab.data().join("hooks").join("pre-land")).unwrap();
    assert!(landed(&lab.ok(&w1, &["land"])));
    let after = lab.quiet(&w1, &["status", "--no-plugins"]);
    assert!(!kinds(&after).contains(&"rejected".into()), "{after}");
}

/// followups 81②: after `aigit sync` creates an `Aigit-Catch-Up` merge commit
/// on top of own commits, `status` and `sync` report the newest own commit and
/// total count (computed from trailer + `HEAD^1`, never persisted).
#[test]
fn commits_under_catch_up_reported_in_status_and_sync_without_persistence() {
    let lab = Lab::new("status-commits-under-catchup");
    lab.no_follow();
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));

    // Make 3 own commits in w1.
    let mut last_own = String::new();
    for (i, line) in [(1, "a"), (2, "b"), (3, "c")] {
        lab.write(&w1, &format!("own{i}.txt"), &format!("{line}\n"));
        lab.git(&w1, &["add", "-A"]);
        lab.git(&w1, &["commit", "-q", "-m", &format!("own {i}")]);
        last_own = lab.git(&w1, &["rev-parse", "HEAD"]);
    }
    let short_own = &last_own[..7];

    // Advance main in w2, then sync w1 to generate a catch-up merge commit.
    lab.write(&w2, "main_other.txt", "from w2\n");
    assert!(landed(&lab.ok(&w2, &["land"])));
    lab.settle();

    let synced = lab.ok(&w1, &["sync"]);
    assert_eq!(
        synced["commits_under_catch_up"]["first"],
        last_own.as_str(),
        "{synced}"
    );
    assert_eq!(synced["commits_under_catch_up"]["count"], 3, "{synced}");
    let sync_text = lab.text(&w1, &["sync"]);
    let expected = format!(
        "主干已并入当前分支，你的 3 个未落地提交（最新 {short_own}）仍在分支历史里，照常 aigit land 即可（git log --first-parent 可见）。"
    );
    assert!(
        sync_text.contains(&expected),
        "sync text missing hint:\n{sync_text}"
    );

    let st = lab.ok(&w1, &["status", "--no-plugins"]);
    assert_eq!(
        st["commits_under_catch_up"]["first"],
        last_own.as_str(),
        "{st}"
    );
    assert_eq!(st["commits_under_catch_up"]["count"], 3, "{st}");
    let st_text = lab.text(&w1, &["status", "--no-plugins"]);
    assert!(
        st_text.contains(&expected),
        "status text missing hint:\n{st_text}"
    );

    // Nothing persisted in aigit-work.json for commits_under_catch_up.
    let wf: Value = serde_json::from_slice(&fs::read(work_json_path(&lab, &w1)).unwrap()).unwrap();
    assert!(wf.get("commits_under_catch_up").is_none(), "{wf}");

    // Making a new commit on top hides the hint (own commit is now at HEAD).
    lab.write(&w1, "own4.txt", "d\n");
    lab.git(&w1, &["add", "own4.txt"]);
    lab.git(&w1, &["commit", "-q", "-m", "own 4"]);
    let st_after = lab.ok(&w1, &["status", "--no-plugins"]);
    assert!(st_after["commits_under_catch_up"].is_null(), "{st_after}");
}

#[test]
fn commits_under_catch_up_excludes_commits_already_on_main() {
    let lab = Lab::new("status-under-catchup-landed");
    lab.no_follow();
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));

    // 1. Make 2 own commits in w1 and land them onto main (`land` creates an Aigit-Catch-Up merge).
    for (i, line) in [(1, "a"), (2, "b")] {
        lab.write(&w1, &format!("done{i}.txt"), &format!("{line}\n"));
        lab.git(&w1, &["add", "-A"]);
        lab.git(&w1, &["commit", "-q", "-m", &format!("done {i}")]);
    }
    assert!(landed(&lab.ok(&w1, &["land"])));
    lab.settle();

    // Already on main: field is still present with count 0, and text stays silent.
    let st = lab.ok(&w1, &["status", "--no-plugins"]);
    assert_eq!(st["commits_under_catch_up"]["count"], 0, "{st}");
    assert!(st["commits_under_catch_up"]["first"].is_null(), "{st}");
    let st_text = lab.text(&w1, &["status", "--no-plugins"]);
    assert!(!st_text.contains("仍在分支历史里"), "{st_text}");

    // Another landing from w2 + sync in w1 keeps count at 0.
    lab.write(&w2, "other1.txt", "o1\n");
    assert!(landed(&lab.ok(&w2, &["land"])));
    lab.settle();
    let synced = lab.ok(&w1, &["sync"]);
    assert_eq!(synced["commits_under_catch_up"]["count"], 0, "{synced}");
    let sync_text = lab.text(&w1, &["sync"]);
    assert!(!sync_text.contains("仍在分支历史里"), "{sync_text}");

    // 2. Make 1 new unlanded commit C3 on top; after w2 lands and w1 syncs, only C3 is counted.
    lab.write(&w1, "fresh3.txt", "c3\n");
    lab.git(&w1, &["add", "fresh3.txt"]);
    lab.git(&w1, &["commit", "-q", "-m", "fresh 3"]);
    let c3 = lab.git(&w1, &["rev-parse", "HEAD"]);
    lab.write(&w2, "other2.txt", "o2\n");
    assert!(landed(&lab.ok(&w2, &["land"])));
    lab.settle();

    let st_c3 = lab.ok(&w1, &["sync"]);
    assert_eq!(st_c3["commits_under_catch_up"]["count"], 1, "{st_c3}");
    assert_eq!(
        st_c3["commits_under_catch_up"]["first"],
        c3.as_str(),
        "{st_c3}"
    );
    let text_c3 = lab.text(&w1, &["status", "--no-plugins"]);
    assert!(
        text_c3.contains(&format!(
            "主干已并入当前分支，你的未落地提交 {} 仍在分支历史里，照常 aigit land 即可（git log --first-parent 可见）。",
            &c3[..7]
        )),
        "{text_c3}"
    );

    // 3. Partial landing: enqueue C3 with `--no-wait`, commit C4 locally before C3 lands,
    //    then land C3 and sync -> only C4 is unlanded under the catch-up merge.
    lab.quiet(&w1, &["land", "--no-wait"]);
    lab.write(&w1, "fresh4.txt", "c4\n");
    lab.git(&w1, &["add", "fresh4.txt"]);
    lab.git(&w1, &["commit", "-q", "-m", "fresh 4"]);
    let c4 = lab.git(&w1, &["rev-parse", "HEAD"]);
    lab.ok(&lab.repo(), &["queue", "run"]);

    let st_c4 = lab.ok(&w1, &["sync"]);
    assert_eq!(st_c4["commits_under_catch_up"]["count"], 1, "{st_c4}");
    assert_eq!(
        st_c4["commits_under_catch_up"]["first"],
        c4.as_str(),
        "{st_c4}"
    );
}
