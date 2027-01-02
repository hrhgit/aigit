use super::{HOST, Lab, Value, fs, json, wait_for};
use aigit_plugin_kit::now;

#[path = "quota/move_recovery.rs"]
mod move_recovery;

// 启动和记录请求沿用原来的假宿主，查询只读本次测试准备的答复。
const QUERIES: &str = r#"#!/bin/sh
case "$1" in
stop-reason|quota)
  host="$0-demo"
  if [ "$1" = stop-reason ]; then
    printf '{"session":"%s","start":%s}\n' "$2" "$4" >> "$host.$1.calls"
    if [ -e "$host.network-once" ]; then
        rm "$host.network-once"
        echo '{"ok":true,"reason":"network","state":"network","reset_at":null}'
        exit 0
    fi
  else
    printf '{"model":"%s"}\n' "$4" >> "$host.$1.calls"
  fi
  cat "$host.$1"
  exit $? ;;
esac
exec "$0-real" "$@"
"#;

fn setup(name: &str) -> Lab {
    let lab = Lab::new(name);
    let agent = lab.repo.bin_dir.join("aigit-agent");
    fs::rename(&agent, lab.repo.bin_dir.join("aigit-agent-real")).unwrap();
    lab.repo.write_exec(&agent, QUERIES);
    lab.repo.write_exec(
        &lab.host,
        &HOST.replace(
            "native)",
            r#"native)
    [ -e "$0.no-session" ] && exit 1"#,
        ),
    );
    lab.repo.aigit(&lab.repo.repo, &["dispatch", "install"]);
    lab.repo.config("aigit-dispatch.retry", "0");
    lab
}

impl Lab {
    fn stop_reason(&self, reason: &str, reset: Option<i64>) {
        let reply = json!({"ok":true,"state":reason,"reason":reason,"reset_at":reset});
        fs::write(self.host.with_extension("stop-reason"), reply.to_string()).unwrap();
    }

    fn quota(&self, state: &str, reset: Option<i64>) {
        let reply = json!({"ok":true,
            "state":state,"reset_at":reset,"read_at":now(),"source":"demo",
            "reason":"sample","windows":[],"complete":true});
        fs::write(self.host.with_extension("quota"), reply.to_string()).unwrap();
    }

    fn calls(&self, kind: &str) -> Vec<Value> {
        fs::read_to_string(self.host.with_extension(format!("{kind}.calls")))
            .unwrap_or_default()
            .lines()
            .filter(|line| !line.is_empty())
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    fn status(&self) -> Value {
        self.repo.aigit(&self.repo.repo, &["dispatch", "status"])
    }

    fn waiting_quota(&self, id: &str) {
        wait_for("等额度并放开派工进程", || {
            let status = self.status();
            let card = status["cards"]
                .as_array()
                .unwrap()
                .iter()
                .find(|c| c["id"] == id)
                .unwrap();
            assert_ne!(card["state"], "paused", "{card}");
            card["state"] == "waiting"
                && card["wait"]["reason"] == "quota"
                && card["running"] == false
        });
    }

    // 只提前下次检查时间。重新登记派工后从底座的入口统一叫起。
    fn tick_due(&self, ids: &[&str]) {
        self.repo.aigit(&self.repo.repo, &["dispatch", "uninstall"]);
        for id in ids {
            let waiting = self.show(id);
            let expect = waiting["dispatch_revision"].as_str().unwrap();
            let out = self.card(&[
                "retry",
                id,
                "--wait",
                "quota",
                "--check-at",
                "1",
                "--expect",
                expect,
            ]);
            assert_eq!(out.code, 0, "{out:?}");
        }
        self.repo.aigit(&self.repo.repo, &["dispatch", "install"]);
        let out = self.card_at(&self.repo.repo.join(".git"), &["_tick"]);
        assert_eq!(out.code, 0, "{out:?}");
    }
}

#[test]
fn restart_resumes_original_session_and_directory_and_explains_missing_daemon() {
    let lab = setup("quota-resume");
    let reset = now() + 3600;
    lab.stop_reason("quota", Some(reset));
    let id = lab.send("runsout", &[]);
    lab.waiting_quota(&id);
    let waiting = lab.show(&id);
    assert_eq!(waiting["wait"]["check_at"], reset);
    assert!(
        waiting["wait_hint"]
            .as_str()
            .unwrap()
            .contains("aigit daemon install")
    );
    assert_eq!(lab.status()["cards"][0]["wait_hint"], waiting["wait_hint"]);
    let plain = lab
        .repo
        .aigit_plain(&lab.repo.repo, &["dispatch", "status"], &[], None);
    assert!(plain.out.contains("aigit daemon install"), "{}", plain.out);
    let stops = lab.calls("stop-reason");
    assert_eq!(stops.len(), 1);
    assert!(stops[0]["start"].is_number());
    lab.card(&["_tick"]);
    assert!(lab.calls("quota").is_empty());
    assert_eq!(lab.requests().len(), 1);
    lab.quota("available", None);
    fs::write(lab.host.with_extension("go"), "").unwrap();
    lab.tick_due(&[&id]);
    let done = lab.wait(&id, "done");
    assert_eq!(done["dir"], waiting["dir"]);
    assert!(done["wait"].is_null());
    assert_eq!(lab.calls("quota")[0]["model"], "runsout");
    let launches = lab.requests();
    assert_eq!(launches.len(), 2);
    assert!(launches[1]["session"].is_string());
    assert_eq!(
        format!("demo/{}", launches[1]["session"].as_str().unwrap()),
        stops[0]["session"]
    );
    assert_eq!(launches[1]["model"], "runsout");
    assert_eq!(launches[1]["effort"], "high");
}

#[test]
fn exhausted_without_session_opens_a_new_session_when_available() {
    let lab = setup("quota-first");
    lab.repo.config("aigit-dispatch.quotaInterval", "1234");
    lab.quota("exhausted", None);
    let flag = lab.host.with_extension("no-session");
    fs::write(&flag, "").unwrap();
    let before = now();
    let id = lab.send("runsout", &[]);
    lab.waiting_quota(&id);
    let waiting = lab.show(&id);
    assert!(waiting["agent"].is_null());
    assert!(
        (before + 1234..=now() + 1234).contains(&waiting["wait"]["check_at"].as_i64().unwrap())
    );
    fs::remove_file(flag).unwrap();
    fs::write(lab.host.with_extension("go"), "").unwrap();
    lab.quota("available", None);
    lab.tick_due(&[&id]);
    assert_eq!(lab.wait(&id, "done")["dir"], waiting["dir"]);
    let requests = lab.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[1]["session"], "");
}

#[test]
fn same_model_shares_one_recheck_and_stopped_card_stays_stopped() {
    let lab = setup("quota-many");
    lab.stop_reason("unknown", None);
    lab.quota("exhausted", Some(now() + 3600));
    let mut ids = vec![];
    for _ in 0..3 {
        let id = lab.send("runsout", &[]);
        lab.waiting_quota(&id);
        ids.push(id);
    }
    assert_eq!(lab.card(&["stop", &ids[2]]).json["card"]["state"], "paused");
    let next = now() + 7200;
    lab.quota("exhausted", Some(next));
    let before = lab.calls("quota").len();
    lab.tick_due(&[&ids[0], &ids[1]]);
    for id in &ids[..2] {
        wait_for("续延到新的重置时间", || {
            lab.show(id)["wait"]["check_at"] == next
        });
        lab.waiting_quota(id);
    }
    assert_eq!(lab.calls("quota").len(), before + 1);
    assert_eq!(lab.requests().len(), 3);
    lab.quota("available", None);
    fs::write(lab.host.with_extension("go"), "").unwrap();
    lab.tick_due(&[&ids[0], &ids[1]]);
    for id in &ids[..2] {
        lab.wait(id, "done");
    }
    assert_eq!(lab.calls("quota").len(), before + 2);
    assert_eq!(lab.show(&ids[2])["reason"], "stopped");
    assert_eq!(lab.requests().len(), 5);
}

#[test]
fn unknown_after_reset_only_tries_once_even_after_another_restart() {
    let lab = setup("quota-unknown");
    let reset = now() + 2;
    lab.stop_reason("quota", Some(reset));
    lab.quota("unknown", None);
    let id = lab.send("runsout", &[]);
    lab.waiting_quota(&id);
    wait_for("到重置点", || now() >= reset);
    // 首轮退出时可能已过重置点，派工此时会按复查间隔安排下一次检查。
    lab.tick_due(&[&id]);
    wait_for("试一次原会话", || lab.requests().len() == 2);
    lab.waiting_quota(&id);
    let waiting = lab.show(&id);
    assert!(waiting["wait"]["check_at"].as_i64().unwrap() > reset);
    lab.tick_due(&[&id]);
    wait_for("只延长等待", || {
        lab.show(&id)["wait"]["check_at"].as_i64().unwrap() > reset
    });
    lab.waiting_quota(&id);
    assert_eq!(lab.requests().len(), 2);
}

#[test]
fn network_keeps_ordinary_retry_even_when_quota_would_be_exhausted() {
    let lab = setup("quota-network");
    lab.stop_reason("network", None);
    lab.quota("exhausted", Some(now() + 3600));
    let id = lab.send("flaky", &[]);
    lab.wait(&id, "done");
    assert_eq!(lab.calls("stop-reason").len(), 1);
    assert!(lab.calls("quota").is_empty());
    assert_eq!(lab.requests().len(), 2);
}

#[test]
fn quota_wait_preserves_the_remaining_network_retries() {
    let lab = setup("quota-retries");
    lab.repo.config("aigit-dispatch.retry", "0,0");
    fs::write(lab.host.with_extension("network-once"), "").unwrap();
    lab.stop_reason("quota", Some(now() + 3600));
    let id = lab.send("runsout", &[]);
    lab.waiting_quota(&id);
    assert_eq!(lab.requests().len(), 2);

    // 两次普通重试，等待前已用掉一次，恢复后还应能用一次。
    lab.quota("available", None);
    lab.stop_reason("network", None);
    lab.tick_due(&[&id]);
    lab.wait(&id, "failed");
    assert_eq!(lab.requests().len(), 4);
}

// 请求记录只精确到秒。同一会话连续几轮的记录逐字相同时，每一轮仍要问到停止原因。
#[test]
fn a_turn_recorded_identically_to_the_last_one_is_still_seen() {
    let lab = setup("quota-same-second");
    lab.repo.config("aigit-dispatch.retry", "0,0");
    fs::write(lab.host.with_extension("network-once"), "").unwrap();
    lab.stop_reason("quota", Some(now() + 3600));
    let id = lab.send("same_second", &[]);
    lab.waiting_quota(&id);
    assert_eq!(lab.requests().len(), 2);

    // 前面已有两条相同的记录，第三条也要认得出来。
    lab.quota("available", None);
    lab.tick_due(&[&id]);
    wait_for("续做一次", || lab.requests().len() == 3);
    lab.waiting_quota(&id);
    assert_eq!(lab.requests().len(), 3);
    assert_eq!(lab.calls("stop-reason").len(), 3);
}

#[test]
fn unknown_without_a_reset_keeps_polling_without_launching() {
    let lab = setup("quota-poll");
    lab.stop_reason("quota", None);
    lab.quota("unknown", None);
    let before = now();
    let id = lab.send("runsout", &[]);
    lab.waiting_quota(&id);
    let waiting = lab.show(&id);
    let check = waiting["wait"]["check_at"].as_i64().unwrap();
    assert!((before + 300..=now() + 300).contains(&check));
    lab.tick_due(&[&id]);
    wait_for("无重置点，继续等", || {
        lab.show(&id)["wait"]["check_at"].as_i64().unwrap() > 1
    });
    lab.waiting_quota(&id);
    let renewed = lab.show(&id);
    assert_eq!(renewed["wait"]["since"], waiting["wait"]["since"]);
    assert_eq!(lab.requests().len(), 1);
}
