//! Queue event field symmetry (`entry`, `kind`, `auto`, `detail.message`)
//! across all emitters (`docs/plugins/on-event.md`).
mod common;
use common::*;
use rusqlite::Connection;
use serde_json::{Value, json};

const ASK: &str = "aigit.preLand";

fn quiet_lab(name: &str) -> Lab {
    let mut lab = Lab::new(name);
    lab.env
        .push(("AIGIT_NO_RUNNER".to_string(), "1".to_string()));
    lab
}

fn last_event(lab: &Lab, kind: &str) -> Value {
    lab.events()
        .into_iter()
        .rfind(|e| e["kind"] == kind)
        .unwrap_or_else(|| panic!("missing event {kind}"))
}

#[test]
fn waiting_canceled_and_queue_alarm_always_carry_entry_and_kind() {
    let lab = quiet_lab("event-fields-kind");
    lab.plugin(
        "waiter",
        "cat >/dev/null\necho '{\"decision\":\"pending\",\"reason\":\"等一下\",\"auto\":true}'",
    );
    lab.name_plugin(ASK, "waiter");

    // 1. Land entry -> `waiting` carries `entry`, `kind: "land"`, and `auto: true`.
    let (_, _, e1) = queued(&lab, "w1", 2, "v1");
    let id1 = e1["entry"].as_i64().unwrap();
    lab.quiet(&lab.repo(), &["queue", "run"]);
    let w_ev = last_event(&lab, "waiting");
    assert_eq!(w_ev["data"]["entry"], id1, "{w_ev}");
    assert_eq!(w_ev["data"]["kind"], "land", "{w_ev}");
    assert_eq!(w_ev["data"]["auto"], true, "{w_ev}");

    // 2. Overdue `queue_alarm` event and `status.queue_alarms` both carry `kind`.
    let db = Connection::open(lab.data().join("state.db")).unwrap();
    db.execute(
        "UPDATE queue SET enqueued = enqueued - 2000 WHERE id=?1",
        [id1],
    )
    .unwrap();
    drop(db);
    let st = lab.quiet(&lab.repo(), &["status", "--no-plugins"]);
    let qa = &st["queue_alarms"][0];
    assert_eq!(qa["entry"], id1, "{qa}");
    assert_eq!(qa["kind"], "land", "{qa}");
    // Raise via runner so `queue_alarm` event is emitted too.
    lab.quiet(&lab.repo(), &["queue", "run"]);
    let qa_ev = last_event(&lab, "queue_alarm");
    assert_eq!(qa_ev["data"]["entry"], id1, "{qa_ev}");
    assert_eq!(qa_ev["data"]["kind"], "land", "{qa_ev}");

    // 3. `commit_cancel` emits `canceled` with `entry` and `kind`.
    lab.ok(&lab.repo(), &["queue", "cancel", &id1.to_string()]);
    let c_ev = last_event(&lab, "canceled");
    assert_eq!(c_ev["data"]["entry"], id1, "{c_ev}");
    assert_eq!(c_ev["data"]["kind"], "land", "{c_ev}");
}

#[test]
fn reverted_carries_entry_and_revert_cancel_carries_kind() {
    let lab = quiet_lab("event-fields-revert");
    let (w1, _, e1) = queued(&lab, "w1", 2, "one");
    let id1 = e1["entry"].as_i64().unwrap();
    lab.quiet(&lab.repo(), &["queue", "run"]);
    assert_eq!(lab.entry(id1)["state"], "landed");
    let landing1 = lab.main();
    let _ = w1;

    // Single revert -> `reverted` event carries `entry`.
    let rev = lab.quiet(&lab.repo(), &["revert", "--no-wait", &landing1])["entry"].clone();
    let rev_id = rev["entry"].as_i64().unwrap();
    lab.quiet(&lab.repo(), &["queue", "run"]);
    assert_eq!(lab.entry(rev_id)["state"], "landed");
    let rev_ev = last_event(&lab, "reverted");
    assert_eq!(rev_ev["data"]["entry"], rev_id, "{rev_ev}");
    assert_eq!(rev_ev["data"]["landing"], landing1, "{rev_ev}");

    // Land a second change, enqueue a revert, then cancel it -> `canceled` carries `kind: "revert"`.
    let before = lab.main();
    let (_, _, e2) = queued(&lab, "w2", 4, "two");
    let id2 = e2["entry"].as_i64().unwrap();
    lab.quiet(&lab.repo(), &["queue", "run"]);
    assert_eq!(lab.entry(id2)["state"], "landed");
    let landing2 = lab.main();

    let rev2 = lab.quiet(&lab.repo(), &["revert", "--no-wait", &landing2])["entry"].clone();
    let rev2_id = rev2["entry"].as_i64().unwrap();
    lab.ok(&lab.repo(), &["queue", "cancel", &rev2_id.to_string()]);
    let c_ev = last_event(&lab, "canceled");
    assert_eq!(c_ev["data"]["entry"], rev2_id, "{c_ev}");
    assert_eq!(c_ev["data"]["kind"], "revert", "{c_ev}");

    // Rollback (`revert --to`) -> `reverted` event carries rollback's `entry`.
    let rb = lab.quiet(&lab.repo(), &["revert", "--no-wait", "--to", &before])["entry"].clone();
    let rb_id = rb["entry"].as_i64().unwrap();
    lab.quiet(&lab.repo(), &["queue", "run"]);
    assert_eq!(lab.entry(rb_id)["state"], "landed");
    let rb_ev = last_event(&lab, "reverted");
    assert_eq!(rb_ev["data"]["entry"], rb_id, "{rb_ev}");
    assert_eq!(rb_ev["data"]["landing"], landing2, "{rb_ev}");
}

#[test]
fn conflict_and_back_in_line_rejected_events_have_complete_fields() {
    let lab = quiet_lab("event-fields-reject");
    let (_, _, e1) = queued(&lab, "w1", 2, "from-w1");
    let (_, _, e2) = queued(&lab, "w2", 2, "from-w2");
    let id1 = e1["entry"].as_i64().unwrap();
    let id2 = e2["entry"].as_i64().unwrap();
    lab.quiet(&lab.repo(), &["queue", "run"]);
    assert_eq!(lab.entry(id1)["state"], "landed");

    // Land conflict carries `detail.message` in Chinese both in entry and in `rejected` event.
    let e2_now = lab.entry(id2);
    assert_eq!(e2_now["state"], "rejected", "{e2_now}");
    assert_eq!(e2_now["reason"], "conflict", "{e2_now}");
    let msg = e2_now["detail"]["message"].as_str().unwrap_or("");
    assert!(msg.contains("和主干冲突"), "{e2_now}");

    let rej_ev = last_event(&lab, "rejected");
    assert_eq!(rej_ev["data"]["entry"], id2, "{rej_ev}");
    assert_eq!(rej_ev["data"]["kind"], "land", "{rej_ev}");
    assert_eq!(rej_ev["data"]["detail"]["message"], msg, "{rej_ev}");

    // Revert conflict carries revert-specific Chinese `detail.message`.
    let landing1 = lab.main();
    let (_, _, e3) = queued(&lab, "w3", 2, "later-edit");
    let id3 = e3["entry"].as_i64().unwrap();
    lab.quiet(&lab.repo(), &["queue", "run"]);
    assert_eq!(lab.entry(id3)["state"], "landed");

    let rev = lab.quiet(&lab.repo(), &["revert", "--no-wait", &landing1])["entry"].clone();
    let rev_id = rev["entry"].as_i64().unwrap();
    lab.quiet(&lab.repo(), &["queue", "run"]);
    let rev_now = lab.entry(rev_id);
    assert_eq!(rev_now["state"], "rejected", "{rev_now}");
    assert_eq!(rev_now["reason"], "conflict", "{rev_now}");
    let rev_msg = rev_now["detail"]["message"].as_str().unwrap_or("");
    assert!(rev_msg.contains("反过来并不上"), "{rev_now}");

    // `back_in_line` emits `canceled` with `kind: "land"` when a newer version replaces
    // an entry whose hook returned pending.
    let lab2 = quiet_lab("event-fields-back-in-line");
    let (w, _, first) = queued(&lab2, "a", 2, "first");
    let first_id = first["entry"].as_i64().unwrap();
    // Hook publishes & enqueues v2 while v1 is being asked, then answers pending for v1.
    let script = format!(
        "cat >/dev/null\n\
         if [ ! -f '{flag}' ]; then\n\
           touch '{flag}'\n\
           printf '1\\nsecond\\n3\\n4\\n5\\n6\\n7\\n8\\n9\\n10\\n' > '{w}/f.txt'\n\
           AIGIT_HOOK= AIGIT_NO_RUNNER=1 \"$AIGIT_EXE\" -C '{w}' land --no-wait >/dev/null\n\
           echo '{{\"decision\":\"pending\",\"reason\":\"later\"}}'\n\
         else\n\
           echo '{{\"decision\":\"allow\"}}'\n\
         fi",
        flag = lab2.root.join("once").display(),
        w = w.display(),
    );
    lab2.plugin("replacer", &script);
    lab2.name_plugin(ASK, "replacer");
    lab2.quiet(&lab2.repo(), &["queue", "run"]);
    assert_eq!(lab2.entry(first_id)["state"], "canceled");
    assert_eq!(lab2.entry(first_id)["reason"], "replaced");
    let c_ev = last_event(&lab2, "canceled");
    assert_eq!(c_ev["data"]["entry"], first_id, "{c_ev}");
    assert_eq!(c_ev["data"]["kind"], "land", "{c_ev}");
    assert_eq!(c_ev["data"]["reason"], "replaced", "{c_ev}");
}

fn durable_events(conn: &Connection) -> i64 {
    conn.query_row(
        "SELECT value FROM meta WHERE key='events_durable'",
        [],
        |r| r.get::<_, String>(0),
    )
    .ok()
    .and_then(|v| v.parse().ok())
    .unwrap_or(0)
}

fn data_version(conn: &Connection) -> i64 {
    conn.query_row("PRAGMA data_version", [], |r| r.get(0))
        .unwrap()
}

#[test]
fn on_disk_requests_never_flush_wal_and_cap_handed_out_seqs() {
    let lab = quiet_lab("on-disk-cap");
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "v1");
    lab.quiet(&w, &["sync"]);
    let change = lab.change(&w);

    let conn = Connection::open(lab.data().join("state.db")).unwrap();
    let top: i64 = conn
        .query_row("SELECT COALESCE(MAX(seq), 0) FROM events", [], |r| r.get(0))
        .unwrap();
    let opened: i64 = conn
        .query_row(
            "SELECT seq FROM events WHERE change_id=?1 AND kind='opened'",
            [&change],
            |r| r.get(0),
        )
        .unwrap();
    // Simulate unflushed events in `(durable, top]` with `opened > durable`.
    let fake_durable = (opened - 1).max(0);
    conn.execute(
        "INSERT OR REPLACE INTO meta(key, value) VALUES('events_durable', ?1)",
        [fake_durable.to_string()],
    )
    .unwrap();
    assert!(top > fake_durable);
    let dv0 = data_version(&conn);

    // 1. `op:"events"` with `on_disk: true` and `since` in `(durable, top]`:
    //    must clamp `next` to `durable` and not flush WAL.
    let ev = lab.request(json!({
        "op": "events", "since": opened, "on_disk": true
    }));
    assert_eq!(ev.code, 0, "{}", ev.out);
    assert_eq!(ev.json["next"], fake_durable, "{}", ev.out);
    assert_eq!(durable_events(&conn), fake_durable);
    assert_eq!(data_version(&conn), dv0);

    // 2. `op:"main"` with `on_disk: true`: clamps `last_event` to `durable`.
    let main = lab.request(json!({"op": "main", "on_disk": true}));
    assert_eq!(main.code, 0, "{}", main.out);
    assert_eq!(main.json["last_event"], fake_durable, "{}", main.out);
    assert_eq!(durable_events(&conn), fake_durable);
    assert_eq!(data_version(&conn), dv0);

    // 3. `op:"status"` with `on_disk: true` (and `events.on_disk: true`):
    //    masks `opened_seq > durable` to null, clamps `next`, and does not flush.
    let st = lab.request(json!({
        "op": "status", "change": change,
        "events": {"since": opened, "on_disk": true}
    }));
    assert_eq!(st.code, 0, "{}", st.out);
    assert!(st.json["change"]["opened_seq"].is_null(), "{}", st.out);
    assert_eq!(st.json["next"], fake_durable, "{}", st.out);
    assert_eq!(durable_events(&conn), fake_durable);
    assert_eq!(data_version(&conn), dv0);
}

#[test]
fn superseded_rejection_uses_last_entry_state_beyond_200_event_window() {
    let lab = quiet_lab("superseded-rej-200");
    lab.no_follow();
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "v1");
    lab.hook("cat >/dev/null; echo nope >&2; exit 1");
    let enq1 = lab.quiet(&w, &["land", "--no-wait"]);
    let id1 = enq1["entry"]["entry"].as_i64().unwrap();
    lab.quiet(&lab.repo(), &["queue", "run"]);
    assert_eq!(lab.entry(id1)["state"], "rejected");

    let change = lab.change(&w);
    let st_rej = lab.request(json!({"op": "status", "change": change})).json;
    assert_eq!(st_rej["last_entry_state"], "rejected", "{st_rej}");
    let cli_rej = lab.quiet(&w, &["status", "--no-plugins"]);
    assert!(
        cli_rej["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["kind"] == "rejected"),
        "{cli_rej}"
    );

    // Push >210 events for this change AFTER the rejection so the later `landed`
    // falls outside the 200-event page starting at the workdir's cursor.
    {
        let conn = Connection::open(lab.data().join("state.db")).unwrap();
        let mut stmt = conn
            .prepare(
                "INSERT INTO events(time, kind, change_id, data) VALUES(1, 'version', ?1, '{}')",
            )
            .unwrap();
        for _ in 0..210 {
            stmt.execute([&change]).unwrap();
        }
    }

    // Remove failing hook and land the version in a second entry.
    std::fs::remove_file(lab.data().join("hooks").join("pre-land")).unwrap();
    let version = st_rej["version"]["commit"].as_str().unwrap();
    let enq2 = lab.request(json!({"op": "enqueue", "change": change, "version": version}));
    assert_eq!(enq2.code, 0, "{}", enq2.out);
    lab.quiet(&lab.repo(), &["queue", "run"]);

    // Kernel `op:"status"` exposes `last_entry_state: "landed"`.
    let st_land = lab.request(json!({"op": "status", "change": change})).json;
    assert_eq!(st_land["last_entry_state"], "landed", "{st_land}");

    // Even though the 200-event window only covers the old `rejected` + filler
    // events (not the later `landed`), `aigit status` omits the superseded rejection
    // in both JSON and text output.
    let cli_land = lab.quiet(&w, &["status", "--no-plugins"]);
    assert!(
        !cli_land["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["kind"] == "rejected"),
        "superseded rejection must not reappear outside 200-event window: {cli_land}"
    );
    let text = lab.text(&w, &["status", "--no-plugins"]);
    assert!(!text.contains("被退回"), "{text}");
}
