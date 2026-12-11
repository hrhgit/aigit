//! Kernel request idempotency, protocol 2 validation, publish conflict refresh,
//! and pre-check guarantees (docs/core/acceptance/README.md #4, #114, #127;
//! docs/core/commands.md).
mod common;

use common::{Lab, helper_version, queued};
use serde_json::json;

// 4. 同一个版本、同一个请求重发，只记一次（幂等靠内容，不用请求号）。
#[test]
fn resending_changes_nothing() {
    let lab = Lab::new("resend");
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "two");
    let version = lab.ok(&w, &["publish"])["published"]
        .as_str()
        .unwrap()
        .to_string();
    let change = lab.change(&w);

    // Same commit published twice (even with expect.latest matching the previous null): idempotent.
    let again = lab.request(json!({
        "op": "publish", "change": change, "commit": version, "expect": {"latest": null}
    }));
    assert_eq!(again.code, 0, "{}", again.out);
    assert_eq!(again.json["added"], false, "{}", again.out);
    assert_eq!(again.json["version_count"], 1, "{}", again.out);
    assert_eq!(lab.count("version", Some(&change)), 1);

    // Same version enqueued twice: returns the same entry, one event.
    lab.hook("cat > /dev/null; exit 0");
    let enqueue = json!({"op": "enqueue", "change": change, "version": version});
    let first = lab.request(enqueue.clone()).json;
    let second = lab.request(enqueue).json;
    assert_eq!(first, second);
    assert_eq!(lab.entries().len(), 1);
    assert_eq!(lab.count("enqueued", Some(&change)), 1);

    // Cancel twice: returns the same canceled entry, one canceled event.
    let id = first["entry"].as_i64().unwrap();
    let c1 = lab.request(json!({"op": "cancel", "entry": id}));
    let c2 = lab.request(json!({"op": "cancel", "entry": id}));
    assert_eq!(c1.code, 0, "{}", c1.out);
    assert_eq!(c2.code, 0, "{}", c2.out);
    assert_eq!(c1.json["state"], "canceled");
    assert_eq!(c2.json["state"], "canceled");
    assert_eq!(lab.count("canceled", Some(&change)), 1);

    // Close twice: idempotent, one closed event.
    let cl1 = lab.request(json!({"op": "close", "change": change, "reason": "done"}));
    let cl2 = lab.request(json!({"op": "close", "change": change, "reason": "done"}));
    assert_eq!(cl1.code, 0, "{}", cl1.out);
    assert_eq!(cl2.code, 0, "{}", cl2.out);
    assert_eq!(cl1.json["state"], "closed");
    assert_eq!(cl2.json["state"], "closed");
    assert_eq!(lab.count("closed", Some(&change)), 1);
}

#[test]
fn only_protocol_two_is_accepted() {
    let lab = Lab::new("protocol");
    let (_w, change, _entry) = queued(&lab, "w1", 2, "two");

    // Any answer says which protocol version this center speaks.
    let main = lab.request(json!({"op": "main"}));
    assert_eq!(main.code, 0, "{}", main.out);
    assert_eq!(main.json["protocol"], 2);
    let said = lab.raw_request(json!({"op": "main", "protocol": 2}));
    assert_eq!(said.code, 0, "{}", said.out);

    // Omitted protocol (= 1), explicit protocol 1, and protocol 3 are all refused without side effects.
    for (req, expected_proto) in [
        (json!({"op": "close", "change": change}), json!(1)),
        (
            json!({"op": "close", "change": change, "protocol": 1}),
            json!(1),
        ),
        (
            json!({"op": "close", "change": change, "protocol": 3}),
            json!(3),
        ),
        (json!({"op": "main", "protocol": 0}), json!(0)),
    ] {
        let refused = lab.raw_request(req);
        assert_eq!(refused.code, 1, "{}", refused.out);
        assert_eq!(refused.json["error"], "protocol", "{}", refused.out);
        assert_eq!(refused.json["protocol"], 2, "{}", refused.out);
        assert_eq!(
            refused.json["data"]["protocol"], expected_proto,
            "{}",
            refused.out
        );
        assert_eq!(refused.json["data"]["oldest"], 2, "{}", refused.out);
        assert_eq!(refused.json["data"]["newest"], 2, "{}", refused.out);
    }

    let status = lab.request(json!({"op": "changes", "ids": [change]}));
    assert_eq!(status.json["changes"][0]["state"], "open", "{}", status.out);

    let text = lab.raw_request(json!({"op": "main", "protocol": "2"}));
    assert_eq!(text.json["error"], "usage", "{}", text.out);
}

// 请求先核对格式再做事：协议号不对、JSON 坏了、protocol 大到装不下、带了去掉的 request_id，
// 都什么也不做；回答（包括出错的）顶层都说这个中心认第 2 版。
#[test]
fn a_refused_request_does_nothing_first() {
    let lab = Lab::new("protocol-first");
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "two");
    lab.ok(&w, &["publish"]);
    let change = lab.change(&w);
    lab.git(
        &lab.repo(),
        &["worktree", "remove", "--force", w.to_str().unwrap()],
    );

    let older = lab.raw_request(json!({"op": "main", "protocol": 1}));
    assert_eq!(older.json["error"], "protocol", "{}", older.out);
    assert_eq!(older.json["protocol"], 2, "{}", older.out);
    let newer = lab.raw_request(json!({"op": "main", "protocol": 3}));
    assert_eq!(newer.json["error"], "protocol", "{}", newer.out);
    assert_eq!(newer.json["protocol"], 2, "{}", newer.out);
    let broken = lab.run(
        &lab.repo(),
        &["request"],
        &[("AIGIT_NO_RUNNER", "1")],
        Some("{not json"),
    );
    assert_ne!(broken.code, 0);
    assert_eq!(broken.json["protocol"], 2, "{}", broken.out);
    let huge = lab.raw_request(json!({"op": "main", "protocol": u64::MAX}));
    assert_eq!(huge.json["error"], "protocol", "{}", huge.out);
    let rid = lab.request(json!({"op": "main", "request_id": "r1"}));
    assert_eq!(rid.json["error"], "usage", "{}", rid.out);
    let rid_num = lab.request(json!({"op": "main", "request_id": 7}));
    assert_eq!(rid_num.json["error"], "usage", "{}", rid_num.out);

    let db = rusqlite::Connection::open(lab.data().join("state.db")).unwrap();
    let state: String = db
        .query_row("SELECT state FROM changes WHERE id=?1", [&change], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(
        state, "open",
        "none of them got as far as ending the change"
    );
}

// publish 的冲突重算在写事务外执行，重算失败不回滚已提交的版本，按内容重发幂等。
#[test]
fn publish_survives_conflict_refresh_error_and_replays_cleanly() {
    let lab = Lab::new("req-pub-refresh");
    let change = "0123456789abcdef0123456789abcdef";
    let version = helper_version(
        &lab,
        change,
        &lab.main(),
        &lab.main(),
        "request.txt",
        "published\n",
    );
    let req = json!({
        "protocol": 2, "op": "publish", "change": change, "commit": version,
    });
    let first = lab.run(
        &lab.repo(),
        &["request"],
        &[
            ("AIGIT_NO_RUNNER", "1"),
            ("AIGIT_TEST_ERRORPOINT", "conflict_refresh"),
        ],
        Some(&req.to_string()),
    );
    assert_eq!(first.code, 0, "{} {}", first.out, first.err);
    assert_eq!(first.json["added"], true, "{}", first.out);
    assert!(
        first.err.contains("没能重算冲突：测试用冲突重算错误"),
        "{}",
        first.err
    );
    let shown = lab.ok(&lab.repo(), &["show", change]);
    assert_eq!(shown["versions"], 1, "{shown}");
    // Re-sending the same commit is content-idempotent (`added: false`).
    let replay = lab.request(req);
    assert_eq!(replay.code, 0, "{}", replay.out);
    assert_eq!(replay.json["added"], false, "{}", replay.out);
    assert_eq!(replay.json["version_count"], 1, "{}", replay.out);

    // With an active conflict, publish refreshes conflicts and returns them.
    let w1 = lab.connect("w1");
    lab.set_line(&w1, "f.txt", 2, "from w1");
    lab.quiet(&w1, &["publish"]);
    let c2 = "fedcba9876543210fedcba9876543210";
    let v2 = helper_version(
        &lab,
        c2,
        &lab.main(),
        &lab.main(),
        "f.txt",
        "1\nfrom c2\n3\n",
    );
    let req2 = json!({"op": "publish", "change": c2, "commit": v2});
    let r2 = lab.request(req2.clone());
    assert_eq!(r2.code, 0, "{}", r2.out);
    assert_eq!(
        r2.json["conflicts"].as_array().unwrap().len(),
        1,
        "{}",
        r2.out
    );
    let r2_again = lab.request(req2);
    assert_eq!(r2_again.json["added"], false);
    assert_eq!(r2_again.json["conflicts"], r2.json["conflicts"]);
}

// 首次发版前，main 请求和 aigit status --json 都给出持久的 machine 号和统一的 merge_rules 指纹。
#[test]
fn main_and_status_expose_machine_and_merge_rules_before_first_publish() {
    let lab = Lab::new("machine-and-rules");
    let repo = lab.repo();
    let w = lab.connect("w1");

    let m1 = lab.request(json!({"op": "main"})).json;
    let machine = m1["machine"].as_str().unwrap().to_string();
    let rules1 = m1["merge_rules"].as_str().unwrap().to_string();
    assert_eq!(machine.len(), 32, "{m1}");
    assert_eq!(rules1.len(), 16, "{m1}");

    let st_before = lab.ok(&w, &["status"]);
    assert_eq!(st_before["machine"], machine.as_str(), "{st_before}");
    assert_eq!(st_before["merge_rules"], rules1.as_str(), "{st_before}");

    // Changing merge.* changes merge_rules everywhere while machine stays persistent.
    lab.git(&repo, &["config", "merge.default", "union"]);
    let m2 = lab.request(json!({"op": "main"})).json;
    let rules2 = m2["merge_rules"].as_str().unwrap().to_string();
    assert_eq!(m2["machine"], machine.as_str());
    assert_ne!(rules2, rules1);

    // After first publish, CLI `show` and `status` expose the same machine & merge_rules.
    lab.set_line(&w, "f.txt", 2, "two");
    lab.ok(&w, &["publish"]);
    let change = lab.change(&w);
    let shown = lab.ok(&repo, &["show", &change]);
    assert_eq!(shown["dir"]["machine"], machine.as_str(), "{shown}");
    assert_eq!(shown["machine"], machine.as_str(), "{shown}");
    assert_eq!(shown["merge_rules"], rules2.as_str(), "{shown}");
    let cli_st = lab.ok(&w, &["status"]);
    assert_eq!(cli_st["status"]["machine"], machine.as_str(), "{cli_st}");
    assert_eq!(cli_st["status"]["merge_rules"], rules2.as_str(), "{cli_st}");
}

// #7 / wdreview M13: `publish` 的回答是冲突重算之后读的现状（加上 `added`）：
// 并发发布了新版本，回答里的 `latest` 是更新的那一版；并发关闭了改动，回答说已关。
#[test]
fn publish_finish_post_preserves_version_and_state_under_concurrent_updates() {
    let lab = Lab::new("pub-finish-race");
    let main = lab.main();

    // Case 1: concurrent v2 on the same change while v1 is paused before finish_post read.
    let c1 = "11112222333344445555666677778888";
    let v1 = helper_version(&lab, c1, &main, &main, "a.txt", "v1\n");
    let v2 = helper_version(&lab, c1, &main, &main, "a.txt", "v2\n");
    let gate1 = lab.root.join("finish-gate-1");
    std::fs::create_dir_all(&gate1).unwrap();
    let pause1 = format!("publish_after_refresh={}", gate1.display());
    let req1 = json!({"protocol": 2, "op": "publish", "change": c1, "commit": v1});

    let res1 = std::thread::scope(|s| {
        let t1 = s.spawn(|| {
            lab.run(
                &lab.repo(),
                &["request"],
                &[
                    ("AIGIT_NO_RUNNER", "1"),
                    ("AIGIT_TEST_PAUSE", pause1.as_str()),
                ],
                Some(&req1.to_string()),
            )
        });
        lab.wait_until("v1 paused in finish_post", || {
            gate1.join("reached").exists() || t1.is_finished()
        });
        assert!(gate1.join("reached").exists());

        let r2 = lab.request(json!({"op": "publish", "change": c1, "commit": v2}));
        assert_eq!(r2.code, 0, "{}", r2.out);
        assert_eq!(r2.json["version_count"], 2);

        std::fs::write(gate1.join("go"), "").unwrap();
        t1.join().unwrap()
    });
    assert_eq!(res1.code, 0, "{} {}", res1.out, res1.err);
    assert_eq!(res1.json["latest"]["commit"], v2.as_str(), "{}", res1.out);
    assert_eq!(res1.json["version_count"], 2, "{}", res1.out);
    assert_eq!(res1.json["added"], true, "{}", res1.out);

    // Case 2: concurrent close on the same change while v1 is paused before finish_post read.
    let c2 = "88887777666655554444333322221111";
    let v2_1 = helper_version(&lab, c2, &main, &main, "b.txt", "b1\n");
    let gate2 = lab.root.join("finish-gate-2");
    std::fs::create_dir_all(&gate2).unwrap();
    let pause2 = format!("publish_after_refresh={}", gate2.display());
    let req2 = json!({"protocol": 2, "op": "publish", "change": c2, "commit": v2_1});

    let res2 = std::thread::scope(|s| {
        let t2 = s.spawn(|| {
            lab.run(
                &lab.repo(),
                &["request"],
                &[
                    ("AIGIT_NO_RUNNER", "1"),
                    ("AIGIT_TEST_PAUSE", pause2.as_str()),
                ],
                Some(&req2.to_string()),
            )
        });
        lab.wait_until("c2 paused in finish_post", || {
            gate2.join("reached").exists() || t2.is_finished()
        });
        assert!(gate2.join("reached").exists());

        let closed = lab.request(json!({"op": "close", "change": c2, "reason": "done"}));
        assert_eq!(closed.code, 0, "{}", closed.out);

        std::fs::write(gate2.join("go"), "").unwrap();
        t2.join().unwrap()
    });
    assert_eq!(res2.code, 0, "{} {}", res2.out, res2.err);
    assert_eq!(res2.json["state"], "closed", "{}", res2.out);
    assert_eq!(res2.json["latest"]["commit"], v2_1.as_str(), "{}", res2.out);
    assert_eq!(res2.json["added"], true, "{}", res2.out);
}

// #15：publish 崩在 after_version 后，stale 记号留在库里，下一条命令补算冲突并清掉 stale。
#[test]
fn publish_crash_after_version_backfills_conflicts_on_next_command() {
    let lab = Lab::new("pub-crash-stale");
    let w1 = lab.connect("w1");
    lab.set_line(&w1, "f.txt", 2, "from w1");
    lab.quiet(&w1, &["publish"]);

    let c2 = "abcdef0123456789abcdef0123456789";
    let v2 = helper_version(
        &lab,
        c2,
        &lab.main(),
        &lab.main(),
        "f.txt",
        "1\nfrom c2\n3\n",
    );
    let req = json!({
        "protocol": 2, "op": "publish", "change": c2, "commit": v2,
    });
    let crashed = lab.run(
        &lab.repo(),
        &["request"],
        &[
            ("AIGIT_NO_RUNNER", "1"),
            ("AIGIT_FAILPOINT", "after_version"),
        ],
        Some(&req.to_string()),
    );
    assert_eq!(crashed.code, 86, "{} {}", crashed.out, crashed.err);

    // Next read command reconciles and catches up stale conflicts.
    let read = lab.request(json!({"op": "changes", "ids": [c2], "with": ["conflicts"]}));
    assert_eq!(read.code, 0, "{} {}", read.out, read.err);
    assert_eq!(
        read.json["changes"][0]["conflicts"]
            .as_array()
            .unwrap()
            .len(),
        1,
        "next command must backfill fresh conflicts: {}",
        read.out
    );
    let stale_left: i64 = rusqlite::Connection::open(lab.data().join("state.db"))
        .unwrap()
        .query_row("SELECT COUNT(*) FROM stale", [], |r| r.get(0))
        .unwrap();
    assert_eq!(stale_left, 0, "next command must clear stale");
}
