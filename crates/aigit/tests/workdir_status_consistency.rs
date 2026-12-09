//! Consistency between `status` and `events` under concurrent writes (review #8),
//! and keeping read-only `aigit status` free of SQLite writes/fsync when the workdir
//! has no unflushed visible events (review #9).
mod common;

use common::{AIGIT, Lab};
use serde_json::json;

fn db(lab: &Lab) -> rusqlite::Connection {
    rusqlite::Connection::open(lab.data().join("state.db")).unwrap()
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

// #8: `publish`/`sync` 复用中途 status 时，若 `after_publish` 期间并发发生了 `close` 或 `enqueue`，
// 本次输出的 `status` 必须刷新，不能与同一次输出的 `events` 自相矛盾。
#[cfg(unix)]
#[test]
fn sync_and_publish_do_not_reuse_stale_status_on_concurrent_close_or_enqueue() {
    // Scenario A: concurrent external `close` during `sync`'s `after_publish` merge-tree.
    {
        let lab = Lab::new("reuse-stale-close");
        let repo = lab.repo();
        let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));

        // Install a custom merge driver on f.txt that closes c1 once when triggered.
        let trigger = lab.root.join("trigger-close");
        let fired = lab.root.join("fired-close");
        let driver = lab.root.join("close-driver.sh");
        let script = format!(
            "#!/bin/sh\n\
             if [ -f '{trigger}' ] && [ ! -f '{fired}' ]; then\n\
               touch '{fired}'\n\
               cid=$(cat '{trigger}')\n\
               env -u AIGIT_NESTED '{AIGIT}' -C '{repo}' --json close \"$cid\" >/dev/null 2>&1 || true\n\
             fi\n\
             git merge-file \"$2\" \"$1\" \"$3\"\n",
            trigger = trigger.display(),
            fired = fired.display(),
            repo = repo.display(),
        );
        common::write_exec(&driver, &script);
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

        // Create two conflicting open changes so w1's second sync runs merge-tree in after_publish.
        lab.set_line(&w2, "f.txt", 2, "w2-two");
        lab.quiet(&w2, &["publish"]);
        lab.set_line(&w1, "f.txt", 2, "w1-two-v1");
        lab.quiet(&w1, &["publish"]);
        let c1 = lab.change(&w1);

        // Arm the merge driver to close c1 while w1's sync is in after_publish.
        std::fs::write(&trigger, &c1).unwrap();
        lab.set_line(&w1, "f.txt", 2, "w1-two-v2");
        let synced = lab.quiet(&w1, &["sync"]);
        assert!(fired.exists(), "custom merge driver must have fired");

        let events = synced["events"].as_array().unwrap();
        assert!(
            events.iter().any(|e| e["kind"] == "closed"),
            "sync events must observe concurrent close: {synced}"
        );
        assert_eq!(
            synced["status"]["change"]["state"], "closed",
            "sync status must not contradict concurrent closed event: {synced}"
        );
        assert_eq!(
            synced["status"]["conflicts"].as_array().unwrap().len(),
            0,
            "closed change must have 0 conflicts: {synced}"
        );
    }

    // Scenario B: concurrent `enqueue` during `publish`'s `after_publish` merge-tree.
    {
        let lab = Lab::new("reuse-stale-enqueue");
        let repo = lab.repo();
        let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));

        let trigger = lab.root.join("trigger-enq");
        let fired = lab.root.join("fired-enq");
        let driver = lab.root.join("enq-driver.sh");
        let script = format!(
            "#!/bin/sh\n\
             if [ -f '{trigger}' ] && [ ! -f '{fired}' ]; then\n\
               touch '{fired}'\n\
               cid=$(cat '{trigger}')\n\
               ver=$(env -u AIGIT_NESTED '{AIGIT}' -C '{repo}' --json show \"$cid\" | sed -n 's/.*\"commit\":\"\\([0-9a-f]\\{{40\\}}\\)\".*/\\1/p' | head -n1)\n\
               printf '{{\"op\":\"enqueue\",\"change\":\"%s\",\"version\":\"%s\"}}\\n' \"$cid\" \"$ver\" | env -u AIGIT_NESTED AIGIT_NO_RUNNER=1 '{AIGIT}' -C '{repo}' request >/dev/null 2>&1 || true\n\
             fi\n\
             git merge-file \"$2\" \"$1\" \"$3\"\n",
            trigger = trigger.display(),
            fired = fired.display(),
            repo = repo.display(),
        );
        common::write_exec(&driver, &script);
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

        lab.set_line(&w2, "f.txt", 2, "w2-two");
        lab.quiet(&w2, &["publish"]);
        lab.set_line(&w1, "f.txt", 2, "w1-two-v1");
        lab.quiet(&w1, &["publish"]);
        let c1 = lab.change(&w1);

        std::fs::write(&trigger, &c1).unwrap();
        lab.set_line(&w1, "f.txt", 2, "w1-two-v2");
        let published = lab.quiet(&w1, &["publish"]);
        assert!(fired.exists(), "custom merge driver must have fired");

        assert_eq!(
            published["status"]["queue"]["state"], "queued",
            "publish status must reflect concurrent enqueue instead of stale queue=null: {published}"
        );
    }
}

// #9: `aigit status` 在本目录没有未落盘的可见事件时，不抢 SQLite 写锁、不推进 `events_durable`、不改 `data_version`；
// 有本目录未落盘可见事件（如刚落地的 `landed`）时，仅落盘到本目录返回事件的最新序号（不顺带刷别的目录更晚的事件）。
#[test]
fn status_does_not_write_db_when_workdir_has_no_unflushed_visible_events() {
    let lab = Lab::new("status-no-write");
    lab.no_follow();
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));

    // w1 publishes and syncs so its cursor is caught up and durable.
    lab.set_line(&w1, "f.txt", 2, "w1-two");
    lab.quiet(&w1, &["sync"]);
    let conn = db(&lab);
    let dur0 = durable_events(&conn);
    let max0 = max_event(&conn);
    assert_eq!(dur0, max0);

    // w2 publishes: opening its change hands out the change's `opened_seq`,
    // so that one is made durable (L10); a later version of the same change
    // hands out no new event number and flushes nothing, leaving events
    // strictly for w2 above the durable mark.
    lab.set_line(&w2, "g.txt", 1, "w2-g");
    let first = lab.quiet(&w2, &["publish"]);
    let opened = first["status"]["change"]["opened_seq"].as_i64().unwrap();
    let dur0 = durable_events(&conn);
    assert!(
        dur0 >= opened,
        "a handed out opened_seq is durable: {first}"
    );
    lab.set_line(&w2, "g.txt", 1, "w2-g2");
    lab.quiet(&w2, &["publish"]);
    let dur1 = durable_events(&conn);
    let max1 = max_event(&conn);
    assert_eq!(
        dur1, dur0,
        "publish must keep on_disk=true without flushing"
    );
    assert!(
        max1 > dur1,
        "w2 publish must create unflushed events above durable"
    );
    let dv1 = data_version(&conn);

    // Case A: w1 has 0 visible events -> status must return [] with zero SQLite writes.
    let st1 = lab.quiet(&w1, &["status", "--no-plugins"]);
    assert_eq!(st1["events"].as_array().unwrap().len(), 0, "{st1}");
    assert_eq!(
        durable_events(&conn),
        dur1,
        "status with 0 visible events must not advance events_durable"
    );
    assert_eq!(
        data_version(&conn),
        dv1,
        "status with 0 visible events must not write state.db"
    );

    // Case B: w1 has already-durable visible events (cursor rewound to 0), plus w2 has unflushed events.
    let gitdir1 = lab.git(&w1, &["rev-parse", "--absolute-git-dir"]);
    let state_path = std::path::Path::new(&gitdir1).join("aigit-work.json");
    let mut state: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&state_path).unwrap()).unwrap();
    state["cursor"] = json!(0);
    std::fs::write(&state_path, serde_json::to_vec_pretty(&state).unwrap()).unwrap();

    let dv2 = data_version(&conn);
    let st2 = lab.quiet(&w1, &["status", "--no-plugins"]);
    assert!(
        !st2["events"].as_array().unwrap().is_empty(),
        "w1 should see its own durable historical events: {st2}"
    );
    assert_eq!(
        durable_events(&conn),
        dur1,
        "status seeing only already-durable events must not flush w2's newer events"
    );
    assert_eq!(
        data_version(&conn),
        dv2,
        "status seeing only already-durable events must not write state.db"
    );

    // Case C (#34 preserved): w1 gets a new unflushed `landed` event, then w2 adds a later unflushed event.
    // w1 status must return its `landed` event and flush only up to w1's last returned seq (not w2's later seq).
    let c1 = lab.change(&w1);
    let v1 = st2["status"]["version"]["commit"]
        .as_str()
        .unwrap()
        .to_string();
    let enq = lab.request(json!({"op": "enqueue", "change": c1, "version": v1}));
    assert_eq!(enq.code, 0, "{}", enq.out);
    lab.quiet(&lab.repo(), &["queue", "run"]);
    lab.set_line(&w2, "g.txt", 1, "w2-g-later");
    lab.quiet(&w2, &["publish"]);
    let max_after_w2 = max_event(&conn);

    let st3 = lab.quiet(&w1, &["status", "--no-plugins"]);
    let evs = st3["events"].as_array().unwrap();
    let landed_seq = evs
        .iter()
        .find(|e| e["kind"] == "landed")
        .and_then(|e| e["seq"].as_i64())
        .unwrap_or_else(|| panic!("w1 status must immediately show landed event: {st3}"));
    let dur3 = durable_events(&conn);
    assert!(
        dur3 >= landed_seq,
        "returned landed event must be durable before handing out"
    );
    assert!(
        dur3 < max_after_w2,
        "w1 status must not flush w2's unrelated later event ({dur3} vs {max_after_w2})"
    );
}

// followups 112/132: a rejection a later request of the same change has
// since taken the place of (it landed after all) is not news any more:
// `status` leaves it out and shows the landing.
#[test]
fn a_rejection_a_later_landing_took_the_place_of_is_not_shown() {
    let lab = Lab::new("old-rejection");
    lab.no_follow();
    let w1 = lab.connect("w1");
    lab.set_line(&w1, "f.txt", 2, "two");
    lab.hook("cat > /dev/null; echo no >&2; exit 1");
    let denied = lab.run(&w1, &["land"], &[], None);
    assert_eq!(denied.json["error"], "rejected", "{}", denied.out);
    let st = lab.quiet(&w1, &["status", "--no-plugins"]);
    let kinds = |st: &serde_json::Value| -> Vec<String> {
        st["events"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["kind"].as_str().unwrap_or("").to_string())
            .collect()
    };
    assert!(kinds(&st).contains(&"rejected".into()), "{st}");

    std::fs::remove_file(lab.data().join("hooks").join("pre-land")).unwrap();
    let change = lab.change(&w1);
    let version = st["status"]["version"]["commit"].as_str().unwrap();
    let enq = lab.request(json!({"op": "enqueue", "change": change, "version": version}));
    assert_eq!(enq.code, 0, "{}", enq.out);
    lab.quiet(&lab.repo(), &["queue", "run"]);
    let st = lab.quiet(&w1, &["status", "--no-plugins"]);
    let seen = kinds(&st);
    assert!(seen.contains(&"landed".into()), "{st}");
    assert!(!seen.contains(&"rejected".into()), "{st}");
}
