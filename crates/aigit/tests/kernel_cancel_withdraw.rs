//! `cancel` with only `if_request` (no `entry`): canceling a request id is final
//! (`formal/README.md` #21, `docs/plugins/commands.md`).
//!
//! - Unqueued `request_id` canceled via `cancel {if_request}` is permanently
//!   recorded as withdrawn (`queued: false`); later `enqueue`/`revert` with that
//!   id is refused with `withdrawn` regardless of content; `entry {request_id}`
//!   reports `withdrawn: true` (not `not_found`); `queue {request_prefix}` does
//!   not list it.
//! - Already-queued `request_id` canceled via `cancel {if_request}` behaves
//!   identically to `cancel {entry, if_request}` (shared entries, holders,
//!   replaced, already landed).
mod common;

use common::{Lab, queued};
use serde_json::json;

fn publish_line(lab: &Lab, name: &str, line: usize, text: &str) -> (String, String) {
    let w = lab.connect(name);
    lab.set_line(&w, "f.txt", line, text);
    let p = lab.quiet(&w, &["publish"]);
    (
        p["status"]["change"]["id"].as_str().unwrap().to_string(),
        p["published"].as_str().unwrap().to_string(),
    )
}

#[test]
fn cancel_by_if_request_before_enqueue_permanently_blocks_request_id() {
    let lab = Lab::new("cancel-withdraw-unqueued");
    let (c1, v1) = publish_line(&lab, "w1", 2, "one");
    let (c2, v2) = publish_line(&lab, "w2", 4, "two");

    // 1. Cancel an unqueued request_id without `entry`.
    let rid = "up/m1/1/land/v1";
    let first = lab.request(json!({"op": "cancel", "if_request": rid}));
    assert_eq!(first.code, 0, "{}", first.out);
    assert_eq!(first.json["withdrawn"], true, "{}", first.out);
    assert_eq!(first.json["queued"], false, "{}", first.out);
    assert!(first.json["entry"].is_null(), "{}", first.out);
    assert_eq!(first.json["request_id"], rid, "{}", first.out);
    assert_eq!(first.json["state"], "canceled", "{}", first.out);

    // Idempotent repeat.
    let second = lab.request(json!({"op": "cancel", "if_request": rid}));
    assert_eq!(second.code, 0, "{}", second.out);
    assert_eq!(second.json["withdrawn"], true, "{}", second.out);
    assert_eq!(second.json["queued"], false, "{}", second.out);

    // 2. Subsequent `enqueue` with that request_id is rejected as `withdrawn`
    //    regardless of content; queue stays empty.
    for (ch, ver, msg) in [(&c1, &v1, "m1"), (&c2, &v2, "different-content")] {
        let late = lab.request(json!({
            "op": "enqueue",
            "change": ch,
            "version": ver,
            "message": msg,
            "request_id": rid,
        }));
        assert_ne!(late.code, 0, "withdrawn id must be refused: {}", late.out);
        assert_eq!(late.json["error"], "withdrawn", "{}", late.out);
    }
    assert!(
        lab.entries().is_empty(),
        "queue must stay empty: {:?}",
        lab.entries()
    );

    // 3. `entry` by request_id reports withdrawn (not `not_found`), and
    //    `queue` by request_prefix does not list it.
    let info = lab.request(json!({"op": "entry", "request_id": rid}));
    assert_eq!(info.code, 0, "{}", info.out);
    assert_eq!(info.json["withdrawn"], true, "{}", info.out);
    assert_eq!(info.json["queued"], false, "{}", info.out);
    assert_eq!(info.json["replaced"], false, "{}", info.out);
    assert!(info.json["entry"].is_null(), "{}", info.out);
    assert!(info.json["live"].is_null(), "{}", info.out);
    assert_eq!(info.json["request_id"], rid, "{}", info.out);

    let active = lab.request(json!({"op": "queue", "request_prefix": "up/m1/"}));
    assert_eq!(active.code, 0, "{}", active.out);
    assert_eq!(active.json["entries"], json!([]), "{}", active.out);

    // 4. `revert` (single landing and rollback) with a withdrawn request_id is also refused.
    let base_main = lab.main();
    let enq = lab.request(json!({"op": "enqueue", "change": c1, "version": v1}));
    assert_eq!(enq.code, 0, "{}", enq.out);
    lab.ok(&lab.repo(), &["queue", "run"]);
    let landing = lab.main();

    let rev_rid = "up/m1/2/revert/l1";
    let c_rev = lab.request(json!({"op": "cancel", "if_request": rev_rid}));
    assert_eq!(c_rev.code, 0, "{}", c_rev.out);
    assert_eq!(c_rev.json["queued"], false, "{}", c_rev.out);
    let late_rev = lab.request(json!({
        "op": "revert",
        "landing": landing,
        "request_id": rev_rid,
    }));
    assert_ne!(late_rev.code, 0, "{}", late_rev.out);
    assert_eq!(late_rev.json["error"], "withdrawn", "{}", late_rev.out);

    let rb_rid = "up/m1/3/rollback/base";
    let c_rb = lab.request(json!({"op": "cancel", "if_request": rb_rid}));
    assert_eq!(c_rb.code, 0, "{}", c_rb.out);
    let late_rb = lab.request(json!({
        "op": "revert",
        "to": base_main,
        "upto": landing,
        "request_id": rb_rid,
    }));
    assert_ne!(late_rb.code, 0, "{}", late_rb.out);
    assert_eq!(late_rb.json["error"], "withdrawn", "{}", late_rb.out);

    // 5. Usage checks.
    let missing = lab.request(json!({"op": "cancel"}));
    assert_eq!(missing.json["error"], "usage", "{}", missing.out);
    let empty_if = lab.request(json!({"op": "cancel", "if_request": ""}));
    assert_eq!(empty_if.json["error"], "usage", "{}", empty_if.out);
}

#[test]
fn cancel_by_if_request_for_queued_shared_replaced_and_held_entries() {
    let lab = Lab::new("cancel-withdraw-queued");

    // 1. Single queued entry canceled without `entry`; after 7-day cache removal,
    //    re-sending the same enqueue returns the entry with `withdrawn: true`.
    let (c1, v1) = publish_line(&lab, "w1", 2, "one");
    let ask1 = json!({
        "op": "enqueue", "change": c1, "version": v1, "request_id": "up/mA/1/land/v1"
    });
    let e1 = lab.request(ask1.clone());
    let id1 = e1.json["entry"].as_i64().unwrap();

    let c1_res = lab.request(json!({"op": "cancel", "if_request": "up/mA/1/land/v1"}));
    assert_eq!(c1_res.code, 0, "{}", c1_res.out);
    assert_eq!(c1_res.json["entry"], id1, "{}", c1_res.out);
    assert_eq!(c1_res.json["state"], "canceled", "{}", c1_res.out);
    assert_eq!(c1_res.json["withdrawn"], true, "{}", c1_res.out);
    assert_eq!(c1_res.json["queued"], true, "{}", c1_res.out);

    let db = rusqlite::Connection::open(lab.data().join("state.db")).unwrap();
    db.execute("DELETE FROM requests", []).unwrap();
    drop(db);
    let replay1 = lab.request(ask1);
    assert_eq!(replay1.code, 0, "{}", replay1.out);
    assert_eq!(replay1.json["entry"], id1, "{}", replay1.out);
    assert_eq!(replay1.json["withdrawn"], true, "{}", replay1.out);

    // 2. Shared entry: canceling by if_request only withdraws that requester until all withdraw.
    let (c2, v2) = publish_line(&lab, "w2", 4, "two");
    let id2 = lab
        .request(
            json!({"op": "enqueue", "change": c2, "version": v2, "request_id": "up/mA/2/land/v2"}),
        )
        .json["entry"]
        .as_i64()
        .unwrap();
    assert_eq!(
        lab.request(
            json!({"op": "enqueue", "change": c2, "version": v2, "request_id": "up/mB/2/land/v2"})
        )
        .json["entry"],
        id2
    );
    let wb = lab.request(json!({"op": "cancel", "if_request": "up/mB/2/land/v2"}));
    assert_eq!(wb.code, 0, "{}", wb.out);
    assert_eq!(wb.json["withdrawn"], true, "{}", wb.out);
    assert_eq!(wb.json["queued"], true, "{}", wb.out);
    assert_eq!(wb.json["state"], "queued", "{}", wb.out);
    let wa = lab.request(json!({"op": "cancel", "if_request": "up/mA/2/land/v2"}));
    assert_eq!(wa.code, 0, "{}", wa.out);
    assert_eq!(wa.json["state"], "canceled", "{}", wa.out);

    // 3. In-place replaced: canceling old request_id by if_request returns `replaced` and spares newer.
    let w3 = lab.connect("w3");
    lab.set_line(&w3, "f.txt", 6, "three-a");
    let p3a = lab.quiet(&w3, &["publish"]);
    let c3 = p3a["status"]["change"]["id"].as_str().unwrap().to_string();
    let v3a = p3a["published"].as_str().unwrap().to_string();
    let id3 = lab
        .request(
            json!({"op": "enqueue", "change": c3, "version": v3a, "request_id": "up/mA/3/land/a"}),
        )
        .json["entry"]
        .as_i64()
        .unwrap();
    lab.set_line(&w3, "f.txt", 6, "three-b");
    let p3b = lab.quiet(&w3, &["publish"]);
    let v3b = p3b["published"].as_str().unwrap().to_string();
    assert_eq!(
        lab.request(
            json!({"op": "enqueue", "change": c3, "version": v3b, "request_id": "up/mA/3/land/b"})
        )
        .json["entry"],
        id3
    );
    let rep = lab.request(json!({"op": "cancel", "if_request": "up/mA/3/land/a"}));
    assert_ne!(rep.code, 0, "{}", rep.out);
    assert_eq!(rep.json["error"], "replaced", "{}", rep.out);
    assert_eq!(lab.entry(id3)["state"], "queued");

    // 4. Already landed: canceling by if_request returns `state: "landed"`, `withdrawn: false`.
    lab.ok(&lab.repo(), &["queue", "run"]);
    let landed = lab.request(json!({"op": "cancel", "if_request": "up/mA/3/land/b"}));
    assert_eq!(landed.code, 0, "{}", landed.out);
    assert_eq!(landed.json["state"], "landed", "{}", landed.out);
    assert_eq!(landed.json["withdrawn"], false, "{}", landed.out);
    assert_eq!(landed.json["queued"], true, "{}", landed.out);

    // 5. Holder hook (`ask_cancel: true`) is still consulted on cancel by if_request.
    let flag = lab.root.join("deny-cancel");
    std::fs::write(&flag, "1").unwrap();
    lab.plugin(
        "hold",
        &format!(
            "input=$(cat)\n\
             case \"$input\" in\n\
               *'\"stage\":\"cancel\"'*)\n\
                 if [ -f '{flag}' ]; then echo '{{\"decision\":\"deny\",\"reason\":\"holder refused\"}}'; fi\n\
                 ;;\n\
               *)\n\
                 echo '{{\"decision\":\"pending\",\"reason\":\"holding\",\"ask_cancel\":true}}'\n\
                 ;;\n\
             esac\n",
            flag = flag.display()
        ),
    );
    lab.name_plugin("aigit.preLand", "hold");
    let (_w4, c4, e4) = queued(&lab, "w4", 8, "held");
    let _ = (c4, e4);
    let (c5, v5) = publish_line(&lab, "w5", 9, "held-rid");
    let id5 = lab
        .request(
            json!({"op": "enqueue", "change": c5, "version": v5, "request_id": "up/mA/5/land/h"}),
        )
        .json["entry"]
        .as_i64()
        .unwrap();
    lab.ok(&lab.repo(), &["queue", "run"]);
    assert_eq!(lab.entry(id5)["state"], "waiting");

    let refused = lab.request(json!({"op": "cancel", "if_request": "up/mA/5/land/h"}));
    assert_ne!(refused.code, 0, "{}", refused.out);
    assert_eq!(refused.json["error"], "cancel_refused", "{}", refused.out);
    assert_eq!(refused.json["data"]["entry"], id5, "{}", refused.out);
    assert_eq!(lab.entry(id5)["state"], "waiting");

    std::fs::remove_file(&flag).unwrap();
    let allowed = lab.request(json!({"op": "cancel", "if_request": "up/mA/5/land/h"}));
    assert_eq!(allowed.code, 0, "{}", allowed.out);
    assert_eq!(allowed.json["state"], "canceled", "{}", allowed.out);
    assert_eq!(allowed.json["withdrawn"], true, "{}", allowed.out);
}
