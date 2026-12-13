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

/// Make it look as if check `by`'s verdict on request `id` (candidate or version)
/// was recorded `secs` ago.
fn age_verdict(lab: &Lab, id: i64, by: &str, secs: i64) {
    let conn = db(lab);
    let (cand, ver): (Option<String>, String) = conn
        .query_row(
            "SELECT candidate, version FROM queue WHERE id=?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    let mut updated = 0usize;
    for commit in cand.into_iter().chain(std::iter::once(ver)) {
        if commit.is_empty() {
            continue;
        }
        updated += conn
            .execute(
                "UPDATE verdicts SET time = time - ?1 WHERE by = ?2 AND commit_sha = ?3",
                rusqlite::params![secs, by, commit],
            )
            .unwrap();
    }
    assert!(updated > 0, "no verdict row aged for entry {id} by {by}");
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

// 157（2026-12-09 排队换做法改了口径：只重问说还在看的程序，别的程序放行留着、attempts 不重做候选就不加）
#[test]
fn a_request_nobody_comes_back_for_is_asked_again_only_on_the_waiting_program() {
    let lab = Lab::new("reask");
    let (first, second) = two_programs(&lab);
    let (_w, _change, entry) = queued(&lab, "w1", 2, "two");
    let id = entry["entry"].as_i64().unwrap();
    lab.quiet(&lab.repo(), &["queue", "run"]);
    let waiting = lab.entry(id);
    assert_eq!(waiting["state"], "waiting", "{waiting}");
    assert_eq!(waiting["detail"]["by"], "wait");
    assert_eq!(waiting["attempts"], 1);
    assert_eq!((times(&first), times(&second)), (1, 1));

    // Not due yet: a command that ends starts nothing.
    lab.ok(&lab.repo(), &["status"]);
    assert!(!lab.data().join("queue.log").exists(), "started too early");

    // Ten minutes by default: past them, the next command that ends asks only
    // the waiting program again; the first program's pass stays valid and
    // attempts stays 1 because the candidate was not rebuilt.
    age_verdict(&lab, id, "wait", 601);
    lab.ok(&lab.repo(), &["status"]);
    lab.wait_until("the waiting program to be asked again", || {
        times(&second) == 2
    });
    lab.settle();
    assert_eq!(
        (times(&first), times(&second)),
        (1, 2),
        "only the waiting program is re-asked"
    );
    let after = lab.entry(id);
    assert_eq!(after["state"], "waiting", "{after}");
    assert_eq!(after["attempts"], 1, "candidate was not rebuilt: {after}");

    // A shorter time is taken as it is written; 0 never asks again.
    set(&lab, "aigit.reaskAfter", "0");
    age_verdict(&lab, id, "wait", 100_000);
    lab.ok(&lab.repo(), &["status"]);
    lab.quiet(&lab.repo(), &["queue", "run"]);
    lab.settle();
    assert_eq!(lab.entry(id)["attempts"], 1);
    assert_eq!((times(&first), times(&second)), (1, 2));
    set(&lab, "aigit.reaskAfter", "5");
    age_verdict(&lab, id, "wait", 6);
    lab.quiet(&lab.repo(), &["queue", "run"]);
    assert_eq!((times(&first), times(&second)), (1, 3));
    assert_eq!(lab.entry(id)["attempts"], 1);
}

fn alarms(lab: &Lab) -> Vec<Value> {
    let r = lab.quiet(&lab.repo(), &["status", "--no-plugins"]);
    r["queue_alarms"].as_array().cloned().unwrap()
}

// 158（新做法：队列超时报警在读 status 时现算，不再发 queue_alarm 事件）
#[test]
fn a_request_in_line_too_long_is_alarmed_about_on_status() {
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
    // Alarms are computed on read; no queue_alarm event is emitted.
    assert_eq!(lab.count("queue_alarm", None), 0);

    // The one behind, queued: where it is in line.
    age(&lab, behind, "enqueued", 1900);
    let said = alarms(&lab);
    assert_eq!(said.len(), 2, "{said:?}");
    assert_eq!(
        (&said[1]["state"], &said[1]["ahead"]),
        (&"queued".into(), &1.into())
    );
    assert_eq!(lab.count("queue_alarm", None), 0);

    // Out of line: no longer said.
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
    // In-place replace builds the new candidate immediately on enqueue,
    // incrementing attempts from 1 to 2 while keeping the original enqueued time.
    let replaced = lab.quiet(&w, &["land", "--no-wait"])["entry"].clone();
    assert_eq!(replaced["entry"], id);
    assert_eq!(replaced["state"], "queued");
    assert_eq!(replaced["attempts"], 2, "{replaced}");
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
    assert!(said.contains("已经被拒了"), "{said}");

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

    // Even when an alarm is overdue, queue ls and status compute alarms on read
    // and never write to the database.
    age(&lab, entry["entry"].as_i64().unwrap(), "enqueued", 1801);
    let before = data_version(&look);
    lab.ok(&lab.repo(), &["queue", "ls"]);
    assert_eq!(
        data_version(&look),
        before,
        "overdue alarm must not write DB"
    );
    let r = lab.quiet(&lab.repo(), &["status", "--no-plugins"]);
    assert_eq!(r["queue_alarms"].as_array().unwrap().len(), 1, "{r}");
    assert_eq!(
        data_version(&look),
        before,
        "status reading alarms must not write DB"
    );
}

// 外置插件退出不私自开库（#12）；正常打开中心的命令在 user_version 对不上时补建缺的表并拉起处理程序推进队列。
#[test]
fn external_plugin_does_not_open_center_while_ls_updates_schema_and_kicks_runner() {
    let lab = Lab::new("ext-plugin-no-open");
    // With a pre-land check configured, `enqueue` keeps the entry queued for the runner.
    lab.hook("cat > /dev/null; exit 0");
    let (_w, _, entry) = queued(&lab, "w1", 2, "two");
    let id = entry["entry"].as_i64().unwrap();
    assert_eq!(entry["state"], "queued", "{entry}");

    // Drop the recomputable `diffs` table and reset `user_version` so opening the center
    // leaves an observable mark (`diffs` recreated).
    let conn = db(&lab);
    conn.busy_timeout(std::time::Duration::from_secs(5))
        .unwrap();
    conn.execute_batch("DROP TABLE diffs; PRAGMA user_version=0;")
        .unwrap();
    drop(conn);

    // An external plugin command does not open the center or touch SQLite on exit (#12).
    lab.plugin("noop", "exit 0");
    let out = lab.run(&lab.repo(), &["noop"], &[], None);
    assert_eq!(out.code, 0, "{} {}", out.out, out.err);
    let conn = db(&lab);
    conn.busy_timeout(std::time::Duration::from_secs(5))
        .unwrap();
    let has_diffs_after_ext: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='diffs')",
            [],
            |r| r.get(0),
        )
        .unwrap();
    drop(conn);
    assert!(
        !has_diffs_after_ext,
        "external plugin exit must not open or update state.db"
    );

    // A command that opens the center recreates missing tables and kicks the runner.
    let out = lab.run(&lab.repo(), &["ls"], &[], None);
    assert_eq!(out.code, 0, "{} {}", out.out, out.err);
    let conn = db(&lab);
    conn.busy_timeout(std::time::Duration::from_secs(5))
        .unwrap();
    let has_diffs: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='diffs')",
            [],
            |r| r.get(0),
        )
        .unwrap();
    drop(conn);
    assert!(has_diffs, "missing table must be recreated on open");

    lab.wait_until("runner to land queued entry", || {
        lab.entry(id)["state"] == "landed"
    });
    lab.settle();
    assert_eq!(lab.main_line("f.txt", 2), "two");
}

// 一个处理程序连着处理时，处理期间到了时长的停在一边的请求也在这一次里重问：
// 第 1 号对版本答还要等（即使后面第 2 号落地导致候选重做，这个版本结论仍然有效），
// 第 2 号的 hook 要跑一阵，这期间第 1 号到期；第 2 号落了之后处理程序不就此退出，
// 把第 1 号重问一次并落地。
#[test]
fn one_runner_asks_again_what_came_due_while_it_worked() {
    let lab = Lab::new("reask-in-batch");
    // A one-second deadline can expire before the second hook even starts.
    // Age the first verdict only while that hook is still in progress.
    set(&lab, "aigit.reaskAfter", "600");
    lab.hook(&format!(
        r#"gate='{}'
input=$(cat)
case "$input" in
  *'"entry":1,'*)
    if [ ! -f "$gate/entry1.seen" ]; then
      touch "$gate/entry1.seen"
      echo '{{"decision":"pending","about":"version","reason":"wait"}}'
    fi
    ;;
  *'"entry":2,'*)
    touch "$gate/entry2.started"
    i=0
    while [ ! -f "$gate/go" ]; do
      [ "$i" -lt 1500 ] || exit 1
      sleep 0.02
      i=$((i+1))
    done
    ;;
esac
exit 0"#,
        lab.root.display()
    ));
    let (_w, _, first) = queued(&lab, "w1", 2, "two");
    let (_w2, _, second) = queued(&lab, "w2", 8, "eight");
    assert_eq!(
        (first["entry"].as_i64(), second["entry"].as_i64()),
        (Some(1), Some(2))
    );
    let r = std::thread::scope(|s| {
        let runner = s.spawn(|| {
            lab.run(
                &lab.repo(),
                &["queue", "run"],
                &[("AIGIT_NO_RUNNER", "1")],
                None,
            )
        });
        lab.wait_until("entry 2's pre-land hook", || {
            lab.root.join("entry2.started").exists() || runner.is_finished()
        });
        assert!(lab.root.join("entry2.started").exists());
        let waiting = lab.entry(1);
        assert_eq!(waiting["state"], "waiting", "{waiting}");
        assert_eq!(waiting["checks"][0]["about"], "version", "{waiting}");
        age_verdict(&lab, 1, "pre-land", 601);
        fs::write(lab.root.join("go"), "").unwrap();
        runner.join().unwrap()
    });
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    let q = lab
        .request(serde_json::json!({"op": "queue", "entry": 1}))
        .json;
    let e = &q["entries"][0];
    assert_eq!(e["state"], "landed", "{e}");
    assert_eq!(e["attempts"], 2, "{e}");
    assert_eq!(lab.main_line("f.txt", 2), "two");
    assert_eq!(lab.main_line("f.txt", 8), "eight");
}

// 160：已经在排着的请求再 retry，什么也不做，retried 是 false。
#[test]
fn retry_of_a_request_already_in_line_says_it_did_nothing() {
    let lab = Lab::new("retry-queued");
    lab.hook("cat > /dev/null; exit 0");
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
}

// 把主干退回的请求排队与等待事件里的 change 都是 null，到期后处理程序照样重问。
#[test]
fn a_rollback_asked_again_is_about_no_change() {
    let lab = Lab::new("reask-rollback");
    let start = lab.main();
    let (_w, _, _) = queued(&lab, "w1", 2, "two");
    let log = lab.root.join("rollback-hook.log");
    lab.hook(&format!(
        "cat > /dev/null; echo x >> '{}'; printf '{{\"decision\":\"pending\",\"reason\":\"wait\"}}\\n'",
        log.display()
    ));
    let cur = lab.main();
    let r = lab.request(serde_json::json!({
        "op": "enqueue",
        "to": start,
        "expect": {"main": cur}
    }));
    let id = r.json["entry"].as_i64().unwrap();
    let enq: Vec<Value> = lab
        .events()
        .into_iter()
        .filter(|e| e["kind"] == "enqueued" && e["data"]["entry"] == id)
        .collect();
    assert_eq!(enq.len(), 1, "{enq:?}");
    assert!(enq[0]["change"].is_null(), "{}", enq[0]);
    let seq = enq[0]["seq"].as_i64().unwrap();
    let sql = "SELECT change_id IS NULL FROM events WHERE seq=?1";
    let stored: bool = db(&lab).query_row(sql, [seq], |r| r.get(0)).unwrap();
    assert!(stored, "kept as no change, not as an empty one");

    lab.quiet(&lab.repo(), &["queue", "run"]);
    assert_eq!(lab.entry(id)["state"], "waiting");
    assert_eq!(times(&log), 1);

    age_verdict(&lab, id, "pre-land", 601);
    lab.quiet(&lab.repo(), &["queue", "run"]);
    assert_eq!(times(&log), 2, "overdue rollback was re-asked");
}

// 多条排队请求同时超期时，status 现算出的 queue_alarms 的 ahead 计数与排队顺序一致，
// 且读取不开启 SQLite 写事务。
#[test]
fn multiple_overdue_entries_report_exact_ahead_and_skip_writes_when_not_due() {
    let mut lab = Lab::new("overdue-ahead-batch");
    lab.env.push(("AIGIT_NO_RUNNER".into(), "1".into()));
    lab.git(&lab.repo(), &["config", "aigit.queueAlarm", "60"]);
    lab.hook("cat > /dev/null; exit 0");
    let (_w1, _, e1) = queued(&lab, "w1", 2, "two");
    let (_w2, _, e2) = queued(&lab, "w2", 5, "five");
    let (_w3, _, e3) = queued(&lab, "w3", 8, "eight");
    let (id1, _id2, id3) = (
        e1["entry"].as_i64().unwrap(),
        e2["entry"].as_i64().unwrap(),
        e3["entry"].as_i64().unwrap(),
    );

    // Warm up status once, then confirm reading status does zero DB writes.
    assert!(alarms(&lab).is_empty());
    let probe = db(&lab);
    let ver_before = data_version(&probe);
    assert!(alarms(&lab).is_empty());
    assert_eq!(
        data_version(&probe),
        ver_before,
        "status must not write DB when nothing is overdue"
    );

    // Age e1 (ahead=0) and e3 (ahead=2), leaving e2 fresh in the middle.
    age(&lab, id1, "enqueued", 120);
    age(&lab, id3, "enqueued", 120);
    let ver_before = data_version(&probe);
    let list = alarms(&lab);
    let pairs: Vec<(i64, i64)> = list
        .iter()
        .map(|a| (a["entry"].as_i64().unwrap(), a["ahead"].as_i64().unwrap()))
        .collect();
    assert_eq!(pairs, vec![(id1, 0), (id3, 2)], "{list:?}");
    assert_eq!(
        data_version(&probe),
        ver_before,
        "status computing overdue alarms must not write DB"
    );
}
