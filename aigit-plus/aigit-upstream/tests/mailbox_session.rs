//! 信箱会话与信箱号绑定测试：
//! - 客户端 `op:"mail"` 带上 `hello` 记下的 `mail_box`，不采信回答里带来的 `mail_box`，
//!   三处遇到 `stale_mailbox` 走同一处理函数；
//! - 服务器 `mail`/`mail_take`/`mail_done` 只认当前会话的机器号（不符报 `machine_mismatch`，
//!   动别机信件报 `not_found`）；
//! - `mail_take`/`mail_done` 在 `mail.db` 缺失时不建库并统一回 `stale_mailbox`。

mod common;

use aigit_upstream::link::{Link, LinkResult};
use aigit_upstream::mail::MailBox;
use aigit_upstream::server::ConnSession;
use common::World;
use serde_json::{Value, json};
use std::cell::RefCell;
use std::rc::Rc;

struct MockLink {
    on_call: Box<dyn FnMut(Value) -> Value>,
}

impl Link for MockLink {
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
fn down_mail_sends_hello_mail_box_and_never_adopts_reply_box() {
    let w = World::new("mb-sess-box");
    let a = w.machine("alpha");
    w.edit(&a, "f0.txt", 1, "hi");
    let ca = w.change(&a);
    w.sync(&a);

    // 1. op:"mail" 必须带上 hello 记下的 mail_box，遇 stale_mailbox 清旧箱待报记录并返回 0。
    let mut m = w.open_machine(&a);
    m.mail_box = Some("box-from-hello".into());
    m.state
        .finish_mail("box-from-hello", 9, "done", "ok")
        .unwrap();
    let seen_box: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));
    let seen_box_c = seen_box.clone();
    let mut link = MockLink {
        on_call: Box::new(move |req| {
            assert_eq!(req["op"], "mail");
            *seen_box_c.borrow_mut() = req["mail_box"].as_str().map(String::from);
            json!({"ok": false, "error": "stale_mailbox", "message": "box changed"})
        }),
    };
    let ran = aigit_upstream::down::mail(&mut m, &mut link).unwrap();
    assert_eq!(ran, 0);
    assert_eq!(
        seen_box.borrow().as_deref(),
        Some("box-from-hello"),
        "op:mail 请求必须带上 hello 记下的 mail_box"
    );
    assert!(
        m.state.mail_entry("box-from-hello", 9).unwrap().is_none(),
        "op:mail 遇 stale_mailbox 应丢弃旧信箱待报记录"
    );

    // 2. 即使回答里带着不同的 mail_box，客户端也不得采信它，后续 mail_take/mail_done 仍用 hello 的 mail_box。
    let mid = m.machine_id().unwrap().unwrap();
    let shown = m.local(json!({"op": "show", "id": &ca})).unwrap();
    let wt = shown["dir"]["path"].as_str().unwrap().to_string();
    m.mail_box = Some("box-hello".into());
    let seen_boxes = Rc::new(RefCell::new(Vec::<(String, Option<String>)>::new()));
    let seen_boxes_c = seen_boxes.clone();
    let mut link2 = MockLink {
        on_call: Box::new(move |req| {
            let op = req["op"].as_str().unwrap_or("").to_string();
            seen_boxes_c
                .borrow_mut()
                .push((op.clone(), req["mail_box"].as_str().map(String::from)));
            match op.as_str() {
                "mail" => json!({
                    "ok": true,
                    "mail_box": "box-spoofed-in-reply",
                    "mail": [{
                        "id": 11, "machine": mid, "change": ca, "dir": wt,
                        "args": ["count", "no-adopt"], "stdin": null, "state": "new",
                        "result": "", "created": 1, "updated": 1, "dismissed": null
                    }]
                }),
                "mail_take" => {
                    json!({"ok": true, "taken": true, "state": "taken", "mail_box": "box-hello"})
                }
                "mail_done" => json!({"ok": true, "changed": true}),
                other => panic!("unexpected op {other}"),
            }
        }),
    };
    let ran2 = aigit_upstream::down::mail(&mut m, &mut link2).unwrap();
    assert_eq!(ran2, 1);
    for (op, got_box) in seen_boxes.borrow().iter() {
        assert_eq!(
            got_box.as_deref(),
            Some("box-hello"),
            "{op} 不得采信回答里带来的 mail_box"
        );
    }
}

#[test]
fn server_mailbox_rpcs_bind_to_session_machine_and_check_ownership() {
    let w = World::new("mb-sess-owner");
    let srv = w.open_server();

    // 未 hello 的连接发 op:mail 应报 stale_session。
    let mut unauth = ConnSession::default();
    let no_sess = srv.handle_in_session(&mut unauth, &json!({"op": "mail", "machine": "m-alpha"}));
    assert_eq!(no_sess["ok"], false, "{no_sess}");
    assert_eq!(no_sess["error"], "stale_session", "{no_sess}");

    // 给 m-beta 放一封信。
    let mb = MailBox::open(&w.server.join("aigit")).unwrap();
    let box_id = mb.box_id().unwrap();
    let id_beta = mb
        .put_with_stdin(
            "m-beta",
            &"b".repeat(32),
            "/wt/beta",
            &["status".into()],
            None,
        )
        .unwrap();
    drop(mb);

    // 用 m-alpha 建立会话。
    let mut sess = ConnSession::default();
    let h = srv.handle_in_session(
        &mut sess,
        &json!({"op": "hello", "machine": "m-alpha", "since": null, "site": "h:/alpha"}),
    );
    assert_eq!(h["ok"], true, "{h}");

    // 1. 请求里的 machine 和会话不一致：三处一律报 machine_mismatch。
    for req in [
        json!({"op": "mail", "machine": "m-beta", "mail_box": box_id}),
        json!({"op": "mail_take", "machine": "m-beta", "mail": id_beta, "claim": "c1", "mail_box": box_id}),
        json!({"op": "mail_done", "machine": "m-beta", "mail": id_beta, "state": "done", "result": "ok", "mail_box": box_id}),
    ] {
        let ans = srv.handle_in_session(&mut sess, &req);
        assert_eq!(ans["ok"], false, "{req} -> {ans}");
        assert_eq!(ans["error"], "machine_mismatch", "{req} -> {ans}");
    }

    // 2. 不带 machine 或带本机号发 mail，只能看到本机的信（空，看不到 m-beta 的信）。
    let mine = srv.handle_in_session(&mut sess, &json!({"op": "mail", "mail_box": box_id}));
    assert_eq!(mine["ok"], true, "{mine}");
    assert_eq!(mine["mail"], json!([]));

    // 3. m-alpha 尝试 mail_take / mail_done 属于 m-beta 的信：按 not_found 回，信保持 new。
    let take_other = srv.handle_in_session(
        &mut sess,
        &json!({"op": "mail_take", "mail": id_beta, "claim": "c1", "mail_box": box_id}),
    );
    assert_eq!(take_other["ok"], false, "{take_other}");
    assert_eq!(take_other["error"], "not_found", "{take_other}");

    let done_other = srv.handle_in_session(
        &mut sess,
        &json!({"op": "mail_done", "mail": id_beta, "state": "done", "result": "ok", "mail_box": box_id}),
    );
    assert_eq!(done_other["ok"], false, "{done_other}");
    assert_eq!(done_other["error"], "not_found", "{done_other}");

    let mb = MailBox::open_readonly(&w.server.join("aigit"))
        .unwrap()
        .unwrap();
    assert_eq!(
        mb.show(id_beta).unwrap().map(|m| m.state).as_deref(),
        Some("new"),
        "别的机器不得修改不属于自己的信"
    );
}

#[test]
fn mail_take_and_mail_done_return_stale_mailbox_without_creating_missing_db() {
    let w = World::new("mb-sess-missing-db");
    let mail_db = w.server.join("aigit/upstream/mail.db");
    assert!(!mail_db.exists());

    let srv = w.open_server();
    let mut sess = ConnSession::default();
    let h = srv.handle_in_session(
        &mut sess,
        &json!({"op": "hello", "machine": "m-alpha", "since": null, "site": "h:/alpha"}),
    );
    assert_eq!(h["ok"], true, "{h}");

    let take_ans = srv.handle_in_session(
        &mut sess,
        &json!({"op": "mail_take", "mail": 1, "claim": "c1"}),
    );
    assert_eq!(take_ans["ok"], false, "{take_ans}");
    assert_eq!(take_ans["error"], "stale_mailbox", "{take_ans}");
    assert!(!mail_db.exists(), "mail_take 在无库时不得建出 mail.db");

    let done_ans = srv.handle_in_session(
        &mut sess,
        &json!({"op": "mail_done", "mail": 1, "state": "done", "result": "ok"}),
    );
    assert_eq!(done_ans["ok"], false, "{done_ans}");
    assert_eq!(done_ans["error"], "stale_mailbox", "{done_ans}");
    assert!(!mail_db.exists(), "mail_done 在无库时不得建出 mail.db");
}

#[test]
fn rebuilt_mailbox_between_hello_and_mail_rpc_returns_stale_mailbox() {
    let w = World::new("mb-sess-rebuild");
    let a = w.machine("alpha");
    w.edit(&a, "f0.txt", 1, "hi");
    let ca = w.change(&a);
    w.sync(&a);

    // 先建出旧信箱并完成一次 hello 记下 old_box。
    let mb_old = MailBox::open(&w.server.join("aigit")).unwrap();
    let old_box = mb_old.box_id().unwrap();
    drop(mb_old);

    let mut m = w.open_machine(&a);
    let mid = m.machine_id().unwrap().unwrap();
    let srv = w.open_server();
    let mut sess = ConnSession::default();
    let site = aigit_upstream::identity::client_site(&m.git);
    let h = srv.handle_in_session(
        &mut sess,
        &json!({"op": "hello", "machine": mid, "since": null, "site": site}),
    );
    assert_eq!(h["ok"], true, "{h}");
    assert_eq!(h["mail_box"].as_str(), Some(old_box.as_str()));
    m.mail_box = Some(old_box.clone());
    m.state.finish_mail(&old_box, 7, "done", "old").unwrap();

    // 在 hello 与 op:"mail" 之间删掉并重建 mail.db，放进一封新信。
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(w.server.join(format!("aigit/upstream/mail.db{suffix}")));
    }
    let mb_new = MailBox::open(&w.server.join("aigit")).unwrap();
    let new_box = mb_new.box_id().unwrap();
    assert_ne!(old_box, new_box);
    let new_id = mb_new
        .put_with_stdin(
            &mid,
            &ca,
            a.wt.to_str().unwrap(),
            &["count".into(), "rebuilt".into()],
            None,
        )
        .unwrap();
    drop(mb_new);

    struct DirectLink<'a> {
        srv: &'a aigit_upstream::server::Server,
        sess: &'a mut ConnSession,
    }
    impl Link for DirectLink<'_> {
        fn call(&mut self, req: Value) -> LinkResult<Value> {
            Ok(self.srv.handle_in_session(self.sess, &req))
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

    // 同一轮用旧 mail_box 调 down::mail：服务器当场回 stale_mailbox，客户端清旧箱待报行，不偷跑新箱的信。
    let mut link = DirectLink {
        srv: &srv,
        sess: &mut sess,
    };
    let ran = aigit_upstream::down::mail(&mut m, &mut link).unwrap();
    assert_eq!(ran, 0);
    assert!(m.state.mail_entry(&old_box, 7).unwrap().is_none());
    assert!(
        w.count_log().is_empty(),
        "遇 stale_mailbox 本轮不得跑新箱信件"
    );
    let mb_check = MailBox::open_readonly(&w.server.join("aigit"))
        .unwrap()
        .unwrap();
    assert_eq!(
        mb_check.show(new_id).unwrap().map(|x| x.state).as_deref(),
        Some("new")
    );
}

#[test]
fn server_mailbox_rpcs_reject_null_and_empty_mail_box_when_box_exists() {
    let w = World::new("mb-sess-null-box");
    let srv = w.open_server();

    // 1. 尚无 mail.db 时：op:"mail" 带 null / 空串 返回空数组不报错，mail_take / mail_done 仍回 stale_mailbox 且不建库。
    let mut sess = ConnSession::default();
    let h = srv.handle_in_session(
        &mut sess,
        &json!({"op": "hello", "machine": "m-alpha", "since": null, "site": "h:/alpha"}),
    );
    assert_eq!(h["ok"], true, "{h}");
    assert!(h["mail_box"].is_null(), "{h}");
    for empty_box in [Value::Null, json!("")] {
        let m = srv.handle_in_session(&mut sess, &json!({"op": "mail", "mail_box": empty_box}));
        assert_eq!(m["ok"], true, "无箱时 op:mail 带 {empty_box} 应放行：{m}");
        assert!(m["mail_box"].is_null(), "{m}");
        assert_eq!(m["mail"], json!([]));

        let t = srv.handle_in_session(
            &mut sess,
            &json!({"op": "mail_take", "id": 1, "claim": "c1", "mail_box": empty_box}),
        );
        assert_eq!(t["ok"], false, "{t}");
        assert_eq!(t["error"], "stale_mailbox", "{t}");

        let d = srv.handle_in_session(
            &mut sess,
            &json!({"op": "mail_done", "id": 1, "state": "done", "result": "ok", "mail_box": empty_box}),
        );
        assert_eq!(d["ok"], false, "{d}");
        assert_eq!(d["error"], "stale_mailbox", "{d}");
    }
    assert!(!w.server.join("aigit/upstream/mail.db").exists());

    // 2. 服务器中途建出 mail.db 并放入一封信：三个入口收到 mail_box: null 或空串一律答 stale_mailbox。
    let mb = MailBox::open(&w.server.join("aigit")).unwrap();
    let id = mb
        .put_with_stdin(
            "m-alpha",
            &"a".repeat(32),
            "/wt/alpha",
            &["status".into()],
            None,
        )
        .unwrap();
    drop(mb);

    for bad_box in [Value::Null, json!("")] {
        for req in [
            json!({"op": "mail", "mail_box": bad_box}),
            json!({"op": "mail_take", "id": id, "claim": "c1", "mail_box": bad_box}),
            json!({"op": "mail_done", "id": id, "state": "done", "result": "ok", "mail_box": bad_box}),
        ] {
            let ans = srv.handle_in_session(&mut sess, &req);
            assert_eq!(ans["ok"], false, "{req} -> {ans}");
            assert_eq!(
                ans["error"], "stale_mailbox",
                "服务器已有信箱时 {req} 必须统一回 stale_mailbox：{ans}"
            );
        }
    }

    let mb_check = MailBox::open_readonly(&w.server.join("aigit"))
        .unwrap()
        .unwrap();
    assert_eq!(
        mb_check.show(id).unwrap().map(|x| x.state).as_deref(),
        Some("new"),
        "被 stale_mailbox 拒绝后信件状态不得被修改"
    );
}

#[test]
fn down_mail_skips_legacy_server_that_ignores_null_mail_box() {
    let w = World::new("mb-sess-legacy-null-box");
    let a = w.machine("alpha");
    w.edit(&a, "f0.txt", 1, "hi");
    let ca = w.change(&a);
    w.sync(&a);

    let mut m = w.open_machine(&a);
    m.mail_box = None;
    let mid = m.machine_id().unwrap().unwrap();
    let shown = m.local(json!({"op": "show", "id": &ca})).unwrap();
    let wt = shown["dir"]["path"].as_str().unwrap().to_string();
    let mut link = MockLink {
        on_call: Box::new(move |req| match req["op"].as_str().unwrap_or("") {
            "mail" => {
                assert!(req["mail_box"].is_null(), "{req}");
                json!({
                    "ok": true,
                    "mail_box": "mid-created-box",
                    "mail": [{
                        "id": 1, "machine": mid, "change": ca, "dir": wt,
                        "args": ["count", "should-skip"], "stdin": null, "state": "new",
                        "result": "", "created": 1, "updated": 1, "dismissed": null
                    }]
                })
            }
            other => panic!("旧服忽略 mail_box: null 时客户端应跳过本轮，不应再发 {other}"),
        }),
    };
    let ran = aigit_upstream::down::mail(&mut m, &mut link).unwrap();
    assert_eq!(ran, 0);
    assert!(w.count_log().is_empty());
}
