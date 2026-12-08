//! 本机服务：`docs/plus/upstream/README.md` “要测的情况”11（服务器来的信一两秒内到目录），
//! 断了按退避重连、连不上久了记警报，被告诉事件时自己拉起。

mod common;
use common::{Mach, World};
use std::time::{Duration, Instant};

/// 测完（包括失败时）把本机服务停掉。
struct Running<'a>(&'a World, Mach);

impl Drop for Running<'_> {
    fn drop(&mut self) {
        let _ = self.0.aigit(&self.1.repo, &["upstream", "stop"]);
    }
}

fn wait_for(what: &str, limit: Duration, mut done: impl FnMut() -> bool) -> Duration {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < limit, "等了 {limit:?} 还没有：{what}");
        std::thread::sleep(Duration::from_millis(50));
    }
    start.elapsed()
}

fn status(w: &World, m: &Mach) -> serde_json::Value {
    w.aigit(&m.repo, &["upstream", "status", "--json"]).json
}

// 11. 本机服务在跑：服务器放进信箱的话一两秒内在那个目录里说出来。
#[test]
fn mail_reaches_the_directory_within_seconds() {
    let w = World::new("daemon-mail");
    let a = w.machine("alpha");
    w.edit(&a, "f0.txt", 1, "a");
    w.sync(&a);
    let r = w.aigit(&a.repo, &["upstream", "start", "--json"]);
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    let _guard = Running(&w, a.clone());
    assert!(status(&w, &a)["running"].is_u64());
    let change = w.change(&a);
    let r = w.aigit(
        &w.server,
        &["upstream", "at", &change, "--", "count", "now"],
    );
    assert_eq!(r.code, 0, "{}", r.err);
    let took = wait_for("信在目录里跑了", Duration::from_secs(10), || {
        !w.count_log().is_empty()
    });
    eprintln!("信从放进信箱到跑完用了 {took:?}");
    assert!(took < Duration::from_secs(4), "一两秒内到：{took:?}");
    // 别的机器上的改动也很快拿进来。
    let b = w.machine("beta");
    w.edit(&b, "f1.txt", 1, "b");
    w.sync(&b);
    let cb = w.change(&b);
    wait_for(
        "beta 的改动到了 alpha",
        Duration::from_secs(10),
        || w.aigit(&a.repo, &["show", &cb, "--json"]).code == 0,
    );
    let r = w.aigit(&a.repo, &["upstream", "stop", "--json"]);
    assert_eq!(r.json["stopped"], true, "{}", r.out);
    assert!(status(&w, &a)["running"].is_null());
}

// 连不上：本机服务一直重连，超过 alarmAfter 记警报；连上之后接着送和拿。
#[test]
fn reconnects_after_the_server_comes_back() {
    let w = World::new("daemon-reconnect");
    let a = w.machine("alpha");
    w.edit(&a, "f0.txt", 1, "a");
    w.sync(&a);
    let url = w.server.to_string_lossy().into_owned();
    let gone = w.root.join("gone.git").to_string_lossy().into_owned();
    w.git(&a.repo, &["remote", "set-url", "origin", &gone]);
    w.git(&a.repo, &["config", "aigit-upstream.alarmAfter", "0"]);
    assert_eq!(w.aigit(&a.repo, &["upstream", "start"]).code, 0);
    let _guard = Running(&w, a.clone());
    wait_for("记了连不上的警报", Duration::from_secs(10), || {
        status(&w, &a)["alarms"]
            .as_array()
            .is_some_and(|l| l.iter().any(|x| x["kind"] == "offline"))
    });
    w.git(&a.repo, &["remote", "set-url", "origin", &url]);
    w.edit(&a, "f0.txt", 2, "after");
    let change = w.change(&a);
    let want = w.ok(&a.wt, &["status"])["status"]["version"]["commit"]
        .as_str()
        .unwrap()
        .to_string();
    wait_for(
        "重连后新版本送上去了",
        Duration::from_secs(40),
        || {
            let s = w.aigit(&w.server, &["show", &change, "--json"]).json;
            s["version"]["commit"] == want.as_str()
        },
    );
    wait_for("警报撤了", Duration::from_secs(10), || {
        status(&w, &a)["alarms"] == serde_json::json!([])
    });
}

// 配了上游、被告诉事件时，本机服务自己起来；已经在跑就不再起一个。
#[test]
fn an_event_starts_the_service_once() {
    let mut w = World::new("daemon-auto");
    w.env.retain(|(k, _)| k != "AIGIT_UPSTREAM_NO_DAEMON");
    let a = w.machine("alpha");
    let _guard = Running(&w, a.clone());
    w.edit(&a, "f0.txt", 1, "a");
    w.ok(&a.repo, &["plugin", "run"]);
    wait_for("本机服务起来了", Duration::from_secs(10), || {
        status(&w, &a)["running"].is_u64()
    });
    let pid = status(&w, &a)["running"].clone();
    w.edit(&a, "f0.txt", 2, "b");
    w.ok(&a.repo, &["plugin", "run"]);
    assert_eq!(status(&w, &a)["running"], pid, "还是那一个");
    // 版本由它送上去。
    let change = w.change(&a);
    wait_for("送上去了", Duration::from_secs(10), || {
        w.aigit(&w.server, &["show", &change, "--json"]).code == 0
    });
}
