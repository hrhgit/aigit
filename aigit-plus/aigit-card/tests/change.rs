mod common;

use aigit_test_kit::TestRepo;
use common::{machines, sync};
use serde_json::{Value, json};
use std::{fs, time::Instant};

fn pair(name: &str) -> (TestRepo, [TestRepo; 2]) {
    let pair = machines(
        "card-change",
        name,
        ["alpha", "beta"],
        &[],
        &["--no-drafts"],
    );
    for repo in &pair.1 {
        repo.config("aigit-card.ready.mock", "v1");
        repo.write_exec(
            repo.bin_dir.join("aigit-mock"),
            "#!/bin/sh\ncat >/dev/null\necho '{\"ok\":true}'\n",
        );
        sync(repo);
    }
    pair
}

fn card(repo: &TestRepo, id: &str) -> Value {
    repo.aigit(&repo.repo, &["card", "show", id])["card"].clone()
}

fn dispatch(repo: &TestRepo, extra: &[&str]) -> String {
    let mut args = vec![
        "card", "new", "--goal", "初稿", "--to", "claude", "--model", "a", "--effort", "low",
        "--on", "beta",
    ];
    args.extend_from_slice(extra);
    repo.aigit(&repo.repo, &args)["card"]["id"]
        .as_str()
        .unwrap()
        .to_owned()
}

fn start(repo: &TestRepo, id: &str) -> Value {
    repo.aigit(
        &repo.repo,
        &["card", "start", id, "--dir", repo.repo.to_str().unwrap()],
    )["card"]
        .clone()
}

fn relay(sender: &TestRepo, worker: &TestRepo) {
    sync(sender);
    sync(worker);
    sync(worker);
    sync(sender);
}

fn request(repo: &TestRepo, args: &[&str]) -> String {
    let answer = repo.aigit(&repo.repo, args);
    assert_eq!(answer["pending"], true, "{answer}");
    assert_eq!(repo.aigit(&repo.repo, args)["request"], answer["request"]);
    answer["request"].as_str().unwrap().to_owned()
}

fn response(repo: &TestRepo, id: &str, key: &str) -> Value {
    let op = card(repo, id)["operations"][key].clone();
    assert_eq!(op["pending"], false, "{op}");
    op["response"].clone()
}

#[test]
fn paused_dispatch_can_be_edited_and_continued_from_the_sender() {
    let (_seed, [a, b]) = pair("paused-at-creation");
    let id = dispatch(&a, &["--paused"]);
    relay(&a, &b);
    assert_eq!(card(&a, &id)["confirmed"], true);
    assert_eq!(card(&b, &id)["state"], "paused");
    let edit = request(&a, &["card", "edit", &id, "--goal", "定稿"]);
    relay(&a, &b);
    assert_eq!(response(&a, &id, &edit)["ok"], true);
    assert_eq!(card(&b, &id)["state"], "paused");
    let resume = request(&a, &["card", "continue", &id]);
    relay(&a, &b);
    assert_eq!(response(&a, &id, &resume)["ok"], true);
    assert_eq!(card(&a, &id)["state"], "waiting");
    assert_eq!(start(&b, &id)["goal"], "定稿");
}

#[test]
fn queued_and_stopped_cards_use_worker_rules_and_keep_dependencies() {
    let (_seed, [a, b]) = pair("queued");
    let id = dispatch(&a, &[]);
    let next = dispatch(&a, &["--after", &id]);
    let stopped = dispatch(&a, &[]);
    let queued = dispatch(&a, &[]);
    relay(&a, &b);
    b.aigit(&b.repo, &["card", "stop", &stopped]);
    sync(&b);
    sync(&a);
    for target in [&id, &stopped] {
        request(&a, &["card", "edit", target, "--goal", "新目标"]);
        relay(&a, &b);
        assert_eq!(card(&b, target)["goal"], "新目标");
        assert_eq!(card(&a, target)["goal"], "新目标");
        let done = request(&a, &["card", "done", target, "--result", "还没做"]);
        relay(&a, &b);
        assert_eq!(response(&a, target, &done)["error"], "queued");
    }
    let edit = request(
        &a,
        &[
            "card", "edit", &id, "--to", "codex", "--model", "m", "--effort", "high", "--on",
            "alpha", "--after", &stopped,
        ],
    );
    relay(&a, &b);
    assert_eq!(response(&a, &id, &edit)["ok"], true);
    let moved = card(&a, &id);
    assert_eq!(moved["id"], id);
    assert_eq!(moved["to"], "codex");
    assert_eq!(moved["model"], "m");
    assert_eq!(moved["effort"], "high");
    assert_eq!(moved["after"], json!([stopped]));
    assert!(moved["on"].is_null(), "{moved}");
    assert_eq!(card(&b, &next)["after"], json!([id]));
    let drop = request(&a, &["card", "drop", &stopped]);
    let queued_drop = request(&a, &["card", "drop", &queued]);
    relay(&a, &b);
    assert_eq!(response(&a, &stopped, &drop)["ok"], true);
    assert_eq!(response(&a, &queued, &queued_drop)["ok"], true);
    assert_eq!(card(&a, &id)["reason"], "blocked");
}

#[test]
fn offline_requests_wait_and_stale_edits_cannot_overwrite_newer_content() {
    let (_seed, [a, b]) = pair("offline");
    let id = dispatch(&a, &[]);
    let other = dispatch(&a, &[]);
    let active = dispatch(&a, &[]);
    relay(&a, &b);
    let started = start(&b, &active);
    sync(&b);
    sync(&a);
    let plain = a.aigit_plain(
        &a.repo,
        &["card", "edit", &id, "--goal", "旧请求"],
        &[],
        None,
    );
    assert_eq!(plain.code, 0, "{plain:?}");
    assert!(
        plain.out.contains("尚未生效") && !plain.out.contains('{'),
        "{plain:?}"
    );
    let stale = request(&a, &["card", "edit", &id, "--goal", "旧请求"]);
    let drop = request(&a, &["card", "drop", &other]);
    let done = request(
        &a,
        &[
            "card",
            "done",
            &active,
            "--result",
            "已核实",
            "--lesson",
            "一次",
        ],
    );
    sync(&a);
    assert_eq!(card(&b, &other)["state"], "waiting");
    assert_eq!(card(&a, &active)["operations"][&done]["pending"], true);
    b.aigit(&b.repo, &["card", "edit", &id, "--goal", "新内容"]);
    sync(&b);
    let before = card(&b, &active);
    assert_eq!(before["result"], "已核实");
    assert_eq!(before["execution_results"].as_array().unwrap().len(), 1);
    assert_eq!(before["dispatch_revision"], started["dispatch_revision"]);
    assert_eq!(card(&b, &id)["goal"], "新内容");
    assert_eq!(card(&b, &other)["reason"], "dropped");
    sync(&b);
    sync(&a);
    assert_eq!(response(&a, &id, &stale)["error"], "changed");
    assert_eq!(response(&a, &active, &done)["ok"], true);
    assert_eq!(response(&a, &other, &drop)["ok"], true);
    assert_eq!(
        card(&b, &active)["execution_results"],
        before["execution_results"]
    );
}

#[test]
fn failed_launch_can_be_reassigned_only_without_changes() {
    let (_seed, [a, b]) = pair("failed");
    let id = dispatch(&a, &[]);
    relay(&a, &b);
    let fail = |reports_rejection: bool| {
        let started = start(&b, &id);
        let flag = if reports_rejection {
            let env = [
                ("AIGIT_CARD_ID", id.as_str()),
                (
                    "AIGIT_CARD_EXECUTION",
                    started["execution"].as_str().unwrap(),
                ),
            ];
            let launch =
                json!({"protocol":1, "host":started["to"], "confirmed":false, "error":"expired"});
            let out = b.aigit_raw(
                &b.repo,
                &["card", "launched"],
                &env,
                Some(launch.to_string().as_bytes()),
            );
            assert_eq!(out.code, 0, "{out:?}");
            "--blocked"
        } else {
            "--error"
        };
        b.aigit(
            &b.repo,
            &[
                "card",
                "end",
                &id,
                "--expect",
                started["dispatch_revision"].as_str().unwrap(),
                flag,
                "登录过期",
            ],
        );
        sync(&b);
        sync(&a);
    };
    fail(true);
    request(
        &a,
        &[
            "card", "edit", &id, "--to", "codex", "--model", "m", "--effort", "high",
        ],
    );
    relay(&a, &b);
    let changed = card(&b, &id);
    assert_eq!(changed["state"], "waiting", "{changed}");
    assert_eq!(changed["dir"], "");
    assert_eq!(changed["to"], "codex");
    fail(false);
    b.write(&b.repo, "work.txt", "保留");
    let key = request(&a, &["card", "edit", &id, "--to", "claude"]);
    relay(&a, &b);
    let refused = response(&a, &id, &key);
    assert_eq!(refused["error"], "started", "{refused}");
    assert!(
        refused["message"]
            .as_str()
            .unwrap()
            .contains("aigit card move")
    );
    assert_eq!(card(&b, &id)["to"], "codex");
}

#[test]
fn ordinary_card_edit_and_drop_are_relayed() {
    let (_seed, [a, b]) = pair("ordinary");
    let created = b.aigit_raw(
        &b.repo,
        &["card", "new", "--goal", "原目标"],
        &[("AIGIT_AGENT", "codex/active")],
        None,
    );
    assert_eq!(created.code, 0, "{created:?}");
    let id = created.json["card"]["id"].as_str().unwrap();
    let waiting = b.aigit_raw(
        &b.repo,
        &["card", "new", "--goal", "等前置的普通卡", "--after", id],
        &[("AIGIT_AGENT", "codex/waiting")],
        None,
    );
    assert_eq!(waiting.code, 0, "{waiting:?}");
    let waiting_id = waiting.json["card"]["id"].as_str().unwrap();
    sync(&b);
    sync(&a);
    request(&a, &["card", "edit", id, "--goal", "改过"]);
    relay(&a, &b);
    assert_eq!(card(&b, id)["goal"], "改过");
    let reassigned = request(
        &a,
        &[
            "card", "edit", waiting_id, "--to", "codex", "--model", "m", "--effort", "high",
        ],
    );
    relay(&a, &b);
    assert_eq!(response(&a, waiting_id, &reassigned)["ok"], true);
    let waiting = card(&b, waiting_id);
    assert_eq!(waiting["state"], "waiting");
    assert_eq!(waiting["dir"], "");
    assert_eq!(waiting["after"], json!([id]));

    request(&a, &["card", "drop", id]);
    relay(&a, &b);
    assert_eq!(card(&b, id)["reason"], "dropped");
    assert!(!a.data_dir().join(format!("card/{id}.json")).exists());
}

#[test]
fn six_remote_changes_share_one_publication() {
    let (_seed, [a, b]) = pair("six");
    let ids: Vec<_> = (0..6).map(|_| dispatch(&a, &[])).collect();
    relay(&a, &b);
    let revision = || {
        fs::read_to_string(a.data_dir().join("card/published-revision"))
            .unwrap()
            .parse::<u64>()
            .unwrap()
    };
    let serial = Instant::now();
    for id in &ids {
        a.aigit(&a.repo, &["card", "edit", id, "--goal", "逐张"]);
    }
    eprintln!("逐张转发六次 edit {:?}", serial.elapsed());
    relay(&a, &b);
    let before = revision();
    let mut args = vec!["card", "edit", &ids[0], "--goal", "同一批"];
    for id in &ids[1..] {
        args.extend(["--also", id]);
    }
    let at = Instant::now();
    let reply = a.aigit(&a.repo, &args);
    let send = at.elapsed();
    assert_eq!(reply["operations"].as_array().unwrap().len(), 6);
    assert_eq!(revision(), before + 1);
    relay(&a, &b);
    eprintln!("六张卡，一次发出 {send:?}，含同步往返 {:?}", at.elapsed());
    for id in ids {
        assert_eq!(card(&b, &id)["goal"], "同一批");
    }
}

#[test]
fn active_edits_reach_the_session_once_and_do_not_invalidate_the_running_attempt() {
    let (_seed, [a, b]) = pair("active");
    let id = dispatch(&a, &["--file", "src/a.rs"]);
    let other = dispatch(&a, &[]);
    relay(&a, &b);
    let started = start(&b, &id);
    let session = json!({"v":1,"id":"start","seq":1,"repo":b.repo,"type":"turn.start","actor":null,"data":{},"session":"claude/worker","dir":b.repo,"at":1000*aigit_plugin_kit::now(),"tags":{"execution":started["execution"]}});
    let opened = b.aigit_raw(
        &b.repo,
        &["card", "agent-event"],
        &[(
            "AIGIT_CARD_EXECUTION",
            started["execution"].as_str().unwrap(),
        )],
        Some(session.to_string().as_bytes()),
    );
    assert_eq!(opened.code, 0, "{opened:?}");
    let log = b.root.join("tell.log");
    b.write_exec(b.bin_dir.join("aigit-agent"),&format!("#!/bin/sh\nif [ \"$1\" = say ]; then echo \"$*\" >> \"{}\"; fi\necho '{{\"ok\":true}}'\n",log.display()));
    sync(&b);
    sync(&a);
    let key = request(
        &a,
        &[
            "card",
            "edit",
            &id,
            "--goal",
            "新目标",
            "--plan",
            "新做法",
            "--bound",
            "新边界",
            "--done-when",
            "新标准",
        ],
    );
    let raw = a.git(&a.repo, &["cat-file", "blob", "refs/aigit/facts/card"]);
    let sent: Value = serde_json::from_str(&raw).unwrap();
    relay(&a, &b);
    let changed = card(&b, &id);
    assert_eq!(changed["dispatch_revision"], started["dispatch_revision"]);
    assert_eq!(changed["goal"], "新目标");
    assert_eq!(changed["bounds"], json!(["新边界"]));
    assert_eq!(response(&a, &id, &key)["ok"], true);
    let text = fs::read_to_string(&log).unwrap();
    for field in [
        "--to claude/worker",
        "src/a.rs",
        "--need act",
        "新目标",
        "新做法",
        "新边界",
        "新标准",
    ] {
        assert!(text.contains(field), "{text}");
    }
    let denied = request(&a, &["card", "edit", &id, "--to", "codex"]);
    relay(&a, &b);
    assert_eq!(response(&a, &id, &denied)["error"], "started");
    let dropped = request(&a, &["card", "drop", &id]);
    relay(&a, &b);
    assert_eq!(response(&a, &id, &dropped)["ok"], true);
    assert_eq!(card(&b, &id)["reason"], "dropped");
    sync(&a);
    sync(&b);
    let machine = a.aigit(&a.repo, &["status"])["machine"]
        .as_str()
        .unwrap()
        .to_owned();
    let path = b.data_dir().join(format!("card/received/{machine}.json"));
    let mut current: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    current["relay"]["requests"][&key] = sent["relay"]["requests"][&key].clone();
    current["revision"] = json!(current["revision"].as_u64().unwrap() + 1);
    let blob = b.root.join("replay");
    fs::write(&blob, current.to_string()).unwrap();
    let oid = b.git(&b.repo, &["hash-object", "-w", blob.to_str().unwrap()]);
    let input = json!({"protocol":1,"op":"receive","machine":b.aigit(&b.repo,&["status"])["machine"],"sources":{(machine):oid}});
    let replay = b.aigit_raw(
        &b.repo,
        &["card", "multi-facts"],
        &[],
        Some(input.to_string().as_bytes()),
    );
    assert_eq!(replay.code, 0, "{replay:?}");
    let snapshot: Value =
        serde_json::from_str(&b.git(&b.repo, &["cat-file", "blob", "refs/aigit/facts/card"]))
            .unwrap();
    assert_eq!(snapshot["relay"]["answers"][&key]["ok"], true);
    assert_eq!(fs::read_to_string(log).unwrap(), text);
    assert_eq!(card(&b, &id)["reason"], "dropped");
    assert_eq!(card(&b, &other)["state"], "waiting");
}

#[test]
fn a_landed_part_on_another_machine_releases_the_card_waiting_here() {
    let (_seed, [a, b]) = pair("parts");
    let id = dispatch(&a, &["--part", "接口=先交这个", "--part", "网页"]);
    let next = |name: &str, agent: &str| {
        let after = format!("{id}:{name}");
        let out = a.aigit_raw(
            &a.repo,
            &["card", "new", "--goal", "等模块", "--after", &after],
            &[("AIGIT_AGENT", agent)],
            None,
        );
        assert_eq!(out.code, 0, "{out:?}");
        out.json["card"]["id"].as_str().unwrap().to_owned()
    };
    let (first, second) = (next("接口", "codex/one"), next("网页", "codex/two"));
    relay(&a, &b);
    let run = start(&b, &id);
    assert_eq!(
        run["parts"][0],
        json!({"name":"接口","what":"先交这个","state":"open","waited_by":[first]})
    );
    let away = a.aigit_raw(&a.repo, &["card", "done", &id, "--part", "接口"], &[], None);
    assert_eq!(away.json["error"], "remote", "{away:?}");
    b.write(&b.repo, "api.txt", "v1");
    let marked = b.aigit(&b.repo, &["card", "done", &id, "--part", "接口"]);
    assert_eq!(marked["land"]["ok"], true, "{marked}");
    relay(&b, &a);
    sync(&a);
    let here = card(&a, &id);
    assert_eq!(here["state"], "active", "{here}");
    assert_eq!(here["parts"][0]["state"], "ready", "{here}");
    assert_eq!(here["parts"][1]["state"], "open", "{here}");
    assert_eq!(here["parts"][1]["waited_by"], json!([second]));
    assert_eq!(card(&a, &first)["state"], "active");
    assert_eq!(card(&a, &second)["state"], "waiting");
}

/// 回归：2026-12-30-card-own-stop-reported-back。
#[test]
fn stopping_your_own_remote_card_is_not_reported_back() {
    let (_seed, [a, b]) = pair("own-stop");
    let send = || {
        let out = a.aigit_raw(
            &a.repo,
            &[
                "card",
                "new",
                "--goal",
                "先备好",
                "--to",
                "claude",
                "--model",
                "a",
                "--effort",
                "low",
                "--on",
                "beta",
            ],
            &[("AIGIT_AGENT", "codex/sender")],
            None,
        );
        assert_eq!(out.code, 0, "{out:?}");
        out.json["card"]["id"].as_str().unwrap().to_owned()
    };
    let (own, other) = (send(), send());
    relay(&a, &b);
    for (id, agent) in [(&own, "codex/sender"), (&other, "codex/someone")] {
        let out = a.aigit_raw(
            &a.repo,
            &["card", "stop", id],
            &[("AIGIT_AGENT", agent)],
            None,
        );
        assert_eq!(out.code, 0, "{out:?}");
    }
    relay(&a, &b);
    sync(&a);
    for (id, pending) in [(&own, false), (&other, true)] {
        let shown = card(&a, id);
        assert_eq!(shown["reason"], "stopped", "{shown}");
        assert_eq!(shown["report_pending"], pending, "{shown}");
    }
    // The sender has ended: the result is still left for it.
    let sender = card(&a, &other)["by"].as_str().unwrap().to_owned();
    let ended = json!({"ok":true,"messages":[]});
    let log = a.root.join("tell.log");
    a.write_exec(
        a.bin_dir.join("aigit-agent"),
        &format!(
            "#!/bin/sh\nif [ \"$1\" = say ]; then echo \"$*\" >> \"{}\"; fi\necho '{ended}'\n",
            log.display()
        ),
    );
    sync(&a);
    a.aigit(&a.repo, &["card", "_tick"]);
    let told = fs::read_to_string(&log).unwrap();
    assert!(
        told.contains(&format!("--key card-{other} --to {sender}"))
            && told.contains("--need act")
            && !told.contains(&own),
        "{told}"
    );
    assert_eq!(card(&a, &other)["report_pending"], false);
}
