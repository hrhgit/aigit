//! Section 1 (F-03) 信箱回归测试：
//! - 统一状态名、客户端仅记待报结果（确认后删除）、双端 30 天清理所有已结束信件；
//! - 不认识的信件状态进入警报并可 `dismiss` / `dismiss --all`；
//! - `mail_take` / `mail_done` 遇到 `stale_mailbox` 统一返 `ok:false, error:"stale_mailbox"` 且客户端清旧箱；
//! - `mail show` / `mail ls` 缺 `meta` 表时均输出 `"mail_box": null`；
//! - `hello` 带 `"ops"` 识别旧服，不再把 `mail_take` 的 `usage` 当成旧服；
//! - 跑信优先按 stdout JSON 的 `ok` 判成败（退出码 0 + `{"ok":false}` 记 `failed`）；
//! - `hello` / `mail` / `watch_mail` 只读不建 `mail.db`；
//! - `at --input-json --json` 透传 `meta` 与结构化 `data.*` 失败码。

mod common;

use aigit_upstream::link::{Link, LinkResult};
use aigit_upstream::local::State;
use aigit_upstream::mail::MailBox;
use aigit_upstream::server::ConnSession;
use common::{World, write_exec};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::path::Path;

struct MockServerLink {
    on_call: Box<dyn FnMut(Value) -> Value>,
}

impl Link for MockServerLink {
    fn call(&mut self, req: Value) -> LinkResult<Value> {
        Ok((self.on_call)(req))
    }
    fn pushes(&mut self) -> Vec<Value> {
        vec![]
    }
    fn push(&mut self, _refspecs: &[String]) -> LinkResult<()> {
        Ok(())
    }
    fn fetch(&mut self, _refspecs: &[String]) -> LinkResult<()> {
        Ok(())
    }
}

#[test]
fn readonly_server_hello_and_mail_never_create_mail_db() {
    let w = World::new("wire-mb-ro-no-create");
    let mail_db = w.server.join("aigit/upstream/mail.db");
    assert!(!mail_db.exists());

    let srv = w.open_server();
    let mut sess = ConnSession::default();
    let h = srv.handle_in_session(
        &mut sess,
        &json!({"op": "hello", "machine": "m1", "since": null, "site": "h:/r"}),
    );
    assert_eq!(h["ok"], true, "{h}");
    assert!(
        h["mail_box"].is_null(),
        "无信箱时 hello.mail_box 应为 null：{h}"
    );
    let ops = h["ops"].as_array().expect("hello 应返回 ops 清单");
    assert!(
        ops.iter().any(|v| v == "mail_take"),
        "ops 应含 mail_take：{h}"
    );
    assert!(!mail_db.exists(), "hello 不得新建 mail.db");

    let m = srv.handle_in_session(&mut sess, &json!({"op": "mail", "machine": "m1"}));
    assert_eq!(m["ok"], true, "{m}");
    assert!(
        m["mail_box"].is_null(),
        "无信箱时 mail.mail_box 应为 null：{m}"
    );
    assert_eq!(m["mail"], json!([]));
    assert!(!mail_db.exists(), "op:mail 不得新建 mail.db");
}

#[test]
fn unknown_mail_state_alarms_and_can_be_dismissed() {
    let w = World::new("wire-mb-unknown-state");
    w.aigit(&w.server, &["upstream", "install", "--server"]);
    let mb = MailBox::open(&w.server.join("aigit")).unwrap();
    let id1 = mb
        .put_with_stdin(
            "m1",
            "a".repeat(32).as_str(),
            "/wt",
            &["status".into()],
            None,
        )
        .unwrap();
    let id2 = mb
        .put_with_stdin(
            "m1",
            "b".repeat(32).as_str(),
            "/wt",
            &["status".into()],
            None,
        )
        .unwrap();
    drop(mb);

    let conn = Connection::open(w.server.join("aigit/upstream/mail.db")).unwrap();
    conn.execute("UPDATE mail SET state='mystery' WHERE id=?1", [id1])
        .unwrap();
    conn.execute("UPDATE mail SET state='alien' WHERE id=?1", [id2])
        .unwrap();
    drop(conn);

    let st = w.aigit(&w.server, &["upstream", "status", "--json"]);
    assert_eq!(st.code, 0, "{} {}", st.out, st.err);
    let alarms = st.json["alarms"].as_array().unwrap();
    let k1 = format!("mail:unknown:{id1}");
    let k2 = format!("mail:unknown:{id2}");
    assert!(
        alarms.iter().any(|a| a["kind"] == k1),
        "不认识的状态应报 mail:unknown 警报：{alarms:?}"
    );
    assert!(
        alarms.iter().any(|a| a["kind"] == k2),
        "不认识的状态应报 mail:unknown 警报：{alarms:?}"
    );

    let d1 = w.aigit(&w.server, &["upstream", "dismiss", &k1, "--json"]);
    assert_eq!(d1.code, 0, "{} {}", d1.out, d1.err);
    assert_eq!(d1.json["dismissed"], json!([k1]));

    let d_all = w.aigit(&w.server, &["upstream", "dismiss", "--all", "--json"]);
    assert_eq!(d_all.code, 0, "{} {}", d_all.out, d_all.err);
    assert!(
        d_all.json["dismissed"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == &k2),
        "dismiss --all 也应清掉不认识状态的信：{}",
        d_all.out
    );
}

#[test]
fn stale_mailbox_unified_error_drops_old_client_pending_results() {
    let w = World::new("wire-mb-stale");
    let a = w.machine("a");
    w.sync(&a);

    // 1. 服务器侧：mail_done 遇到旧 box_id 必须统一返回 ok:false, error:"stale_mailbox"。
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
    drop(mb);
    let srv = w.open_server();
    let mut sess = ConnSession::default();
    let h = srv.handle_in_session(
        &mut sess,
        &json!({"op": "hello", "machine": "m1", "since": null, "site": "h:/r"}),
    );
    assert_eq!(h["ok"], true);
    let done = srv.handle_in_session(
        &mut sess,
        &json!({"op": "mail_done", "mail": id, "mail_box": "wrong-box", "state": "done", "result": "ok"}),
    );
    assert_eq!(
        done["ok"], false,
        "mail_done 遇到旧信箱必须 ok:false：{done}"
    );
    assert_eq!(done["error"], "stale_mailbox", "{done}");

    // 2. 客户端侧：收到 stale_mailbox 后必须丢弃属于旧信箱的待报结果。
    let mut m = w.open_machine(&a);
    m.mail_box = Some("old-box".into());
    m.state.finish_mail("old-box", 9, "done", "ok").unwrap();
    assert!(m.state.mail_entry("old-box", 9).unwrap().is_some());
    let mut link = MockServerLink {
        on_call: Box::new(|req| match req["op"].as_str().unwrap_or("") {
            "mail" => json!({"ok": true, "mail_box": "old-box", "mail": []}),
            "mail_done" => json!({"ok": false, "error": "stale_mailbox", "message": "box changed"}),
            other => panic!("unexpected op {other}"),
        }),
    };
    aigit_upstream::down::mail(&mut m, &mut link).unwrap();
    assert!(
        m.state.mail_entry("old-box", 9).unwrap().is_none(),
        "收到 stale_mailbox 后必须丢掉旧信箱的待报结果"
    );
}

#[test]
fn mail_show_and_ls_both_emit_null_mail_box_when_meta_missing() {
    let w = World::new("wire-mb-no-meta");
    let up = w.server.join("aigit/upstream");
    std::fs::create_dir_all(&up).unwrap();
    let conn = Connection::open(up.join("mail.db")).unwrap();
    conn.execute_batch(
        "CREATE TABLE mail(
            id INTEGER PRIMARY KEY AUTOINCREMENT, machine TEXT NOT NULL, change TEXT NOT NULL,
            path TEXT NOT NULL, args TEXT NOT NULL, stdin TEXT, state TEXT NOT NULL DEFAULT 'new',
            result TEXT NOT NULL DEFAULT '', created INTEGER NOT NULL, updated INTEGER NOT NULL,
            dismissed INTEGER NOT NULL DEFAULT 0, claim TEXT NOT NULL DEFAULT '');
         INSERT INTO mail(machine, change, path, args, state, result, created, updated)
            VALUES('m1', 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa', '/wt', '[\"status\"]', 'done', 'ok', 10, 10);",
    )
    .unwrap();
    drop(conn);

    let show = w.aigit(&w.server, &["upstream", "mail", "show", "1", "--json"]);
    assert_eq!(show.code, 0, "{} {}", show.out, show.err);
    assert!(
        show.json.as_object().unwrap().contains_key("mail_box") && show.json["mail_box"].is_null(),
        "mail show 缺 meta 时应输出 mail_box: null：{}",
        show.out
    );
    let ls = w.aigit(&w.server, &["upstream", "mail", "ls", "--all", "--json"]);
    assert_eq!(ls.code, 0, "{} {}", ls.out, ls.err);
    assert!(
        ls.json.as_object().unwrap().contains_key("mail_box") && ls.json["mail_box"].is_null(),
        "mail ls 缺 meta 时应输出 mail_box: null：{}",
        ls.out
    );
}

#[test]
fn mail_take_usage_error_is_not_mistaken_for_legacy_server_and_json_ok_false_marks_failed() {
    let w = World::new("wire-mb-ops-json");
    let a = w.machine("a");
    w.edit(&a, "f0.txt", 1, "hi");
    let ca = w.change(&a);
    w.sync(&a);

    // 1. 现代服务器在 mail_take 返回 usage 时必须报错，不能当旧服务器直接执行。
    let mut m = w.open_machine(&a);
    m.mail_box = Some("b1".into());
    let mid = m.machine_id().unwrap().unwrap();
    let shown = m.local(json!({"op": "show", "id": &ca})).unwrap();
    let wt = shown["dir"]["path"].as_str().unwrap().to_string();
    let mut link = MockServerLink {
        on_call: Box::new(move |req| match req["op"].as_str().unwrap_or("") {
            "mail" => json!({
                "ok": true,
                "mail_box": "b1",
                "mail": [{
                    "id": 1, "machine": mid, "change": ca, "dir": wt,
                    "args": ["status"], "stdin": null, "state": "new",
                    "result": "", "created": 1, "updated": 1, "dismissed": null
                }]
            }),
            "mail_take" => json!({"ok": false, "error": "usage", "message": "bad param"}),
            other => panic!("不该继续执行或调用 {other}: {req}"),
        }),
    };
    let err = aigit_upstream::down::mail(&mut m, &mut link).unwrap_err();
    assert_eq!(err.code, "usage", "mail_take 报 usage 不得被当成旧服跳过");

    // 2. 命令退出码 0 但输出 JSON `{"ok":false,...}` 时，必须记成 failed。
    let extra_bin = w.root.join("extra-bin");
    std::fs::create_dir_all(&extra_bin).unwrap();
    write_exec(
        extra_bin.join("aigit-jsonfail"),
        "#!/bin/sh\necho '{\"ok\":false,\"error\":\"boom\",\"message\":\"json failed\"}'\nexit 0\n",
    );
    let ca2 = w.change(&a);
    let queued = w.aigit(
        &w.server,
        &["upstream", "at", &ca2, "--json", "--", "jsonfail"],
    );
    assert_eq!(queued.code, 0, "{} {}", queued.out, queued.err);
    let id = queued.json["mail"].as_i64().unwrap();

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

    let shown = w.aigit(
        &w.server,
        &["upstream", "mail", "show", &id.to_string(), "--json"],
    );
    assert_eq!(shown.code, 0);
    assert_eq!(
        shown.json["state"], "failed",
        "退出码 0 但输出 JSON ok:false 必须判为 failed：{}",
        shown.out
    );
    // 确认收到后客户端 state.db:mail 行已删除。
    let st = State::open_readonly(&a.repo.join(".git/aigit"))
        .unwrap()
        .unwrap();
    let box_id = queued.json["mail_box"].as_str().unwrap();
    assert!(
        st.mail_entry(box_id, id).unwrap().is_none(),
        "服务器确认收到后客户端应删掉待报结果"
    );
}

#[test]
fn at_input_json_stores_meta_and_surfaces_structured_local_failure_data() {
    let w = World::new("wire-mb-at-json");
    let a = w.machine("a");
    w.edit(&a, "f0.txt", 1, "hi");
    let ca = w.change(&a);
    w.sync(&a);

    let req = json!({
        "change": ca,
        "args": ["agent", "tell", "--key", "k", "--main", "m1", "--json"],
        "stdin": "src/a.rs\n",
        "meta": {"confirm_only": true}
    });
    let queued = w.aigit_in(
        &w.server,
        &["upstream", "at", "--input-json", "--json"],
        Some(&req.to_string()),
    );
    assert_eq!(queued.code, 0, "{} {}", queued.out, queued.err);
    let id = queued.json["mail"].as_i64().unwrap();
    let shown = w.aigit(
        &w.server,
        &["upstream", "mail", "show", &id.to_string(), "--json"],
    );
    assert_eq!(shown.code, 0, "{} {}", shown.out, shown.err);
    assert_eq!(shown.json["meta"]["confirm_only"], true, "{}", shown.out);
    assert_eq!(shown.json["stdin"], "src/a.rs\n");

    // 本机目录上直接执行失败命令时，data.* 带结构化 ran/error/name/code 字段。
    let local_req = json!({
        "change": ca,
        "args": ["no-such-plugin-subcmd", "--json"],
    });
    let local_fail = w.aigit_in(
        &a.repo,
        &["upstream", "at", "--input-json", "--json"],
        Some(&local_req.to_string()),
    );
    assert_ne!(local_fail.code, 0, "{}", local_fail.out);
    assert_eq!(local_fail.json["data"]["ran"], true, "{}", local_fail.out);
    assert!(
        local_fail.json["data"]["code"].as_i64().is_some(),
        "data.code 应给出非零退出码：{}",
        local_fail.out
    );
    assert_eq!(
        local_fail.json["data"]["error"], "plugin_not_found",
        "缺少外部插件时 data.error 应为结构化 plugin_not_found：{}",
        local_fail.out
    );
    assert_eq!(
        local_fail.json["data"]["name"], "no-such-plugin-subcmd",
        "{}",
        local_fail.out
    );
}

#[test]
fn legacy_server_without_hello_ops_skips_mail_take() {
    let w = World::new("wire-mb-legacy-ops");
    let a = w.machine("a");
    w.edit(&a, "f0.txt", 1, "hi");
    let ca = w.change(&a);
    w.sync(&a);

    let mut m = w.open_machine(&a);
    // 模拟已收到旧服务器 hello（未带 ops 字段）-> server_ops = Some([])。
    m.server_ops = Some(vec![]);
    m.mail_box = Some("legacy-box".into());
    let mid = m.machine_id().unwrap().unwrap();
    let shown = m.local(json!({"op": "show", "id": &ca})).unwrap();
    let wt = shown["dir"]["path"].as_str().unwrap().to_string();
    let done_seen = std::rc::Rc::new(std::cell::RefCell::new(None::<String>));
    let done_seen2 = done_seen.clone();
    let mut link = MockServerLink {
        on_call: Box::new(move |req| match req["op"].as_str().unwrap_or("") {
            "mail" => json!({
                "ok": true,
                "mail_box": "legacy-box",
                "mail": [{
                    "id": 42, "machine": mid, "change": ca, "dir": wt,
                    "args": ["count", "legacy-ok"], "stdin": null, "state": "new",
                    "result": "", "created": 1, "updated": 1, "dismissed": null
                }]
            }),
            "mail_take" => {
                panic!("旧服务器未在 hello.ops 声明 mail_take，客户端不得调用 mail_take")
            }
            "mail_done" => {
                *done_seen2.borrow_mut() = req["state"].as_str().map(String::from);
                json!({"ok": true, "changed": true})
            }
            other => panic!("unexpected op {other}: {req}"),
        }),
    };
    let ran = aigit_upstream::down::mail(&mut m, &mut link).unwrap();
    assert_eq!(ran, 1);
    assert_eq!(done_seen.borrow().as_deref(), Some("done"));
    assert_eq!(w.count_log().len(), 1);
}

#[test]
fn dismiss_mail_catalog_gates_allowed_states_and_mailbox_validates_entries() {
    let w = World::new("wire-mb-dismiss-single");
    w.aigit(&w.server, &["upstream", "install", "--server"]);

    // 1. 无 mail.db 时：非异常状态（new/taken/done）由 CATALOG 直接拒为 cannot_dismiss；
    //    可清除的异常/未知态格式（failed/aborted/dir_gone/unknown）因无库报 not_found，且不建 mail.db。
    for kind in ["mail:new:999", "mail:taken:999", "mail:done:999"] {
        let r = w.aigit(&w.server, &["upstream", "dismiss", kind, "--json"]);
        assert_ne!(r.code, 0, "{kind}: {}", r.out);
        assert_eq!(r.json["error"], "cannot_dismiss", "{kind}: {}", r.out);
    }
    for kind in [
        "mail:failed:999",
        "mail:aborted:999",
        "mail:dir_gone:999",
        "mail:unknown:999",
    ] {
        let r = w.aigit(&w.server, &["upstream", "dismiss", kind, "--json"]);
        assert_ne!(r.code, 0, "{kind}: {}", r.out);
        assert_eq!(r.json["error"], "not_found", "{kind}: {}", r.out);
    }
    assert!(
        !w.server.join("aigit/upstream/mail.db").exists(),
        "dismiss 不应凭空建 mail.db"
    );

    // 2. 建出 mail.db，包含 new / taken / done / mystery 四种状态的信。
    let mb = MailBox::open(&w.server.join("aigit")).unwrap();
    let put = |tag: &str| {
        mb.put_with_stdin("m1", &tag.repeat(32), "/wt", &["status".into()], None)
            .unwrap()
    };
    let id_new = put("a");
    let id_taken = put("b");
    let id_done = put("c");
    let id_mystery = put("d");
    assert!(mb.take_for("m1", id_taken, "claim-1").unwrap().0);
    assert!(mb.done_for("m1", id_done, "done", "ok").unwrap());
    drop(mb);
    let conn = Connection::open(w.server.join("aigit/upstream/mail.db")).unwrap();
    conn.execute("UPDATE mail SET state='mystery' WHERE id=?1", [id_mystery])
        .unwrap();
    drop(conn);

    // 3. 已有 mail.db：new/taken/done 仍由 CATALOG 拒为 cannot_dismiss；可清除格式查不到信报 not_found。
    for kind in ["mail:new:999", "mail:taken:999", "mail:done:999"] {
        let r = w.aigit(&w.server, &["upstream", "dismiss", kind, "--json"]);
        assert_ne!(r.code, 0, "{kind}: {}", r.out);
        assert_eq!(r.json["error"], "cannot_dismiss", "{kind}: {}", r.out);
    }
    for kind in [
        "mail:failed:999",
        "mail:aborted:999",
        "mail:dir_gone:999",
        "mail:unknown:999",
    ] {
        let r = w.aigit(&w.server, &["upstream", "dismiss", kind, "--json"]);
        assert_ne!(r.code, 0, "{kind}: {}", r.out);
        assert_eq!(r.json["error"], "not_found", "{kind}: {}", r.out);
    }

    // 4. 信存在且为 new/taken/done 一律回 cannot_dismiss（含猜错成 mail:failed:<id_new>）。
    for kind in [
        format!("mail:new:{id_new}"),
        format!("mail:failed:{id_new}"),
        format!("mail:taken:{id_taken}"),
        format!("mail:done:{id_done}"),
    ] {
        let r = w.aigit(&w.server, &["upstream", "dismiss", &kind, "--json"]);
        assert_ne!(r.code, 0, "{kind}: {}", r.out);
        assert_eq!(r.json["error"], "cannot_dismiss", "{kind}: {}", r.out);
    }

    // 5. 未知状态只能按 mail:unknown:<id> 清，不能按原始状态名清。
    let raw_unknown = w.aigit(
        &w.server,
        &[
            "upstream",
            "dismiss",
            &format!("mail:mystery:{id_mystery}"),
            "--json",
        ],
    );
    assert_ne!(raw_unknown.code, 0, "{}", raw_unknown.out);
    assert_eq!(
        raw_unknown.json["error"], "cannot_dismiss",
        "{}",
        raw_unknown.out
    );
    let ok_unknown = w.aigit(
        &w.server,
        &[
            "upstream",
            "dismiss",
            &format!("mail:unknown:{id_mystery}"),
            "--json",
        ],
    );
    assert_eq!(ok_unknown.code, 0, "{} {}", ok_unknown.out, ok_unknown.err);
    assert_eq!(
        ok_unknown.json["dismissed"],
        json!([format!("mail:unknown:{id_mystery}")])
    );
}
