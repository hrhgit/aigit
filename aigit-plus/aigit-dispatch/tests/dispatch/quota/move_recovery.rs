use super::{Lab, Value, fs, now, setup, wait_for};
use crate::dispatch_bin;
use aigit_test_kit::{TestRepo, build_bin};
use std::path::Path;

fn move_target(source: &TestRepo) -> TestRepo {
    let remote = source.root.join("move.git");
    let remote = remote.to_str().unwrap();
    source.git(
        &source.repo,
        &["init", "-q", "--bare", "-b", "main", remote],
    );
    source.git(&source.repo, &["push", "-q", remote, "main"]);
    source.git(&source.repo, &["remote", "add", "origin", remote]);
    let mut target = TestRepo::from_seed("dispatch", "quota-target", dispatch_bin(), &source.repo);
    target.set_env("AIGIT_NO_RUNNER", "1");
    target.git(&target.repo, &["remote", "set-url", "origin", remote]);
    target.link_bin(&target.aigit, "aigit");
    target.link_bin(
        build_bin(Path::new(dispatch_bin()), "aigit-card", "aigit-card"),
        "aigit-card",
    );
    for (repo, name) in [(source, "source"), (&target, "target")] {
        repo.config("aigit.machineName", name);
        for bin in ["aigit-multi", "aigit-versions"] {
            repo.link_bin(build_bin(Path::new(dispatch_bin()), bin, bin), bin);
        }
        repo.init_aigit();
        repo.aigit(&repo.repo, &["card", "install"]);
        repo.aigit(&repo.repo, &["multi", "install", "origin"]);
        repo.aigit(&repo.repo, &["multi", "stop"]);
    }
    sync(&target);
    sync(source);
    target
}

fn sync(repo: &TestRepo) {
    repo.aigit(&repo.repo, &["multi", "run", "--once"]);
}

fn quota_record(lab: &Lab, id: &str) -> Value {
    let file = lab
        .repo
        .data_dir()
        .join("dispatch")
        .join(format!("{id}.quota"));
    serde_json::from_slice(&fs::read(file).unwrap()).unwrap()
}

fn recheck_without_launch(lab: &Lab, id: &str) {
    lab.tick_due(&[id]);
    wait_for("额度检查已重新安排", || {
        lab.show(id)["wait"]["check_at"]
            .as_i64()
            .is_some_and(|time| time > 1)
    });
    lab.waiting_quota(id);
}

#[test]
fn failed_handoff_preserves_quota_reset_probe_and_retry_budget() {
    let lab = setup("quota-move-failed");
    let target = move_target(&lab.repo);
    lab.repo.config("aigit-dispatch.retry", "0,0");
    fs::write(lab.host.with_extension("network-once"), "").unwrap();
    let reset = now() + 2;
    lab.stop_reason("quota", Some(reset));
    lab.quota("unknown", None);
    let id = lab.send("runsout", &[]);
    lab.waiting_quota(&id);
    assert_eq!(lab.requests().len(), 2);
    wait_for("到重置点", || now() >= reset);
    lab.tick_due(&[&id]);
    wait_for("重置后已试一次", || lab.requests().len() == 3);
    lab.waiting_quota(&id);
    let waiting = lab.show(&id);
    let old_order = waiting["order"]["at"].as_i64().unwrap_or(0);
    let saved = quota_record(&lab, &id);
    assert_eq!(saved["reset_at"], reset);
    assert_eq!(saved["tried_at"], reset);
    assert_eq!(saved["retries"], 1);

    let work = Path::new(waiting["dir"].as_str().unwrap());
    lab.repo.write(work, "conflict.txt", "source");
    target.write(&target.repo, "conflict.txt", "target");
    let moved = lab.card(&["move", &id, "--on", "target"]);
    assert_eq!(moved.code, 0, "{moved:?}");
    sync(&lab.repo);
    sync(&target);
    let claim = target.aigit_raw(
        &target.repo,
        &["card", "start", &id, "--dir", target.repo.to_str().unwrap()],
        &[],
        None,
    );
    assert_eq!(claim.json["error"], "conflict", "{claim:?}");
    sync(&target);
    sync(&lab.repo);
    lab.waiting_quota(&id);
    let restored = lab.show(&id);
    let order = restored["order"]["at"].as_i64().unwrap();
    assert!(order > old_order, "{restored}");
    assert_eq!(restored["wait"], waiting["wait"]);
    assert_eq!(restored["dir"], waiting["dir"]);

    recheck_without_launch(&lab, &id);
    assert_eq!(quota_record(&lab, &id), saved);
    assert_eq!(lab.requests().len(), 3);

    // 额度可用后续做一次，仍报额度用完时，落盘记录与新指令号开始的等待对齐。
    lab.quota("available", None);
    lab.tick_due(&[&id]);
    wait_for("在原目录续做并再次等待", || {
        lab.requests().len() == 4
    });
    lab.waiting_quota(&id);
    lab.quota("unknown", None);
    recheck_without_launch(&lab, &id);
    let renewed = quota_record(&lab, &id);
    assert_eq!(renewed["order_at"], order);
    assert_eq!(renewed["reset_at"], reset);
    assert_eq!(renewed["tried_at"], reset);
    assert_eq!(renewed["retries"], 1);
    assert_eq!(lab.requests().len(), 4);

    lab.quota("available", None);
    lab.stop_reason("network", None);
    lab.tick_due(&[&id]);
    lab.wait(&id, "failed");
    assert_eq!(lab.requests().len(), 6);
}

#[test]
fn manual_stop_and_continue_with_new_settings_start_a_fresh_quota_retry_budget() {
    let lab = setup("quota-explicit-continue");
    lab.repo.config("aigit-dispatch.retry", "0,0");
    fs::write(lab.host.with_extension("network-once"), "").unwrap();
    lab.stop_reason("quota", Some(now() + 3600));
    let id = lab.send("runsout", &[]);
    lab.waiting_quota(&id);
    assert_eq!(lab.requests().len(), 2);
    assert_eq!(quota_record(&lab, &id)["retries"], 1);
    let stopped = lab.card(&["stop", &id]);
    assert_eq!(stopped.code, 0, "{stopped:?}");
    assert!(lab.show(&id)["wait"].is_null());
    lab.stop_reason("network", None);
    let continued = lab.card(&["continue", &id, "--effort", "xhigh"]);
    assert_eq!(continued.code, 0, "{continued:?}");
    lab.wait(&id, "failed");
    assert_eq!(lab.requests().len(), 5);
    assert_eq!(lab.requests().last().unwrap()["effort"], "xhigh");
}
