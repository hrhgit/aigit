//! Format 2 -> format 3 upgrade fixes from the second kernel review
//! (复审二轮 R-01/R-13/R-17). Transitional: same deletion condition as `main.rs`.
use super::format2::{LANDED_AT, center, dress_as_format2, one};
use crate::common::{Lab, MAIN, helper_version, queued};
use rusqlite::Connection;
use serde_json::{Value, json};

fn upgrade(lab: &Lab) -> Value {
    let up = lab.run(
        &lab.repo(),
        &["init", "--upgrade"],
        &[("AIGIT_NO_RUNNER", "1")],
        None,
    );
    assert_eq!(up.code, 0, "{} {}", up.out, up.err);
    up.json
}

fn state_db(lab: &Lab) -> Connection {
    Connection::open(lab.data().join("state.db")).unwrap()
}

// 主干在格式 2 最后看到的之后又挪过：升级收尾核对主干时写出的事件也随这条命令
// 落盘，返回后 events_durable 等于最大的事件号，按落盘读的读者看得见主干挪动
// （复审二轮 R-01）。
#[test]
fn format2_upgrade_makes_events_of_its_closing_reconcile_durable() {
    let (lab, _) = center("r01-durable");
    let repo = lab.repo();
    dress_as_format2(&lab);
    let seen = lab.main();
    let tree = format!("{seen}^{{tree}}");
    let moved = lab.git(
        &repo,
        &["commit-tree", &tree, "-p", &seen, "-m", "moved by hand"],
    );
    lab.git(&repo, &["update-ref", MAIN, &moved, &seen]);
    upgrade(&lab);
    assert_eq!(lab.main(), moved);

    let db = state_db(&lab);
    let last: i64 = one(&db, "SELECT MAX(seq) FROM events");
    let durable: String = one(&db, "SELECT value FROM meta WHERE key='events_durable'");
    assert_eq!(
        durable,
        last.to_string(),
        "events left the upgrade unsynced"
    );
    drop(db);
    let on_disk = lab.request(json!({"op": "events", "since": 0, "on_disk": true}));
    assert_eq!(on_disk.code, 0, "{}", on_disk.out);
    let moves = on_disk.json["events"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["kind"] == "main_advanced" && e["data"]["to"] == json!(moved));
    assert!(moves, "{}", on_disk.out);
}

// 格式 2 的中心主干被改写，旧 last_main 已被 git gc 清掉：升级从主干引用重算，
// 不报错，之后日常命令照常，新改动还能落地（复审二轮 R-13）。
#[test]
fn format2_upgrade_rebuilds_at_main_when_last_main_was_collected() {
    let lab = Lab::new("r13-collected");
    let repo = lab.repo();
    let m0 = lab.main();
    let (w1, _, _) = queued(&lab, "w1", 2, "one");
    lab.quiet(&repo, &["queue", "run"]);
    let landing = lab.main();
    assert_ne!(landing, m0);
    dress_as_format2(&lab);

    lab.git(&repo, &["update-ref", MAIN, &m0]);
    lab.git(&repo, &["reset", "-q", "--hard", &m0]);
    lab.git(
        &repo,
        &["worktree", "remove", "--force", w1.to_str().unwrap()],
    );
    let refs = lab.git(&repo, &["for-each-ref", "--format=%(refname)"]);
    for name in refs.lines() {
        if name != "refs/heads/main" && name != MAIN {
            lab.git(&repo, &["update-ref", "-d", name]);
        }
    }
    lab.git(&repo, &["reflog", "expire", "--expire=now", "--all"]);
    lab.git(&repo, &["gc", "-q", "--prune=now"]);
    assert_ne!(
        lab.git_code(&repo, &["cat-file", "-e", &landing]).0,
        0,
        "last_main is gone from git"
    );
    let refused = lab.run(&repo, &["ls"], &[("AIGIT_NO_RUNNER", "1")], None);
    assert_eq!(refused.json["error"], "format", "{}", refused.out);

    let up = upgrade(&lab);
    assert_eq!(up["kernel"]["reconcile"]["main"], json!(m0), "{up}");
    lab.quiet(&repo, &["ls"]);
    lab.quiet(&repo, &["status"]);
    let main = lab.request(json!({"op": "main"}));
    assert_eq!(main.json["main"], json!(m0), "{}", main.out);
    queued(&lab, "w2", 5, "five");
    lab.quiet(&repo, &["queue", "run"]);
    assert_eq!(lab.main_line("f.txt", 5), "five");
}

// 晚期格式 2 只在 trunk_landings 里记着还没认的落地（版本还没发过）：升级后它的
// 时间保持原值，不变成升级的时刻；之后发版、排队，回答的落地时间也是原值
// （复审二轮 R-17）。
#[test]
fn format2_upgrade_keeps_times_of_landings_not_yet_matched() {
    let lab = Lab::new("r17-pending-times");
    let repo = lab.repo();
    queued(&lab, "w1", 2, "one");
    lab.quiet(&repo, &["queue", "run"]);
    let known = lab.main();
    let change = "d2000000000000000000000000000002";
    let version = helper_version(&lab, change, &known, &known, "p.txt", "p\n");
    let tree = format!("{version}^{{tree}}");
    let msg = format!("pending landing\n\nAigit-Change: {change}\nAigit-Version: {version}\n");
    let pending = lab.git(&repo, &["commit-tree", &tree, "-p", &known, "-m", &msg]);
    let advanced = lab.request(json!({"op": "advance", "commit": pending, "shared": true}));
    assert_eq!(advanced.json["advanced"], true, "{}", advanced.out);
    dress_as_format2(&lab);
    let db = state_db(&lab);
    let in_landings: i64 = one(
        &db,
        &format!("SELECT COUNT(*) FROM landings WHERE main_commit='{pending}'"),
    );
    assert_eq!(in_landings, 0, "format 2 had not matched it yet");
    db.execute(
        "UPDATE trunk_landings SET created=2222 WHERE main_commit=?1",
        [&pending],
    )
    .unwrap();
    drop(db);

    upgrade(&lab);
    let db = state_db(&lab);
    let created = |commit: &str| -> i64 {
        one(
            &db,
            &format!("SELECT created FROM trunk_landings WHERE main_commit='{commit}'"),
        )
    };
    assert_eq!(created(&known), LANDED_AT);
    assert_eq!(
        created(&pending),
        2222,
        "pending landing got the upgrade time"
    );
    drop(db);

    let published = lab.request(json!({"op": "publish", "change": change, "commit": version}));
    assert_eq!(published.code, 0, "{}", published.out);
    let answer = lab.request(json!({"op": "enqueue", "change": change, "version": version}));
    assert_eq!(answer.json["state"], "landed", "{}", answer.out);
    assert_eq!(answer.json["candidate"], json!(pending), "{}", answer.out);
    assert_eq!(answer.json["enqueued"], 2222, "{}", answer.out);
}
