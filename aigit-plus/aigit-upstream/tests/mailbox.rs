//! `docs/plus/upstream/README.md` 的“要测的情况”7 和信箱的规则：服务器上的插件用
//! `aigit upstream at` 给别的机器上的目录放一条 aigit 命令；那台机器在那个目录里
//! 跑，同一封取两次只跑一次；目录没了是 `dir_gone`；没记着目录是 `dir_unknown`。

mod common;
use common::World;
use serde_json::json;

fn at(w: &World, change: &str, args: &[&str]) -> common::RunOut {
    let mut full = vec!["upstream", "at", change, "--json", "--"];
    full.extend_from_slice(args);
    w.aigit(&w.server, &full)
}

#[test]
fn mail_runs_once_in_the_directory_on_its_machine() {
    let w = World::new("mail");
    let a = w.machine("alpha");
    let b = w.machine("beta");
    w.edit(&a, "f0.txt", 1, "a");
    w.sync(&a);
    w.sync(&b);
    let change = w.change(&a);
    let r = at(&w, &change, &["count", "hello"]);
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    let id = r.json["mail"].as_i64().expect("放进了信箱");
    w.sync(&b);
    assert!(w.count_log().is_empty(), "别的机器不跑");
    w.sync(&a);
    let wt = a.wt.canonicalize().unwrap();
    assert_eq!(
        w.count_log(),
        [format!("hello {}", wt.display())],
        "在那个目录里跑了一次"
    );

    // 服务器没收到回报（比如回报丢了），同一封又取到一次：不再跑。
    let db = w.server.join("aigit/upstream/mail.db");
    let conn = rusqlite::Connection::open(db).unwrap();
    conn.execute("UPDATE mail SET state='new' WHERE id=?1", [id])
        .unwrap();
    w.sync(&a);
    assert_eq!(w.count_log().len(), 1, "同一封只跑一次");
    let st = w.aigit(&w.server, &["upstream", "status", "--json"]).json;
    assert_eq!(st["mail"], json!([]), "都回报了：{st}");
}

#[test]
fn a_gone_directory_and_an_unknown_one_are_said() {
    let w = World::new("mail-gone");
    let a = w.machine("alpha");
    w.edit(&a, "f0.txt", 1, "a");
    w.sync(&a);
    let change = w.change(&a);
    // 改动交上来的目录记着，但目录已经没了。
    let r = at(&w, &change, &["count", "late"]);
    assert_eq!(r.code, 0, "{}", r.out);
    w.git(
        &a.repo,
        &["worktree", "remove", "--force", a.wt.to_str().unwrap()],
    );
    w.sync(&a);
    assert!(w.count_log().is_empty());
    let st = w.aigit(&w.server, &["upstream", "status", "--json"]).json;
    assert_eq!(st["mail"][0]["state"], "dir_gone", "{st}");
    assert!(
        st["alarms"]
            .as_array()
            .is_some_and(|a| a.iter().any(|x| x["state"] == "dir_gone")),
        "dir_gone 信应出现在顶层 alarms：{st}"
    );

    // 没说是从哪个目录交上来的改动：不知道送到哪里。
    let src = w.root.join("src");
    std::fs::write(src.join("x.txt"), "x\n").unwrap();
    let id = "0123456789abcdef0123456789abcdef";
    w.git(
        &src,
        &["fetch", "-q", w.server.to_str().unwrap(), "refs/aigit/main"],
    );
    w.git(&src, &["checkout", "-q", "FETCH_HEAD"]);
    std::fs::write(src.join("x.txt"), "x\n").unwrap();
    w.git(&src, &["add", "x.txt"]);
    let msg = format!("by hand\n\nAigit-Change: {id}");
    w.git(&src, &["commit", "-q", "-m", &msg]);
    let v = w.git(&src, &["rev-parse", "HEAD"]);
    w.git(
        &src,
        &[
            "push",
            "-q",
            w.server.to_str().unwrap(),
            &format!("{v}:refs/aigit/v/{id}/{v}"),
        ],
    );
    let req = json!({"op": "publish", "change": id, "commit": v}).to_string();
    let p = w.aigit_in(&w.server, &["request"], Some(&req));
    assert_eq!(p.code, 0, "{}", p.out);
    let r = at(&w, id, &["count", "x"]);
    assert_ne!(r.code, 0);
    assert_eq!(r.json["error"], "dir_unknown", "{}", r.out);
}

#[test]
fn crashed_and_failed_mail_never_ack_done_and_surface_in_alarms() {
    let w = World::new("mail-crash-fail");
    let a = w.machine("alpha");
    w.edit(&a, "f0.txt", 1, "a");
    w.sync(&a);
    let change = w.change(&a);

    // 1. 模拟跑信中途本机服务被杀：本机库里留着 state='running'。
    let r = at(&w, &change, &["count", "interrupted"]);
    assert_eq!(r.code, 0, "{}", r.out);
    let id_aborted = r.json["mail"].as_i64().unwrap();
    let box_id = aigit_upstream::mail::MailBox::open(&w.server.join("aigit"))
        .unwrap()
        .box_id()
        .unwrap();
    let local_state = aigit_upstream::local::State::open(&a.repo.join(".git/aigit")).unwrap();
    assert!(local_state.take_mail(&box_id, id_aborted).unwrap());

    w.sync(&a);
    assert!(w.count_log().is_empty(), "中断的信不能再跑第二遍");
    let (st_local, _, reported) = local_state
        .mail_result(&box_id, id_aborted)
        .unwrap()
        .unwrap();
    assert_eq!(
        st_local, "aborted",
        "本机必须如实记为 aborted，不能记成 done"
    );
    assert!(reported);

    let st = w.aigit(&w.server, &["upstream", "status", "--json"]).json;
    assert!(
        st["mail"].as_array().is_some_and(|l| l
            .iter()
            .any(|m| m["id"] == id_aborted && m["state"] == "aborted")),
        "服务器 status.mail 应留着 aborted 的信：{st}"
    );
    assert!(
        st["alarms"].as_array().is_some_and(|l| l
            .iter()
            .any(|x| x["mail"] == id_aborted && x["state"] == "aborted")),
        "服务器顶层 alarms 应暴露 aborted 信：{st}"
    );

    // 2. 跑失败的信（不存在的子命令）：记为 failed，并出现在顶层 alarms。
    let r = at(&w, &change, &["definitely-not-a-subcommand"]);
    assert_eq!(r.code, 0, "{}", r.out);
    let id_failed = r.json["mail"].as_i64().unwrap();
    w.sync(&a);
    let st = w.aigit(&w.server, &["upstream", "status", "--json"]).json;
    assert!(
        st["mail"].as_array().is_some_and(|l| l
            .iter()
            .any(|m| m["id"] == id_failed && m["state"] == "failed")),
        "服务器 status.mail 应留着 failed 的信：{st}"
    );
    assert!(
        st["alarms"].as_array().is_some_and(|l| l
            .iter()
            .any(|x| x["mail"] == id_failed && x["state"] == "failed")),
        "服务器顶层 alarms 应暴露 failed 信：{st}"
    );
}

// 回归 #54：服务器仓 `aigit upstream status` 首次查完 `machine` 后写入缓存，后续调用不再起
// `aigit request main`；信箱只经部分索引查未完成信，耗时不随历史已完成信件数增长。
#[test]
fn server_status_caches_machine_id_and_ignores_done_mail_volume() {
    let w = World::new("status-perf");
    let first = w.aigit(&w.server, &["upstream", "status", "--json"]).json;
    let machine = first["machine"]
        .as_str()
        .expect("首次 status 应查到 machine")
        .to_string();
    let state = aigit_upstream::local::State::open(&w.server.join("aigit")).unwrap();
    assert_eq!(
        state.meta(aigit_upstream::machine::MACHINE_KEY).unwrap(),
        Some(machine.clone()),
        "服务器仓首次 status 后应缓存 machine，后续不再起 aigit request main"
    );

    // 灌入大量已完成信件 + 3 封未完成信件（默认 5000 封，全量 20000 封）。
    let done_count = if common::expensive() { 20_000 } else { 5_000 };
    let mb = aigit_upstream::mail::MailBox::open(&w.server.join("aigit")).unwrap();
    drop(mb);
    let conn = rusqlite::Connection::open(w.server.join("aigit/upstream/mail.db")).unwrap();
    let args = json!(["agent", "tell", "--key", "aigit-test", "--text", "fix"]).to_string();
    let tx = conn.unchecked_transaction().unwrap();
    {
        let mut ins = tx
            .prepare("INSERT INTO mail(machine, change, path, args, state, result, created, updated) VALUES(?1, ?2, ?3, ?4, ?5, ?6, 1700000000, 1700000001)")
            .unwrap();
        for i in 0..done_count {
            ins.execute(rusqlite::params![
                format!("m{}", i % 5),
                format!("{i:032x}"),
                "/work/wt",
                &args,
                "done",
                "ok"
            ])
            .unwrap();
        }
        let now = aigit_plugin_kit::now();
        let mut ins_undone = tx
            .prepare("INSERT INTO mail(machine, change, path, args, state, result, created, updated) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)")
            .unwrap();
        for st in ["new", "failed", "aborted"] {
            ins_undone
                .execute(rusqlite::params![
                    "m0",
                    "b".repeat(32),
                    "/work/wt",
                    &args,
                    st,
                    "sample",
                    now
                ])
                .unwrap();
        }
    }
    tx.commit().unwrap();
    drop(conn);

    // 把 AIGIT_EXE 换成不存在的路径：若 status 再次起 `aigit request main` 会直接丢掉 machine 或失败。
    let mut times = vec![];
    let mut last = serde_json::Value::Null;
    for _ in 0..5 {
        let t0 = std::time::Instant::now();
        let out = w
            .cmd(
                std::path::Path::new(env!("CARGO_BIN_EXE_aigit-upstream")),
                &w.server,
            )
            .args(["status", "--json"])
            .env("AIGIT_EXE", w.root.join("no-such-aigit"))
            .output()
            .unwrap();
        times.push(t0.elapsed());
        assert!(
            out.status.success(),
            "后续 status 不应再依赖 aigit 进程：{}",
            String::from_utf8_lossy(&out.stderr)
        );
        last = serde_json::from_slice(&out.stdout).unwrap();
    }
    times.sort();
    let median = times[times.len() / 2];
    eprintln!(
        "server `aigit-upstream status` ({done_count} done + 3 undone): median={median:?}, all={times:?}"
    );
    assert_eq!(last["machine"], machine.as_str());
    assert_eq!(last["mail"].as_array().map(Vec::len), Some(3), "{last}");
    assert_eq!(last["alarms"].as_array().map(Vec::len), Some(2), "{last}");
    assert!(
        median < std::time::Duration::from_millis(500),
        "有 {done_count} 条已完成信时 status 中位耗时不应随历史线性膨胀：{median:?}"
    );
}

// 回归 M15：
// 1. 本机 `aigit upstream status` 暴露本机 `state.db` 中尚未回报的 `running`/`aborted` 信；
// 2. 服务器 `aigit upstream status` 对停在 `new`（或 `taken`）超过 `alarmAfter` 的信报滞留警报。
#[test]
fn m15_local_unreported_mail_and_server_stale_mail_surface_in_status() {
    let w = World::new("m15-mail-alarms");
    let a = w.machine("alpha");
    w.edit(&a, "f0.txt", 1, "a");
    w.sync(&a);
    let ca = w.change(&a);

    // 1. 服务器放一封新信，刚放进去时（默认 alarmAfter=300s）不应报滞留警报。
    let r = at(&w, &ca, &["count", "stale-check"]);
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    let id = r.json["mail"].as_i64().unwrap();
    let srv_fresh = w.aigit(&w.server, &["upstream", "status", "--json"]).json;
    assert!(
        !srv_fresh["alarms"]
            .as_array()
            .unwrap()
            .iter()
            .any(|x| x["kind"] == format!("mail:stale:{id}")),
        "刚放进信箱的新信不应立刻报滞留：{srv_fresh}"
    );

    // 把服务器 alarmAfter 设为 60 并把该信的 created 回调 600 秒：服务器必须报 mail:stale:<id>。
    w.git(&w.server, &["config", "aigit-upstream.alarmAfter", "60"]);
    let old = aigit_plugin_kit::now() - 600;
    let srv_conn = rusqlite::Connection::open(w.server.join("aigit/upstream/mail.db")).unwrap();
    srv_conn
        .execute(
            "UPDATE mail SET created=?1 WHERE id=?2",
            rusqlite::params![old, id],
        )
        .unwrap();
    drop(srv_conn);

    let srv_stale = w.aigit(&w.server, &["upstream", "status", "--json"]).json;
    assert!(
        srv_stale["alarms"]
            .as_array()
            .unwrap()
            .iter()
            .any(|x| x["kind"] == format!("mail:stale:{id}") && x["mail"] == id),
        "超过 alarmAfter 仍为 new 的信必须报 mail:stale:{id}：{srv_stale}"
    );
    let d_stale = w.aigit(
        &w.server,
        &["upstream", "dismiss", &format!("mail:stale:{id}"), "--json"],
    );
    assert_ne!(d_stale.code, 0);
    assert_eq!(d_stale.json["error"], "cannot_dismiss", "{}", d_stale.out);

    // 2. 本机模拟跑信中途崩溃（state='running', reported=0）：同步回报前本机 status 必须可见。
    let box_id = aigit_upstream::mail::MailBox::open(&w.server.join("aigit"))
        .unwrap()
        .box_id()
        .unwrap();
    let local_state = aigit_upstream::local::State::open(&a.repo.join(".git/aigit")).unwrap();
    assert!(local_state.take_mail(&box_id, id).unwrap());
    let local_running = w.aigit(&a.repo, &["upstream", "status", "--json"]).json;
    assert!(
        local_running["alarms"]
            .as_array()
            .unwrap()
            .iter()
            .any(|x| x["kind"] == format!("local_mail:running:{id}") && x["state"] == "running"),
        "本机未回报的 running 信必须出现在本机 status.alarms：{local_running}"
    );

    // 模拟本机已标为 aborted 但尚未回报服务器（reported=0）：本机 status 应报 local_mail:aborted:<id>。
    local_state
        .finish_mail(&box_id, id, "aborted", "中断测试")
        .unwrap();
    let local_aborted = w.aigit(&a.repo, &["upstream", "status", "--json"]).json;
    assert!(
        local_aborted["alarms"]
            .as_array()
            .unwrap()
            .iter()
            .any(|x| x["kind"] == format!("local_mail:aborted:{id}") && x["state"] == "aborted"),
        "本机未回报的 aborted 信必须出现在本机 status.alarms：{local_aborted}"
    );

    // 同步回报成功后：本机 local_mail:* 消失，服务器从 mail:stale 变为 mail:aborted。
    w.sync(&a);
    let local_after = w.aigit(&a.repo, &["upstream", "status", "--json"]).json;
    assert!(
        !local_after["alarms"]
            .as_array()
            .unwrap()
            .iter()
            .any(|x| x["kind"]
                .as_str()
                .is_some_and(|k| k.starts_with("local_mail:"))),
        "回报成功后本机 local_mail:* 应消失：{local_after}"
    );
    let srv_after = w.aigit(&w.server, &["upstream", "status", "--json"]).json;
    assert!(
        srv_after["alarms"]
            .as_array()
            .unwrap()
            .iter()
            .any(|x| x["kind"] == format!("mail:aborted:{id}")),
        "服务器应转为 mail:aborted:{id}：{srv_after}"
    );
    assert!(
        !srv_after["alarms"]
            .as_array()
            .unwrap()
            .iter()
            .any(|x| x["kind"] == format!("mail:stale:{id}")),
        "回报后不应再报 mail:stale:{id}：{srv_after}"
    );
}
