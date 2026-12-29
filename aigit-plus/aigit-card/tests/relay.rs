//! 三机统一中继回归：只由当前执行机改状态、过期换机拒绝、运行中换机续办与失败恢复、换机保字段、快照清理与乱序收敛。
use aigit_plugin_kit::testing::{RunOut, TestRepo, build_bin, copy_bin};
use serde_json::{Value, json};
use std::{fs, path::Path};

const BIN: &str = env!("CARGO_BIN_EXE_aigit-card");
const REF: &str = "refs/aigit/facts/card";

fn install(repo: &mut TestRepo) {
    repo.set_env("AIGIT_NO_RUNNER", "1");
    copy_bin(
        &repo.aigit,
        repo.bin_dir.join(repo.aigit.file_name().unwrap()),
    );
    copy_bin(BIN, repo.bin_dir.join(Path::new(BIN).file_name().unwrap()));
    repo.init_aigit();
    repo.aigit(&repo.repo, &["card", "install"]);
}

fn machine(seed: &TestRepo, remote: &Path, name: &str) -> TestRepo {
    let mut repo = TestRepo::from_seed("card-relay", name, BIN, &seed.repo);
    repo.git(
        &repo.repo,
        &["remote", "set-url", "origin", remote.to_str().unwrap()],
    );
    repo.config("aigit.machineName", name);
    for bin in ["aigit-multi", "aigit-versions"] {
        let path = build_bin(Path::new(BIN), bin, bin);
        copy_bin(&path, repo.bin_dir.join(path.file_name().unwrap()));
    }
    install(&mut repo);
    repo.aigit(&repo.repo, &["multi", "install", "origin"]);
    repo.aigit(&repo.repo, &["multi", "stop"]);
    repo
}

fn trio(name: &str) -> (TestRepo, TestRepo, TestRepo, TestRepo) {
    let seed = TestRepo::new("card-relay", name, BIN);
    seed.git(&seed.repo, &["commit", "--allow-empty", "-qm", "init"]);
    let remote = seed.root.join("remote.git");
    let path = remote.to_str().unwrap();
    seed.git(&seed.repo, &["init", "-q", "--bare", "-b", "main", path]);
    seed.git(&seed.repo, &["push", "-q", path, "main"]);
    let a = machine(&seed, &remote, "alpha");
    let b = machine(&seed, &remote, "beta");
    let c = machine(&seed, &remote, "gamma");
    for repo in [&c, &b, &a] {
        sync(repo);
    }
    (seed, a, b, c)
}

fn sync(repo: &TestRepo) {
    repo.aigit(&repo.repo, &["multi", "run", "--once"]);
}

fn call(repo: &TestRepo, command: &str, request: Value) -> RunOut {
    repo.aigit_raw(
        &repo.repo,
        &["card", command],
        &[],
        Some(request.to_string().as_bytes()),
    )
}

fn refresh(repo: &TestRepo) {
    let out = call(repo, "multi-facts", json!({"protocol":1,"op":"refresh"}));
    assert_eq!(out.code, 0, "{out:?}");
}

fn show_card(repo: &TestRepo, id: &str) -> Value {
    repo.aigit(&repo.repo, &["card", "show", id])["card"].clone()
}

fn snapshot_relay(repo: &TestRepo) -> Value {
    let raw = repo.git(&repo.repo, &["cat-file", "blob", REF]);
    let snap: Value = serde_json::from_str(&raw).unwrap();
    snap["relay"].clone()
}

fn sync_rounds(repos: &[&TestRepo], order: &[usize], rounds: usize) {
    for _ in 0..rounds {
        for &idx in order {
            sync(repos[idx]);
        }
    }
}

/// 回归：2026-12-29-card-stale-move；并验证运行中换机续办与交接失败恢复原任务。
#[test]
fn stale_move_is_rejected_while_stopping_move_resumes_and_recovers_on_failure() {
    let (_seed, a, b, c) = trio("stale-and-stopping-move");
    let sent = a.aigit(
        &a.repo,
        &[
            "card",
            "new",
            "--goal",
            "防止过期换机",
            "--on",
            "beta",
            "--to",
            "demo",
            "--model",
            "demo",
            "--effort",
            "high",
        ],
    );
    let id = sent["card"]["id"].as_str().unwrap();
    sync(&a);
    sync(&b);
    b.aigit(
        &b.repo,
        &["card", "start", id, "--dir", b.repo.to_str().unwrap()],
    );
    sync(&b);
    sync(&c);

    // 1. 丙先基于旧指令发出换机（暂不推送），乙本地停续并带着 newer 重新开工。
    let stale_req = c.aigit(&c.repo, &["card", "move", id, "--on", "gamma"])["request"]
        .as_str()
        .unwrap()
        .to_owned();
    b.aigit(&b.repo, &["card", "stop", id]);
    b.aigit(&b.repo, &["card", "continue", id, "--say", "newer"]);
    b.aigit(
        &b.repo,
        &["card", "start", id, "--dir", b.repo.to_str().unwrap()],
    );
    sync(&c);
    sync(&b);
    refresh(&b);
    sync(&b);
    sync(&c);

    let beta = show_card(&b, id);
    assert_eq!(beta["state"], "active", "{beta}");
    assert!(beta["on"].is_null(), "{beta}");
    assert_eq!(beta["order"]["say"], "newer", "{beta}");
    let gamma_ops = show_card(&c, id)["operations"].clone();
    assert_eq!(gamma_ops[&stale_req]["pending"], false, "{gamma_ops}");
    assert_eq!(
        gamma_ops[&stale_req]["response"]["error"], "changed",
        "{gamma_ops}"
    );

    // 2. 模拟乙正在运行（持有 dispatch 锁）：丙发新换机被受理并进入暂停等待；此时迟到请求仍被拒。
    let lock_dir = b.data_dir().join("dispatch");
    fs::create_dir_all(&lock_dir).unwrap();
    let held =
        aigit_plugin_kit::fsutil::lock_exclusive(&lock_dir.join(format!("{id}.lock"))).unwrap();
    let fail_req = c.aigit(&c.repo, &["card", "move", id, "--on", "gamma"])["request"]
        .as_str()
        .unwrap()
        .to_owned();
    // 甲看到的是更早的指令，此时发来的停卡请求必须被拒，不能干扰已受理的换机。
    let late_stop = a.aigit(&a.repo, &["card", "stop", id])["request"]
        .as_str()
        .unwrap()
        .to_owned();
    sync(&c);
    sync(&a);
    sync(&b);
    refresh(&b);
    let stopping = show_card(&b, id);
    assert_eq!(stopping["state"], "paused", "{stopping}");
    assert_eq!(stopping["reason"], "stopped", "{stopping}");
    assert!(stopping["on"].is_null(), "{stopping}");
    assert!(
        snapshot_relay(&b)["answers"].get(&fail_req).is_none(),
        "{}",
        snapshot_relay(&b)
    );
    assert_eq!(
        snapshot_relay(&b)["answers"][&late_stop]["error"],
        "changed"
    );

    // 3. 进程退出后交接失败（中途关掉草稿同步）：乙必须恢复原任务 active 及 order.say，并把原因答复丙。
    b.config("aigit-multi.drafts", "off");
    drop(held);
    refresh(&b);
    sync(&b);
    sync(&c);
    sync(&a);
    let restored = show_card(&b, id);
    assert_eq!(restored["state"], "active", "{restored}");
    assert!(restored["on"].is_null(), "{restored}");
    assert_eq!(restored["order"]["say"], "newer", "{restored}");
    assert_eq!(show_card(&a, id)["state"], "active");
    let fail_op = show_card(&c, id)["operations"][&fail_req].clone();
    assert_eq!(fail_op["pending"], false, "{fail_op}");
    assert_eq!(fail_op["response"]["ok"], false, "{fail_op}");
    assert_eq!(fail_op["response"]["error"], "no_drafts", "{fail_op}");

    // 4. 恢复草稿同步后再试一次运行中换机：进入暂停等待，释放锁后续办成功且保留 order.say。
    b.config("aigit-multi.drafts", "v1:versions");
    sync_rounds(&[&a, &b, &c], &[2, 1, 0], 3);
    let held =
        aigit_plugin_kit::fsutil::lock_exclusive(&lock_dir.join(format!("{id}.lock"))).unwrap();
    let ok_req = c.aigit(&c.repo, &["card", "move", id, "--on", "gamma"])["request"]
        .as_str()
        .unwrap()
        .to_owned();
    sync(&c);
    sync(&b);
    refresh(&b);
    assert_eq!(show_card(&b, id)["reason"], "stopped");
    drop(held);
    refresh(&b);
    sync(&b);
    sync(&c);
    let moved_b = show_card(&b, id);
    assert!(moved_b["on"].is_string(), "{moved_b}");
    let moved_c = show_card(&c, id);
    assert_eq!(moved_c["state"], "waiting", "{moved_c}");
    assert_eq!(moved_c["order"]["say"], "newer", "{moved_c}");
    assert_eq!(moved_c["operations"][&ok_req]["pending"], true);
    c.aigit(
        &c.repo,
        &["card", "start", id, "--dir", c.repo.to_str().unwrap()],
    );
    sync_rounds(&[&a, &b, &c], &[2, 1, 0], 3);
    assert_eq!(
        show_card(&c, id)["operations"][&ok_req]["response"]["ok"],
        true
    );
}

/// 回归：2026-12-29-card-drop-after-move；发卡机与旧执行机不自行改状态，多次换机和打乱同步顺序结果一致。
#[test]
fn drop_after_move_reaches_current_worker_across_shuffled_sync_orders() {
    for (idx, order) in [[0, 1, 2], [2, 0, 1], [0, 2, 1]].into_iter().enumerate() {
        let (_seed, a, b, c) = trio(&format!("drop-after-move-{idx}"));
        let sent = a.aigit(
            &a.repo,
            &[
                "card",
                "new",
                "--goal",
                "换机后放弃",
                "--on",
                "beta",
                "--to",
                "demo",
                "--model",
                "demo",
                "--effort",
                "high",
            ],
        );
        let id = sent["card"]["id"].as_str().unwrap();
        sync(&a);
        sync(&b);
        b.aigit(
            &b.repo,
            &["card", "start", id, "--dir", b.repo.to_str().unwrap()],
        );
        b.aigit(&b.repo, &["card", "move", id, "--on", "gamma"]);
        sync_rounds(&[&a, &b, &c], &order, 2);
        c.aigit(
            &c.repo,
            &["card", "start", id, "--dir", c.repo.to_str().unwrap()],
        );
        sync_rounds(&[&a, &b, &c], &order, 2);
        assert_eq!(show_card(&c, id)["state"], "active");

        // 换过一次机器后，由旧执行机乙叫停、发卡机甲继续，再由发卡机甲放弃：都转给当前执行机丙。
        let stop_out = b.aigit(&b.repo, &["card", "stop", id]);
        assert_eq!(stop_out["pending"], true, "{stop_out}");
        assert_eq!(show_card(&b, id)["state"], "active");
        sync_rounds(&[&a, &b, &c], &order, 4);
        assert_eq!(show_card(&c, id)["reason"], "stopped");
        assert_eq!(show_card(&a, id)["reason"], "stopped");

        let cont_out = a.aigit(&a.repo, &["card", "continue", id, "--say", "再看一眼"]);
        assert_eq!(cont_out["pending"], true, "{cont_out}");
        sync_rounds(&[&a, &b, &c], &order, 4);
        assert_eq!(show_card(&c, id)["state"], "waiting");
        assert_eq!(show_card(&c, id)["order"]["say"], "再看一眼");
        c.aigit(
            &c.repo,
            &["card", "start", id, "--dir", c.repo.to_str().unwrap()],
        );
        sync_rounds(&[&a, &b, &c], &order, 3);

        let dropped = a.aigit(&a.repo, &["card", "drop", id, "--result", "改做别的"]);
        assert_eq!(dropped["pending"], true, "{dropped}");
        assert_eq!(show_card(&a, id)["state"], "active");

        sync_rounds(&[&a, &b, &c], &order, 5);
        for repo in [&a, &b, &c] {
            refresh(repo);
            let card = show_card(repo, id);
            assert_eq!(card["state"], "closed", "order={order:?} {card}");
            assert_eq!(card["reason"], "dropped", "order={order:?} {card}");
            assert_eq!(card["result"], "改做别的", "order={order:?} {card}");
            assert_eq!(card["order"]["say"], "再看一眼", "order={order:?} {card}");
            let relay = snapshot_relay(repo);
            assert_eq!(relay["requests"], json!({}), "order={order:?} {relay}");
            assert_eq!(relay["answers"], json!({}), "order={order:?} {relay}");
        }
    }
}

/// 回归：2026-12-29-card-move-loses-fields；换机保留 --say 补充、自动修复 message 与全部卡内容。
#[test]
fn move_preserves_continue_say_repair_message_and_card_fields() {
    let (_seed, a, b, c) = trio("move-keeps-fields");
    let sent = a.aigit(
        &a.repo,
        &[
            "card",
            "new",
            "--goal",
            "保留全部字段",
            "--done-when",
            "测试全绿",
            "--plan",
            "分两步",
            "--bound",
            "不改内核",
            "--file",
            "docs/a.md",
            "--alters",
            "协议不变",
            "--test",
            "facts",
            "--minutes",
            "25",
            "--on",
            "beta",
            "--to",
            "demo",
            "--model",
            "demo",
            "--effort",
            "high",
        ],
    );
    let id = sent["card"]["id"].as_str().unwrap();
    sync(&a);
    sync(&b);
    let log = b.root.join("beta.log");
    fs::write(&log, "log").unwrap();
    b.aigit(
        &b.repo,
        &[
            "card",
            "start",
            id,
            "--dir",
            b.repo.to_str().unwrap(),
            "--log",
            log.to_str().unwrap(),
        ],
    );
    // 写入自动修复编号，并走停 -> 继续带 --say -> 未重开即换机。
    let path = b.data_dir().join("card").join(format!("{id}.json"));
    let mut raw: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    raw["message"] = json!("aigit-test:repair:case-42");
    fs::write(&path, serde_json::to_vec(&raw).unwrap()).unwrap();
    b.aigit(&b.repo, &["card", "stop", id]);
    b.aigit(&b.repo, &["card", "continue", id, "--say", "只改文档"]);
    b.aigit(&b.repo, &["card", "move", id, "--on", "gamma"]);
    sync(&b);
    sync(&c);

    let gamma = show_card(&c, id);
    assert_eq!(gamma["state"], "waiting", "{gamma}");
    assert_eq!(gamma["order"]["say"], "只改文档", "{gamma}");
    assert_eq!(gamma["message"], "aigit-test:repair:case-42", "{gamma}");
    assert_eq!(gamma["done_when"], "测试全绿");
    assert_eq!(gamma["plan"], "分两步");
    assert_eq!(gamma["bounds"], json!(["不改内核"]));
    assert_eq!(gamma["files"], json!(["docs/a.md"]));
    assert_eq!(gamma["alters"], json!(["协议不变"]));
    assert_eq!(gamma["tests"], json!(["facts"]));
    assert_eq!(gamma["minutes"], 25);
    assert_eq!(gamma["dir"], "");
    assert!(gamma["agent"].is_null());
    assert!(gamma["log"].is_null());

    // 丙核对并接手后再换回乙，仍保留 --say 和 message。
    c.aigit(
        &c.repo,
        &["card", "start", id, "--dir", c.repo.to_str().unwrap()],
    );
    c.aigit(&c.repo, &["card", "move", id, "--on", "beta"]);
    sync(&c);
    sync(&b);
    let back = show_card(&b, id);
    assert_eq!(back["state"], "waiting", "{back}");
    assert_eq!(back["order"]["say"], "只改文档", "{back}");
    assert_eq!(back["message"], "aigit-test:repair:case-42", "{back}");
    assert_eq!(back["dir"], "");
    assert!(back["log"].is_null());
}

/// 回归：2026-12-29-card-snapshot-keeps-handoff；答复先让请求方看到，再从双方快照清理停续与换机请求。
#[test]
fn answered_relay_requests_are_cleaned_from_snapshots_after_requester_observes_reply() {
    let (_seed, a, b, c) = trio("cleanup-relay-snapshot");
    let sent = a.aigit(
        &a.repo,
        &[
            "card",
            "new",
            "--goal",
            "清理中继快照",
            "--on",
            "beta",
            "--to",
            "demo",
            "--model",
            "demo",
            "--effort",
            "high",
        ],
    );
    let id = sent["card"]["id"].as_str().unwrap();
    sync(&a);
    sync(&b);
    b.aigit(
        &b.repo,
        &["card", "start", id, "--dir", b.repo.to_str().unwrap()],
    );
    sync(&b);
    sync(&c);

    // 丙发起 stop：丙尚未看到答复前，乙快照保留答复；丙看到后再从丙、乙快照清理。
    let stop_key = c.aigit(&c.repo, &["card", "stop", id])["request"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(snapshot_relay(&c)["requests"].get(&stop_key).is_some());
    sync(&c);
    sync(&b);
    refresh(&b);
    assert_eq!(snapshot_relay(&b)["answers"][&stop_key]["ok"], true);
    sync(&b);
    sync(&c);
    assert_eq!(
        show_card(&c, id)["operations"][&stop_key]["response"]["ok"],
        true
    );
    refresh(&c);
    assert_eq!(snapshot_relay(&c)["requests"], json!({}));
    sync(&c);
    sync(&b);
    refresh(&b);
    assert_eq!(snapshot_relay(&b)["answers"], json!({}));

    c.aigit(&c.repo, &["card", "continue", id, "--say", "继续"]);
    sync_rounds(&[&a, &b, &c], &[2, 1, 0], 3);
    c.aigit(&c.repo, &["card", "move", id, "--on", "gamma"]);
    sync_rounds(&[&a, &b, &c], &[2, 1, 0], 3);
    c.aigit(
        &c.repo,
        &["card", "start", id, "--dir", c.repo.to_str().unwrap()],
    );
    sync_rounds(&[&a, &b, &c], &[0, 2, 1], 3);
    a.aigit(&a.repo, &["card", "drop", id]);
    sync_rounds(&[&a, &b, &c], &[1, 0, 2], 5);

    for repo in [&a, &b, &c] {
        refresh(repo);
        let relay = snapshot_relay(repo);
        assert_eq!(relay["requests"], json!({}), "{relay}");
        assert_eq!(relay["answers"], json!({}), "{relay}");
    }
    let beta_blob: Value =
        serde_json::from_str(&b.git(&b.repo, &["cat-file", "blob", REF])).unwrap();
    let beta_card = beta_blob["cards"]
        .as_array()
        .unwrap()
        .iter()
        .find(|card| card["id"] == id)
        .unwrap();
    assert!(beta_card.get("handoff").is_none(), "{beta_card}");
}

#[path = "relay/recovery.rs"]
mod recovery;

#[test]
fn configured_resume_is_validated_by_the_worker_and_rejects_old_orders() {
    let (_seed, a, b, c) = trio("configured-resume");
    let sent = a.aigit(
        &a.repo,
        &[
            "card",
            "new",
            "--goal",
            "原会话续做",
            "--on",
            "beta",
            "--to",
            "demo",
            "--model",
            "before",
            "--effort",
            "high",
        ],
    );
    let id = sent["card"]["id"].as_str().unwrap();
    sync(&a);
    sync(&b);
    let start = b.aigit(
        &b.repo,
        &["card", "start", id, "--dir", b.repo.to_str().unwrap()],
    );
    let out = b.aigit_raw(
        &b.repo,
        &["card", "launched"],
        &[
            ("AIGIT_CARD_ID", id),
            (
                "AIGIT_CARD_EXECUTION",
                start["card"]["execution"].as_str().unwrap(),
            ),
        ],
        Some(br#"{"protocol":1,"host":"demo","session":"same","confirmed":false}"#),
    );
    assert_eq!(out.code, 0, "{out:?}");
    b.aigit(&b.repo, &["card", "stop", id]);
    sync(&b);
    sync(&a);
    sync(&c);
    b.write_exec(
        b.bin_dir.join("aigit-agent"),
        r#"#!/bin/sh
echo '{"ok":true,"complete":true,"models":[{"model":"after","efforts":["xhigh"]}]}'"#,
    );
    let stale = c.aigit(&c.repo, &["card", "continue", id, "--speed", "fast"]);
    let bad = a.aigit(&a.repo, &["card", "continue", id, "--model", "wrong"]);
    sync_rounds(&[&a, &b], &[0, 1], 2);
    sync(&a);
    assert_eq!(
        show_card(&a, id)["operations"][bad["request"].as_str().unwrap()]["response"]["error"],
        "model"
    );
    assert_eq!(show_card(&b, id)["state"], "paused");
    a.aigit(
        &a.repo,
        &[
            "card", "continue", id, "--model", "after", "--effort", "xhigh", "--speed", "standard",
        ],
    );
    sync_rounds(&[&a, &b], &[0, 1], 2);
    sync_rounds(&[&c, &b], &[0, 1], 2);
    sync(&c);
    assert_eq!(
        show_card(&c, id)["operations"][stale["request"].as_str().unwrap()]["response"]["error"],
        "changed"
    );
    sync(&a);
    for repo in [&a, &b, &c] {
        let card = show_card(repo, id);
        assert_eq!(card["model"], "after", "{card}");
        assert_eq!(card["effort"], "xhigh");
        assert_eq!(card["speed"], "standard");
        assert_eq!(card["agent"], "demo/same");
        assert_eq!(card["state"], "waiting");
        assert_eq!(card["launch"]["confirmed"], false);
    }
}
