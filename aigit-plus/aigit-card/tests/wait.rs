//! 任务卡定时等待：到点前不开工、到点后通知派工、停止与提前继续、迟到 retry 被拒、跨机可见与换机清理。
mod common;

use aigit_plugin_kit::now;
use aigit_test_kit::{RunOut, TestRepo, wait_for};
use common::{card_bin, machines, sync};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
};

const REF: &str = "refs/aigit/facts/card";

#[test]
fn model_aliases_expand_before_dispatch_and_watch_registration() {
    let lab = Lab::new("model-aliases");
    let repo = &lab.repo;
    repo.config("aigit-card.modelAlias", "sol codex codex/gpt-6.2-sol high");
    repo.git(
        &repo.repo,
        &["config", "--add", "aigit-card.modelAlias", "快 demo m2 low"],
    );
    let aliases = repo.aigit(&lab.dir, &["card", "aliases"]);
    assert_eq!(
        aliases["aliases"],
        json!([
            {"name":"sol","to":"codex","model":"codex/gpt-6.2-sol","effort":"high"},
            {"name":"快","to":"demo","model":"m2","effort":"low"}
        ])
    );
    repo.write_exec(repo.bin_dir.join("aigit-agent"), r#"#!/bin/sh
echo '{"ok":true,"complete":true,"models":[{"model":"codex/gpt-6.2-sol","efforts":["high","xhigh"]},{"model":"sol","efforts":["low"]}]}'"#);
    let new = |args: &[&str]| {
        let mut command = vec!["card", "new", "--goal", "复核", "--model", "sol"];
        command.extend_from_slice(args);
        repo.aigit_raw(&repo.repo, &command, &[], None)
    };
    let sent = new(&[]);
    assert_eq!(sent.code, 0, "{sent:?}");
    assert_eq!(sent.json["card"]["to"], "codex");
    assert_eq!(sent.json["card"]["model"], "codex/gpt-6.2-sol");
    assert_eq!(sent.json["card"]["effort"], "high");
    assert_eq!(new(&["--effort", "xhigh"]).json["card"]["effort"], "xhigh");
    assert_eq!(new(&["--effort", "low"]).json["error"], "effort");
    assert_eq!(
        new(&["--to", "codex", "--effort", "low"]).json["card"]["model"],
        "sol"
    );
    let rule = repo.aigit(
        &repo.repo,
        &[
            "card", "watch", "new", "--every", "30m", "--goal", "复核", "--model", "sol",
        ],
    );
    repo.git(
        &repo.repo,
        &["config", "--unset-all", "aigit-card.modelAlias"],
    );
    let saved = repo.aigit(&repo.repo, &["card", "watch", "ls"]);
    assert_eq!(saved["rules"][0]["plan"], rule["rule"]["plan"]);
    assert_eq!(saved["rules"][0]["plan"]["model"], "codex/gpt-6.2-sol");
    assert_eq!(new(&[]).json["error"], "usage");
}

struct Lab {
    repo: TestRepo,
    dir: PathBuf,
    ready_log: PathBuf,
}

impl Lab {
    fn new(name: &str) -> Self {
        let mut repo = TestRepo::new("card-wait", name, card_bin());
        repo.link_bin(card_bin(), "aigit-card");
        repo.set_env("AIGIT_NO_RUNNER", "1");
        repo.git(&repo.repo, &["commit", "--allow-empty", "-qm", "init"]);
        repo.init_aigit();
        let dir = repo.connect("work");
        let ready_log = repo.root.join("ready.jsonl");
        let script = format!(
            "#!/bin/sh\nif [ \"$1\" = \"cards-ready\" ]; then\n  cat >> \"{}\"\n  printf '\\n' >> \"{}\"\n  echo '{{\"ok\":true}}'\n  exit 0\nfi\necho '{{\"ok\":true}}'\n",
            ready_log.display(),
            ready_log.display(),
        );
        repo.write_exec(repo.bin_dir.join("aigit-mock"), &script);
        repo.config("aigit-card.ready.mock", "v1");
        Self {
            repo,
            dir,
            ready_log,
        }
    }

    fn new_dispatched(&self, goal: &str) -> String {
        let created = self.repo.aigit(
            &self.repo.repo,
            &[
                "card", "new", "--goal", goal, "--to", "codex", "--model", "m1", "--effort", "high",
            ],
        );
        created["card"]["id"].as_str().unwrap().to_owned()
    }

    fn start_with_session(&self, id: &str, session: &str) -> Value {
        let started = self.repo.aigit(
            &self.repo.repo,
            &["card", "start", id, "--dir", self.dir.to_str().unwrap()],
        );
        let input = json!({
            "v":1,"id":"start","type":"turn.start","seq":1,"actor":null,"data":{},"repo":self.dir,"session":format!("codex/{session}"),"dir":self.dir,"at":now()*1000,"tags":{"execution":started["card"]["execution"]}
        });
        let out = self.repo.aigit_raw(
            &self.dir,
            &["card", "agent-event"],
            &[(
                "AIGIT_CARD_EXECUTION",
                started["card"]["execution"].as_str().unwrap(),
            )],
            Some(input.to_string().as_bytes()),
        );
        assert_eq!(out.code, 0, "{out:?}");
        started["card"].clone()
    }

    fn show(&self, id: &str) -> Value {
        self.repo.aigit(&self.repo.repo, &["card", "show", id])["card"].clone()
    }

    fn clear_ready_log(&self) {
        let _ = fs::remove_file(&self.ready_log);
    }

    fn ready_calls(&self) -> Vec<Value> {
        let Ok(raw) = fs::read_to_string(&self.ready_log) else {
            return vec![];
        };
        raw.lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    fn ready_has(&self, id: &str) -> bool {
        self.ready_calls().iter().any(|call| {
            call["cards"]
                .as_array()
                .is_some_and(|cards| cards.iter().any(|c| c == id))
        })
    }
}

#[test]
fn paused_at_creation_only_notifies_dispatch_after_continue() {
    let lab = Lab::new("paused-at-creation");
    let repo = &lab.repo;
    let created = repo.aigit(
        &repo.repo,
        &[
            "card", "new", "--goal", "初稿", "--to", "codex", "--model", "m1", "--effort", "high",
            "--paused",
        ],
    );
    let id = created["card"]["id"].as_str().unwrap();
    assert_eq!(created["card"]["state"], "paused");
    assert_eq!(created["card"]["reason"], "stopped");
    assert!(created["card"]["execution"].is_null());
    let start = repo.aigit_raw(
        &repo.repo,
        &["card", "start", id, "--dir", lab.dir.to_str().unwrap()],
        &[],
        None,
    );
    assert_eq!(start.json["error"], "not_queued");
    let edited = repo.aigit(
        &repo.repo,
        &["card", "edit", id, "--goal", "定稿", "--model", "m2"],
    );
    assert_eq!(edited["card"]["state"], "paused");
    let next = repo.aigit(
        &repo.repo,
        &["card", "new", "--append", id, "--goal", "复核", "--paused"],
    );
    assert_eq!(next["card"]["state"], "paused");
    assert_eq!(next["card"]["after"], json!([id]));
    assert!(lab.ready_calls().is_empty());
    let resumed = repo.aigit(&repo.repo, &["card", "continue", id]);
    assert_eq!(resumed["card"]["state"], "waiting");
    assert!(lab.ready_has(id));
    let started = lab.start_with_session(id, "s1");
    assert_eq!(started["goal"], "定稿");
    assert_eq!(started["model"], "m2");
}

#[test]
fn paused_requires_a_dispatch_target() {
    let lab = Lab::new("paused-without-target");
    let out = lab.repo.aigit_raw(
        &lab.repo.repo,
        &["card", "new", "--goal", "自己做", "--paused"],
        &[],
        None,
    );
    assert_eq!(out.json["error"], "usage");
}

#[test]
fn wait_blocks_start_until_check_at_then_notifies_via_tick_write_and_turn_start() {
    let lab = Lab::new("due-notify");
    let id = lab.new_dispatched("额度耗尽后等待续做");
    lab.start_with_session(&id, "s1");

    // 1. 普通 retry 不带 --wait/--check-at 时行为不变：立刻回到 waiting 并通知派工。
    lab.clear_ready_log();
    let expected = lab.show(&id);
    let plain = lab.repo.aigit(
        &lab.repo.repo,
        &[
            "card",
            "retry",
            &id,
            "--expect",
            expected["dispatch_revision"].as_str().unwrap(),
        ],
    );
    assert_eq!(plain["card"]["state"], "waiting");
    assert!(plain["card"]["wait"].is_null());
    assert!(lab.ready_has(&id), "普通 retry 应立刻通知派工");
    lab.repo.aigit(
        &lab.repo.repo,
        &["card", "start", &id, "--dir", lab.dir.to_str().unwrap()],
    );

    // 2. 带 --wait 和 --check-at：写入 wait，保留目录、会话、模型和思考强度；到点前不开工也不通知。
    let check_at = now() + 3;
    let check_arg = check_at.to_string();
    lab.clear_ready_log();
    let retried = lab.repo.aigit(
        &lab.repo.repo,
        &[
            "card",
            "retry",
            &id,
            "--expect",
            lab.show(&id)["dispatch_revision"].as_str().unwrap(),
            "--wait",
            "quota",
            "--check-at",
            &check_arg,
        ],
    );
    let card = &retried["card"];
    assert_eq!(card["state"], "waiting");
    assert_eq!(card["dir"], lab.dir.to_str().unwrap());
    assert_eq!(card["agent"], "codex/s1");
    assert_eq!(card["model"], "m1");
    assert_eq!(card["effort"], "high");
    assert_eq!(card["wait"]["reason"], "quota");
    assert_eq!(card["wait"]["check_at"], check_at);
    assert!(card["wait"]["since"].as_i64().is_some_and(|s| s > 0));
    assert!(!lab.ready_has(&id), "到点前 retry 不应通知派工");

    // show、ls（文本与 JSON）、status 均展示等待原因与时间。
    let shown_json = lab.show(&id);
    assert_eq!(shown_json["wait"]["reason"], "quota");
    assert_eq!(shown_json["wait"]["check_at"], check_at);
    let shown_plain = lab
        .repo
        .aigit_plain(&lab.repo.repo, &["card", "show", &id], &[], None);
    assert_eq!(shown_plain.code, 0, "{shown_plain:?}");
    assert!(shown_plain.out.contains("\"quota\""), "{}", shown_plain.out);
    assert!(shown_plain.out.contains(&check_arg), "{}", shown_plain.out);
    let ls_plain = lab
        .repo
        .aigit_plain(&lab.repo.repo, &["card", "ls"], &[], None);
    assert_eq!(ls_plain.code, 0, "{ls_plain:?}");
    assert!(ls_plain.out.contains("等 quota"), "{}", ls_plain.out);
    assert!(ls_plain.out.contains("UTC"), "{}", ls_plain.out);
    let status = lab.repo.aigit(&lab.repo.repo, &["card", "status"]);
    assert_eq!(status["sent"][0]["wait"]["reason"], "quota");
    assert_eq!(status["sent"][0]["wait"]["check_at"], check_at);

    // 到点前：start 被拒，_tick、写卡和 agent-event 都不会通知派工。
    let early = lab.repo.aigit_raw(
        &lab.repo.repo,
        &["card", "start", &id, "--dir", lab.dir.to_str().unwrap()],
        &[],
        None,
    );
    assert_eq!(early.json["error"], "not_queued", "{early:?}");

    lab.clear_ready_log();
    lab.repo.aigit(&lab.repo.repo, &["card", "_tick"]);
    assert!(!lab.ready_has(&id), "到点前 _tick 不应通知派工");

    lab.repo.aigit_raw(
        &lab.repo.repo,
        &["card", "new", "--goal", "旁边的卡"],
        &[("AIGIT_AGENT", "codex/other")],
        None,
    );
    assert!(!lab.ready_has(&id), "到点前写卡不应通知派工");

    let turn_in = json!({
        "v":1,"id":"start","type":"turn.start","seq":1,"actor":null,"data":{},"repo":lab.repo.repo,"session":"codex/other","dir":lab.repo.repo,"at":now()*1000
    });
    let turn_out = lab.repo.aigit_raw(
        &lab.repo.repo,
        &["card", "agent-event"],
        &[],
        Some(turn_in.to_string().as_bytes()),
    );
    assert_eq!(turn_out.code, 0, "{turn_out:?}");
    assert!(!lab.ready_has(&id), "到点前请求开头不应通知派工");

    // 3. 到点后：_tick、写卡和 agent-event 都会通知派工；认领后清掉 wait。
    wait_for("等到 check_at", || now() >= check_at);

    lab.clear_ready_log();
    lab.repo.aigit(&lab.repo.repo, &["card", "_tick"]);
    assert!(lab.ready_has(&id), "到点后 _tick 应通知派工");

    lab.clear_ready_log();
    lab.repo.aigit_raw(
        &lab.repo.repo,
        &["card", "edit", "--plan", "更新"],
        &[("AIGIT_AGENT", "codex/other")],
        None,
    );
    assert!(lab.ready_has(&id), "到点后写卡应通知派工");

    lab.clear_ready_log();
    let turn_due = lab.repo.aigit_raw(
        &lab.repo.repo,
        &["card", "agent-event"],
        &[],
        Some(turn_in.to_string().as_bytes()),
    );
    assert_eq!(turn_due.code, 0, "{turn_due:?}");
    assert!(lab.ready_has(&id), "到点后请求开头应通知派工");

    let claimed = lab.repo.aigit(
        &lab.repo.repo,
        &["card", "start", &id, "--dir", lab.dir.to_str().unwrap()],
    );
    assert_eq!(claimed["card"]["state"], "active");
    assert!(claimed["card"]["wait"].is_null());
}

#[test]
fn stop_drop_and_early_continue_handle_wait() {
    let lab = Lab::new("stop-continue");
    let id = lab.new_dispatched("可提前继续的等待卡");
    lab.start_with_session(&id, "s1");

    let future = (now() + 3600).to_string();
    lab.repo.aigit(
        &lab.repo.repo,
        &[
            "card",
            "retry",
            &id,
            "--expect",
            lab.show(&id)["dispatch_revision"].as_str().unwrap(),
            "--wait",
            "quota",
            "--check-at",
            &future,
        ],
    );

    // 1. 提前 continue：清掉 wait，立即通知派工且可马上认领。
    lab.clear_ready_log();
    let resumed = lab.repo.aigit(
        &lab.repo.repo,
        &["card", "continue", &id, "--say", "换账号了先跑"],
    );
    assert_eq!(resumed["card"]["state"], "waiting");
    assert!(resumed["card"]["wait"].is_null());
    assert_eq!(resumed["card"]["order"]["say"], "换账号了先跑");
    assert!(lab.ready_has(&id), "提前 continue 应立刻通知派工");

    // 没有 wait 的普通 waiting 卡不能 continue。
    let dup = lab
        .repo
        .aigit_raw(&lab.repo.repo, &["card", "continue", &id], &[], None);
    assert_eq!(dup.json["error"], "not_stopped", "{dup:?}");

    let claimed = lab.repo.aigit(
        &lab.repo.repo,
        &["card", "start", &id, "--dir", lab.dir.to_str().unwrap()],
    );
    assert_eq!(claimed["card"]["state"], "active");

    // 2. stop 清掉 wait，且到点后 _tick 不再通知。
    let soon = now() + 2;
    lab.repo.aigit(
        &lab.repo.repo,
        &[
            "card",
            "retry",
            &id,
            "--expect",
            lab.show(&id)["dispatch_revision"].as_str().unwrap(),
            "--wait",
            "quota",
            "--check-at",
            &soon.to_string(),
        ],
    );
    let stopped = lab.repo.aigit(&lab.repo.repo, &["card", "stop", &id]);
    assert_eq!(stopped["card"]["state"], "paused");
    assert_eq!(stopped["card"]["reason"], "stopped");
    assert!(stopped["card"]["wait"].is_null());
    wait_for("等到原 check_at 之后", || now() >= soon);
    lab.clear_ready_log();
    lab.repo.aigit(&lab.repo.repo, &["card", "_tick"]);
    assert!(!lab.ready_has(&id), "已停止的卡到点后不应通知派工");

    // 3. drop 也清掉 wait。
    lab.repo.aigit(&lab.repo.repo, &["card", "continue", &id]);
    lab.repo.aigit(
        &lab.repo.repo,
        &["card", "start", &id, "--dir", lab.dir.to_str().unwrap()],
    );
    lab.repo.aigit(
        &lab.repo.repo,
        &[
            "card",
            "retry",
            &id,
            "--expect",
            lab.show(&id)["dispatch_revision"].as_str().unwrap(),
            "--wait",
            "quota",
            "--check-at",
            &future,
        ],
    );
    let dropped = lab.repo.aigit(
        &lab.repo.repo,
        &["card", "drop", &id, "--result", "改用别的方案"],
    );
    assert_eq!(dropped["card"]["state"], "closed");
    assert_eq!(dropped["card"]["reason"], "dropped");
    assert!(dropped["card"]["wait"].is_null());
}

#[test]
fn stale_retry_is_rejected_and_renewing_wait_keeps_since() {
    let lab = Lab::new("stale-retry");
    let id = lab.new_dispatched("防迟到重试");
    let started = lab.start_with_session(&id, "s1");
    let initial = started["dispatch_revision"].as_str().unwrap();

    let future = (now() + 600).to_string();
    let later = now() + 1200;

    // 1. 同一轮续延 check_at：允许更新并保留原始 since。
    let first = lab.repo.aigit(
        &lab.repo.repo,
        &[
            "card",
            "retry",
            &id,
            "--expect",
            initial,
            "--wait",
            "quota",
            "--check-at",
            &future,
            "--order-at",
            "0",
        ],
    );
    let since = first["card"]["wait"]["since"].as_i64().unwrap();
    let renewed = lab.repo.aigit(
        &lab.repo.repo,
        &[
            "card",
            "retry",
            &id,
            "--expect",
            first["card"]["dispatch_revision"].as_str().unwrap(),
            "--wait",
            "quota",
            "--check-at",
            &later.to_string(),
            "--order-at",
            "0",
        ],
    );
    assert_eq!(renewed["card"]["wait"]["check_at"], later);
    assert_eq!(renewed["card"]["wait"]["since"], since);

    // 2. 人提前 continue 后，旧一轮带旧 order-at 或不带 order-at 的迟到 retry 都应被拒且不改卡。
    lab.repo.aigit(&lab.repo.repo, &["card", "continue", &id]);
    let late_with_order = lab.repo.aigit_raw(
        &lab.repo.repo,
        &[
            "card",
            "retry",
            &id,
            "--expect",
            initial,
            "--wait",
            "quota",
            "--check-at",
            &future,
            "--order-at",
            "0",
        ],
        &[],
        None,
    );
    assert_ne!(late_with_order.code, 0);
    assert_eq!(late_with_order.json["error"], "changed");
    let continued = lab.show(&id);
    assert!(continued["wait"].is_null());

    let late_without_order = lab.repo.aigit_raw(
        &lab.repo.repo,
        &[
            "card",
            "retry",
            &id,
            "--expect",
            continued["dispatch_revision"].as_str().unwrap(),
            "--wait",
            "quota",
            "--check-at",
            &future,
        ],
        &[],
        None,
    );
    assert_ne!(late_without_order.code, 0);
    assert_eq!(late_without_order.json["error"], "not_active");
    assert!(lab.show(&id)["wait"].is_null());

    // 3. 新一轮已重新开工（active，order.at 已递增），旧一轮带旧 order-at 的 retry 必须被拒。
    lab.repo.aigit(
        &lab.repo.repo,
        &["card", "start", &id, "--dir", lab.dir.to_str().unwrap()],
    );
    let late_active = lab.repo.aigit_raw(
        &lab.repo.repo,
        &[
            "card",
            "retry",
            &id,
            "--expect",
            initial,
            "--wait",
            "quota",
            "--check-at",
            &future,
            "--order-at",
            "0",
        ],
        &[],
        None,
    );
    assert_ne!(late_active.code, 0);
    assert_eq!(late_active.json["error"], "changed");
    let current = lab.show(&id);
    assert_eq!(current["state"], "active");
    assert!(current["wait"].is_null());

    // 4. 停止后，旧一轮 retry 被拒。
    lab.repo.aigit(&lab.repo.repo, &["card", "stop", &id]);
    let late_stopped = lab.repo.aigit_raw(
        &lab.repo.repo,
        &[
            "card",
            "retry",
            &id,
            "--expect",
            lab.show(&id)["dispatch_revision"].as_str().unwrap(),
            "--wait",
            "quota",
            "--check-at",
            &future,
        ],
        &[],
        None,
    );
    assert_ne!(late_stopped.code, 0);
    assert_eq!(late_stopped.json["error"], "not_active");
    let stopped = lab.show(&id);
    assert_eq!(stopped["state"], "paused");
    assert!(stopped["wait"].is_null());
}

fn refresh(repo: &TestRepo) -> RunOut {
    repo.aigit_raw(
        &repo.repo,
        &["card", "multi-facts"],
        &[],
        Some(
            json!({"protocol": 1, "op": "refresh"})
                .to_string()
                .as_bytes(),
        ),
    )
}

#[test]
fn cross_machine_facts_show_wait_support_remote_continue_and_clear_on_move() {
    let (_seed, [a, b, c]) = machines(
        "card-wait-multi",
        "seed",
        ["alpha", "beta", "gamma"],
        &[],
        &["--drafts"],
    );
    for repo in [&c, &b, &a] {
        sync(repo);
    }

    // 1. 甲发给乙，乙开工后进入定时等待。
    let sent = a.aigit(
        &a.repo,
        &[
            "card",
            "new",
            "--goal",
            "跨机等额度",
            "--on",
            "beta",
            "--to",
            "codex",
            "--model",
            "m1",
            "--effort",
            "high",
        ],
    );
    let id = sent["card"]["id"].as_str().unwrap().to_owned();
    sync(&a);
    sync(&b);

    let dir = b.repo.to_str().unwrap();
    b.aigit(&b.repo, &["card", "start", &id, "--dir", dir]);
    let check_at = now() + 1800;
    let check_arg = check_at.to_string();
    b.aigit(
        &b.repo,
        &[
            "card",
            "retry",
            &id,
            "--expect",
            b.aigit(&b.repo, &["card", "show", &id])["card"]["dispatch_revision"]
                .as_str()
                .unwrap(),
            "--wait",
            "quota",
            "--check-at",
            &check_arg,
        ],
    );

    // 校验跨机事实保持 format = 2 且带上 wait。
    let raw_fact = b.git(&b.repo, &["cat-file", "blob", REF]);
    let snap: Value = serde_json::from_str(&raw_fact).unwrap();
    assert_eq!(snap["format"], 2);
    let fact_card = snap["cards"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == id)
        .unwrap();
    assert_eq!(fact_card["wait"]["reason"], "quota");
    assert_eq!(fact_card["wait"]["check_at"], check_at);

    // 2. 同步到甲和丙：两台机器都能看到 wait 原因和时间（show、ls、status）。
    sync(&b);
    sync(&a);
    sync(&c);

    for repo in [&a, &c] {
        let shown = repo.aigit(&repo.repo, &["card", "show", &id])["card"].clone();
        assert_eq!(shown["state"], "waiting", "{shown}");
        assert_eq!(shown["wait"]["reason"], "quota", "{shown}");
        assert_eq!(shown["wait"]["check_at"], check_at, "{shown}");

        let ls_plain = repo.aigit_plain(&repo.repo, &["card", "ls"], &[], None);
        assert_eq!(ls_plain.code, 0, "{ls_plain:?}");
        assert!(ls_plain.out.contains("等 quota"), "{}", ls_plain.out);
        assert!(ls_plain.out.contains("UTC"), "{}", ls_plain.out);
    }
    let status_a = a.aigit(&a.repo, &["card", "status", "--all-machines"]);
    assert_eq!(status_a["sent"][0]["wait"]["reason"], "quota");
    assert_eq!(status_a["sent"][0]["wait"]["check_at"], check_at);

    // 3. 甲远程提前 continue，乙收到后清掉 wait 并确认同步回甲。
    a.aigit(&a.repo, &["card", "continue", &id, "--say", "远端提前续"]);
    sync(&a);
    sync(&b);
    assert_eq!(refresh(&b).code, 0);
    sync(&b);
    sync(&a);
    let over = b.aigit(&b.repo, &["card", "show", &id])["card"].clone();
    assert_eq!(over["state"], "waiting");
    assert!(over["wait"].is_null());
    assert_eq!(over["order"]["say"], "远端提前续");
    let here = a.aigit(&a.repo, &["card", "show", &id])["card"].clone();
    assert!(here["wait"].is_null(), "{here}");

    // 4. 乙再次开工并进入等待，然后换机到丙：换机时清掉 wait，丙接手后直接可开工。
    b.aigit(&b.repo, &["card", "start", &id, "--dir", dir]);
    b.aigit(
        &b.repo,
        &[
            "card",
            "retry",
            &id,
            "--expect",
            b.aigit(&b.repo, &["card", "show", &id])["card"]["dispatch_revision"]
                .as_str()
                .unwrap(),
            "--wait",
            "quota",
            "--check-at",
            &check_arg,
        ],
    );
    b.aigit(&b.repo, &["card", "move", &id, "--on", "gamma"]);
    let moved_b = b.aigit(&b.repo, &["card", "show", &id])["card"].clone();
    assert!(moved_b["wait"].is_null(), "{moved_b}");
    sync(&b);
    sync(&c);
    let adopted_c = c.aigit(&c.repo, &["card", "show", &id])["card"].clone();
    assert_eq!(adopted_c["state"], "waiting");
    assert!(adopted_c["wait"].is_null(), "{adopted_c}");
    let claimed_c = c.aigit(
        &c.repo,
        &["card", "start", &id, "--dir", c.repo.to_str().unwrap()],
    );
    assert_eq!(claimed_c["card"]["state"], "active");
}

#[test]
fn launch_reports_are_bound_to_the_current_execution_and_original_session() {
    let lab = Lab::new("launch-report");
    let id = lab.new_dispatched("核对续做身份");
    let first = lab.start_with_session(&id, "s1");
    let report = |dir: &Path, card: &str, execution: &Value, body: Value| {
        lab.repo.aigit_raw(
            dir,
            &["card", "launched"],
            &[
                ("AIGIT_CARD_ID", card),
                ("AIGIT_CARD_EXECUTION", execution.as_str().unwrap()),
            ],
            Some(body.to_string().as_bytes()),
        )
    };
    let token = &first["execution"];
    let evidence = json!({"protocol":1,"host":"codex","session":"s1","model":"m1","effort":"high","speed":"fast","confirmed":true});
    for (dir, host, session) in [
        (&lab.repo.repo, "codex", "s1"),
        (&lab.dir, "other", "s1"),
        (&lab.dir, "codex", "s2"),
    ] {
        let mut wrong = evidence.clone();
        wrong["host"] = json!(host);
        wrong["session"] = json!(session);
        let out = report(dir, &id, token, wrong);
        assert_eq!(out.json["error"], "changed", "{out:?}");
    }
    let out = report(&lab.dir, &id, token, evidence.clone());
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(lab.show(&id)["launch"]["confirmed"], true);
    lab.repo.aigit(&lab.repo.repo, &["card", "stop", &id]);
    lab.repo.aigit(
        &lab.repo.repo,
        &["card", "continue", &id, "--speed", "standard"],
    );
    let second = lab.start_with_session(&id, "s1");
    assert_ne!(second["execution"], *token);
    assert_eq!(lab.show(&id)["launch"]["confirmed"], false);
    let stale = report(&lab.dir, &id, token, evidence.clone());
    assert_eq!(stale.json["error"], "changed", "{stale:?}");
    let mismatch = report(&lab.dir, &id, &second["execution"], evidence);
    assert_eq!(mismatch.code, 0, "{mismatch:?}");
    let current = lab.show(&id);
    assert_eq!(current["launch"]["confirmed"], false);
    assert_eq!(current["launch"]["speed"], "fast");
    assert_eq!(current["launch"]["reason"], "mismatch");
}
