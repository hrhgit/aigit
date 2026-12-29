use super::*;

fn start_on_beta(a: &TestRepo, b: &TestRepo, c: &TestRepo) -> String {
    let sent = a.aigit(
        &a.repo,
        &[
            "card",
            "new",
            "--goal",
            "换机恢复",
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
    let id = sent["card"]["id"].as_str().unwrap().to_owned();
    sync(a);
    sync(b);
    b.aigit(
        &b.repo,
        &["card", "start", &id, "--dir", b.repo.to_str().unwrap()],
    );
    sync(b);
    sync(c);
    id
}

fn hold_dispatch(repo: &TestRepo, id: &str) -> aigit_plugin_kit::fsutil::FileLock {
    let dir = repo.data_dir().join("dispatch");
    fs::create_dir_all(&dir).unwrap();
    aigit_plugin_kit::fsutil::lock_exclusive(&dir.join(format!("{id}.lock"))).unwrap()
}

#[test]
fn newer_stop_cancels_move_while_original_process_exits() {
    let (_seed, a, b, c) = trio("stop-during-move");
    let id = start_on_beta(&a, &b, &c);
    let held = hold_dispatch(&b, &id);
    let moving = c.aigit(&c.repo, &["card", "move", &id, "--on", "gamma"]);
    let key = moving["request"].as_str().unwrap();
    sync(&c);
    sync(&b);
    sync(&b);
    sync(&a);
    let stop = a.aigit(&a.repo, &["card", "stop", &id]);
    sync(&a);
    sync(&b);
    assert_eq!(
        snapshot_relay(&b)["answers"][stop["request"].as_str().unwrap()]["ok"],
        true
    );
    drop(held);
    refresh(&b);
    sync(&b);
    sync(&c);
    let original = show_card(&b, &id);
    assert_eq!(original["reason"], "stopped", "{original}");
    assert!(original["on"].is_null(), "{original}");
    assert_eq!(
        show_card(&c, &id)["operations"][key]["response"]["error"],
        "cancelled"
    );
    let denied = c.aigit_raw(
        &c.repo,
        &["card", "start", &id, "--dir", c.repo.to_str().unwrap()],
        &[],
        None,
    );
    assert_ne!(denied.code, 0, "{denied:?}");
}

#[test]
fn accepted_move_survives_a_round_without_the_requester() {
    let (_seed, a, b, c) = trio("missing-requester");
    let id = start_on_beta(&a, &b, &c);
    let held = hold_dispatch(&b, &id);
    let moving = c.aigit(&c.repo, &["card", "move", &id, "--on", "gamma"]);
    let key = moving["request"].as_str().unwrap();
    let sent = snapshot_relay(&c)["requests"][key].clone();
    sync(&c);
    sync(&b);
    assert_eq!(show_card(&b, &id)["reason"], "stopped");
    let me = b.aigit(&b.repo, &["status"])["machine"].clone();
    let out = call(
        &b,
        "multi-facts",
        json!({"protocol":1,"op":"receive","machine":me,"sources":{}}),
    );
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(show_card(&b, &id)["reason"], "stopped");
    drop(held);
    refresh(&b);
    sync(&b);
    sync(&c);
    let waiting = show_card(&c, &id);
    assert_eq!(waiting["state"], "waiting");
    assert_eq!(waiting["operations"][key]["pending"], true);
    c.aigit(
        &c.repo,
        &["card", "start", &id, "--dir", c.repo.to_str().unwrap()],
    );
    sync(&c);
    sync(&b);
    sync(&b);
    sync(&c);
    let expected = show_card(&c, &id)["operations"][key]["response"].clone();
    assert_eq!(expected["ok"], true);

    // 已答复后重放带旧请求的快照，也只能返回这次交接原有的答复。
    let replay = b.root.join("replay.json");
    let raw = c.git(&c.repo, &["cat-file", "blob", REF]);
    let mut replayed_snapshot: Value = serde_json::from_str(&raw).unwrap();
    replayed_snapshot["revision"] = json!(replayed_snapshot["revision"].as_u64().unwrap() + 1);
    replayed_snapshot["relay"]["requests"][key] = sent;
    fs::write(&replay, serde_json::to_vec(&replayed_snapshot).unwrap()).unwrap();
    let oid = b.git(&b.repo, &["hash-object", "-w", replay.to_str().unwrap()]);
    let gamma = c.aigit(&c.repo, &["status"])["machine"]
        .as_str()
        .unwrap()
        .to_owned();
    let replayed = call(
        &b,
        "multi-facts",
        json!({"protocol":1,"op":"receive","machine":me,"sources":{gamma:oid}}),
    );
    assert_eq!(replayed.code, 0, "{replayed:?}");
    assert_eq!(snapshot_relay(&b)["answers"][key], expected);
    assert_eq!(show_card(&c, &id)["generation"], 1);
}

#[cfg(unix)]
#[test]
fn interrupted_local_move_resumes_from_durable_stop() {
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    let (_seed, a, b, c) = trio("interrupted-local-move");
    let id = start_on_beta(&a, &b, &c);
    let held = hold_dispatch(&b, &id);
    let hook = b.bin_dir.join("aigit-testhold");
    let marker = b.root.join("notified");
    let gate = b.root.join("release-hook");
    b.write_exec(
        &hook,
        &format!(
            "#!/bin/sh\nread -r request\ncase \"$request\" in *'\"stop\":[\"{id}\"]'*) touch '{}'\nwhile [ ! -f '{}' ]; do sleep 0.05; done;; esac\nprintf '{{\"ok\":true}}\\n'\n",
            marker.display(),
            gate.display()
        ),
    );
    b.config("aigit-card.ready.testhold", "v1");
    let mut move_cmd = b
        .command(BIN, &b.repo)
        .args(["--json", "move", &id, "--on", "gamma"])
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    while !marker.exists() && Instant::now() < deadline && move_cmd.try_wait().unwrap().is_none() {
        std::thread::sleep(Duration::from_millis(20));
    }
    let notified = marker.exists();
    let _ = move_cmd.kill();
    let _ = move_cmd.wait();
    fs::write(&gate, "").unwrap();
    drop(held);
    assert!(notified, "move never notified dispatch to stop");
    assert_eq!(show_card(&b, &id)["reason"], "stopped");
    b.git(&b.repo, &["config", "--unset", "aigit-card.ready.testhold"]);
    refresh(&b);
    sync(&b);
    sync(&c);
    assert_eq!(show_card(&c, &id)["state"], "waiting");
    assert!(show_card(&b, &id)["on"].is_string());
}

#[test]
fn newer_stop_reaches_target_even_if_original_machine_already_offered() {
    let (_seed, a, b, c) = trio("stop-crosses-offer");
    let id = start_on_beta(&a, &b, &c);
    fs::write(b.repo.join("source.txt"), "fixed version").unwrap();
    let held = hold_dispatch(&b, &id);
    let moving = c.aigit(&c.repo, &["card", "move", &id, "--on", "gamma"]);
    let move_key = moving["request"].as_str().unwrap();
    sync(&c);
    sync(&b);
    sync(&b);
    sync(&a);
    let stopping = a.aigit(&a.repo, &["card", "stop", &id]);
    let stop_key = stopping["request"].as_str().unwrap();

    // 停卡指令依据原机的暂停指令。交接已发出，但尚未送到目标机。
    drop(held);
    refresh(&b);
    let offered = show_card(&b, &id);
    assert!(offered["handoff"]["version"].is_string(), "{offered}");
    sync(&a);
    sync(&b);
    sync(&b);
    sync(&c);
    let target = show_card(&c, &id);
    assert_eq!(target["state"], "paused", "{target}");
    assert_eq!(target["dir"], "", "{target}");
    let denied = c.aigit_raw(
        &c.repo,
        &["card", "start", &id, "--dir", c.repo.to_str().unwrap()],
        &[],
        None,
    );
    assert_eq!(denied.json["error"], "not_queued", "{denied:?}");
    assert!(!c.repo.join("source.txt").exists());

    // 丙发出拒绝接手的回执，乙收到再回信，甲、丙分别看到停卡和换机结果。
    sync_through([&a, &b, &c], [C, B, A], &[C, B, B, A, C]);
    assert_eq!(
        show_card(&a, &id)["operations"][stop_key]["response"]["ok"],
        true
    );
    assert_eq!(
        show_card(&c, &id)["operations"][move_key]["response"]["error"],
        "cancelled"
    );
    let source = show_card(&b, &id);
    assert_eq!(source["state"], "paused", "{source}");
    assert_eq!(source["dir"], b.repo.to_str().unwrap(), "{source}");
    assert!(
        b.git(&b.repo, &["for-each-ref", "refs/aigit/draft-pins"])
            .is_empty()
    );
}
