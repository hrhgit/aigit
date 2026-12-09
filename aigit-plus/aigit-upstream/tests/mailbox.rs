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

    // 服务器确认收到后，客户端应已删掉待报结果（信的状态以服务器 mail.db 为准）。
    let box_id = aigit_upstream::mail::MailBox::open(&w.server.join("aigit"))
        .unwrap()
        .box_id()
        .unwrap();
    let local_state = aigit_upstream::local::State::open(&a.repo.join(".git/aigit")).unwrap();
    assert!(
        local_state.mail_entry(&box_id, id).unwrap().is_none(),
        "服务器确认收到后客户端应删掉待报结果"
    );

    // 模拟回报在半路丢了（服务器还没收到回报，客户端仍留着待报结果），同一封又取到一次：不再跑，直接补报。
    let db = w.server.join("aigit/upstream/mail.db");
    let conn = rusqlite::Connection::open(db).unwrap();
    conn.execute("UPDATE mail SET state='new', claim='' WHERE id=?1", [id])
        .unwrap();
    local_state
        .finish_mail(&box_id, id, "done", "cached-ok")
        .unwrap();
    w.sync(&a);
    assert_eq!(w.count_log().len(), 1, "同一封只跑一次");
    assert!(
        local_state.mail_entry(&box_id, id).unwrap().is_none(),
        "补报确认后客户端应删掉待报结果"
    );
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

    // 1. 模拟跑信中途本机服务被杀：本机库里留着 state='taken'。
    let r = at(&w, &change, &["count", "interrupted"]);
    assert_eq!(r.code, 0, "{}", r.out);
    let id_aborted = r.json["mail"].as_i64().unwrap();
    let box_id = aigit_upstream::mail::MailBox::open(&w.server.join("aigit"))
        .unwrap()
        .box_id()
        .unwrap();
    let local_state = aigit_upstream::local::State::open(&a.repo.join(".git/aigit")).unwrap();
    local_state.mark_mail_taken(&box_id, id_aborted).unwrap();

    w.sync(&a);
    assert!(w.count_log().is_empty(), "中断的信不能再跑第二遍");
    assert!(
        local_state
            .mail_entry(&box_id, id_aborted)
            .unwrap()
            .is_none(),
        "服务器确认收到 aborted 后，客户端应删掉待报结果"
    );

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

// 回归 #54 与 M1：裸仓 `status` 不建库；`install --server`（或 `hello`）把 `server_machine` 缓存在
// `server.db`，后续 `aigit upstream status` 不再起 `aigit request main` 也不建 `state.db`；
// 信箱只经部分索引查未完成信，耗时不随历史已完成信件数增长。
#[test]
fn server_status_caches_machine_id_and_ignores_done_mail_volume() {
    let w = World::new("status-perf");
    let bare = w.aigit(&w.server, &["upstream", "status", "--json"]).json;
    let machine = bare["machine"]
        .as_str()
        .expect("首次 status 应查到 machine")
        .to_string();
    assert!(
        !w.server.join("aigit/upstream/state.db").exists()
            && !w.server.join("aigit/upstream/server.db").exists(),
        "裸仓只读 status 不得建 state.db 或 server.db"
    );

    w.aigit(&w.server, &["upstream", "install", "--server"]);
    assert!(
        !w.server.join("aigit/upstream/state.db").exists(),
        "服务器仓 install --server 不应建客户端 state.db"
    );
    let srv = aigit_upstream::server_state::ServerState::open_existing(&w.server.join("aigit"))
        .unwrap()
        .expect("install --server 应建 server.db");
    assert_eq!(
        srv.meta(aigit_upstream::server_state::SERVER_MACHINE_META)
            .unwrap(),
        Some(machine.clone()),
        "install --server 应在 server.db 缓存 server_machine，后续 status 不再起 aigit request main"
    );
    drop(srv);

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

    // 2. 本机模拟跑信中途崩溃（state='taken'）：同步回报前本机 status 必须可见。
    let box_id = aigit_upstream::mail::MailBox::open(&w.server.join("aigit"))
        .unwrap()
        .box_id()
        .unwrap();
    let local_state = aigit_upstream::local::State::open(&a.repo.join(".git/aigit")).unwrap();
    local_state.mark_mail_taken(&box_id, id).unwrap();
    let local_taken = w.aigit(&a.repo, &["upstream", "status", "--json"]).json;
    assert!(
        local_taken["alarms"]
            .as_array()
            .unwrap()
            .iter()
            .any(|x| x["kind"] == format!("local_mail:taken:{id}") && x["state"] == "taken"),
        "本机未回报的 taken 信必须出现在本机 status.alarms：{local_taken}"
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

// #37 / followups #105：
// 1. `aigit upstream mail show <号> --json` 返回精确终态与 `dismissed`（区分“被人 dismiss 的失败信”
//    和“已经跑完的 done 信”）；`mail ls` 默认列未完成未清除，`--all` / `--state` 可查历史审计；
// 2. `aigit upstream at` 本机命令失败时退出码非 0 且给出规范 `ok:false/error/message` JSON；
// 3. `aigit upstream at --stdin` 把标准输入透传给本机与远端目录里运行的 aigit 命令。
#[test]
fn mail_show_ls_distinguishes_dismissed_failures_and_at_supports_stdin_and_error_format() {
    let w = World::new("mail-receipt-stdin");
    let a = w.machine("alpha");
    w.edit(&a, "f0.txt", 1, "a");
    w.sync(&a);
    let ca = w.change(&a);

    // 放一个会回显标准输入到日志的小插件 `aigit-echoin`，用来验证本机和远端 stdin 透传。
    let stdin_log = w.root.join("stdin.log");
    common::write_exec(
        w.root.join("bin/aigit-echoin"),
        &format!(
            "#!/bin/sh\n{{ printf '%s|' \"$*\"; tr '\\n' ','; printf '\\n'; }} >> '{}'\necho '{{\"ok\":true}}'\n",
            stdin_log.display()
        ),
    );

    // 1. 远端 `at --stdin`：stdin 经信箱送到 alpha 并在目标目录里原样喂给 aigit 命令。
    let put_ok = w.aigit_in(
        &w.server,
        &[
            "upstream",
            "at",
            &ca,
            "--stdin",
            "--json",
            "--",
            "echoin",
            "--paths-from",
            "-",
        ],
        Some("src/a.rs\nsrc/b.rs\n"),
    );
    assert_eq!(put_ok.code, 0, "{} {}", put_ok.out, put_ok.err);
    let id_done = put_ok.json["mail"].as_i64().unwrap();

    // 再放一封会失败的信，执行后 dismiss 掉。
    let put_fail = at(&w, &ca, &["definitely-not-a-cmd"]);
    assert_eq!(put_fail.code, 0, "{} {}", put_fail.out, put_fail.err);
    let id_failed = put_fail.json["mail"].as_i64().unwrap();

    w.sync(&a);
    let got_stdin = std::fs::read_to_string(&stdin_log).unwrap_or_default();
    assert!(
        got_stdin.contains("--paths-from -|src/a.rs,src/b.rs,"),
        "远端信箱必须原样透传 stdin：{got_stdin}"
    );

    // dismiss 掉失败的信：它从 `status.mail` 里消失，但 `mail show <id>` 仍能分清它是 dismissed 的 failed！
    let d = w.aigit(
        &w.server,
        &[
            "upstream",
            "dismiss",
            &format!("mail:failed:{id_failed}"),
            "--json",
        ],
    );
    assert_eq!(d.code, 0, "{} {}", d.out, d.err);
    let srv_st = w.aigit(&w.server, &["upstream", "status", "--json"]).json;
    assert_eq!(
        srv_st["mail"],
        json!([]),
        "dismiss 后 status.mail 为空：{srv_st}"
    );

    let show_done = w.aigit(
        &w.server,
        &["upstream", "mail", "show", &id_done.to_string(), "--json"],
    );
    assert_eq!(show_done.code, 0, "{} {}", show_done.out, show_done.err);
    assert_eq!(show_done.json["ok"], true);
    assert_eq!(show_done.json["id"], id_done);
    assert_eq!(show_done.json["state"], "done");
    assert!(show_done.json["dismissed"].is_null());
    assert_eq!(show_done.json["stdin"], "src/a.rs\nsrc/b.rs\n");

    let show_failed = w.aigit(
        &w.server,
        &["upstream", "mail", "show", &id_failed.to_string(), "--json"],
    );
    assert_eq!(
        show_failed.code, 0,
        "{} {}",
        show_failed.out, show_failed.err
    );
    assert_eq!(show_failed.json["ok"], true);
    assert_eq!(show_failed.json["id"], id_failed);
    assert_eq!(show_failed.json["state"], "failed");
    assert!(
        show_failed.json["dismissed"]
            .as_i64()
            .is_some_and(|t| t > 0),
        "dismissed 应记时间戳，不能和 done 混淆：{}",
        show_failed.out
    );
    assert!(
        !show_failed.json["result"].as_str().unwrap_or("").is_empty(),
        "应带结果说明：{}",
        show_failed.out
    );

    let show_missing = w.aigit(&w.server, &["upstream", "mail", "show", "99999", "--json"]);
    assert_ne!(show_missing.code, 0);
    assert_eq!(show_missing.json["ok"], false);
    assert_eq!(show_missing.json["error"], "not_found");

    // `mail ls` 默认只列未完成且未清除（现为空），`--all` 列出全部，`--state failed` 查到被 dismiss 的失败信。
    let ls_def = w.aigit(&w.server, &["upstream", "mail", "ls", "--json"]);
    assert_eq!(ls_def.code, 0, "{} {}", ls_def.out, ls_def.err);
    assert_eq!(ls_def.json["mail"], json!([]));
    let ls_all = w.aigit(&w.server, &["upstream", "mail", "ls", "--all", "--json"]);
    assert_eq!(ls_all.code, 0, "{} {}", ls_all.out, ls_all.err);
    assert_eq!(ls_all.json["mail"].as_array().map(Vec::len), Some(2));
    let ls_failed = w.aigit(
        &w.server,
        &["upstream", "mail", "ls", "--state", "failed", "--json"],
    );
    assert_eq!(ls_failed.code, 0, "{} {}", ls_failed.out, ls_failed.err);
    assert_eq!(ls_failed.json["mail"].as_array().map(Vec::len), Some(1));
    assert_eq!(ls_failed.json["mail"][0]["id"], id_failed);

    // 2. 本机 `at`：stdin 透传成功；本机子命令失败时退出码非 0 且按规范给 `error`/`message`。
    let local_ok = w.aigit_in(
        &a.repo,
        &[
            "upstream", "at", &ca, "--stdin", "--json", "--", "echoin", "--local",
        ],
        Some("x.txt\ny.txt\n"),
    );
    assert_eq!(local_ok.code, 0, "{} {}", local_ok.out, local_ok.err);
    assert_eq!(local_ok.json["ok"], true);
    assert_eq!(local_ok.json["ran"], true);
    let got_stdin2 = std::fs::read_to_string(&stdin_log).unwrap_or_default();
    assert!(
        got_stdin2.contains("--local|x.txt,y.txt,"),
        "本机 at --stdin 必须透传标准输入：{got_stdin2}"
    );

    let local_fail = w.aigit(
        &a.repo,
        &[
            "upstream",
            "at",
            &ca,
            "--json",
            "--",
            "definitely-not-a-cmd",
        ],
    );
    assert_ne!(
        local_fail.code, 0,
        "本机命令失败时 `at` 退出码必须非 0：{}",
        local_fail.out
    );
    assert_eq!(local_fail.json["ok"], false, "{}", local_fail.out);
    assert!(
        local_fail.json["error"]
            .as_str()
            .is_some_and(|e| !e.is_empty()),
        "本机失败 JSON 必须有 error 字段：{}",
        local_fail.out
    );
    assert!(
        local_fail.json["message"]
            .as_str()
            .is_some_and(|m| !m.is_empty()),
        "本机失败 JSON 必须有 message 字段：{}",
        local_fail.out
    );
}
