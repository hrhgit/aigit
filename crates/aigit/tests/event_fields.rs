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
