//! 回归 S17、S21、S22、M1、M11、L1、L7：
//! - S17 / M11：`status` 和 `mail ls` 走摘要视图（省略完整 `stdin`、截断 `result` 与警报文本），
//!   4 MiB 大 `stdin` 或 2.2 MiB `\n` 大 `result` 绝不撑破 `aigit status` 4 MiB Flood；`mail show` 仍返回完整内容；
//! - S21：客户端 `mail_done` 回答丢在半路后，下次同步从 `unreported_mail` 自愈清掉幽灵 `local_mail:aborted:*`；
//! - S22：`MailBox::done_for` 与 `serve mail_done` 拒绝非法终态和缺省 `state`；
//! - M1：`status`、`mail show`、`mail ls`、`machine ls` 严格只读，新仓不建库、只读目录/旧 `DELETE` 模式库可正常读；
//! - L1：`mail ls --machine/--change` 前缀匹配不把 `%`/`_` 当 SQL `LIKE` 通配符；
//! - L7：`exec_mail` 用换行拼 stdout/stderr，`report_mail_done` 失败时不误标 `reported=1`。

mod common;

use aigit_upstream::link::{Link, LinkError, LinkResult};
use aigit_upstream::local::State;
use aigit_upstream::mail::{MAX_SUMMARY_RESULT_BYTES, MailBox};
use aigit_upstream::server::Server;
use common::{World, write_exec};
use serde_json::{Value, json};
use std::path::Path;

/// 回归 S17 & M11 & L1：大 stdin/大 result 不撑破 `aigit status`；`mail ls` 输出摘要、空箱仍含 `mail_box: null`；
/// `mail ls --machine/--change` 的 `%`/`_` 按字面匹配不作 LIKE 通配。
#[test]
fn summary_view_bounds_status_and_mail_ls_while_mail_show_is_full_and_literal_prefix() {
    let w = World::new("mail-s17-m11-l1");
    // 空箱 `mail ls --json` 也有一致的 `mail_box: null` 字段（M11）。
    let empty_ls = w.aigit(&w.server, &["upstream", "mail", "ls", "--json"]);
    assert_eq!(empty_ls.code, 0, "{} {}", empty_ls.out, empty_ls.err);
    assert!(
        empty_ls.json.as_object().unwrap().contains_key("mail_box"),
        "空箱 mail ls 也应含 mail_box 字段：{}",
        empty_ls.out
    );
    assert!(empty_ls.json["mail_box"].is_null());

    w.aigit(&w.server, &["upstream", "install", "--server"]);
    let a = w.machine("a");
    w.edit(&a, "f0.txt", 1, "hi");
    let ca = w.change(&a);
    w.sync(&a);

    // 投一封带 2 MiB `\n`（JSON 转义后 > 4 MiB！）标准输入的信，并检查 `at` 返回 `mail_box`（S19）。
    let big_stdin = "\n".repeat(2_200_000);
    let queued = w.aigit_in(
        &w.server,
        &["upstream", "at", &ca, "--stdin", "--json", "--", "status"],
        Some(&big_stdin),
    );
    assert_eq!(queued.code, 0, "{} {}", queued.out, queued.err);
    let id1 = queued.json["mail"].as_i64().expect("mail id");
    let box_id = queued.json["mail_box"]
        .as_str()
        .filter(|s| !s.is_empty())
        .expect("S19: at 入箱必须返回 mail_box")
        .to_string();

    // 再灌一封带 2.2 MiB `\n` 错误结果的 failed 信，直接检验 `aigit status --json` 绝不触发 4 MiB Flood！
    let mb = MailBox::open(&w.server.join("aigit")).unwrap();
    let id2 = mb
        .put_with_stdin("m_literal", &ca, "/wt/m", &["status".into()], None)
        .unwrap();
    let big_result = "\n".repeat(2_200_000);
    assert!(
        mb.done_for("m_literal", id2, "failed", &big_result)
            .unwrap()
    );
    // 再放一封 `mXliteral` 用来测 L1（`_` 不得通配 `X`）。
    let _id3 = mb
        .put_with_stdin("mXliteral", &ca, "/wt/x", &["status".into()], None)
        .unwrap();
    drop(mb);

    // 核心验证 S17：在服务器工作目录跑 `aigit status --json`，经内核 4 MiB 输出上限仍能完整通过，并展示 mail:failed 警报！
    let srv_wt = w.root.join("srv-wt");
    w.ok(&w.server, &["connect", srv_wt.to_string_lossy().as_ref()]);
    let core_st = w.aigit(&srv_wt, &["status", "--json"]);
    assert_eq!(core_st.code, 0, "{} {}", core_st.out, core_st.err);
    let up_block = core_st.json["plugins"]
        .as_array()
        .expect("plugins 数组")
        .iter()
        .find(|p| p["name"] == "upstream")
        .expect("plugins 应含 upstream");
    assert_eq!(
        up_block["ok"], true,
        "S17: 大信箱条目不得撑爆 aigit status 4 MiB 上限：{up_block}"
    );
    let alarm2 = up_block["alarms"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["kind"] == format!("mail:failed:{id2}"))
        .expect("应保留 failed 警报");
    assert!(
        alarm2["text"].as_str().unwrap().len() < 2048,
        "警报文字必须截断：{alarm2}"
    );

    // `aigit upstream status --json` 的 `mail` 走摘要视图：无完整 stdin、带 stdin_bytes、截断 result。
    let up_st = w.aigit(&w.server, &["upstream", "status", "--json"]);
    assert_eq!(up_st.code, 0, "{} {}", up_st.out, up_st.err);
    let st_mail = up_st.json["mail"].as_array().unwrap();
    assert_eq!(st_mail.len(), 3);
    let m1_sum = st_mail.iter().find(|m| m["id"] == id1).unwrap();
    assert!(
        m1_sum.get("stdin").is_none(),
        "摘要视图不得展开完整 stdin：{m1_sum}"
    );
    assert_eq!(m1_sum["stdin_bytes"], big_stdin.len());
    let m2_sum = st_mail.iter().find(|m| m["id"] == id2).unwrap();
    assert_eq!(m2_sum["result_truncated"], true);
    assert!(m2_sum["result"].as_str().unwrap().len() <= MAX_SUMMARY_RESULT_BYTES);

    // `mail show <id>` 仍返回完整 stdin / 完整 result 和匹配的 mail_box。
    let show1 = w.aigit(
        &w.server,
        &["upstream", "mail", "show", &id1.to_string(), "--json"],
    );
    assert_eq!(show1.code, 0);
    assert_eq!(show1.json["mail_box"], box_id);
    assert_eq!(
        show1.json["stdin"].as_str().map(str::len),
        Some(big_stdin.len())
    );
    let show2 = w.aigit(
        &w.server,
        &["upstream", "mail", "show", &id2.to_string(), "--json"],
    );
    assert_eq!(show2.code, 0);
    assert_eq!(
        show2.json["result"].as_str().map(str::len),
        Some(big_result.len())
    );

    // L1：`--machine %` 和 `--machine m_` 按字面匹配，不作 LIKE 通配。
    let ls_pct = w.aigit(
        &w.server,
        &["upstream", "mail", "ls", "--machine", "%", "--json"],
    );
    assert_eq!(ls_pct.code, 0);
    assert_eq!(ls_pct.json["mail"], json!([]), "L1: % 不得匹配所有机器");
    let ls_under = w.aigit(
        &w.server,
        &["upstream", "mail", "ls", "--machine", "m_", "--json"],
    );
    assert_eq!(ls_under.code, 0);
    assert_eq!(
        ls_under.json["mail"].as_array().map(Vec::len),
        Some(1),
        "L1: m_ 只应匹配 m_literal 而不匹配 mXliteral：{}",
        ls_under.out
    );
    assert_eq!(ls_under.json["mail"][0]["id"], id2);
}

/// 回归 S22：`MailBox::done_for` 与 `serve mail_done` 拒绝非法或缺失的 `state`。
#[test]
fn mail_done_rejects_missing_or_unknown_terminal_state() {
    let w = World::new("mail-s22");
    let mb = MailBox::open(&w.server.join("aigit")).unwrap();
    let id = mb
        .put_with_stdin(
            "m1",
            "a".repeat(32).as_str(),
            "/wt",
            &["status".into()],
            None,
        )
        .unwrap();
    assert!(
        mb.done_for("m1", id, "typo_state", "x").is_err(),
        "MailBox::done_for 不得把非法终态静默写成 done"
    );
    assert!(mb.done_for("m1", id, "new", "x").is_err());
    assert_eq!(
        mb.show(id).unwrap().map(|m| m.state).as_deref(),
        Some("new")
    );
    drop(mb);

    // 先 hello 建立会话，再经 `serve` 协议发送缺少 state 和非法 state 的 mail_done：均返回 ok:false, error:usage，信保持 new。
    let reqs = format!(
        "{}\n{}\n{}\n",
        json!({"call": 1, "op": "hello", "machine": "m1", "since": null, "site": "h:/s22"}),
        json!({"call": 2, "op": "mail_done", "mail": id, "result": "x"}),
        json!({"call": 3, "op": "mail_done", "mail": id, "state": "bogus", "result": "x"})
    );
    let out = w.aigit_in(
        &w.server,
        &["upstream", "serve", w.server.to_str().unwrap()],
        Some(&reqs),
    );
    assert_eq!(out.code, 0, "{} {}", out.out, out.err);
    let replies: Vec<Value> = out
        .out
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .filter(|v| v.get("push").is_none())
        .collect();
    assert_eq!(replies.len(), 3, "{}", out.out);
    assert_eq!(replies[0]["ok"], true);
    assert_eq!(replies[1]["ok"], false);
    assert_eq!(replies[1]["error"], "usage");
    assert_eq!(replies[2]["ok"], false);
    assert_eq!(replies[2]["error"], "usage");

    let mb = MailBox::open_readonly(&w.server.join("aigit"))
        .unwrap()
        .unwrap();
    assert_eq!(
        mb.show(id).unwrap().map(|m| m.state).as_deref(),
        Some("new")
    );
}

/// 回归 M1：裸仓、已安装客户端仓与只读目录（含未切 WAL 的 DELETE 模式 `mail.db`）下，
/// `status` / `mail ls` / `mail show` / `machine ls` 严格只读，绝不建库也不报错。
#[test]
fn readonly_commands_never_create_dbs_and_work_on_readonly_dir_and_delete_journal() {
    let w = World::new("mail-m1-ro");
    // 1. 裸仓：所有只读命令跑完后 `aigit/upstream` 目录仍不存在。
    let up_dir = w.server.join("aigit/upstream");
    assert!(!up_dir.exists());
    assert_eq!(
        w.aigit(&w.server, &["upstream", "status", "--json"]).code,
        0
    );
    assert_eq!(
        w.aigit(&w.server, &["upstream", "mail", "ls", "--json"])
            .code,
        0
    );
    assert_eq!(
        w.aigit(&w.server, &["upstream", "machine", "ls", "--json"])
            .code,
        0
    );
    assert!(!up_dir.exists(), "M1: 裸仓只读命令不得创建 aigit/upstream");

    // 2. 在服务器仓造一个 DELETE 模式（非 WAL）的 mail.db，再把整个 `aigit/upstream` 设为只读。
    std::fs::create_dir_all(&up_dir).unwrap();
    let mail_db = up_dir.join("mail.db");
    let conn = rusqlite::Connection::open(&mail_db).unwrap();
    conn.execute_batch(
        "PRAGMA journal_mode = DELETE;
         CREATE TABLE meta(key TEXT PRIMARY KEY, value TEXT NOT NULL);
         INSERT INTO meta(key, value) VALUES('box_id', 'ro-box-1');
         CREATE TABLE mail(
             id INTEGER PRIMARY KEY AUTOINCREMENT, machine TEXT NOT NULL, change TEXT NOT NULL,
             path TEXT NOT NULL, args TEXT NOT NULL, stdin TEXT, state TEXT NOT NULL DEFAULT 'new',
             result TEXT NOT NULL DEFAULT '', created INTEGER NOT NULL, updated INTEGER NOT NULL,
             dismissed INTEGER NOT NULL DEFAULT 0, claim TEXT NOT NULL DEFAULT '');
         INSERT INTO mail(machine, change, path, args, state, result, created, updated)
             VALUES('m1', 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa', '/wt', '[\"status\"]', 'failed', 'oops', 100, 101);",
    )
    .unwrap();
    drop(conn);

    struct RestorePerm(std::path::PathBuf, std::fs::Permissions);
    impl Drop for RestorePerm {
        fn drop(&mut self) {
            let _ = std::fs::set_permissions(&self.0, self.1.clone());
        }
    }
    let file_orig = std::fs::metadata(&mail_db).unwrap().permissions();
    let dir_orig = std::fs::metadata(&up_dir).unwrap().permissions();
    let _guard_file = RestorePerm(mail_db.clone(), file_orig.clone());
    let _guard_dir = RestorePerm(up_dir.clone(), dir_orig.clone());
    for (target, mut p) in [(&mail_db, file_orig), (&up_dir, dir_orig)] {
        p.set_readonly(true);
        std::fs::set_permissions(target, p).unwrap();
    }

    let st = w.aigit(&w.server, &["upstream", "status", "--json"]);
    assert_eq!(
        st.code, 0,
        "M1: 只读目录 status 应成功：{} {}",
        st.out, st.err
    );
    assert_eq!(st.json["mail"].as_array().map(Vec::len), Some(1));
    let show = w.aigit(&w.server, &["upstream", "mail", "show", "1", "--json"]);
    assert_eq!(
        show.code, 0,
        "M1: 只读目录 mail show 应成功：{} {}",
        show.out, show.err
    );
    assert_eq!(show.json["result"], "oops");
    let ls = w.aigit(&w.server, &["upstream", "mail", "ls", "--json"]);
    assert_eq!(
        ls.code, 0,
        "M1: 只读目录 mail ls 应成功：{} {}",
        ls.out, ls.err
    );
    assert_eq!(ls.json["mail"].as_array().map(Vec::len), Some(1));
    assert!(
        !up_dir.join("mail.db-wal").exists() && !up_dir.join("state.db").exists(),
        "M1: 只读查询不得产生 -wal 或 state.db"
    );
}

struct DropOneMailDoneReply {
    server: Server,
    session: aigit_upstream::server::ConnSession,
    dropped_once: bool,
    reject_next_done: bool,
}

impl Link for DropOneMailDoneReply {
    fn call(&mut self, req: Value) -> LinkResult<Value> {
        let is_done = req["op"] == "mail_done";
        if is_done && self.reject_next_done {
            self.reject_next_done = false;
            return Ok(json!({"ok": false, "error": "busy", "message": "injected busy"}));
        }
        let ans = self.server.handle_in_session(&mut self.session, &req);
        if is_done && !self.dropped_once {
            self.dropped_once = true;
            return Err(LinkError::Down("injected lost mail_done answer".into()));
        }
        Ok(ans)
    }
    fn pushes(&mut self) -> Vec<Value> {
        vec![]
    }
    fn fetch(&mut self, _refspecs: &[String]) -> LinkResult<()> {
        Ok(())
    }
    fn push(&mut self, _refspecs: &[String]) -> LinkResult<()> {
        Ok(())
    }
}

/// 回归 S21 & L7：
/// 1) 客户端跑完失败信并把 `mail_done` 送达服务器，但 `mail_done` 回答在半路丢失 ->
///    服务器已把信迁出 pending，客户端仍留 `reported=0` 的 `aborted`/`failed`；下次同步应主动
///    扫 `unreported_mail` 补报，服务器返回 `changed:false` 后清掉 `local_mail:aborted:*`；
/// 2) `mail_done` 返回服务器错误（`ok:false`）时不得静默标 `reported=1`（L7）；
/// 3) 失败命令同时输出 stdout 和 stderr 时用换行拼接（L7）。
#[test]
fn lost_mail_done_reply_self_heals_ghost_alarm_and_reports_errors_and_formats_output() {
    let w = World::new("mail-s21-l7");
    let a = w.machine("a");
    w.edit(&a, "f0.txt", 1, "hi");
    let ca = w.change(&a);
    w.sync(&a);

    let extra_bin = w.root.join("extra-bin");
    std::fs::create_dir_all(&extra_bin).unwrap();
    write_exec(
        extra_bin.join("aigit-bothout"),
        "#!/bin/sh\necho 'out-line'\necho 'err-line' >&2\nexit 1\n",
    );
    let queued = w.aigit(
        &w.server,
        &["upstream", "at", &ca, "--json", "--", "bothout"],
    );
    assert_eq!(queued.code, 0, "{} {}", queued.out, queued.err);
    let id = queued.json["mail"].as_i64().unwrap();
    let box_id = queued.json["mail_box"].as_str().unwrap().to_string();

    // 经隔离 Runner 打开进程内 Machine/Server，带齐 AIGIT_NO_RUNNER/AIGIT_UPSTREAM_NO_DAEMON 与隔离 PATH，
    // 防止 m.machine_id() 触发 plugin::kick 私起不带 extra_bin 的后台守护进程抢跑信件（规则 1、规则 3）。
    let mut m = w.open_machine(&a);
    let server = w.open_server();
    let mut session = aigit_upstream::server::ConnSession::default();
    let site = aigit_upstream::identity::client_site(&m.git);
    let mid = m.machine_id().unwrap().unwrap();
    let h = server.handle_in_session(
        &mut session,
        &json!({"op": "hello", "machine": &mid, "since": null, "site": site}),
    );
    assert_eq!(h["ok"], true, "{h}");
    m.mail_box = h["mail_box"].as_str().map(String::from);
    let mut link = DropOneMailDoneReply {
        server,
        session,
        dropped_once: false,
        reject_next_done: false,
    };

    // 先把 `local_mail` 放成一条已中断且未回报的记录，再把服务器该信标成 aborted（模拟 S21 丢回包）。
    let st = State::open(&m.git.data_dir).unwrap();
    st.finish_mail(&box_id, id, "aborted", "interrupted")
        .unwrap();
    drop(st);
    let mb = MailBox::open(&w.server.join("aigit")).unwrap();
    assert!(mb.done_for(&mid, id, "aborted", "interrupted").unwrap());
    drop(mb);

    // 此时本机 status 应有 `local_mail:aborted:<id>` 警报，而服务器 pending 已不含该信。
    let before = w.aigit(&a.repo, &["upstream", "status", "--json"]).json;
    assert!(
        before["alarms"]
            .as_array()
            .unwrap()
            .iter()
            .any(|x| x["kind"] == format!("local_mail:aborted:{id}")),
        "前置条件：应有未回报的 local_mail:aborted 警报：{before}"
    );

    // 先验证 L7：服务器对 `mail_done` 回 `ok:false, error:busy` 时，down::mail 报错且不标 reported=1！
    link.dropped_once = true;
    link.reject_next_done = true;
    let err = aigit_upstream::down::mail(&mut m, &mut link).unwrap_err();
    assert_eq!(err.code, "busy", "L7: mail_done 服务端错误不得被静默吞掉");
    let still = State::open_readonly(&m.git.data_dir)
        .unwrap()
        .unwrap()
        .unreported_mail(None)
        .unwrap();
    assert_eq!(still.len(), 1, "L7: mail_done 失败后不得误标 reported=1");

    // 再正常同步一次：S21 扫 `unreported_mail` 补报，服务器回 `ok:true, changed:false`，幽灵警报立刻消失！
    aigit_upstream::down::mail(&mut m, &mut link).unwrap();
    drop(link);
    let after = w.aigit(&a.repo, &["upstream", "status", "--json"]).json;
    assert!(
        !after["alarms"]
            .as_array()
            .unwrap()
            .iter()
            .any(|x| x["kind"] == format!("local_mail:aborted:{id}")),
        "S21: 下次同步后幽灵 local_mail:aborted 警报必须自愈清除：{after}"
    );

    // 验证 L7：stdout 与 stderr 同时非空时用换行拼接。
    let mb = MailBox::open(&w.server.join("aigit")).unwrap();
    let id_fmt = mb
        .put_with_stdin(
            &m.machine_id().unwrap().unwrap(),
            &ca,
            a.wt.to_str().unwrap(),
            &["bothout".into()],
            None,
        )
        .unwrap();
    drop(mb);
    let base_path = w
        .env
        .iter()
        .find(|(k, _)| k == "PATH")
        .map(|(_, v)| v.as_str())
        .unwrap_or("");
    let joined = format!("{}:{base_path}", extra_bin.display());
    let run_out = w
        .cmd(Path::new(env!("CARGO_BIN_EXE_aigit-upstream")), &a.repo)
        .env("PATH", &joined)
        .args(["--json"])
        .output()
        .unwrap();
    assert!(
        run_out.status.success(),
        "{}",
        String::from_utf8_lossy(&run_out.stderr)
    );
    let show_fmt = w.aigit(
        &w.server,
        &["upstream", "mail", "show", &id_fmt.to_string(), "--json"],
    );
    assert!(
        !a.repo.join(".git/aigit/upstream/daemon.lock").exists(),
        "测试期间不应私起后台 upstream 守护进程"
    );
    assert_eq!(show_fmt.json["state"], "failed");
    let res = show_fmt.json["result"].as_str().unwrap();
    assert!(
        res.contains("out-line\nerr-line"),
        "L7: stdout 与 stderr 之间应有换行分隔：{res:?}"
    );
}
