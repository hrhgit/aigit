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
