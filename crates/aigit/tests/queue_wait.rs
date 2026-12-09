//! Unified queue waiting loop (`wait::entry`), `queue wait` behavior for manual
//! vs `auto: true` waiting, `AIGIT_HOOK` re-entrancy guard, and unified queue
//! work detection (`overdue::has_work_now`).
mod common;
use common::*;
use rusqlite::Connection;
use serde_json::json;
use std::fs;
use std::time::{Duration, Instant};

// 166. `aigit queue wait <号>` 等一个请求离开队列，和 `land` 等的一样：落了退出码
// 0，hook 说还要等 2，被退回报 `rejected`；`--settled` 时还要等也接着等，
// `--timeout` 到了还在排，退出码 3、`timed_out`。号不存在报 `not_found`。
#[test]
fn queue_wait_waits_for_one_request() {
    let lab = Lab::new("queue-wait");
    let a = lab.connect("a");
    lab.set_line(&a, "f.txt", 2, "two");
    let asked = lab.ok(&a, &["land", "--no-wait"]);
    let entry = asked["entry"]["entry"].as_i64().unwrap().to_string();
    let r = lab.run(&lab.repo(), &["queue", "wait", &entry], &[], None);
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    assert_eq!(r.json["entry"]["state"], "landed", "{}", r.out);
    assert_eq!(r.json["timed_out"], false, "{}", r.out);
    lab.settle();

    // A hook that says to wait (without `auto`).
    lab.hook(r#"cat >/dev/null; echo '{"decision":"pending","reason":"later"}'"#);
    lab.set_line(&a, "f.txt", 3, "three");
    let asked = lab.ok(&a, &["land", "--no-wait"]);
    let entry = asked["entry"]["entry"].as_i64().unwrap().to_string();
    let r = lab.run(&lab.repo(), &["queue", "wait", &entry], &[], None);
    assert_eq!(r.code, 2, "{} {}", r.out, r.err);
    assert_eq!(r.json["entry"]["state"], "waiting", "{}", r.out);
    let args = ["queue", "wait", &entry, "--settled", "--timeout", "1"];
    let r = lab.run(&lab.repo(), &args, &[], None);
    assert_eq!(r.code, 3, "{} {}", r.out, r.err);
    assert_eq!(r.json["timed_out"], true, "{}", r.out);

    // Turned down.
    lab.hook("cat >/dev/null; echo no; exit 1");
    lab.ok(&lab.repo(), &["queue", "retry", &entry]);
    let r = lab.run(&lab.repo(), &["queue", "wait", &entry], &[], None);
    assert_eq!(r.code, 1, "{} {}", r.out, r.err);
    assert_eq!(r.json["error"], "rejected", "{}", r.out);
    assert_eq!(r.json["data"]["entry"]["state"], "rejected", "{}", r.out);

    let r = lab.run(&lab.repo(), &["queue", "wait", "999"], &[], None);
    assert_eq!(r.json["error"], "not_found", "{}", r.out);
}

#[test]
fn queue_wait_kicks_runner_immediately_without_two_second_delay() {
    let lab = Lab::new("queue-wait-fast-kick");
    // Enqueue without starting a runner so the entry stays `queued`.
    let (_, _, entry) = queued(&lab, "a", 2, "fast");
    let id = entry["entry"].as_i64().unwrap();
    assert_eq!(lab.entry(id)["state"], "queued");

    let start = Instant::now();
    let r = lab.run(&lab.repo(), &["queue", "wait", &id.to_string()], &[], None);
    let elapsed = start.elapsed();
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    assert_eq!(r.json["entry"]["state"], "landed", "{}", r.out);
    assert!(
        elapsed < Duration::from_millis(1800),
        "queue wait must kick runner before looping, took {elapsed:?}"
    );
}

#[test]
fn queue_wait_inside_pre_land_hook_returns_nested_immediately() {
    let lab = Lab::new("queue-wait-nested");
    let outside = lab.root.join("not-a-repo");
    fs::create_dir_all(&outside).unwrap();

    // Direct invocation with AIGIT_HOOK set fails before even opening a center.
    let start = Instant::now();
    let r = lab.run(
        &outside,
        &["queue", "wait", "1", "--timeout", "60"],
        &[("AIGIT_HOOK", "pre-land")],
        None,
    );
    assert_eq!(r.code, 1, "{} {}", r.out, r.err);
    assert_eq!(r.json["error"], "nested", "{}", r.out);
    assert!(
        r.json["message"].as_str().unwrap().contains("AIGIT_HOOK"),
        "{}",
        r.out
    );
    assert!(start.elapsed() < Duration::from_secs(5));

    // Real pre-land hook calling `aigit queue wait` returns `nested` instead of deadlocking.
    lab.git(&lab.repo(), &["config", "aigit.hookTimeout", "20"]);
    let said = lab.root.join("hook-wait.out");
    let aigit = common::AIGIT;
    let repo = lab.repo();
    lab.hook(&format!(
        "cat >/dev/null\n'{aigit}' -C '{}' --json queue wait 1 --timeout 15 > '{}' 2>&1\nexit 0",
        repo.display(),
        said.display(),
    ));
    let w = lab.connect("w");
    lab.set_line(&w, "f.txt", 2, "hook-wait");
    let start = Instant::now();
    let r = lab.ok(&w, &["land"]);
    assert_eq!(r["entry"]["state"], "landed", "{r}");
    assert!(start.elapsed() < Duration::from_secs(10));
    let out = fs::read_to_string(&said).unwrap();
    assert!(out.contains("\"error\":\"nested\""), "{out}");
}

#[test]
fn queue_wait_keeps_waiting_for_auto_pending_until_settled_or_timeout() {
    let lab = Lab::new("queue-wait-auto");
    let reply = lab.root.join("reply.json");
    fs::write(
        &reply,
        json!({"decision": "pending", "reason": "远端处理中", "auto": true}).to_string(),
    )
    .unwrap();
    lab.plugin(
        "autoplug",
        &format!("cat >/dev/null\ncat '{}'", reply.display()),
    );
    lab.name_plugin("aigit.preLand", "autoplug");

    let w = lab.connect("w");
    lab.set_line(&w, "f.txt", 2, "auto-wait");
    let land = lab.run(&w, &["land"], &[], None);
    assert_eq!(land.code, 0, "{} {}", land.out, land.err);
    assert_eq!(land.json["entry"]["state"], "waiting", "{}", land.out);
    let id = land.json["entry"]["entry"].as_i64().unwrap();

    // Without `--settled`, `queue wait` STILL waits for `auto: true` until timeout.
    let timed = lab.run(
        &lab.repo(),
        &["queue", "wait", &id.to_string(), "--timeout", "1"],
        &[],
        None,
    );
    assert_eq!(timed.code, 3, "{} {}", timed.out, timed.err);
    assert_eq!(timed.json["timed_out"], true, "{}", timed.out);

    // Once the plugin finishes (e.g. reask/retry allows it), `queue wait` settles with code 0.
    fs::write(&reply, json!({"decision": "allow"}).to_string()).unwrap();
    lab.git(&lab.repo(), &["config", "aigit.reaskAfter", "1"]);
    let db = Connection::open(lab.data().join("state.db")).unwrap();
    db.execute("UPDATE queue SET updated = updated - 5 WHERE id=?1", [id])
        .unwrap();
    drop(db);

    let settled = lab.run(
        &lab.repo(),
        &["queue", "wait", &id.to_string(), "--timeout", "10"],
        &[],
        None,
    );
    assert_eq!(settled.code, 0, "{} {}", settled.out, settled.err);
    assert_eq!(settled.json["entry"]["state"], "landed", "{}", settled.out);
    assert_eq!(settled.json["timed_out"], false, "{}", settled.out);
}

#[test]
fn overdue_waiting_entry_sets_spread_owed_in_run_queue() {
    let mut lab = Lab::new("overdue-spread-owed");
    lab.env
        .push(("AIGIT_NO_RUNNER".to_string(), "1".to_string()));
    lab.git(&lab.repo(), &["config", "aigit.reaskAfter", "5"]);

    let reply = lab.root.join("reply.json");
    fs::write(
        &reply,
        json!({"decision": "pending", "reason": "稍后再试"}).to_string(),
    )
    .unwrap();
    lab.hook(&format!("cat >/dev/null\ncat '{}'", reply.display()));

    let (_, _, entry) = queued(&lab, "w1", 2, "overdue-owe");
    let id = entry["entry"].as_i64().unwrap();
    lab.quiet(&lab.repo(), &["queue", "run"]);
    assert_eq!(lab.entry(id)["state"], "waiting");

    // Age `waiting` past `reaskAfter` and switch hook to `allow`.
    let db = Connection::open(lab.data().join("state.db")).unwrap();
    db.execute("UPDATE queue SET updated = updated - 10 WHERE id=?1", [id])
        .unwrap();
    db.execute("DELETE FROM meta WHERE key='spread_owed'", [])
        .unwrap();
    drop(db);
    fs::write(&reply, json!({"decision": "allow"}).to_string()).unwrap();

    // Crash right after advancing main: `run_queue` must have written `spread_owed`
    // because overdue `waiting` counts as queue work.
    let crashed = lab.run(
        &lab.repo(),
        &["queue", "run"],
        &[("AIGIT_FAILPOINT", "after_land")],
        None,
    );
    assert_eq!(crashed.code, 86, "{} {}", crashed.out, crashed.err);

    let db = Connection::open(lab.data().join("state.db")).unwrap();
    let owed: Option<String> = db
        .query_row("SELECT value FROM meta WHERE key='spread_owed'", [], |r| {
            r.get(0)
        })
        .ok();
    assert!(
        owed.as_deref().is_some_and(|v| !v.is_empty()),
        "run_queue must mark spread_owed when only overdue waiting work exists: {owed:?}"
    );
}
