//! 第三轮审查修补：S8（服务器与信箱身份）、M14（本机机器号变化与两机同号）、M7（state.db 丢失）。

use crate::net::{FakeLink, Faults};
use crate::world::Sim;
use aigit_upstream::local::State;
use aigit_upstream::machine::MACHINE_KEY;
use aigit_upstream::server::Server;

fn state(sim: &Sim, i: usize) -> State {
    State::open(&sim.ms[i].repo.join(".git/aigit")).unwrap()
}

fn alarm_kinds(sim: &Sim, i: usize) -> Vec<String> {
    state(sim, i)
        .alarms()
        .unwrap()
        .into_iter()
        .map(|(k, _, _)| k)
        .collect()
}

fn delete_upstream_db(dir: &std::path::Path, base: &str) {
    let up = dir.join("upstream");
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(up.join(format!("{base}{suffix}")));
    }
}

fn set_center_machine_id(data_dir: &std::path::Path, new_id: &str) {
    let db = rusqlite::Connection::open(data_dir.join("state.db")).unwrap();
    db.execute(
        "INSERT INTO meta(key, value) VALUES('machine', ?1) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        [new_id],
    )
    .unwrap();
}

// S8-A：服务器重建 mail.db 后自增 id 从 1 重计，客户端必须按（信箱标识, 号）防重并报警，
// 绝不能把新信箱的第 1 封信当成旧信箱已跑完的 #1 静默吞掉并伪报 done。
#[test]
fn s8_server_rebuilt_mailbox_does_not_swallow_new_mail() {
    let mut sim = Sim::new("s8-mailbox-rebuild", 1, 51);
    sim.w.edit(&sim.ms[0], "f0.txt", 1, "a");
    sim.pass(0, Faults::none(), None).unwrap();
    let change = sim.w.change(&sim.ms[0]);
    let data = sim.server.git.data_dir.clone();

    let put1 = aigit_upstream::at::at_with(
        &sim.server.run,
        &data,
        &change,
        &["count".into(), "old-box".into()],
    )
    .unwrap();
    assert_eq!(put1["mail"].as_i64(), Some(1));
    sim.pass(0, Faults::none(), None).unwrap();
    assert_eq!(sim.w.count_log().len(), 1);

    // 删掉服务器 mail.db 重建，新放一封全新信件（id 仍为 1）。
    delete_upstream_db(&data, "mail.db");
    let put2 = aigit_upstream::at::at_with(
        &sim.server.run,
        &data,
        &change,
        &["count".into(), "new-box".into()],
    )
    .unwrap();
    assert_eq!(put2["mail"].as_i64(), Some(1));

    sim.pass(0, Faults::none(), None).unwrap();
    let log = sim.w.count_log();
    assert_eq!(
        log.len(),
        2,
        "重建信箱后的新信 #1 必须真正执行，不能被旧记录吞掉：{log:?}"
    );
    assert!(log[1].starts_with("new-box "), "{log:?}");
    assert!(
        alarm_kinds(&sim, 0).contains(&"mailbox_reset".to_string()),
        "信箱标识变化应显式报警：{:?}",
        alarm_kinds(&sim, 0)
    );
}

// S8-B：切换到另一台服务器后，`hello` 发现服务器标识变化：显式报警 `server_changed`，
// 并作废按旧服务器记的缓存（信、requests.server_entry、sent、imported、SERVER_SEQ、SEEN_MAIN）。
#[test]
fn s8_switching_server_alarms_and_invalidates_per_server_caches() {
    let mut sim = Sim::new("s8-switch-server", 2, 52);
    // 在 server1 上：M0 发改动 CA 并请求落地，M1 发改动 CB 让 M0 导入，server1 给 M0 发一封信 #1。
    sim.w.edit(&sim.ms[0], "f0.txt", 1, "alpha-1");
    let ca = sim.w.change(&sim.ms[0]);
    sim.w.ok(&sim.ms[0].wt, &["land", "--no-wait"]);
    sim.w.local_queue_run(&sim.ms[0]);
    sim.w.edit(&sim.ms[1], "f1.txt", 1, "beta-1");
    let cb = sim.w.change(&sim.ms[1]);
    sim.pass(0, Faults::none(), None).unwrap();
    sim.pass(1, Faults::none(), None).unwrap();
    sim.pass(0, Faults::none(), None).unwrap();
    assert_eq!(
        sim.w.ok(&sim.ms[0].repo, &["show", &cb])["change"]["state"],
        "open"
    );
    let data1 = sim.server.git.data_dir.clone();
    let put1 = aigit_upstream::at::at_with(
        &sim.server.run,
        &data1,
        &ca,
        &["count".into(), "srv1-mail".into()],
    )
    .unwrap();
    assert_eq!(put1["mail"].as_i64(), Some(1));
    sim.pass(0, Faults::none(), None).unwrap();
    assert_eq!(sim.w.count_log().len(), 1);

    // 建第二台独立服务器 server2（同起点裸克隆 + 全新 aigit init）。
    let server2_path = sim.w.root.join("server2.git");
    sim.w.git(
        &sim.w.root,
        &[
            "clone",
            "-q",
            "--bare",
            sim.w.server.to_str().unwrap(),
            server2_path.to_str().unwrap(),
        ],
    );
    sim.w.ok(&server2_path, &["init"]);
    let server2 =
        Server::open_with(&server2_path, crate::world::runner(&sim.w, &server2_path)).unwrap();

    // M0 切到 server2 并同步一次：应报 server_changed、重传 CA 并重排请求到 server2、补关旧 CB。
    {
        let mut m0 = sim.machine(0);
        let mut link = FakeLink::new(&sim.net, &server2, m0.run.clone());
        m0.pass(&mut link).unwrap();
    }
    assert!(
        alarm_kinds(&sim, 0).contains(&"server_changed".to_string()),
        "换服务器应记 server_changed 警报：{:?}",
        alarm_kinds(&sim, 0)
    );
    assert_eq!(
        sim.w.aigit(&server2_path, &["show", &ca, "--json"]).code,
        0,
        "作废 sent 缓存后本机开放改动 CA 应重新送到 server2"
    );
    let q2 = sim.w.ok(&server2_path, &["queue", "ls", "--all"]);
    assert_eq!(
        q2["entries"].as_array().map(Vec::len),
        Some(1),
        "作废 requests.server_entry 后等待中的落地请求应重新排进 server2：{q2}"
    );
    assert_eq!(
        sim.w.ok(&sim.ms[0].repo, &["show", &cb])["change"]["state"],
        "closed",
        "server2 上没有的旧远端改动 CB 应被补关"
    );

    // server2 发第 1 封信给 M0（id=1）：绝不能撞上 server1 的 mail #1。
    let data2 = server2.git.data_dir.clone();
    let put2 = aigit_upstream::at::at_with(
        &server2.run,
        &data2,
        &ca,
        &["count".into(), "srv2-mail".into()],
    )
    .unwrap();
    assert_eq!(put2["mail"].as_i64(), Some(1));
    {
        let mut m0 = sim.machine(0);
        let mut link = FakeLink::new(&sim.net, &server2, m0.run.clone());
        m0.pass(&mut link).unwrap();
    }
    let log = sim.w.count_log();
    assert_eq!(log.len(), 2, "server2 的信 #1 必须执行：{log:?}");
    assert!(log[1].starts_with("srv2-mail "), "{log:?}");

    // 一次性警报 `server_changed` 可用 `aigit upstream dismiss` 清除。
    let d = sim.w.aigit(
        &sim.ms[0].repo,
        &["upstream", "dismiss", "server_changed", "--json"],
    );
    assert_eq!(d.code, 0, "{} {}", d.out, d.err);
    assert!(!alarm_kinds(&sim, 0).contains(&"server_changed".to_string()));
}

// M14-A：本机中心的机器号变化后，`Machine::pass` 发 `hello` 前必须核对最新机器号并更新缓存、
// 请求重连长连接，发出的 `hello` 必须带着新机器号。
#[test]
fn m14_local_machine_id_change_updates_before_hello_and_flags_reconnect() {
    let mut sim = Sim::new("m14-machine-change", 1, 53);
    sim.pass(0, Faults::none(), None).unwrap();
    let old_id = state(&sim, 0).meta(MACHINE_KEY).unwrap().unwrap();
    let new_id = "11223344556677889900aabbccddeeff";
    assert_ne!(old_id, new_id);
    set_center_machine_id(&sim.ms[0].repo.join(".git/aigit"), new_id);

    // 捕获 hello 里发送的 machine 字段。
    struct CaptureHello<'a> {
        inner: FakeLink<'a>,
        hello_machine: Option<String>,
    }
    impl aigit_upstream::link::Link for CaptureHello<'_> {
        fn call(
            &mut self,
            req: serde_json::Value,
        ) -> aigit_upstream::link::LinkResult<serde_json::Value> {
            if req["op"] == "hello" {
                self.hello_machine = req["machine"].as_str().map(String::from);
            }
            self.inner.call(req)
        }
        fn pushes(&mut self) -> Vec<serde_json::Value> {
            self.inner.pushes()
        }
        fn push(&mut self, refspecs: &[String]) -> aigit_upstream::link::LinkResult<()> {
            self.inner.push(refspecs)
        }
        fn fetch(&mut self, refspecs: &[String]) -> aigit_upstream::link::LinkResult<()> {
            self.inner.fetch(refspecs)
        }
    }

    let mut m0 = sim.machine(0);
    let mut link = CaptureHello {
        inner: FakeLink::new(&sim.net, &sim.server, m0.run.clone()),
        hello_machine: None,
    };
    let report = m0.pass(&mut link).unwrap();
    assert!(report.reconnect, "本机机器号变化应要求常驻服务重连长连接");
    assert_eq!(
        link.hello_machine.as_deref(),
        Some(new_id),
        "hello 发出前必须核对最新本机机器号，不能沿用旧缓存"
    );
    assert_eq!(
        state(&sim, 0).meta(MACHINE_KEY).unwrap().as_deref(),
        Some(new_id)
    );
    assert!(
        alarm_kinds(&sim, 0).contains(&"machine_changed".to_string()),
        "本机机器号变化应记警报：{:?}",
        alarm_kinds(&sim, 0)
    );
}

// M14-B：两台机器同号（拷贝了 `.git/aigit/state.db`）交替同步（A->B->A）或与服务器同号：
// 必须报警并拒绝同步，且说明修法（重建中心），不偷跑对方信件。
#[test]
fn m14_duplicate_machine_id_alarms_and_refuses_sync() {
    let mut sim = Sim::new("m14-dup-machine", 2, 54);
    sim.w.edit(&sim.ms[0], "f0.txt", 1, "a");
    sim.pass(0, Faults::none(), None).unwrap();
    let id0 = state(&sim, 0).meta(MACHINE_KEY).unwrap().unwrap();
    let ca = sim.w.change(&sim.ms[0]);
    let data = sim.server.git.data_dir.clone();

    // 模拟把 M0 的 `.git/aigit/state.db` 拷贝到 M1（使两机同号）。
    // 先让 M1 在自己的目录里发一个改动并同步一次（单次换位 A->B 视作搬家），
    // 再给 M1 放一封信，随后 M0 同步回来（B->A 立刻判拷贝报 duplicate_machine），绝不偷跑 M1 的信。
    set_center_machine_id(&sim.ms[1].repo.join(".git/aigit"), &id0);
    sim.w.edit(&sim.ms[1], "f1.txt", 1, "b");
    let cb = sim.w.change(&sim.ms[1]);
    sim.pass(1, Faults::none(), None).unwrap();

    let put = aigit_upstream::at::at_with(
        &sim.server.run,
        &data,
        &cb,
        &["count".into(), "for-m1".into()],
    )
    .unwrap();
    let mail_id = put["mail"].as_i64().unwrap();

    let err = sim.pass(0, Faults::none(), None).unwrap_err();
    assert!(
        err.contains("duplicate_machine") && err.contains("重建中心"),
        "两机交替同号必须拒绝同步并说明重建中心：{err}"
    );
    assert!(
        alarm_kinds(&sim, 0).contains(&"duplicate_machine".to_string()),
        "M0 应记 duplicate_machine 警报：{:?}",
        alarm_kinds(&sim, 0)
    );
    let mb = aigit_upstream::mail::MailBox::open(&data).unwrap();
    assert_eq!(
        mb.show(mail_id).unwrap().map(|m| m.state).as_deref(),
        Some("new"),
        "被拒绝的同号机器不能偷跑信件"
    );

    // M1 处于当前登记位置仍可正常收信执行。
    sim.pass(1, Faults::none(), None).unwrap();
    assert_eq!(sim.w.count_log().len(), 1);
    assert_eq!(
        mb.show(mail_id).unwrap().map(|m| m.state).as_deref(),
        Some("done")
    );
    let _ = ca;

    // 场景 2：客户端与服务器同号也必须拒绝同步。
    let srv_id = sim
        .w
        .aigit(&sim.w.server, &["upstream", "status", "--json"])
        .json["machine"]
        .as_str()
        .unwrap()
        .to_string();
    set_center_machine_id(&sim.ms[1].repo.join(".git/aigit"), &srv_id);
    let err2 = sim.pass(1, Faults::none(), None).unwrap_err();
    assert!(
        err2.contains("duplicate_machine"),
        "与服务器同号必须拒绝同步：{err2}"
    );
}

// M7-A：`state.db` 丢了后，`bootstrap_open` 也检查本机中心里仍开着的远端改动，
// 把服务器上已经关闭的补关，不留永久假冲突。
#[test]
fn m7_state_db_loss_closes_stale_open_remote_changes() {
    let mut sim = Sim::new("m7-bootstrap-close", 2, 55);
    sim.w.edit(&sim.ms[1], "f1.txt", 1, "beta-open");
    let cb = sim.w.change(&sim.ms[1]);
    sim.pass(1, Faults::none(), None).unwrap();
    sim.pass(0, Faults::none(), None).unwrap();
    assert_eq!(
        sim.w.ok(&sim.ms[0].repo, &["show", &cb])["change"]["state"],
        "open"
    );

    // M1 关闭 CB 并同步到服务器；删掉 M0 的 upstream/state.db 后再同步。
    sim.w.ok(&sim.ms[1].repo, &["close", &cb]);
    sim.pass(1, Faults::none(), None).unwrap();
    assert_eq!(
        sim.w.ok(&sim.w.server, &["show", &cb])["change"]["state"],
        "closed"
    );
    delete_upstream_db(&sim.ms[0].repo.join(".git/aigit"), "state.db");

    sim.pass(0, Faults::none(), None).unwrap();
    assert_eq!(
        sim.w.ok(&sim.ms[0].repo, &["show", &cb])["change"]["state"],
        "closed",
        "state.db 丢失后 bootstrap_open 必须补关服务器上已关闭的远端改动"
    );
}

// M7-B：跑信后 `mail_done` 还没送到服务器，本机 `state.db` 丢了：
// 服务器在取信前已记 `taken`，下次同步不得重复执行第二遍，并转报 `aborted` 进警报。
#[test]
fn m7_state_db_loss_after_mail_run_does_not_run_mail_twice() {
    let mut sim = Sim::new("m7-mail-db-loss", 1, 56);
    sim.w.edit(&sim.ms[0], "f0.txt", 1, "a");
    sim.pass(0, Faults::none(), None).unwrap();
    let ca = sim.w.change(&sim.ms[0]);
    let data = sim.server.git.data_dir.clone();
    let put = aigit_upstream::at::at_with(
        &sim.server.run,
        &data,
        &ca,
        &["count".into(), "once-only".into()],
    )
    .unwrap();
    let mail_id = put["mail"].as_i64().unwrap();

    // 第一次同步：信执行完一次，但 `mail_done` 到达服务器前断了。
    {
        let mut m0 = sim.machine(0);
        let mut link = FakeLink::new(&sim.net, &sim.server, m0.run.clone());
        link.drop_req_of = Some("mail_done".into());
        assert!(
            m0.pass(&mut link).is_err(),
            "mail_done 请求应在到服务器前断掉"
        );
    }
    assert_eq!(sim.w.count_log().len(), 1, "第一次同步应已跑完 1 次");

    // 删掉本机 upstream/state.db，模拟状态库丢失。
    delete_upstream_db(&sim.ms[0].repo.join(".git/aigit"), "state.db");

    // 第二次同步：绝不能再跑第二遍，且服务器应记成 aborted 进警报。
    sim.pass(0, Faults::none(), None).unwrap();
    assert_eq!(
        sim.w.count_log().len(),
        1,
        "state.db 丢失后同一封信绝不能跑第二遍：{:?}",
        sim.w.count_log()
    );
    let mb = aigit_upstream::mail::MailBox::open(&data).unwrap();
    assert_eq!(
        mb.show(mail_id).unwrap().map(|m| m.state).as_deref(),
        Some("aborted"),
        "无法确认是否已跑完时应回报 aborted"
    );
}
