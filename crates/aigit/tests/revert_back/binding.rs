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
                lab.run(
                    &dir,
                    &["queue", "cancel", &queued.json["entry"].to_string()],
                    &[("AIGIT_NO_RUNNER", "1")],
                    None
                )
                .code,
                0
            );
        } else {
            lab.quiet(&lab.repo(), &["queue", "run"]);
        }
        let raw = lab.request(json!({"op":"changes","ids":[id]}));
        assert_eq!(
            raw.json["changes"][0]["close_reason"],
            if cancel { "reverted" } else { "landed" }
        );
    }
}

#[test]
fn failed_cleanup_warns_after_a_successful_revert_and_the_next_command_retries() {
    let lab = Lab::new("rev-close-failed");
    let author = lab.connect("author");
    lab.write(&author, "file", "landed");
    let entry = super::land(&lab, &author);
    let id = entry["change"].as_str().unwrap();
    let db = rusqlite::Connection::open(lab.data().join("state.db")).unwrap();
    db.execute_batch(
        "CREATE TRIGGER fail_close BEFORE UPDATE OF close_reason ON changes
        WHEN NEW.close_reason = 'reverted' BEGIN SELECT RAISE(ABORT, 'test close failed'); END;",
    )
    .unwrap();
    let rev = lab.run(
        &lab.repo(),
        &["revert", id],
        &[("AIGIT_NO_RUNNER", "1")],
        None,
    );
    assert_eq!(rev.code, 0, "{} {}", rev.out, rev.err);
    assert_eq!(rev.json["entry"]["state"], "landed");
    assert!(rev.err.contains("test close failed"), "{}", rev.err);
    assert!(
        lab.git(&lab.repo(), &["show", "-s", "--format=%B", &lab.main()])
            .contains("撤回")
    );
    db.execute_batch("DROP TRIGGER fail_close").unwrap();
    let report = super::show(&lab, id);
    assert_eq!(report["change"]["close_reason"], "reverted");
}
