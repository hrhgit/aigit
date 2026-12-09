//! 多机同步和内核的界面对齐测试（F-11 剩余项 + 服务器大局视图）：
//! 1. `pre-land` 回答里不重复写插件名，并写明排在哪个远端服务器上；
//! 2. 服务器三种信件警报不给 `dir`，改给 `machine` + `path`，正文写“机器 <短号> 的目录 <path>”。

mod common;

use common::World;
use serde_json::json;
use std::io::Write;
use std::path::Path;
use std::process::Stdio;

fn run_pre_land(w: &World, repo: &Path, input: &serde_json::Value) -> (i32, String, String) {
    let mut cmd = w.cmd(Path::new(common::UPSTREAM), repo);
    cmd.args(["pre-land"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.to_string().as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn pre_land_reasons_omit_plugin_name_and_name_remote() {
    let w = World::new("align-pre-land");
    let a = w.machine("alpha");
    w.edit(&a, "f0.txt", 1, "v1");

    // 1. 允许本地 runner 跑 `aigit land`：内核转述时只出现一次 `aigit-upstream`，并点明远端名 origin。
    let mut cmd = w.cmd(common::aigit_bin(), &a.wt);
    cmd.args(["land"]).env_remove("AIGIT_NO_RUNNER");
    let out = cmd.output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout={stdout} stderr={stderr}"
    );
    assert!(
        stdout.contains("已交给 aigit-upstream，会自动收尾：在服务器 origin 上排队"),
        "stdout={stdout}"
    );
    assert_eq!(
        stdout.matches("aigit-upstream").count(),
        1,
        "插件名不应重复出现：stdout={stdout}"
    );
    let entry = &w.local_entries(&a)[0];
    let detail_msg = entry["detail"]["message"].as_str().unwrap_or("");
    assert_eq!(
        detail_msg, "aigit-upstream：在服务器 origin 上排队",
        "detail={entry}"
    );

    // 2. 换远端名 corp：WAITING 和 CANCEL_WAITING 都不含 `aigit-upstream`，并带出远端名 corp。
    w.git(&a.repo, &["remote", "rename", "origin", "corp"]);
    w.git(&a.repo, &["config", "aigit-upstream.remote", "corp"]);
    let ask = json!({
        "entry": entry["entry"],
        "kind": "land",
        "change": entry["change"],
        "version": entry["version"],
        "stage": "land",
    });
    let (code, out_wait, err_wait) = run_pre_land(&w, &a.repo, &ask);
    assert_eq!(code, 0, "out={out_wait} err={err_wait}");
    let reply: serde_json::Value = serde_json::from_str(out_wait.trim()).unwrap();
    assert_eq!(reply["decision"], "pending", "{reply}");
    assert_eq!(reply["reason"], "在服务器 corp 上排队", "{reply}");

    // 写入 want_cancel 模拟待取消，再问 stage=land 走 CANCEL_WAITING。
    let alpha_id = w.aigit(&a.repo, &["upstream", "status", "--json"]).json["machine"]
        .as_str()
        .unwrap()
        .to_string();
    let rid = format!(
        "up/{alpha_id}/{}/land/{}",
        entry["entry"].as_i64().unwrap(),
        entry["version"].as_str().unwrap()
    );
    let state = aigit_upstream::local::State::open(&a.repo.join(".git/aigit")).unwrap();
    state.note_want_cancel(&rid).unwrap();
    drop(state);

    let (code, out_cancel, err_cancel) = run_pre_land(&w, &a.repo, &ask);
    assert_eq!(code, 0, "out={out_cancel} err={err_cancel}");
    let reply_c: serde_json::Value = serde_json::from_str(out_cancel.trim()).unwrap();
    let reason_c = reply_c["reason"].as_str().unwrap_or("");
    assert!(
        !reason_c.contains("aigit-upstream"),
        "取消等待文案不得包含插件名：{reply_c}"
    );
    assert!(
        reason_c.contains("corp"),
        "取消等待文案应带远端名：{reply_c}"
    );

    // 3. 删掉 remote 走 NO_REMOTE_INFLIGHT：不出现“由 aigit-upstream 拦住”。
    w.git(&a.repo, &["config", "--unset", "aigit-upstream.remote"]);
    let (code, out_nr, err_nr) = run_pre_land(&w, &a.repo, &ask);
    assert_eq!(code, 0, "out={out_nr} err={err_nr}");
    let reply_nr: serde_json::Value = serde_json::from_str(out_nr.trim()).unwrap();
    let reason_nr = reply_nr["reason"].as_str().unwrap_or("");
    assert!(
        !reason_nr.contains("由 aigit-upstream"),
        "无远端提示不应自报插件名：{reply_nr}"
    );

    // 4. `pre-land` 失败退出（如服务器角色）：stderr 不自己再冠 `aigit-upstream：`。
    let inst = w.aigit(&w.server, &["upstream", "install", "--server", "--json"]);
    assert_eq!(inst.code, 0, "{} {}", inst.out, inst.err);
    let (code, _, err_srv) = run_pre_land(&w, &w.server, &ask);
    assert_ne!(code, 0);
    assert!(
        !err_srv.trim_start().starts_with("aigit-upstream："),
        "pre-land 失败 stderr 不应自带插件名前缀：{err_srv}"
    );
}

#[test]
fn server_mail_alarms_use_machine_and_path_not_dir() {
    let w = World::new("align-mail-alarms");
    let srv_wt = w.root.join("srv-wt");
    w.ok(&w.server, &["connect", srv_wt.to_string_lossy().as_ref()]);
    let inst = w.aigit(&w.server, &["upstream", "install", "--server", "--json"]);
    assert_eq!(inst.code, 0, "{} {}", inst.out, inst.err);
    w.git(&w.server, &["config", "aigit-upstream.alarmAfter", "60"]);

    let a = w.machine("alpha");
    w.edit(&a, "f0.txt", 1, "m1");
    w.sync(&a);
    let ca = w.change(&a);
    let alpha_id = w.aigit(&a.repo, &["upstream", "status", "--json"]).json["machine"]
        .as_str()
        .unwrap()
        .to_string();
    let short_m = aigit_plugin_kit::short_id(&alpha_id);
    let remote_dir = a.wt.canonicalize().unwrap().to_string_lossy().into_owned();

    // 1. failed 信
    let m_fail = w.aigit(
        &w.server,
        &["upstream", "at", &ca, "--json", "--", "no-such-cmd"],
    );
    assert_eq!(m_fail.code, 0, "{} {}", m_fail.out, m_fail.err);
    let id_fail = m_fail.json["mail"].as_i64().unwrap();
    w.sync(&a);

    // 2. stale 信（new）+ stale 信（taken）+ unknown 状态信
    let m_stale_new = w.aigit(
        &w.server,
        &["upstream", "at", &ca, "--json", "--", "status"],
    );
    let id_stale_new = m_stale_new.json["mail"].as_i64().unwrap();
    let m_stale_taken = w.aigit(
        &w.server,
        &["upstream", "at", &ca, "--json", "--", "status"],
    );
    let id_stale_taken = m_stale_taken.json["mail"].as_i64().unwrap();
    let m_unknown = w.aigit(
        &w.server,
        &["upstream", "at", &ca, "--json", "--", "status"],
    );
    let id_unknown = m_unknown.json["mail"].as_i64().unwrap();

    let old = aigit_plugin_kit::now() - 600;
    {
        let conn = rusqlite::Connection::open(w.server.join("aigit/upstream/mail.db")).unwrap();
        conn.execute(
            "UPDATE mail SET created=?1 WHERE id=?2",
            rusqlite::params![old, id_stale_new],
        )
        .unwrap();
        conn.execute(
            "UPDATE mail SET state='taken', created=?1 WHERE id=?2",
            rusqlite::params![old, id_stale_taken],
        )
        .unwrap();
        conn.execute(
            "UPDATE mail SET state='mystery' WHERE id=?1",
            rusqlite::params![id_unknown],
        )
        .unwrap();
    }

    let st = w.aigit(&w.server, &["upstream", "status", "--json"]).json;
    let alarms = st["alarms"].as_array().unwrap();
    let expected_loc = format!("机器 {short_m} 的目录 {remote_dir}");
    for kind in [
        format!("mail:failed:{id_fail}"),
        format!("mail:stale:{id_stale_new}"),
        format!("mail:stale:{id_stale_taken}"),
        format!("mail:unknown:{id_unknown}"),
    ] {
        let alarm = alarms
            .iter()
            .find(|x| x["kind"] == kind)
            .unwrap_or_else(|| panic!("缺少警报 {kind}：{alarms:?}"));
        assert!(
            alarm.get("dir").is_none(),
            "{kind} 不得再带 dir 字段：{alarm}"
        );
        assert_eq!(alarm["machine"], alpha_id, "{kind}: {alarm}");
        assert_eq!(alarm["path"], remote_dir, "{kind}: {alarm}");
        let text = alarm["text"].as_str().unwrap_or("");
        assert!(
            text.contains(&expected_loc),
            "{kind} 正文应写“{expected_loc}”：{text}"
        );
    }

    // 3. 在服务器工作目录跑 `aigit status`：内核不再把远端路径当成本机目录冠上“目录 alpha-w1：”。
    let srv_status = w.aigit(&srv_wt, &["status"]);
    assert_eq!(srv_status.code, 0, "{}", srv_status.err);
    assert!(
        !srv_status.out.contains("目录 alpha-w1："),
        "服务器 aigit status 不得把远端目录标成本机目录：\n{}",
        srv_status.out
    );
    assert!(
        srv_status.out.contains(&expected_loc),
        "服务器 aigit status 应显示机器短号和远端路径：\n{}",
        srv_status.out
    );
}

#[test]
fn server_status_shows_full_picture_machines_queue_and_mail_counts() {
    let w = World::new("align-srv-overview");
    let inst = w.aigit(&w.server, &["upstream", "install", "--server", "--json"]);
    assert_eq!(inst.code, 0, "{} {}", inst.out, inst.err);
    w.git(&w.server, &["config", "aigit-upstream.alarmAfter", "60"]);

    // 1. 干净服务器只读 status 不建库，顶层有空 queue。
    let empty_st = w.aigit(&w.server, &["upstream", "status", "--json"]);
    assert_eq!(empty_st.code, 0, "{} {}", empty_st.out, empty_st.err);
    assert_eq!(empty_st.json["queue"], json!([]), "{}", empty_st.out);
    assert!(!w.server.join("aigit/upstream").exists());

    let a = w.machine("alpha");
    let b = w.machine("beta");
    let alpha_id = w.aigit(&a.repo, &["upstream", "status", "--json"]).json["machine"]
        .as_str()
        .unwrap()
        .to_string();
    let beta_id = w.aigit(&b.repo, &["upstream", "status", "--json"]).json["machine"]
        .as_str()
        .unwrap()
        .to_string();
    let short_a = aigit_plugin_kit::short_id(&alpha_id);
    let short_b = aigit_plugin_kit::short_id(&beta_id);

    // 2. alpha 先落一版到主干（已结束条目，之后不应出现在活跃 queue 中），再排一版新的落地。
    w.edit(&a, "f0.txt", 1, "first-landed");
    w.ok(&a.wt, &["land", "--no-wait"]);
    w.local_queue_run(&a);
    w.sync(&a);
    // beta 先导入这一版，落地后才能在本机认出这次落地并发起 revert。
    w.sync(&b);
    w.server_queue_run();
    w.sync(&a);
    let landed_main = w.git(&w.server, &["rev-parse", common::MAIN]);
    let prev_main = w.git(&w.server, &["rev-parse", &format!("{}~1", common::MAIN)]);

    // alpha 排一个未结束的 land 请求；beta 排一个未结束的 revert 请求与一个 rollback 请求。
    w.edit(&a, "f1.txt", 2, "pending-land");
    let land_req = w.ok(&a.wt, &["land", "--no-wait"]);
    let land_ver = land_req["entry"]["version"].as_str().unwrap().to_string();
    w.local_queue_run(&a);
    w.sync(&a);

    w.sync(&b);
    let rev_req = w.ok(&b.repo, &["revert", &landed_main, "--no-wait"]);
    assert_eq!(rev_req["entry"]["kind"], "revert", "{rev_req}");
    let rb_req = w.ok(&b.repo, &["revert", "--to", &prev_main, "--no-wait"]);
    assert_eq!(rb_req["entry"]["kind"], "rollback", "{rb_req}");
    w.local_queue_run(&b);
    w.sync(&b);

    // 3. 制造多种信箱状态（done / new / failed / aborted / dir_gone）与一台常驻掉线 + 一台按需机器。
    let ca = w.change(&a);
    let m_done = w.aigit(
        &w.server,
        &["upstream", "at", &ca, "--json", "--", "status"],
    );
    assert_eq!(m_done.code, 0, "{} {}", m_done.out, m_done.err);
    w.sync(&a);
    let m_fail = w.aigit(
        &w.server,
        &["upstream", "at", &ca, "--json", "--", "no-such-cmd"],
    );
    assert_eq!(m_fail.code, 0, "{} {}", m_fail.out, m_fail.err);
    w.sync(&a);
    let m_new = w.aigit(
        &w.server,
        &["upstream", "at", &ca, "--json", "--", "status"],
    );
    assert_eq!(m_new.code, 0, "{} {}", m_new.out, m_new.err);
    let m_taken = w.aigit(
        &w.server,
        &["upstream", "at", &ca, "--json", "--", "status"],
    );
    let id_taken = m_taken.json["mail"].as_i64().unwrap();
    {
        let conn = rusqlite::Connection::open(w.server.join("aigit/upstream/mail.db")).unwrap();
        conn.execute("UPDATE mail SET state='taken' WHERE id=?1", [id_taken])
            .unwrap();
    }
    let old = aigit_plugin_kit::now() - 600;
    {
        let conn = rusqlite::Connection::open(w.server.join("aigit/upstream/server.db")).unwrap();
        conn.execute(
            "UPDATE machines SET has_daemon=1, last_seen=?1 WHERE machine_id=?2",
            rusqlite::params![old, &alpha_id],
        )
        .unwrap();
        conn.execute(
            "UPDATE machines SET has_daemon=0 WHERE machine_id=?1",
            [&beta_id],
        )
        .unwrap();
    }

    // 4. 校验 JSON：顶层 queue 只含 3 条未结束请求，且每项带 machine；mail_counts 各状态准确。
    let st_json = w.aigit(&w.server, &["upstream", "status", "--json"]).json;
    let queue = st_json["queue"]
        .as_array()
        .expect("server status JSON 应有顶层 queue 数组");
    assert_eq!(queue.len(), 3, "只应列未结束请求：{queue:?}");
    let q_land = queue
        .iter()
        .find(|e| e["kind"] == "land")
        .unwrap_or_else(|| panic!("缺 land 条目：{queue:?}"));
    assert_eq!(q_land["machine"], alpha_id, "{q_land}");
    assert_eq!(q_land["version"], land_ver, "{q_land}");
    assert_eq!(q_land["state"], "queued", "{q_land}");

    let q_rev = queue
        .iter()
        .find(|e| e["kind"] == "revert")
        .unwrap_or_else(|| panic!("缺 revert 条目：{queue:?}"));
    assert_eq!(q_rev["machine"], beta_id, "{q_rev}");
    assert_eq!(q_rev["reverts"], landed_main, "{q_rev}");

    let q_rb = queue
        .iter()
        .find(|e| e["kind"] == "rollback")
        .unwrap_or_else(|| panic!("缺 rollback 条目：{queue:?}"));
    assert_eq!(q_rb["machine"], beta_id, "{q_rb}");
    assert_eq!(q_rb["to"], prev_main, "{q_rb}");

    assert_eq!(st_json["mail_counts"]["done"], 1, "{st_json}");
    assert_eq!(st_json["mail_counts"]["failed"], 1, "{st_json}");
    assert_eq!(st_json["mail_counts"]["new"], 1, "{st_json}");
    assert_eq!(st_json["mail_counts"]["taken"], 1, "{st_json}");

    // 5. 校验给人看的文字输出：每台机器一行、队列各机器未结束请求、信箱各状态封数。
    let text = w.aigit(&w.server, &["upstream", "status"]).out;
    let a_site = st_json["machines"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["machine"] == alpha_id)
        .unwrap()["site"]
        .as_str()
        .unwrap();
    let b_site = st_json["machines"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["machine"] == beta_id)
        .unwrap()["site"]
        .as_str()
        .unwrap();
    let a_line = text
        .lines()
        .find(|l| l.contains(short_a) && l.contains(a_site))
        .unwrap_or_else(|| panic!("缺少 alpha 机器行：\n{text}"));
    assert!(
        a_line.contains("常驻") && a_line.contains("掉线") && a_line.contains("前同步"),
        "alpha 行信息不全：{a_line}"
    );
    let b_line = text
        .lines()
        .find(|l| l.contains(short_b) && l.contains(b_site))
        .unwrap_or_else(|| panic!("缺少 beta 机器行：\n{text}"));
    assert!(
        b_line.contains("按需") && b_line.contains("未掉线") && b_line.contains("前同步"),
        "beta 行信息不全：{b_line}"
    );

    let land_entry_id = q_land["entry"].as_i64().unwrap();
    let rev_entry_id = q_rev["entry"].as_i64().unwrap();
    let rb_entry_id = q_rb["entry"].as_i64().unwrap();
    let land_line = text
        .lines()
        .find(|l| l.contains(&format!("第 {land_entry_id} 号")))
        .unwrap_or_else(|| panic!("缺少 land 队列行：\n{text}"));
    assert!(
        land_line.contains(short_a)
            && land_line.contains("落地")
            && land_line.contains(aigit_plugin_kit::short_id(&land_ver))
            && land_line.contains("排队中")
            && land_line.contains("排了 "),
        "land 队列行不全：{land_line}"
    );
    let rev_line = text
        .lines()
        .find(|l| l.contains(&format!("第 {rev_entry_id} 号")))
        .unwrap_or_else(|| panic!("缺少 revert 队列行：\n{text}"));
    assert!(
        rev_line.contains(short_b)
            && rev_line.contains("撤回")
            && rev_line.contains(aigit_plugin_kit::short_id(&landed_main)),
        "revert 队列行不全：{rev_line}"
    );
    let rb_line = text
        .lines()
        .find(|l| l.contains(&format!("第 {rb_entry_id} 号")))
        .unwrap_or_else(|| panic!("缺少 rollback 队列行：\n{text}"));
    assert!(
        rb_line.contains(short_b)
            && rb_line.contains("退回")
            && rb_line.contains(aigit_plugin_kit::short_id(&prev_main)),
        "rollback 队列行不全：{rb_line}"
    );
    assert!(
        text.lines().any(|l| l.starts_with("信箱：")
            && l.contains("待领 1")
            && l.contains("已取 1")
            && l.contains("完成 1")
            && l.contains("失败 1")),
        "缺少信箱各状态封数汇总：\n{text}"
    );
}
