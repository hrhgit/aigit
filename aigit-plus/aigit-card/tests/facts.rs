use aigit_plugin_kit::{
    now,
    testing::{RunOut, TestRepo, build_bin, copy_bin},
};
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
    let mut repo = TestRepo::from_seed("card", name, BIN, &seed.repo);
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

fn new(repo: &TestRepo, goal: &str) -> Value {
    let out = repo.aigit_raw(
        &repo.repo,
        &["card", "new", "--goal", goal, "--file", "src/a.rs"],
        &[("AIGIT_AGENT", "codex/s")],
        None,
    );
    assert_eq!(out.code, 0, "{out:?}");
    out.json
}

fn sync(repo: &TestRepo) {
    repo.aigit(&repo.repo, &["multi", "run", "--once"]);
}

fn list(repo: &TestRepo) -> Value {
    repo.aigit(&repo.repo, &["card", "ls", "--all"])["cards"].clone()
}

#[test]
fn two_machines_exchange_only_their_own_cards_and_forget() {
    let seed = TestRepo::new("card", "seed", BIN);
    seed.git(&seed.repo, &["commit", "--allow-empty", "-qm", "init"]);
    let remote = seed.root.join("remote.git");
    let path = remote.to_str().unwrap();
    seed.git(&seed.repo, &["init", "-q", "--bare", "-b", "main", path]);
    seed.git(&seed.repo, &["push", "-q", path, "main"]);
    let a = machine(&seed, &remote, "alpha");
    let b = machine(&seed, &remote, "beta");
    let aid = a.aigit(&a.repo, &["status"])["machine"].clone();
    let bid = b.aigit(&b.repo, &["status"])["machine"].clone();
    let card = new(&a, "甲");
    let id = card["card"]["id"].as_str().unwrap();
    sync(&a);
    sync(&b);
    assert_eq!(list(&b)[0]["machine"], aid);
    let other = new(&b, "乙");
    assert_eq!(other["related"][0]["machine"], aid);
    sync(&b);
    sync(&a);
    assert!(
        list(&a)
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["machine"] == bid)
    );
    assert_eq!(list(&a).as_array().unwrap().len(), 2);
    let before = b.git(&b.repo, &["rev-parse", REF]);
    let result = b.aigit_raw(&b.repo, &["card", "done", id, "--result", "错"], &[], None);
    assert_eq!(result.json["error"], "remote", "{result:?}");
    assert_eq!(b.git(&b.repo, &["rev-parse", REF]), before);
    a.aigit(&a.repo, &["card", "done", id, "--result", "完成"]);
    sync(&a);
    sync(&b);
    assert_eq!(
        b.aigit(&b.repo, &["card", "show", id])["card"]["result"],
        "完成"
    );
    b.aigit(&b.repo, &["multi", "forget", "alpha"]);
    sync(&b);
    assert_eq!(list(&b).as_array().unwrap().len(), 1);
    assert!(list(&b)[0]["machine"].is_null());
}

fn solo() -> TestRepo {
    let mut repo = TestRepo::new("card", "facts", BIN);
    repo.git(&repo.repo, &["commit", "--allow-empty", "-qm", "init"]);
    install(&mut repo);
    repo
}

fn call(repo: &TestRepo, command: &str, request: Value) -> RunOut {
    repo.aigit_raw(
        &repo.repo,
        &["card", command],
        &[],
        Some(request.to_string().as_bytes()),
    )
}

fn blob(repo: &TestRepo, body: &str) -> String {
    repo.write(&repo.root, "blob", body);
    repo.git(
        &repo.repo,
        &[
            "hash-object",
            "-w",
            repo.root.join("blob").to_str().unwrap(),
        ],
    )
}

#[test]
fn synced_change_without_a_path_leaves_local_and_queued_cards_alone() {
    let repo = solo();
    let local = new(&repo, "本机任务");
    let queued = repo.aigit(
        &repo.repo,
        &[
            "card",
            "follow-up",
            "--agent",
            "codex",
            "--key",
            "peer:1",
            "--text",
            "排队任务",
        ],
    );
    let id = queued["card"].as_str().unwrap();

    // 模拟接收端记下另一台机器的无目录改动。
    let change = "98f021d6";
    repo.write(&repo.repo, "settings", "shared");
    repo.git(&repo.repo, &["add", "settings"]);
    let tree = repo.git(&repo.repo, &["write-tree"]);
    let message = format!("设置\n\nAigit-Change: {change}");
    let commit = repo.git(
        &repo.repo,
        &["commit-tree", &tree, "-p", "HEAD", "-m", &message],
    );
    let request = json!({
        "protocol": 2, "op": "publish", "change": change, "commit": commit,
        "dir": {"machine": "a".repeat(32)}
    });
    let published = repo.aigit_raw(
        &repo.repo,
        &["request"],
        &[],
        Some(request.to_string().as_bytes()),
    );
    assert_eq!(published.json["added"], true, "{published:?}");

    let list = repo.aigit(&repo.repo, &["card", "ls"]);
    let cards = list["cards"].as_array().unwrap();
    assert_eq!(cards.len(), 2);
    assert!(cards.contains(&local["card"]));
    let shown = repo.aigit(&repo.repo, &["card", "show", id]);
    let card = &shown["card"];
    assert!(cards.contains(card));
    assert_eq!(
        card["execution_machine"],
        repo.aigit(&repo.repo, &["status"])["machine"]
    );
    assert_eq!(card["dir"], "");
    assert_eq!(card["pending"], json!([]));
    assert_eq!(card["actual"], json!([]));

    let refresh = call(
        &repo,
        "multi-facts",
        json!({"protocol":1,"op":"refresh","machine":"local"}),
    );
    assert_eq!(refresh.code, 0, "{refresh:?}");
    assert_eq!(refresh.json["result"]["count"], 2);
}

#[test]
fn incompatible_card_source_does_not_abort_the_round_and_recovers_on_replacement() {
    let seed = TestRepo::new("card", "old-source", BIN);
    seed.git(&seed.repo, &["commit", "--allow-empty", "-qm", "init"]);
    let remote = seed.root.join("remote.git");
    let path = remote.to_str().unwrap();
    seed.git(&seed.repo, &["init", "-q", "--bare", "-b", "main", path]);
    seed.git(&seed.repo, &["push", "-q", path, "main"]);
    let a = machine(&seed, &remote, "alpha");
    let b = machine(&seed, &remote, "beta");
    let aid = a.aigit(&a.repo, &["status"])["machine"].clone();
    let old = blob(&a, r#"{"format":1,"cards":[]}"#);
    a.git(
        &a.repo,
        &["config", "--unset-all", "aigit-multi.factRefresh.card"],
    );
    a.git(&a.repo, &["update-ref", REF, &old]);
    sync(&a);
    let round = b.aigit(&b.repo, &["multi", "run", "--once"]);
    assert_eq!(round["peer_errors"][0]["machine"], aid, "{round}");
    let status = b.aigit(&b.repo, &["multi", "status"]);
    assert_eq!(status["last_round"]["ok"], true);
    assert!(
        status["alarms"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["kind"] == "peer_error")
    );
    assert_eq!(list(&b), json!([]));
    new(&a, "新版");
    sync(&a);
    sync(&b);
    let status = b.aigit(&b.repo, &["multi", "status"]);
    assert_eq!(status["last_round"]["peer_errors"], json!([]));
    assert_eq!(list(&b)[0]["machine"], aid);
}

#[test]
fn unchanged_refresh_and_bad_sources_keep_previous_snapshot() {
    let repo = solo();
    new(&repo, "甲");
    let oid = repo.git(&repo.repo, &["rev-parse", REF]);
    let refresh = call(
        &repo,
        "multi-facts",
        json!({"protocol":1,"op":"refresh","machine":"local"}),
    );
    assert_eq!(refresh.json["result"]["changed"], false, "{refresh:?}");
    assert_eq!(repo.git(&repo.repo, &["rev-parse", REF]), oid);
    let a = "a".repeat(32);
    let b = "b".repeat(32);
    let c = "c".repeat(32);
    let receive = |sources| {
        call(
            &repo,
            "multi-facts",
            json!({"protocol":1,"op":"receive","sources":sources}),
        )
    };
    assert_eq!(receive(json!({(&a):oid})).code, 0);
    let bad = receive(
        json!({(&a):blob(&repo,"{"),(&b):blob(&repo,r#"{"format":1,"cards":[]}"#),(&c):oid}),
    );
    assert_eq!(bad.code, 0, "{bad:?}");
    let errors = bad.json["result"]["peer_errors"].as_array().unwrap();
    assert_eq!(errors.len(), 2);
    assert_eq!(errors[0]["machine"], a);
    assert_eq!(errors[1]["machine"], b);
    assert_eq!(errors[1]["error"], "format");
    let rows = list(&repo);
    assert_eq!(rows.as_array().unwrap().len(), 3);
    assert!(
        rows.as_array()
            .unwrap()
            .iter()
            .any(|row| row["machine"] == a)
    );
    assert!(
        rows.as_array()
            .unwrap()
            .iter()
            .any(|row| row["machine"] == c)
    );
}

#[test]
fn opening_and_new_use_fresh_remote_cards_even_for_same_session() {
    let repo = solo();
    new(&repo, "本机");
    let now = now();
    let mut card = list(&repo)[0].clone();
    let mut rows = vec![];
    for i in 0..5 {
        card["id"] = json!(format!("{i:08x}"));
        card["start"] = json!(now - 10);
        card["last"] = json!(if i == 0 { now - 86401 } else { now - 10 });
        rows.push(card.clone());
    }
    let machine = "a".repeat(32);
    let oid = blob(
        &repo,
        &json!({"format":2,"revision":1,"cards":rows}).to_string(),
    );
    assert_eq!(
        call(
            &repo,
            "multi-facts",
            json!({"protocol":1,"op":"receive","sources":{(&machine):oid}})
        )
        .code,
        0
    );
    let reply = new(&repo, "新任务");
    assert_eq!(reply["related"].as_array().unwrap().len(), 3);
    assert_eq!(reply["more"], 1);
    assert_eq!(list(&repo).as_array().unwrap().len(), 7);
    let turns = json!({"ok":true,"turns":[{"agent":"codex","session":"s","dir":repo.repo,"start":now-20,"end":now-15,"state":"done"}]});
    repo.write_exec(
        repo.bin_dir.join("aigit-agent"),
        &format!("#!/bin/sh\necho '{turns}'\n"),
    );
    let out = call(
        &repo,
        "agent-turn-start",
        json!({"protocol":1,"agent":"codex","session":"s","dir":repo.repo,"start":now+1}),
    );
    let text = out.json["text"].as_str().unwrap();
    assert_eq!(text.matches("aaaaaaaa").count(), 1, "{out:?}");
    assert!(!text.contains("00000000"));
    assert!(
        fs::read_dir(repo.data_dir().join("card/received"))
            .unwrap()
            .next()
            .is_some()
    );
}

#[test]
fn refresh_bounds_actual_paths_and_text_without_losing_local_content() {
    let repo = solo();
    let work = repo.connect("work");
    let goal = "字".repeat(1001);
    let result = repo.aigit_raw(
        &work,
        &["card", "new", "--goal", &goal],
        &[("AIGIT_AGENT", "codex/s")],
        None,
    );
    assert_eq!(result.code, 0, "{result:?}");
    for i in 0..101 {
        repo.write(&work, &format!("src/{i}"), "a");
    }
    let result = repo.aigit_raw(&work, &["publish"], &[("AIGIT_AGENT", "codex/s")], None);
    assert_eq!(result.code, 0, "{result:?}");
    let result = call(
        &repo,
        "multi-facts",
        json!({"protocol":1,"op":"refresh","machine":"local"}),
    );
    assert_eq!(result.code, 0, "{result:?}");
    let data: Value =
        serde_json::from_str(&repo.git(&repo.repo, &["cat-file", "blob", REF])).unwrap();
    let card = &data["cards"][0];
    assert_eq!(card["actual_total"], 101);
    assert_eq!(card["actual"].as_array().unwrap().len(), 100);
    assert_eq!(card["goal"].as_str().unwrap().chars().count(), 1000);
    assert!(card.get("requests").is_none());
    assert_eq!(list(&repo)[0]["goal"], goal);
}

#[test]
fn a_card_for_another_machine_is_taken_there_and_followed_here() {
    let seed = TestRepo::new("card", "seed-on", BIN);
    seed.git(&seed.repo, &["commit", "--allow-empty", "-qm", "init"]);
    let remote = seed.root.join("remote.git");
    let path = remote.to_str().unwrap();
    seed.git(&seed.repo, &["init", "-q", "--bare", "-b", "main", path]);
    seed.git(&seed.repo, &["push", "-q", path, "main"]);
    let a = machine(&seed, &remote, "alpha");
    let b = machine(&seed, &remote, "beta");
    sync(&b);
    sync(&a);
    let goal = "长".repeat(1500);
    let send = |on: &str| {
        let args = [
            "card", "new", "--goal", &goal, "--to", "codex", "--model", "m", "--effort", "high",
            "--on", on,
        ];
        a.aigit_raw(&a.repo, &args, &[], None)
    };
    assert_eq!(send("gamma").json["error"], "machine");
    #[cfg(unix)]
    {
        let check = |dispatch: bool, effort: &str| {
            let reply = json!({"ok":true,"dispatch":dispatch,"complete":true,"models":[{"model":"m","efforts":[effort]}]});
            a.write_exec(a.bin_dir.join("aigit-agent"),&format!("#!/bin/sh\ncase \" $* \" in *' models codex '*' --on '*) echo '{reply}';; *) echo '{{\"ok\":false}}';; esac\n"));
        };
        check(false, "high");
        assert_eq!(send("beta").json["error"], "no_dispatcher");
        check(true, "medium");
        assert_eq!(send("beta").json["error"], "effort");
        check(true, "high");
    }
    let sent = send("beta");
    assert_eq!(sent.code, 0, "{sent:?}");
    let id = sent.json["card"]["id"].as_str().unwrap();
    sync(&a);
    sync(&b);
    sync(&b);
    let taken = list(&b)
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| c["machine"].is_null())
        .cloned()
        .collect::<Vec<_>>();
    assert_eq!(taken.len(), 1, "{taken:?}");
    let there = &taken[0];
    assert_eq!(there["id"], id);
    assert_eq!(list(&b).as_array().unwrap().len(), 1);
    assert_eq!(there["state"], "waiting");
    assert_eq!(there["goal"], goal);
    assert!(there["on"].is_null());

    let there = there["id"].as_str().unwrap();
    let dir = b.repo.to_str().unwrap();
    b.aigit(&b.repo, &["card", "start", there, "--dir", dir]);
    let again = b.aigit_raw(&b.repo, &["card", "start", there, "--dir", dir], &[], None);
    assert_eq!(again.json["error"], "not_queued", "{again:?}");
    let state = || a.aigit(&a.repo, &["card", "show", id])["card"].clone();
    sync(&b);
    sync(&a);
    assert_eq!(state()["state"], "active");
    assert_eq!(state()["dir"], dir);
    assert_eq!(state()["worker_id"], id);
    assert_eq!(list(&a).as_array().unwrap().len(), 1);
    assert_eq!(
        a.aigit(&a.repo, &["card", "status", "--all-machines"])["sent"][0]["worker_id"],
        id
    );
    // 发卡的这边叫停、叫继续，那边照办。
    let relay = |args: &[&str]| {
        a.aigit(&a.repo, &[&["card"][..], args].concat());
        sync(&a);
        sync(&b);
        // 接单方刚刚执行指令，主动走一次定时刷新才会把确认发回去。
        let refresh = call(&b, "multi-facts", json!({"protocol":1,"op":"refresh"}));
        assert_eq!(refresh.code, 0, "{refresh:?}");
        sync(&b);
        sync(&a);
        (
            state(),
            b.aigit(&b.repo, &["card", "show", there])["card"].clone(),
        )
    };
    let (here, over) = relay(&["stop", id]);
    assert_eq!(here["order"], over["order"], "{over}");
    assert_eq!(
        (&over["state"], &over["order"]["stopped"]),
        (&json!("paused"), &json!(true))
    );
    assert_eq!(over["reason"], "stopped");
    assert_eq!(here["confirmed"], true);
    let (here, over) = relay(&["continue", id, "--say", "换个做法"]);
    assert_eq!(over["order"]["say"], "换个做法", "{over}");
    assert_eq!(
        (&here["state"], &here["order"]["stopped"]),
        (&json!("waiting"), &json!(false))
    );
    assert_eq!(over["state"], "waiting");
    let resumed = b.aigit(&b.repo, &["card", "start", there, "--dir", dir]);
    assert_eq!(resumed["card"]["start"], over["start"]);
    b.aigit(&b.repo, &["card", "stop", there, "--blocked", "需要确认"]);
    sync(&b);
    sync(&a);
    assert_eq!(state()["reason"], "blocked");
    assert_eq!(state()["result"], "需要确认");
    relay(&["continue", id]);
    b.aigit(&b.repo, &["card", "start", there, "--dir", dir]);
    let before = b.aigit(&b.repo, &["card", "show", there]);
    let old = before["card"]["dispatch_revision"].as_str().unwrap();
    let retry = b.aigit(&b.repo, &["card", "retry", there, "--expect", old]);
    assert_eq!(retry["card"]["state"], "waiting");
    assert_eq!(retry["card"]["dir"], over["dir"]);
    let restarted = b.aigit(&b.repo, &["card", "start", there, "--dir", dir]);
    assert_eq!(restarted["card"]["state"], "active");
    assert_eq!(restarted["card"]["order"], before["card"]["order"]);
    let expect = restarted["card"]["dispatch_revision"].as_str().unwrap();
    assert_ne!(old, expect);
    for action in ["end", "retry"] {
        let late = b.aigit_raw(
            &b.repo,
            &["card", action, there, "--expect", old],
            &[],
            None,
        );
        assert_eq!(late.json["error"], "changed", "{late:?}");
    }
    let late = b.aigit_raw(
        &b.repo,
        &["card", "done", there, "--result", "过期的结果"],
        &[(
            "AIGIT_CARD_EXECUTION",
            before["card"]["execution"].as_str().unwrap(),
        )],
        None,
    );
    assert_eq!(late.json["error"], "changed", "{late:?}");

    // 写了结果还不算完，派工插件看到改动落了地才收场。
    let execution = restarted["card"]["execution"].as_str().unwrap();
    let wrote = b.aigit_raw(
        &b.repo,
        &["card", "done", there, "--result", "那边做完"],
        &[
            ("AIGIT_CARD_EXECUTION", execution),
            ("AIGIT_AGENT", "codex/current"),
        ],
        None,
    );
    assert_eq!(wrote.json["card"]["state"], "active", "{wrote:?}");
    let wrong_session = b.aigit_raw(
        &b.repo,
        &["card", "done", there, "--result", "另一个会话"],
        &[
            ("AIGIT_CARD_EXECUTION", execution),
            ("AIGIT_AGENT", "codex/previous"),
        ],
        None,
    );
    assert_eq!(wrong_session.json["error"], "changed", "{wrong_session:?}");
    b.aigit(&b.repo, &["card", "end", there, "--expect", expect]);
    let late = b.aigit_raw(
        &b.repo,
        &["card", "end", there, "--expect", expect, "--error", "迟到"],
        &[],
        None,
    );
    assert_eq!(late.json["error"], "changed", "{late:?}");
    sync(&b);
    sync(&a);
    assert_eq!(state()["state"], "closed");
    assert_eq!(state()["reason"], "done");
    assert_eq!(state()["result"], "那边做完");

    // 还排着就放弃的，那边也不再做。
    let sent = send("beta");
    let id = sent.json["card"]["id"].as_str().unwrap();
    sync(&a);
    sync(&b);
    a.aigit(&a.repo, &["card", "drop", id]);
    sync(&a);
    sync(&b);
    let rows = list(&b);
    let taken = rows.as_array().unwrap().iter().find(|c| c["id"] == id);
    assert_eq!(taken.unwrap()["state"], "closed", "{rows}");
    assert_eq!(taken.unwrap()["reason"], "dropped");
}

#[test]
fn old_received_snapshot_is_kept_on_replace_and_forget() {
    let repo = solo();
    new(&repo, "甲");
    let oid = repo.git(&repo.repo, &["rev-parse", REF]);
    let machine = "a".repeat(32);
    let received = repo.data_dir().join("card/received");
    fs::create_dir_all(&received).unwrap();
    let path = received.join(format!("{machine}.json"));
    let old = br#"{"format":1,"cards":[]}"#;
    fs::write(&path, old).unwrap();
    for sources in [json!({(&machine):oid}), json!({})] {
        let answer = call(
            &repo,
            "multi-facts",
            json!({"protocol":1,"op":"receive","sources":sources}),
        );
        assert_eq!(answer.code, 0, "{answer:?}");
        let error = &answer.json["result"]["peer_errors"][0];
        assert_eq!(error["machine"], machine);
        assert_eq!(error["error"], "format");
        assert_eq!(fs::read(&path).unwrap(), old);
    }
}

#[test]
fn publishing_keeps_all_open_cards_and_dependency_results() {
    let repo = solo();
    let mut card = new(&repo, "one")["card"].clone();
    let root = repo.data_dir().join("card");
    card["state"] = json!("waiting");
    card["to"] = json!("demo");
    card["on"] = json!("b".repeat(32));
    card["after"] = json!(["aaaa1234"]);
    for i in 1..=205 {
        card["id"] = json!(format!("{i:08x}"));
        fs::write(root.join(format!("{i:08x}.json")), card.to_string()).unwrap();
    }
    card["id"] = json!("aaaa1234");
    card["start"] = json!(1);
    card["agent"] = Value::Null;
    card["dir"] = json!("");
    card["on"] = Value::Null;
    card["to"] = Value::Null;
    card["state"] = json!("closed");
    card["reason"] = json!("done");
    fs::write(root.join("aaaa1234.json"), card.to_string()).unwrap();
    let out = call(&repo, "multi-facts", json!({"protocol":1,"op":"refresh"}));
    assert_eq!(out.json["result"]["count"], 207, "{out:?}");
}

#[test]
fn a_third_machine_reads_logs_pauses_resumes_and_takes_over_a_card() {
    let seed = TestRepo::new("card", "relay", BIN);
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
    let sent = a.aigit(
        &a.repo,
        &[
            "card",
            "new",
            "--goal",
            "跨机器交接",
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
    let log = b.root.join("work.log");
    fs::write(&log, "收到命令").unwrap();
    let claim = |repo: &TestRepo| {
        repo.aigit(
            &repo.repo,
            &[
                "card",
                "start",
                id,
                "--dir",
                repo.repo.to_str().unwrap(),
                "--log",
                log.to_str().unwrap(),
            ],
        )
    };
    claim(&b);
    sync(&b);
    sync(&c);
    let read = || c.aigit(&c.repo, &["card", "show", id, "--full", "--log"])["card"].clone();
    assert_eq!(read()["details_pending"], true);
    let relay = || {
        sync(&c);
        sync(&b);
        let refresh = call(&b, "multi-facts", json!({"op":"refresh","protocol":1}));
        assert_eq!(refresh.code, 0, "{refresh:?}");
        sync(&b);
        sync(&c);
    };
    relay();
    assert_eq!(read()["log_text"], "收到命令");
    c.aigit(&c.repo, &["card", "stop", id]);
    relay();
    let state = || b.aigit(&b.repo, &["card", "show", id])["card"].clone();
    assert_eq!(state()["reason"], "stopped");
    c.aigit(&c.repo, &["card", "continue", id, "--say", "继续交接"]);
    relay();
    assert_eq!(state()["state"], "waiting");
    claim(&b);
    b.write(&b.repo, "draft.txt", "尚未落地");
    c.aigit(&c.repo, &["card", "move", id, "--on", "gamma"]);
    relay();
    assert!(state()["on"].is_string());
    assert_eq!(list(&c).as_array().unwrap().len(), 1);
    claim(&c);
    assert_eq!(
        fs::read_to_string(c.repo.join("draft.txt")).unwrap(),
        "尚未落地"
    );
    assert_eq!(
        fs::read_to_string(b.repo.join("draft.txt")).unwrap(),
        "尚未落地"
    );
    assert_eq!(
        b.aigit_raw(
            &b.repo,
            &["card", "start", id, "--dir", b.repo.to_str().unwrap()],
            &[],
            None
        )
        .json["error"],
        "not_queued"
    );
    sync(&c);
    sync(&a);
    assert_eq!(
        a.aigit(&a.repo, &["card", "show", id])["card"]["state"],
        "active"
    );
}

#[test]
fn cross_machine_prerequisite_waits_for_trunk_landing_and_blocks_on_revert() {
    let seed = TestRepo::new("card", "seed-after-live", BIN);
    seed.git(&seed.repo, &["commit", "--allow-empty", "-qm", "init"]);
    let remote = seed.root.join("remote.git");
    let path = remote.to_str().unwrap();
    seed.git(&seed.repo, &["init", "-q", "--bare", "-b", "main", path]);
    seed.git(&seed.repo, &["push", "-q", path, "main"]);
    let a = machine(&seed, &remote, "alpha");
    let b = machine(&seed, &remote, "beta");
    let aid = a.aigit(&a.repo, &["status"])["machine"]
        .as_str()
        .unwrap()
        .to_owned();
    let bid = b.aigit(&b.repo, &["status"])["machine"]
        .as_str()
        .unwrap()
        .to_owned();

    // 甲的前置卡落地并完成。
    let prev = new(&a, "新增接口");
    let pid = prev["card"]["id"].as_str().unwrap().to_owned();
    a.write(&a.repo, "api.txt", "v1");
    let landed = a.aigit_raw(
        &a.repo,
        &["land", "-m", "add api"],
        &[("AIGIT_AGENT", "codex/s")],
        None,
    );
    assert_eq!(landed.code, 0, "{landed:?}");
    let m1 = a.main_commit();
    a.aigit_raw(
        &a.repo,
        &["card", "done", &pid, "--result", "api 已落地"],
        &[("AIGIT_AGENT", "codex/s")],
        None,
    );

    // 任务卡状态先同步到乙，但主干提交尚未到达乙。
    let fact_blob = a.git(&a.repo, &["cat-file", "blob", REF]);
    let oid = blob(&b, &fact_blob);
    let received = call(
        &b,
        "multi-facts",
        json!({"protocol":1,"op":"receive","machine":bid,"sources":{(&aid):oid}}),
    );
    assert_eq!(received.code, 0, "{received:?}");
    let remote_prev = b.aigit(&b.repo, &["card", "show", &pid])["card"].clone();
    assert_eq!(remote_prev["state"], "closed");
    assert_eq!(remote_prev["reason"], "done");
    assert_eq!(remote_prev["live_landings"], json!([m1]));

    // 乙建两张等它的卡（一张派工卡、一张手写卡）：主干未到前都不能放行。
    b.config("aigit-card.ready.noop", "v1");
    let dispatched = b.aigit(
        &b.repo,
        &[
            "card",
            "new",
            "--goal",
            "使用接口",
            "--to",
            "demo",
            "--model",
            "m",
            "--effort",
            "high",
            "--after",
            &pid,
        ],
    );
    let did = dispatched["card"]["id"].as_str().unwrap().to_owned();
    assert_eq!(dispatched["card"]["state"], "waiting", "{dispatched}");
    assert_eq!(dispatched["card"]["waiting_for"], json!([pid]));
    let early_start = b.aigit_raw(
        &b.repo,
        &["card", "start", &did, "--dir", b.repo.to_str().unwrap()],
        &[],
        None,
    );
    assert_eq!(early_start.json["error"], "not_queued", "{early_start:?}");

    let manual = b.aigit_raw(
        &b.repo,
        &["card", "new", "--goal", "手写后续", "--after", &pid],
        &[("AIGIT_AGENT", "codex/b")],
        None,
    );
    let mid = manual.json["card"]["id"].as_str().unwrap().to_owned();
    assert_eq!(manual.json["card"]["state"], "waiting", "{manual:?}");
    assert_eq!(manual.json["card"]["waiting_for"], json!([pid]));

    // 主干同步到乙后，两张后续卡都能放行且主干上确有 api.txt。
    sync(&a);
    sync(&b);
    assert_eq!(b.on_main("api.txt"), "v1");
    assert_eq!(
        b.aigit(&b.repo, &["card", "show", &mid])["card"]["state"],
        "active"
    );
    let ready = b.aigit(&b.repo, &["card", "show", &did])["card"].clone();
    assert_eq!(ready["waiting_for"], json!([]), "{ready}");
    let started = b.aigit(
        &b.repo,
        &["card", "start", &did, "--dir", b.repo.to_str().unwrap()],
    );
    assert_eq!(started["card"]["state"], "active", "{started}");

    // 若前置卡的落地随后在甲被撤回并同步到乙，乙新发的后续卡应转为 paused/blocked 并说明原因。
    a.aigit(&a.repo, &["revert", &m1]);
    sync(&a);
    sync(&b);
    let blocked = b.aigit(
        &b.repo,
        &[
            "card",
            "new",
            "--goal",
            "撤回后后续",
            "--to",
            "demo",
            "--model",
            "m",
            "--effort",
            "high",
            "--after",
            &pid,
        ],
    );
    assert_eq!(blocked["card"]["state"], "paused", "{blocked}");
    assert_eq!(blocked["card"]["reason"], "blocked");
    let why = blocked["card"]["result"].as_str().unwrap();
    assert!(why.contains(&pid) && why.contains("撤回"), "{blocked}");
}
