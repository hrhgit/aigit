//! 二、身份、搬家/拷贝/并发会话、按需不掉线与 `machine forget` 清信回归测试（F-07 #1–3）。

mod common;

use common::{World, wait_for_ok};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Stdio};

struct StopDaemon<'a>(&'a World, std::path::PathBuf);
impl Drop for StopDaemon<'_> {
    fn drop(&mut self) {
        let _ = self.0.aigit(&self.1, &["upstream", "stop"]);
    }
}

fn set_center_machine_id(data_dir: &Path, new_id: &str) {
    let conn = rusqlite::Connection::open(data_dir.join("state.db")).unwrap();
    conn.execute(
        "INSERT INTO meta(key, value) VALUES('machine', ?1) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        [new_id],
    )
    .unwrap();
}

struct ServeConn {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
    call: i64,
}

impl ServeConn {
    fn spawn(w: &World) -> Self {
        let mut cmd = w.cmd(Path::new(common::UPSTREAM), &w.server);
        cmd.args(["serve", w.server.to_str().unwrap()])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = cmd.spawn().unwrap();
        let stdin = child.stdin.take();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        Self {
            child,
            stdin,
            stdout,
            call: 1,
        }
    }

    fn rpc(&mut self, mut req: Value) -> Value {
        let id = self.call;
        self.call += 1;
        req["call"] = json!(id);
        let stdin = self.stdin.as_mut().unwrap();
        writeln!(stdin, "{req}").unwrap();
        stdin.flush().unwrap();
        let mut line = String::new();
        loop {
            line.clear();
            assert!(
                self.stdout.read_line(&mut line).unwrap() > 0,
                "serve 提前退出"
            );
            let v: Value = serde_json::from_str(&line).unwrap();
            if v.get("push").is_some() {
                continue;
            }
            assert_eq!(v["re"], json!(id), "{v}");
            return v;
        }
    }

    fn close(mut self) {
        self.stdin.take();
        let _ = self.child.wait();
    }
}

impl Drop for ServeConn {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn live_machine_id_used_everywhere_without_stale_cache() {
    let w = World::new("f07-live-id");
    assert_eq!(
        w.aigit(&w.server, &["upstream", "install", "--server", "--json"])
            .code,
        0
    );
    let a = w.machine("alpha");
    w.sync(&a);

    // 1. 改掉客户端本机中心的机器号（未跑下次 pass）：status 立刻返回新号，不读旧缓存。
    let new_client_id = "aa112233445566778899aabbccddeeff";
    set_center_machine_id(&a.repo.join(".git/aigit"), new_client_id);
    let cli_st = w.aigit(&a.repo, &["upstream", "status", "--json"]).json;
    assert_eq!(
        cli_st["machine"], new_client_id,
        "客户端 status 必须现取本机机器号，不读旧缓存：{cli_st}"
    );

    // 2. 改掉服务器中心的机器号（未跑下次 hello）：服务器 status 立刻返回新号，不三级回退。
    let new_srv_id = "bb112233445566778899aabbccddeeff";
    set_center_machine_id(&w.server.join("aigit"), new_srv_id);
    let srv_st = w.aigit(&w.server, &["upstream", "status", "--json"]).json;
    assert_eq!(
        srv_st["machine"], new_srv_id,
        "服务器 status 必须现取 server_machine，不再回退旧缓存：{srv_st}"
    );

    // 3. land.rs / cancel_rpc.rs 也必须拿现取的机器号（而不是 state.db 旧缓存）。
    let m = w.open_machine(&a);
    assert_eq!(
        m.machine_id().unwrap().as_deref(),
        Some(new_client_id),
        "Machine::machine_id 必须现取本机最新机器号"
    );
}

#[test]
fn site_move_and_hostname_rename_allowed_but_copy_alternation_alarms() {
    let w = World::new("f07-move-vs-copy");
    assert_eq!(
        w.aigit(&w.server, &["upstream", "install", "--server", "--json"])
            .code,
        0
    );

    // 1. 改主机名（host1:/repo -> host2:/repo）：只换一次，算搬家，更新地方且不报警。
    let id_host = "10000000000000000000000000000001";
    {
        let mut c = ServeConn::spawn(&w);
        let h1 = c.rpc(json!({"op": "hello", "machine": id_host, "since": null, "site": "host1:/work/repo", "daemon": false}));
        assert_eq!(h1["ok"], true, "{h1}");
        c.close();
    }
    {
        let mut c = ServeConn::spawn(&w);
        let h2 = c.rpc(json!({"op": "hello", "machine": id_host, "since": null, "site": "host2:/work/repo", "daemon": false}));
        assert_eq!(h2["ok"], true, "改主机名只换一次应算搬家不报警：{h2}");
        c.close();
    }
    let mls = w
        .aigit(&w.server, &["upstream", "machine", "ls", "--json"])
        .json;
    let rec = mls["machines"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["machine"] == id_host)
        .unwrap();
    assert_eq!(rec["site"], "host2:/work/repo", "搬家后应更新 site：{mls}");
    let srv_st = w.aigit(&w.server, &["upstream", "status", "--json"]).json;
    assert_eq!(srv_st["alarms"], json!([]), "搬家不应报警：{srv_st}");

    // 2. 真实仓库搬家（移动工作仓路径 A -> B）：搬过去后同步成功，不报 duplicate_machine。
    let a = w.machine("alpha");
    w.sync(&a);
    let moved_repo = w.root.join("alpha-moved");
    std::fs::rename(&a.repo, &moved_repo).unwrap();
    let sync_moved = w.aigit(&moved_repo, &["upstream", "--json"]);
    assert_eq!(
        sync_moved.code, 0,
        "仓库路径搬家后应允许同步不报警：{} {}",
        sync_moved.out, sync_moved.err
    );
    let srv_after_move = w.aigit(&w.server, &["upstream", "status", "--json"]).json;
    assert_eq!(
        srv_after_move["alarms"],
        json!([]),
        "路径搬家后服务器不应报 duplicate_machine：{srv_after_move}"
    );

    // 3. 拷贝后两边交替（A -> B -> A）：回到旧地方 A 立刻判拷贝、报 duplicate_machine。
    let id_copy = "20000000000000000000000000000002";
    {
        let mut c = ServeConn::spawn(&w);
        assert_eq!(
            c.rpc(json!({"op": "hello", "machine": id_copy, "since": null, "site": "h:/copy-a", "daemon": false}))["ok"],
            true
        );
        c.close();
    }
    {
        let mut c = ServeConn::spawn(&w);
        assert_eq!(
            c.rpc(json!({"op": "hello", "machine": id_copy, "since": null, "site": "h:/copy-b", "daemon": false}))["ok"],
            true
        );
        c.close();
    }
    {
        let mut c = ServeConn::spawn(&w);
        let back = c.rpc(json!({"op": "hello", "machine": id_copy, "since": null, "site": "h:/copy-a", "daemon": false}));
        assert_eq!(back["ok"], false, "A->B->A 来回换必须判拷贝拒绝：{back}");
        assert_eq!(back["error"], "duplicate_machine", "{back}");
        c.close();
    }
    let srv_dup = w.aigit(&w.server, &["upstream", "status", "--json"]).json;
    assert!(
        srv_dup["alarms"]
            .as_array()
            .unwrap()
            .iter()
            .any(|x| x["kind"] == format!("duplicate_machine:{id_copy}")),
        "A->B->A 必须在服务器记 duplicate_machine 警报：{srv_dup}"
    );
}

#[test]
fn simultaneous_two_sessions_same_machine_id_rejected_even_same_site() {
    let w = World::new("f07-two-sessions");
    assert_eq!(
        w.aigit(&w.server, &["upstream", "install", "--server", "--json"])
            .code,
        0
    );

    // 1. 同主机名、同路径、同机器号，但两个不同实例同时开着会话 -> 立即判 duplicate_machine。
    let id = "30000000000000000000000000000003";
    let mut c1 = ServeConn::spawn(&w);
    let h1 = c1.rpc(json!({
        "op": "hello",
        "machine": id,
        "since": null,
        "site": "same-host:/same/path",
        "daemon": true,
        "instance": "inst-copy-1",
    }));
    assert_eq!(h1["ok"], true, "{h1}");

    let mut c2 = ServeConn::spawn(&w);
    let h2 = c2.rpc(json!({
        "op": "hello",
        "machine": id,
        "since": null,
        "site": "same-host:/same/path",
        "daemon": true,
        "instance": "inst-copy-2",
    }));
    assert_eq!(
        h2["ok"], false,
        "同号同时开着两个不同会话必须拒绝（抓同主机名同路径拷贝）：{h2}"
    );
    assert_eq!(h2["error"], "duplicate_machine", "{h2}");
    c2.close();

    // 2. 同一实例重连（断网半开重连或同机前台与自己的常驻共生）不误报 duplicate_machine。
    let mut c_same = ServeConn::spawn(&w);
    let h_same = c_same.rpc(json!({
        "op": "hello",
        "machine": id,
        "since": null,
        "site": "same-host:/same/path",
        "daemon": true,
        "instance": "inst-copy-1",
    }));
    assert_eq!(h_same["ok"], true, "同实例重连不应误报重号：{h_same}");
    c_same.close();
    c1.close();

    // 3. 真实端到端：alpha 跑着常驻服务时，同仓库前台 `aigit upstream` 不误报重号；
    //    而另一个拷贝了同机器号的仓库 beta 前台同步（哪怕同时开着）会立刻被拒 duplicate_machine。
    let a = w.machine("alpha");
    w.git(&a.repo, &["config", "aigit-upstream.interval", "0.2"]);
    assert_eq!(w.aigit(&a.repo, &["upstream", "start", "--json"]).code, 0);
    let _guard = StopDaemon(&w, a.repo.clone());
    let alpha_id = w.aigit(&a.repo, &["upstream", "status", "--json"]).json["machine"]
        .as_str()
        .unwrap()
        .to_string();
    wait_for_ok("alpha 常驻完成首次握手", || {
        let mls = w.aigit(&w.server, &["upstream", "machine", "ls", "--json"]);
        if mls.json["machines"]
            .as_array()
            .is_some_and(|l| l.iter().any(|m| m["machine"] == alpha_id))
        {
            Ok(())
        } else {
            Err(mls.out)
        }
    });

    // 同机前台同步不误报重号。
    let fg_ok = w.aigit(&a.repo, &["upstream", "--json"]);
    assert_eq!(
        fg_ok.code, 0,
        "同机常驻运行中前台同步不得误报重号：{} {}",
        fg_ok.out, fg_ok.err
    );

    // 另一仓库拷了 alpha 的机器号，在 alpha 常驻会话开着时同步 -> 即使只连一次也立刻报 duplicate_machine。
    let b = w.machine("beta");
    set_center_machine_id(&b.repo.join(".git/aigit"), &alpha_id);
    let dup = w.aigit(&b.repo, &["upstream", "--json"]);
    assert_ne!(dup.code, 0, "并发同号拷贝应立刻被拒：{}", dup.out);
    assert_eq!(dup.json["error"], "duplicate_machine", "{}", dup.out);

    let _ = w.aigit(&a.repo, &["upstream", "stop"]);
}

#[test]
fn on_demand_machine_never_triggers_offline_alarm_while_daemon_machine_does() {
    let w = World::new("f07-on-demand");
    assert_eq!(
        w.aigit(&w.server, &["upstream", "install", "--server", "--json"])
            .code,
        0
    );
    w.git(&w.server, &["config", "aigit-upstream.alarmAfter", "60"]);

    // 1. alpha 按需同步（无常驻服务）。
    let a = w.machine("alpha");
    w.sync(&a);
    let alpha_id = w.aigit(&a.repo, &["upstream", "status", "--json"]).json["machine"]
        .as_str()
        .unwrap()
        .to_string();

    // 2. beta 起常驻服务完成一次握手后停服。
    let b = w.machine("beta");
    w.git(&b.repo, &["config", "aigit-upstream.interval", "0.2"]);
    assert_eq!(w.aigit(&b.repo, &["upstream", "start", "--json"]).code, 0);
    let _guard = StopDaemon(&w, b.repo.clone());
    let beta_id = w.aigit(&b.repo, &["upstream", "status", "--json"]).json["machine"]
        .as_str()
        .unwrap()
        .to_string();
    wait_for_ok("beta 常驻同步登记到服务器", || {
        let mls = w.aigit(&w.server, &["upstream", "machine", "ls", "--json"]);
        if mls.json["machines"]
            .as_array()
            .is_some_and(|l| l.iter().any(|m| m["machine"] == beta_id))
        {
            Ok(())
        } else {
            Err(mls.out)
        }
    });
    assert_eq!(w.aigit(&b.repo, &["upstream", "stop", "--json"]).code, 0);

    // 3. 把两台机器的 last_seen 都回调到很久以前。
    let old = aigit_plugin_kit::now() - 600;
    {
        let conn = rusqlite::Connection::open(w.server.join("aigit/upstream/server.db")).unwrap();
        conn.execute("UPDATE machines SET last_seen=?1", [old])
            .unwrap();
    }

    let srv_st = w.aigit(&w.server, &["upstream", "status", "--json"]).json;
    let mls = w
        .aigit(&w.server, &["upstream", "machine", "ls", "--json"])
        .json;
    let find_m = |arr: &Value, id: &str| {
        arr["machines"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["machine"] == id)
            .unwrap()
            .clone()
    };

    // 按需机器 alpha：daemon=false、offline=false、无 machine_offline 警报，仍保留 last_seen。
    let st_a = find_m(&srv_st, &alpha_id);
    let ls_a = find_m(&mls, &alpha_id);
    assert_eq!(st_a["daemon"], false, "{st_a}");
    assert_eq!(st_a["offline"], false, "{st_a}");
    assert_eq!(st_a["last_seen"], old, "{st_a}");
    assert_eq!(ls_a, st_a, "status 与 machine ls 机器条目口径必须一致");
    assert!(
        !srv_st["alarms"]
            .as_array()
            .unwrap()
            .iter()
            .any(|x| x["kind"] == format!("machine_offline:{alpha_id}")),
        "按需模式不得报 machine_offline：{srv_st}"
    );

    // 常驻机器 beta：daemon=true、offline=true、报 machine_offline:<beta_id>。
    let st_b = find_m(&srv_st, &beta_id);
    let ls_b = find_m(&mls, &beta_id);
    assert_eq!(st_b["daemon"], true, "{st_b}");
    assert_eq!(st_b["offline"], true, "{st_b}");
    assert_eq!(ls_b, st_b, "status 与 machine ls 机器条目口径必须一致");
    assert!(
        srv_st["alarms"]
            .as_array()
            .unwrap()
            .iter()
            .any(|x| x["kind"] == format!("machine_offline:{beta_id}")),
        "常驻模式超时必须报 machine_offline：{srv_st}"
    );
}

#[test]
fn machine_forget_aborts_unfinished_mail_and_clears_stale_alarm() {
    let w = World::new("f07-forget-mail");
    assert_eq!(
        w.aigit(&w.server, &["upstream", "install", "--server", "--json"])
            .code,
        0
    );
    w.git(&w.server, &["config", "aigit-upstream.alarmAfter", "60"]);
    let a = w.machine("alpha");
    w.edit(&a, "f0.txt", 1, "hi");
    w.sync(&a);
    let ca = w.change(&a);
    let alpha_id = w.aigit(&a.repo, &["upstream", "status", "--json"]).json["machine"]
        .as_str()
        .unwrap()
        .to_string();

    // 放两封信：一封停在 new，一封停在 taken，都回调 created 触发 mail:stale。
    let m1 = w.aigit(
        &w.server,
        &["upstream", "at", &ca, "--json", "--", "status"],
    );
    assert_eq!(m1.code, 0, "{}", m1.out);
    let id1 = m1.json["mail"].as_i64().unwrap();
    let m2 = w.aigit(
        &w.server,
        &["upstream", "at", &ca, "--json", "--", "status"],
    );
    assert_eq!(m2.code, 0, "{}", m2.out);
    let id2 = m2.json["mail"].as_i64().unwrap();
    let old = aigit_plugin_kit::now() - 600;
    {
        let conn = rusqlite::Connection::open(w.server.join("aigit/upstream/mail.db")).unwrap();
        conn.execute("UPDATE mail SET created=?1", [old]).unwrap();
        conn.execute(
            "UPDATE mail SET state='taken', claim='c1' WHERE id=?1",
            [id2],
        )
        .unwrap();
    }
    let before = w.aigit(&w.server, &["upstream", "status", "--json"]).json;
    assert!(
        before["alarms"]
            .as_array()
            .unwrap()
            .iter()
            .any(|x| x["kind"] == format!("mail:stale:{id1}")),
        "注销前应有 mail:stale：{before}"
    );

    // 注销 alpha：两封未完信标成 aborted，不再报 mail:stale，且可以 dismiss。
    let fg = w.aigit(
        &w.server,
        &["upstream", "machine", "forget", &alpha_id[..8], "--json"],
    );
    assert_eq!(fg.code, 0, "{} {}", fg.out, fg.err);
    assert_eq!(fg.json["aborted_mail"], json!([id1, id2]), "{}", fg.out);

    for id in [id1, id2] {
        let show = w
            .aigit(
                &w.server,
                &["upstream", "mail", "show", &id.to_string(), "--json"],
            )
            .json;
        assert_eq!(show["state"], "aborted", "应标成 aborted：{show}");
    }
    let after = w.aigit(&w.server, &["upstream", "status", "--json"]).json;
    let kinds: Vec<&str> = after["alarms"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|x| x["kind"].as_str())
        .collect();
    assert!(
        !kinds.iter().any(|k| k.starts_with("mail:stale:")),
        "注销后不得再报 mail:stale：{after}"
    );
    assert!(
        kinds.contains(&format!("mail:aborted:{id1}").as_str())
            && kinds.contains(&format!("mail:aborted:{id2}").as_str()),
        "注销后应转为可清除的 mail:aborted：{after}"
    );
}

#[test]
fn empty_instance_id_connections_are_not_treated_as_same_session_owner() {
    let w = World::new("sess-empty-inst");
    assert_eq!(
        w.aigit(&w.server, &["upstream", "install", "--server", "--json"])
            .code,
        0
    );

    // 连接 1 与连接 2 都传空 instance_id：两边 instance_id 非空且相等才算同一主人，
    // 第二个活跃连接必须被拒为 duplicate_machine，不再命中 same_owner。
    let id = "40000000000000000000000000000004";
    let mut c1 = ServeConn::spawn(&w);
    let h1 = c1.rpc(json!({
        "op": "hello",
        "machine": id,
        "since": null,
        "site": "same-host:/empty-inst",
        "daemon": true,
        "instance": "",
    }));
    assert_eq!(h1["ok"], true, "{h1}");

    let mut c2 = ServeConn::spawn(&w);
    let h2 = c2.rpc(json!({
        "op": "hello",
        "machine": id,
        "since": null,
        "site": "same-host:/empty-inst",
        "daemon": true,
        "instance": "",
    }));
    assert_eq!(
        h2["ok"], false,
        "两边 instance_id 均为空时不得当成同一个主人放行：{h2}"
    );
    assert_eq!(h2["error"], "duplicate_machine", "{h2}");
    c2.close();
    c1.close();
}
