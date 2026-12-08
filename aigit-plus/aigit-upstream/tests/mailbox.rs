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
    let local_state = aigit_upstream::local::State::open(&a.repo.join(".git/aigit")).unwrap();
    assert!(local_state.take_mail(id_aborted).unwrap());

    w.sync(&a);
    assert!(w.count_log().is_empty(), "中断的信不能再跑第二遍");
    let (st_local, _, reported) = local_state.mail_result(id_aborted).unwrap().unwrap();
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
