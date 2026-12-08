//! Requests that stay: asked again when nobody comes back for them, alarmed
//! about when in line too long, and what a command's exit costs meanwhile
//! (`docs/core/merge.md`, "谁来推动队列" and section 4).
mod common;

use common::{Lab, queued};
use serde_json::Value;
use std::fs;
use std::path::Path;

fn db(lab: &Lab) -> rusqlite::Connection {
    rusqlite::Connection::open(lab.data().join("state.db")).unwrap()
}

/// Make it look as if `col` of request `id` was written `secs` ago.
fn age(lab: &Lab, id: i64, col: &str, secs: i64) {
    let sql = format!("UPDATE queue SET {col} = {col} - ?2 WHERE id=?1");
    db(lab).execute(&sql, [id, secs]).unwrap();
}

/// The file in `hooks/` notes each time it is asked, and lets through; the
/// plugin `aigit-wait` after it notes each time too, and says to wait.
fn two_programs(lab: &Lab) -> (std::path::PathBuf, std::path::PathBuf) {
    let (first, second) = (lab.root.join("first.log"), lab.root.join("second.log"));
    lab.hook(&format!("cat > /dev/null; echo x >> '{}'", first.display()));
    lab.plugin(
        "wait",
        &format!(
            "[ \"$1\" = pre-land ] || {{ echo {{}}; exit 0; }}; cat > /dev/null; echo x >> '{}'; printf '{{\"decision\":\"pending\",\"reason\":\"等人批\\\\n第二行\"}}\\n'",
            second.display()
        ),
    );
    lab.name_plugin("aigit.preLand", "wait");
    (first, second)
}

fn times(log: &Path) -> usize {
    fs::read_to_string(log).unwrap_or_default().lines().count()
}

fn set(lab: &Lab, key: &str, value: &str) {
    lab.git(&lab.repo(), &["config", key, value]);
}

// 157
#[test]
fn a_request_nobody_comes_back_for_is_asked_again_from_the_first_program() {
    let lab = Lab::new("reask");
    let (first, second) = two_programs(&lab);
    let (_w, change, entry) = queued(&lab, "w1", 2, "two");
    let id = entry["entry"].as_i64().unwrap();
    lab.quiet(&lab.repo(), &["queue", "run"]);
    let waiting = lab.entry(id);
    assert_eq!(waiting["state"], "waiting", "{waiting}");
    assert_eq!(waiting["detail"]["by"], "wait");
    assert_eq!((times(&first), times(&second)), (1, 1));

    // Not due yet: a command that ends starts nothing.
    lab.ok(&lab.repo(), &["status"]);
    assert!(!lab.data().join("queue.log").exists(), "started too early");

    // Ten minutes by default: past them, the next command that ends asks again.
    age(&lab, id, "updated", 601);
    lab.ok(&lab.repo(), &["status"]);
    lab.wait_until("the request to be asked again", || {
        let e = lab.entry(id);
        e["state"] == "waiting" && e["attempts"] == 2
    });
    lab.settle();
    assert_eq!(
        (times(&first), times(&second)),
        (2, 2),
        "from the first program"
    );
    let reasked: Vec<Value> = lab
        .events()
        .into_iter()
        .filter(|e| e["kind"] == "enqueued" && e["data"]["reask"] == true)
        .collect();
    assert_eq!(reasked.len(), 1, "{reasked:?}");
    assert_eq!(reasked[0]["change"], change.as_str());
    assert_eq!(reasked[0]["data"]["entry"], id);
    assert_eq!(reasked[0]["data"]["retry"], true);

    // A shorter time is taken as it is written; 0 never asks again.
    set(&lab, "aigit.reaskAfter", "0");
    age(&lab, id, "updated", 100_000);
    lab.ok(&lab.repo(), &["status"]);
    lab.quiet(&lab.repo(), &["queue", "run"]);
    lab.settle();
    assert_eq!(lab.entry(id)["attempts"], 2);
    assert_eq!(times(&second), 2);
    set(&lab, "aigit.reaskAfter", "5");
    age(&lab, id, "updated", 6);
    lab.quiet(&lab.repo(), &["queue", "run"]);
    assert_eq!(lab.entry(id)["attempts"], 3);
}

fn alarms(lab: &Lab) -> Vec<Value> {
    let r = lab.quiet(&lab.repo(), &["status", "--no-plugins"]);
    r["queue_alarms"].as_array().cloned().unwrap()
}

// 158
#[test]
fn a_request_in_line_too_long_is_alarmed_about_once_and_by_itself() {
    let mut lab = Lab::new("queue-alarm");
    // The queue is driven here: what is in line stays where it is.
    lab.env.push(("AIGIT_NO_RUNNER".into(), "1".into()));
    two_programs(&lab);
    let (w, change, entry) = queued(&lab, "w1", 2, "two");
    let id = entry["entry"].as_i64().unwrap();
    lab.quiet(&lab.repo(), &["queue", "run"]);
    let (_w2, _, behind) = queued(&lab, "w2", 8, "eight");
    let behind = behind["entry"].as_i64().unwrap();
    assert!(alarms(&lab).is_empty());
    assert_eq!(lab.count("queue_alarm", None), 0);

    // Half an hour by default, counted from when it was put in line; the one
    // that waits is the one said, not the one behind it.
    age(&lab, id, "enqueued", 1801);
    let said = alarms(&lab);
    assert_eq!(said.len(), 1, "{said:?}");
    let a = &said[0];
    assert_eq!(a["entry"], id);
    assert_eq!(a["change"], change.as_str());
    assert_eq!(a["state"], "waiting");
    assert_eq!(a["by"], "wait");
    assert!(a["waited"].as_i64().unwrap() >= 1801, "{a}");
    let text = lab.text(&lab.repo(), &["status", "--no-plugins"]);
    assert!(text.contains("警报："), "{text}");
    assert!(
        text.contains(&format!(
            "队列：第 {id} 号（改动 {}）排了 30 分钟，在等 aigit-wait：等人批\n",
            &change[..8]
        )),
        "{text}"
    );
    // Said once as an event, however many commands look.
    lab.quiet(&lab.repo(), &["status"]);
    let events: Vec<Value> = lab
        .events()
        .into_iter()
        .filter(|e| e["kind"] == "queue_alarm")
        .collect();
    assert_eq!(events.len(), 1, "{events:?}");
    let data = &events[0]["data"];
    assert_eq!(events[0]["change"], change.as_str());
    assert_eq!((&data["entry"], &data["by"]), (&id.into(), &"wait".into()));
    assert!(data["waited"].as_i64().unwrap() >= 1801, "{data}");

    // The one behind, queued: where it is in line.
    age(&lab, behind, "enqueued", 1900);
    let said = alarms(&lab);
    assert_eq!(said.len(), 2, "{said:?}");
    assert_eq!(
        (&said[1]["state"], &said[1]["ahead"]),
        (&"queued".into(), &1.into())
    );
    assert_eq!(lab.count("queue_alarm", None), 2);

    // Out of line: no longer said, and not said again.
    let r = lab.run(
        &w,
        &["queue", "cancel", &id.to_string()],
        &[("AIGIT_NO_RUNNER", "1")],
        None,
    );
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    let said = alarms(&lab);
    assert_eq!(said.len(), 1, "{said:?}");
    assert_eq!(said[0]["entry"], behind);
    assert_eq!(lab.count("queue_alarm", None), 2);

    // 0: never.
    set(&lab, "aigit.queueAlarm", "0");
    assert!(alarms(&lab).is_empty());
    let text = lab.text(&lab.repo(), &["status", "--no-plugins"]);
    assert!(!text.contains("队列："), "{text}");
}

// 159
#[test]
fn asking_again_for_a_change_in_line_keeps_its_count_and_its_time() {
    let lab = Lab::new("replace-keeps");
    lab.hook(r#"cat > /dev/null; printf '{"decision":"pending","reason":"wait"}\n'"#);
    let (w, _change, first) = queued(&lab, "w1", 2, "v1");
    let id = first["entry"].as_i64().unwrap();
    lab.quiet(&lab.repo(), &["queue", "run"]);
    age(&lab, id, "enqueued", 100);
    let before = lab.entry(id);
    assert_eq!(before["attempts"], 1);

    lab.set_line(&w, "f.txt", 3, "v2");
    let replaced = lab.quiet(&w, &["land", "--no-wait"])["entry"].clone();
    assert_eq!(replaced["entry"], id);
    assert_eq!(replaced["state"], "queued");
    assert_eq!(replaced["attempts"], 1, "{replaced}");
    assert_eq!(replaced["enqueued"], before["enqueued"], "{replaced}");
    lab.quiet(&lab.repo(), &["queue", "run"]);
    assert_eq!(lab.entry(id)["attempts"], 2);
}

// 160
#[test]
fn a_cancel_that_does_not_happen_says_why() {
    let lab = Lab::new("cancel-fails");
    lab.hook("cat > /dev/null; echo 不行 >&2; exit 1");
    let (_w, _, entry) = queued(&lab, "w1", 2, "two");
    let id = entry["entry"].as_i64().unwrap().to_string();
    lab.quiet(&lab.repo(), &["queue", "run"]);
    assert_eq!(lab.entry(id.parse().unwrap())["state"], "rejected");

    let quiet = [("AIGIT_NO_RUNNER", "1")];
    for (n, code, word) in [
        (id.as_str(), "cannot_cancel", "rejected"),
        ("999", "not_found", "999"),
    ] {
        let r = lab.run(&lab.repo(), &["queue", "cancel", n], &quiet, None);
        assert_ne!(r.code, 0, "{}", r.out);
        assert_eq!(r.json["ok"], false, "{}", r.out);
        assert_eq!(r.json["error"], code, "{}", r.out);
        assert!(
            r.json["message"].as_str().unwrap().contains(word),
            "{}",
            r.out
        );
    }
    // The request as it is, for a program to read.
    let r = lab.run(&lab.repo(), &["queue", "cancel", &id], &quiet, None);
    assert_eq!(r.json["data"]["state"], "rejected", "{}", r.out);
    let said = lab.text(&lab.repo(), &["queue", "cancel", &id]);
    assert!(said.contains("已经被退回了"), "{said}");

    // Asking again one that no longer waits does nothing, and says so.
    let r = lab.run(&lab.repo(), &["queue", "retry", &id], &quiet, None);
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    assert_eq!(
        (&r.json["ok"], &r.json["retried"]),
        (&true.into(), &false.into())
    );
    assert!(
        r.json["message"].as_str().unwrap().contains("rejected"),
        "{}",
        r.out
    );
}

/// What each connection to the database has seen committed: unchanged
/// when nobody else wrote.
fn data_version(db: &rusqlite::Connection) -> i64 {
    db.query_row("PRAGMA data_version", [], |r| r.get(0))
        .unwrap()
}

// 161
#[test]
fn a_command_exit_with_nothing_due_writes_nothing() {
    let lab = Lab::new("exit-quiet");
    let look = db(&lab);
    lab.ok(&lab.repo(), &["queue", "ls"]);
    let before = data_version(&look);
    lab.ok(&lab.repo(), &["queue", "ls"]);
    assert_eq!(data_version(&look), before, "an empty queue was written");
    assert!(!lab.data().join("queue.log").exists());

    // A request that waits, neither due to be asked again nor to be said.
    lab.hook(r#"cat > /dev/null; printf '{"decision":"pending","reason":"wait"}\n'"#);
    let (_w, _, entry) = queued(&lab, "w1", 2, "two");
    lab.quiet(&lab.repo(), &["queue", "run"]);
    lab.ok(&lab.repo(), &["queue", "ls"]);
    let before = data_version(&look);
    lab.ok(&lab.repo(), &["queue", "ls"]);
    assert_eq!(data_version(&look), before, "a request not due was written");
    assert!(
        !lab.data().join("queue.log").exists(),
        "a runner was started"
    );

    // Once due to be said, the exit writes, once.
    age(&lab, entry["entry"].as_i64().unwrap(), "enqueued", 1801);
    lab.ok(&lab.repo(), &["queue", "ls"]);
    assert_ne!(data_version(&look), before);
    let before = data_version(&look);
    lab.ok(&lab.repo(), &["queue", "ls"]);
    assert_eq!(data_version(&look), before, "said twice");
}

// 旧中心升级（含仅按 SCHEMA 文本算出的 user_version）：缺 queue.alarmed 时外置插件退出不私自开库，
// 正常打开中心的命令补列并拉起处理程序推进队列。
#[test]
fn old_center_without_alarmed_upgrades_on_open() {
    let lab = Lab::new("migrate-alarmed");
    let (_w, _, entry) = queued(&lab, "w1", 2, "two");
    let id = entry["entry"].as_i64().unwrap();

    // Recreate `queue` without `alarmed` (pre-27a3b50 layout) while keeping the queued row,
    // and stamp `user_version` with the SCHEMA-only mark (1180315261) to prove migration
    // does not rely on SCHEMA text changing alone.
    let conn = db(&lab);
    conn.execute_batch(
        "CREATE TABLE queue_old(
           id INTEGER PRIMARY KEY AUTOINCREMENT, change_id TEXT NOT NULL, version TEXT NOT NULL,
           message TEXT NOT NULL DEFAULT '', state TEXT NOT NULL, reason TEXT NOT NULL DEFAULT '',
           detail TEXT NOT NULL DEFAULT 'null', candidate TEXT, main_at TEXT,
           attempts INTEGER NOT NULL DEFAULT 0, enqueued INTEGER NOT NULL, updated INTEGER NOT NULL,
           files INTEGER);
         INSERT INTO queue_old SELECT id, change_id, version, message, state, reason, detail,
           candidate, main_at, attempts, enqueued, updated, files FROM queue;
         DROP TABLE queue;
         ALTER TABLE queue_old RENAME TO queue;
         CREATE INDEX queue_state ON queue(state, id);
         PRAGMA user_version=1180315261;",
    )
    .unwrap();
    drop(conn);

    // An external plugin command does not open the center or touch SQLite on exit (#12).
    lab.plugin("noop", "exit 0");
    let out = lab.run(&lab.repo(), &["noop"], &[], None);
    assert_eq!(out.code, 0, "{} {}", out.out, out.err);
    let conn = db(&lab);
    let has_alarmed_after_ext: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('queue') WHERE name='alarmed')",
            [],
            |r| r.get(0),
        )
        .unwrap();
    drop(conn);
    assert!(
        !has_alarmed_after_ext,
        "external plugin exit must not open or migrate state.db"
    );

    // A command that opens the center migrates `queue.alarmed` and kicks the runner.
    let out = lab.run(&lab.repo(), &["ls"], &[], None);
    assert_eq!(out.code, 0, "{} {}", out.out, out.err);
    let conn = db(&lab);
    let has_alarmed: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('queue') WHERE name='alarmed')",
            [],
            |r| r.get(0),
        )
        .unwrap();
    drop(conn);
    assert!(has_alarmed, "queue.alarmed must be migrated on open");

    lab.wait_until("migrated runner to land queued entry", || {
        lab.entry(id)["state"] == "landed"
    });
    lab.settle();
    assert_eq!(lab.main_line("f.txt", 2), "two");
}

// 一个处理程序连着处理时，处理期间到了时长的停在一边的请求也在这一次里重问：
// 第 1 号答还要等，第 2 号的 hook 要跑一阵，这期间第 1 号到期；第 2 号落了之后
// 处理程序不就此退出，把第 1 号放回排队重问、落地。不靠 AIGIT_TEST_ONE_STEP。
#[test]
fn one_runner_asks_again_what_came_due_while_it_worked() {
    let lab = Lab::new("reask-in-batch");
    set(&lab, "aigit.reaskAfter", "1");
    lab.hook(
        r#"input=$(cat)
case "$input" in
  *'"entry":1,'*) case "$input" in
      *'"attempt":1,'*) echo '{"decision":"pending","reason":"wait"}' ;;
    esac ;;
  *) sleep 2.5 ;;
esac
exit 0"#,
    );
    let (_w, _, first) = queued(&lab, "w1", 2, "two");
    let (_w2, _, second) = queued(&lab, "w2", 8, "eight");
    assert_eq!(
        (first["entry"].as_i64(), second["entry"].as_i64()),
        (Some(1), Some(2))
    );
    let r = lab.run(
        &lab.repo(),
        &["queue", "run"],
        &[("AIGIT_NO_RUNNER", "1")],
        None,
    );
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    let e = lab
        .request(serde_json::json!({"op": "entry", "entry": 1}))
        .json;
    assert_eq!(e["state"], "landed", "{e}");
    assert_eq!(e["attempts"], 2, "{e}");
    assert_eq!(lab.main_line("f.txt", 2), "two");
    assert_eq!(lab.main_line("f.txt", 8), "eight");
}

// 160：已经在排着的请求（比如内核已经重问过）再 retry，什么也不做，retried 是 false。
#[test]
fn retry_of_a_request_already_in_line_says_it_did_nothing() {
    let lab = Lab::new("retry-queued");
    let (_w, _, entry) = queued(&lab, "w1", 2, "two");
    let id = entry["entry"].to_string();
    let quiet = [("AIGIT_NO_RUNNER", "1")];
    let r = lab.run(&lab.repo(), &["queue", "retry", &id], &quiet, None);
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    assert_eq!(r.json["retried"], false, "{}", r.out);
    assert!(
        r.json["message"].as_str().unwrap().contains("queued"),
        "{}",
        r.out
    );
    let asked = serde_json::json!({"op": "retry", "entry": entry["entry"]});
    assert_eq!(lab.request(asked).json["retried"], false);
}

// 把主干退回的请求被内核兜底重问时，enqueued 事件的 change 是 null，和别处一样。
#[test]
fn a_rollback_asked_again_is_about_no_change() {
    let lab = Lab::new("reask-rollback");
    let start = lab.main();
    let (_w, _, _) = queued(&lab, "w1", 2, "two");
    lab.quiet(&lab.repo(), &["queue", "run"]);
    lab.hook(r#"cat > /dev/null; printf '{"decision":"pending","reason":"wait"}\n'"#);
    let r = lab.request(serde_json::json!({"op": "revert", "to": start}));
    let id = r.json["entry"].as_i64().unwrap();
    lab.quiet(&lab.repo(), &["queue", "run"]);
    assert_eq!(lab.entry(id)["state"], "waiting");
    age(&lab, id, "updated", 601);
    lab.quiet(&lab.repo(), &["queue", "run"]);
    let reasked: Vec<Value> = lab
        .events()
        .into_iter()
        .filter(|e| e["kind"] == "enqueued" && e["data"]["reask"] == true)
        .collect();
    assert_eq!(reasked.len(), 1, "{reasked:?}");
    assert!(reasked[0]["change"].is_null(), "{}", reasked[0]);
    let seq = reasked[0]["seq"].as_i64().unwrap();
    let sql = "SELECT change_id IS NULL FROM events WHERE seq=?1";
    let stored: bool = db(&lab).query_row(sql, [seq], |r| r.get(0)).unwrap();
    assert!(stored, "kept as no change, not as an empty one");
}

// #25：多条排队/等待请求同时超期时，alarms 和 raise 的 ahead 计数与排队顺序一致，
// 且无到期请求时 reask/raise 不开启 SQLite 写事务。
#[test]
fn multiple_overdue_entries_report_exact_ahead_and_skip_writes_when_not_due() {
    let lab = Lab::new("overdue-ahead-batch");
    lab.git(&lab.repo(), &["config", "aigit.queueAlarm", "60"]);
    let (_w1, _, e1) = queued(&lab, "w1", 2, "two");
    let (_w2, _, e2) = queued(&lab, "w2", 5, "five");
    let (_w3, _, e3) = queued(&lab, "w3", 8, "eight");
    let (id1, _id2, id3) = (
        e1["entry"].as_i64().unwrap(),
        e2["entry"].as_i64().unwrap(),
        e3["entry"].as_i64().unwrap(),
    );

    // Nothing due yet -> reask/raise should do zero DB writes (data_version stays unchanged).
    let store = aigit_core::Store::open(&lab.repo().join(".git")).unwrap();
    let limits = aigit_core::overdue::Limits::of(&store);
    let probe = db(&lab);
    let ver_before: i64 = probe
        .query_row("PRAGMA data_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!(aigit_core::overdue::reask(&store, limits).unwrap(), 0);
    assert_eq!(aigit_core::overdue::raise(&store, limits).unwrap(), 0);
    let ver_after: i64 = probe
        .query_row("PRAGMA data_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!(ver_before, ver_after, "no-op reask/raise must not write DB");

    // Age e1 (ahead=0) and e3 (ahead=2), leaving e2 fresh in the middle.
    age(&lab, id1, "enqueued", 120);
    age(&lab, id3, "enqueued", 120);
    let list = aigit_core::overdue::alarms(&store, limits).unwrap();
    let pairs: Vec<(i64, i64)> = list
        .iter()
        .map(|a| (a["entry"].as_i64().unwrap(), a["ahead"].as_i64().unwrap()))
        .collect();
    assert_eq!(pairs, vec![(id1, 0), (id3, 2)], "{list:?}");
    assert_eq!(aigit_core::overdue::raise(&store, limits).unwrap(), 2);
    assert_eq!(aigit_core::overdue::raise(&store, limits).unwrap(), 0);
    let emitted: Vec<(i64, i64)> = lab
        .events()
        .into_iter()
        .filter(|e| e["kind"] == "queue_alarm")
        .map(|e| {
            (
                e["data"]["entry"].as_i64().unwrap(),
                e["data"]["ahead"].as_i64().unwrap(),
            )
        })
        .collect();
    assert_eq!(emitted, vec![(id1, 0), (id3, 2)]);
}
