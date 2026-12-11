use crate::common::{Lab, landed};
use serde_json::json;
use std::fs;

#[test]
fn r42_no_wait_closes_a_gone_reopened_change_before_returning() {
    let lab = Lab::new("r42-gone");
    let w = lab.connect("w");
    lab.set_line(&w, "f.txt", 2, "gone");
    let entry = lab.quiet(&w, &["land"])["entry"].clone();
    let id = entry["change"].as_str().unwrap();
    lab.quiet(&lab.repo(), &["queue", "run"]);
    fs::remove_dir_all(&w).unwrap();
    assert!(landed(
        &lab.quiet(&lab.repo(), &["revert", id, "--no-wait"])
    ));
    let raw = lab.request(json!({"op":"changes","ids":[id]}));
    assert_eq!(
        raw.json["changes"][0]["close_reason"], "reverted",
        "{}",
        raw.out
    );
}

#[test]
fn requeued_detached_change_stays_open_until_the_entry_finishes() {
    for cancel in [true, false] {
        let lab = Lab::new("rev-queued");
        let dir = lab.connect("author");
        lab.write(&dir, "file", "landed");
        let landed = super::land(&lab, &dir);
        let id = &landed["change"];
        let rev = lab.request(json!({"op":"enqueue", "revert":landed["candidate"]}));
        assert_eq!(rev.json["state"], "landed", "{}", rev.out);
        lab.hook("cat >/dev/null; exit 0");
        let queued = lab.request(json!({"op":"enqueue", "change":id, "version":landed["version"]}));
        assert_eq!(queued.code, 0, "{}", queued.out);
        let close = lab.request(
            json!({"op":"close", "change":id, "reason":"reverted", "expect":{"queued":false}}),
        );
        assert_eq!(close.json["error"], "changed");
        assert_eq!(close.json["data"]["queued"], true);
        let item = super::show(&lab, id.as_str().unwrap());
        assert_eq!(item["change"]["state"], "open");
        assert_eq!(item["dir"]["attached"], false);
        if cancel {
            assert_eq!(
                lab.request(json!({"op":"cancel", "entry":queued.json["entry"]}))
                    .code,
                0
            );
        } else {
            lab.quiet(&lab.repo(), &["queue", "run"]);
        }
        let item = super::show(&lab, id.as_str().unwrap());
        assert_eq!(
            item["change"]["close_reason"],
            if cancel { "reverted" } else { "landed" }
        );
    }
}
