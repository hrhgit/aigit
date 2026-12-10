//! 回归 #26-3（服务器关掉本机改动）与 #70（统一清除一次性警报与 revert 自动清 cancel_late）。

mod common;
use common::{Mach, World};

fn land(w: &World, m: &Mach) {
    w.ok(&m.wt, &["land", "--no-wait"]);
    w.local_queue_run(m);
}

// #26-3：服务器上直接关掉本机发的改动。
// - 本机最新版等于已送出版本且无在途请求：本机跟着关，不报警。
// - 本机有还没送出的新版本：不关改动，记一条 server_closed:<改动> 警报；本机手动关闭并同步后清警。
// - 本机最新版等于已送出版本但有在途请求：先不关，请求结束后下次同步跟着关。
#[test]
fn server_closing_local_change_follows_or_alarms() {
    // 场景 A：无未送新版本、无在途请求 -> 本机跟着关。
    let w = World::new("srv-close-follow");
    let a = w.machine("alpha");
    w.edit(&a, "f0.txt", 1, "v1");
    let ca = w.change(&a);
    w.sync(&a);
    assert_eq!(w.ok(&w.server, &["show", &ca])["change"]["state"], "open");

    w.ok(&w.server, &["close", &ca]);
    assert_eq!(w.ok(&w.server, &["show", &ca])["change"]["state"], "closed");

    w.sync(&a);
    let shown = w.ok(&a.repo, &["show", &ca]);
    assert_eq!(
        shown["change"]["state"], "closed",
        "服务器关掉本机改动且无未送新版本时，本机应跟着关：{shown}"
    );
    assert_eq!(shown["change"]["close_reason"], "closed", "{shown}");
    let st = w.aigit(&a.repo, &["upstream", "status", "--json"]).json;
    assert_eq!(
        st["alarms"],
        serde_json::json!([]),
        "自动跟着关不应报警：{st}"
    );

    // 再同步一次保持幂等、不报警。
    w.sync(&a);
    let st = w.aigit(&a.repo, &["upstream", "status", "--json"]).json;
    assert_eq!(st["alarms"], serde_json::json!([]), "{st}");

    // 场景 B：本机有还没送出的新版本 -> 不关改动，记一条 server_closed:<改动> 警报。
    let w = World::new("srv-close-unsent");
    let a = w.machine("alpha");
    w.edit(&a, "f0.txt", 1, "v1");
    let ca = w.change(&a);
    w.sync(&a);

    w.ok(&w.server, &["close", &ca]);
    let v2 = w.edit(&a, "f0.txt", 2, "v2-unsent")["published"]
        .as_str()
        .unwrap()
        .to_string();

    w.sync(&a);
    let shown = w.ok(&a.repo, &["show", &ca]);
    assert_eq!(
        shown["change"]["state"], "open",
        "本机有未送出新版本时不能静默关闭改动：{shown}"
    );
    assert_eq!(shown["version"]["commit"], v2.as_str(), "{shown}");
    let st = w.aigit(&a.repo, &["upstream", "status", "--json"]).json;
    let alarm_kind = format!("server_closed:{ca}");
    assert!(
        st["alarms"]
            .as_array()
            .is_some_and(|l| l.iter().any(|x| x["kind"] == alarm_kind.as_str())),
        "本机有未送新版本时应记 {alarm_kind} 警报：{st}"
    );

    // 本机手动关闭改动并同步 -> 警报清除。
    w.ok(&a.repo, &["close", &ca]);
    w.sync(&a);
    let st = w.aigit(&a.repo, &["upstream", "status", "--json"]).json;
    assert!(
        !st["alarms"]
            .as_array()
            .is_some_and(|l| l.iter().any(|x| x["kind"] == alarm_kind.as_str())),
        "本机关掉改动并同步后应清除 {alarm_kind} 警报：{st}"
    );

    // 场景 C：本机最新版等于已送出版本，但有在途落地请求 -> 请求未结束前不关，结束后跟着关。
    let w = World::new("srv-close-inflight");
    let a = w.machine("alpha");
    w.edit(&a, "f0.txt", 1, "v1");
    let ca = w.change(&a);
    w.sync(&a);

    // 本机发起落地但尚未跑完队列（AIGIT_NO_RUNNER=1，此时在途）。
    w.ok(&a.wt, &["land", "--no-wait"]);
    let close_req =
        serde_json::json!({"op": "close", "change": ca, "reason": "superseded"}).to_string();
    assert_eq!(
        w.aigit_in(&w.server, &["request"], Some(&close_req)).code,
        0
    );
    w.sync(&a);
    assert_eq!(
        w.ok(&a.repo, &["show", &ca])["change"]["state"],
        "open",
        "有在途请求时不应提前关改动"
    );

    // 推进本机队列 -> 同步送到服务器被以 closed 拒绝 -> 本机队列收尾成 rejected -> 下次同步跟着关。
    w.local_queue_run(&a);
    w.sync(&a);
    w.local_queue_run(&a);
    assert_eq!(w.local_entries(&a)[0]["state"], "rejected");
    w.sync(&a);
    let shown = w.ok(&a.repo, &["show", &ca]);
    assert_eq!(
        shown["change"]["state"], "closed",
        "在途请求结束后同步应跟着关改动：{shown}"
    );
    assert_eq!(shown["change"]["close_reason"], "superseded");

    // 场景 D：已送到服务器的在途请求被服务器 aigit close 自动取消 -> 同步后本机取消请求并跟着关。
    let w = World::new("srv-close-cancel-inflight");
    let a = w.machine("alpha");
    w.edit(&a, "f0.txt", 1, "v1");
    let ca = w.change(&a);
    land(&w, &a);
    w.sync(&a);
    w.ok(&w.server, &["close", &ca]);
    w.sync(&a);
    assert_eq!(w.local_entries(&a)[0]["state"], "canceled");
    assert_eq!(
        w.ok(&a.repo, &["show", &ca])["change"]["state"],
        "closed",
        "服务器关改动并取消队列后，本机应同步取消并跟着关"
    );
}

// #70：aigit upstream dismiss <kind>|--all 清除一次性警报（cancel_late:* 与异常 mail:*），
// 保留服务器 mail.db 审计记录；显式拒绝状态型警报与状态为 new 的信。
#[test]
fn dismiss_clears_one_shot_alarms_and_refuses_state_or_new_mail() {
    let w = World::new("dismiss-alarms");
    let a = w.machine("alpha");

    // 1. 制造本机 cancel_late:* 警报（断网发起取消 -> cancel_pending -> 服务器落地 -> 恢复同步）。
    w.edit(&a, "f0.txt", 1, "late-1");
    land(&w, &a);
    w.sync(&a);
    let entry = w.local_entries(&a)[0]["entry"].to_string();
    let good_url = w.git(&a.repo, &["config", "remote.origin.url"]);
    w.git(
        &a.repo,
        &["config", "remote.origin.url", "/no/such/repo.git"],
    );
    let pend = w.aigit(&a.repo, &["queue", "cancel", &entry, "--json"]);
    assert_eq!(pend.json["error"], "cancel_pending", "{}", pend.out);
    w.server_queue_run();
    w.git(&a.repo, &["config", "remote.origin.url", &good_url]);
    w.sync(&a);

    let st = w.aigit(&a.repo, &["upstream", "status", "--json"]).json;
    let late_kind = st["alarms"]
        .as_array()
        .unwrap()
        .iter()
        .find_map(|x| x["kind"].as_str().filter(|k| k.starts_with("cancel_late:")))
        .expect("应有 cancel_late 警报")
        .to_string();

    // 顺手再制造一个状态型警报（not_installed）验证 dismiss 拒绝清状态型警报，--all 也保留它。
    w.git(&a.repo, &["config", "--local", "aigit.landHere", "true"]);
    w.sync(&a);
    for state_kind in [
        "offline",
        "not_installed",
        "rewound",
        "main_conflict",
        "apart",
        "protocol",
        "send:deadbeef",
        "server_closed:deadbeef",
    ] {
        let r = w.aigit(&a.repo, &["upstream", "dismiss", state_kind, "--json"]);
        assert_ne!(r.code, 0, "状态型警报 {state_kind} 必须拒绝：{:?}", r.out);
        assert_eq!(r.json["ok"], false, "{}", r.out);
        assert_eq!(r.json["error"], "cannot_dismiss", "{}", r.out);
        assert!(
            !r.json["message"].as_str().unwrap_or("").is_empty(),
            "应说明原因：{}",
            r.out
        );
    }

    // 单个清除 cancel_late:* 成功，status 不再显示它，not_installed 仍在。
    let r = w.aigit(&a.repo, &["upstream", "dismiss", &late_kind, "--json"]);
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    assert_eq!(r.json["ok"], true);
    assert_eq!(r.json["dismissed"], serde_json::json!([late_kind]));
    let st = w.aigit(&a.repo, &["upstream", "status", "--json"]).json;
    let kinds: Vec<&str> = st["alarms"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|x| x["kind"].as_str())
        .collect();
    assert!(!kinds.contains(&late_kind.as_str()), "{st}");
    assert!(kinds.contains(&"not_installed"), "{st}");

    // 再清同一条报 not_found。
    let again = w.aigit(&a.repo, &["upstream", "dismiss", &late_kind, "--json"]);
    assert_ne!(again.code, 0);
    assert_eq!(again.json["error"], "not_found");

    // 恢复 preLand，准备测服务器信箱警报。
    assert_eq!(w.aigit(&a.repo, &["upstream", "install"]).code, 0);
    w.sync(&a);

    // 2. 制造服务器 mail:aborted、mail:failed、mail:dir_gone 和一封仍是 new 的信。
    w.edit(&a, "f1.txt", 1, "for-mail");
    let ca = w.change(&a);
    let wt2 = w.root.join("alpha-w2");
    w.ok(&a.repo, &["connect", wt2.to_str().unwrap()]);
    let a2 = Mach {
        wt: wt2.clone(),
        ..a.clone()
    };
    w.edit(&a2, "f2.txt", 1, "for-dir-gone");
    let ca2 = w.change(&a2);
    w.sync(&a);

    let put = |cid: &str, args: &[&str]| -> i64 {
        let mut full = vec!["upstream", "at", cid, "--json", "--"];
        full.extend_from_slice(args);
        let r = w.aigit(&w.server, &full);
        assert_eq!(r.code, 0, "{} {}", r.out, r.err);
        r.json["mail"].as_i64().unwrap()
    };
    let id_aborted = put(&ca, &["count", "aborted"]);
    let box_id = aigit_upstream::mail::MailBox::open(&w.server.join("aigit"))
        .unwrap()
        .box_id()
        .unwrap();
    let local_state = aigit_upstream::local::State::open(&a.repo.join(".git/aigit")).unwrap();
    local_state.mark_mail_taken(&box_id, id_aborted).unwrap();
    let id_failed = put(&ca, &["no-such-subcmd"]);
    let id_gone = put(&ca2, &["count", "gone"]);
    w.git(
        &a.repo,
        &["worktree", "remove", "--force", wt2.to_str().unwrap()],
    );
    w.sync(&a);

    // 再放一封还没取走的 new 信。
    let id_new = put(&ca, &["count", "still-new"]);

    // 拒绝清除 new 的信（不论写成 mail:new:<id> 还是猜错状态 mail:failed:<id_new>）。
    for bad in [
        format!("mail:new:{id_new}"),
        format!("mail:failed:{id_new}"),
    ] {
        let r = w.aigit(&w.server, &["upstream", "dismiss", &bad, "--json"]);
        assert_ne!(r.code, 0, "新信 {bad} 必须拒绝：{}", r.out);
        assert_eq!(r.json["error"], "cannot_dismiss", "{}", r.out);
    }

    // 单个清除 mail:aborted:<id_aborted>。
    let aborted_kind = format!("mail:aborted:{id_aborted}");
    let r = w.aigit(&w.server, &["upstream", "dismiss", &aborted_kind, "--json"]);
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    assert_eq!(r.json["dismissed"], serde_json::json!([aborted_kind]));

    // status 跳过已清的 aborted，保留 failed、dir_gone 与 new。
    let srv = w.aigit(&w.server, &["upstream", "status", "--json"]).json;
    let alarm_kinds: Vec<&str> = srv["alarms"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|x| x["kind"].as_str())
        .collect();
    assert!(!alarm_kinds.contains(&aborted_kind.as_str()), "{srv}");
    assert!(
        alarm_kinds.contains(&format!("mail:failed:{id_failed}").as_str()),
        "{srv}"
    );
    assert!(
        alarm_kinds.contains(&format!("mail:dir_gone:{id_gone}").as_str()),
        "{srv}"
    );
    let mail_ids: Vec<i64> = srv["mail"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|m| m["id"].as_i64())
        .collect();
    assert!(!mail_ids.contains(&id_aborted), "{srv}");
    assert!(mail_ids.contains(&id_failed), "{srv}");
    assert!(mail_ids.contains(&id_gone), "{srv}");
    assert!(mail_ids.contains(&id_new), "{srv}");

    // 再用 --all 清掉剩下的 failed 与 dir_gone；new 信不受影响。
    let r = w.aigit(&w.server, &["upstream", "dismiss", "--all", "--json"]);
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    assert_eq!(
        r.json["dismissed"],
        serde_json::json!([
            format!("mail:failed:{id_failed}"),
            format!("mail:dir_gone:{id_gone}"),
        ])
    );
    let srv = w.aigit(&w.server, &["upstream", "status", "--json"]).json;
    assert_eq!(srv["alarms"], serde_json::json!([]), "{srv}");
    let mail_ids: Vec<i64> = srv["mail"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|m| m["id"].as_i64())
        .collect();
    assert_eq!(mail_ids, vec![id_new], "new 信仍保留：{srv}");

    // 审计记录必须留在 mail.db 里（状态原样保留且 dismissed > 0）。
    let mb = aigit_upstream::mail::MailBox::open(&w.server.join("aigit")).unwrap();
    let all = mb
        .list(&aigit_upstream::mail::MailFilter {
            all: true,
            ..Default::default()
        })
        .unwrap();
    for (id, want_state) in [
        (id_aborted, "aborted"),
        (id_failed, "failed"),
        (id_gone, "dir_gone"),
    ] {
        let rec = all.iter().find(|m| m.id == id).expect("保留审计");
        assert_eq!(rec.state, want_state);
        assert!(rec.dismissed > 0);
    }
    let rec_new = all.iter().find(|m| m.id == id_new).expect("保留 new 信");
    assert_eq!(rec_new.state, "new");
    assert_eq!(rec_new.dismissed, 0);
}

// #70：主干上已经 revert 掉的改动，cancel_late:* 在同步时自动清。
#[test]
fn reverted_landing_auto_clears_cancel_late_alarm_on_sync() {
    let w = World::new("cancel-late-revert");
    let a = w.machine("alpha");
    w.edit(&a, "f0.txt", 1, "oops");
    land(&w, &a);
    w.sync(&a);
    // 本机断网取消 -> cancel_pending -> 期间服务器落地 -> 联网同步记 cancel_late:<改动>@<版本>。
    let entry = w.local_entries(&a)[0]["entry"].to_string();
    let good_url = w.git(&a.repo, &["config", "remote.origin.url"]);
    w.git(
        &a.repo,
        &["config", "remote.origin.url", "/no/such/repo.git"],
    );
    let pend = w.aigit(&a.repo, &["queue", "cancel", &entry, "--json"]);
    assert_eq!(pend.json["error"], "cancel_pending", "{}", pend.out);
    w.server_queue_run();
    let landing = w.main_of(&w.server);
    w.git(&a.repo, &["config", "remote.origin.url", &good_url]);
    w.sync(&a);
    let st = w.aigit(&a.repo, &["upstream", "status", "--json"]).json;
    assert!(
        st["alarms"]
            .as_array()
            .is_some_and(|l| l.iter().any(|x| x["kind"]
                .as_str()
                .is_some_and(|k| k.starts_with("cancel_late:")))),
        "取消晚了应记 cancel_late：{st}"
    );

    // 还没 revert 前再同步一次，警报保持不消。
    w.sync(&a);
    let st = w.aigit(&a.repo, &["upstream", "status", "--json"]).json;
    assert!(
        st["alarms"]
            .as_array()
            .is_some_and(|l| l.iter().any(|x| x["kind"]
                .as_str()
                .is_some_and(|k| k.starts_with("cancel_late:")))),
        "未 revert 时 cancel_late 应保留：{st}"
    );

    // 服务器上 revert 掉这次落地 -> 本机同步后自动清掉 cancel_late。
    w.ok(&w.server, &["revert", &landing, "--no-wait"]);
    w.server_queue_run();
    w.sync(&a);
    let st = w.aigit(&a.repo, &["upstream", "status", "--json"]).json;
    assert_eq!(
        st["alarms"],
        serde_json::json!([]),
        "主干上已 revert 掉的改动，同步时应自动清掉 cancel_late：{st}"
    );
}

#[test]
fn dismiss_help_and_fallback_match_catalog_and_server_rejections_clear_on_sync() {
    let w = World::new("alarm-catalog-clear");
    let a = w.machine("alpha");

    // 1. `--help` 和未知 kind 兜底提示必须覆盖全部一次性警报类别（与清单一致，F-12 #9）。
    let help = w.aigit(&a.repo, &["upstream", "dismiss", "--help"]);
    assert_eq!(help.code, 0, "{} {}", help.out, help.err);
    let fallback = w.aigit(&a.repo, &["upstream", "dismiss", "no_such_alarm", "--json"]);
    assert_ne!(fallback.code, 0);
    assert_eq!(fallback.json["error"], "cannot_dismiss");
    let fallback_msg = fallback.json["message"].as_str().unwrap_or("");
    for token in [
        "cancel_late:*",
        "server_changed",
        "mailbox_reset",
        "machine_changed",
        "duplicate_machine:*",
        "mail:<failed|aborted|dir_gone|unknown>:<号>",
    ] {
        assert!(
            help.out.contains(token),
            "dismiss --help 缺少 {token}：{}",
            help.out
        );
        assert!(
            fallback_msg.contains(token),
            "dismiss 兜底提示缺少 {token}：{fallback_msg}"
        );
    }

    // 2. 客户端记下的 lands_here_disabled 和 role_conflict 警报，下一轮同步成功即自动清掉（一.6）。
    let st_db = aigit_upstream::local::State::open(&a.repo.join(".git/aigit")).unwrap();
    let now = aigit_plugin_kit::now();
    st_db
        .alarm("lands_here_disabled", "服务器临时关闭落地", now)
        .unwrap();
    st_db
        .alarm("role_conflict", "服务器临时角色错", now)
        .unwrap();
    drop(st_db);
    w.sync(&a);
    let st = w.aigit(&a.repo, &["upstream", "status", "--json"]).json;
    assert_eq!(
        st["alarms"],
        serde_json::json!([]),
        "同步成功后 lands_here_disabled / role_conflict 必须自动清除：{st}"
    );
}
