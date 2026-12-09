//! 多机同步和内核的界面对齐测试（F-11 剩余项 + 服务器大局视图）：
//! 1. `pre-land` 回答里不重复写插件名，并写明排在哪个远端服务器上；
//! 2. 服务器三种信件警报不给 `dir`，改给 `machine` + `path`，正文写“机器 <短号> 的目录 <path>”；
//! 3. 服务器 `aigit upstream status` 全局视图：机器行、队列各机请求、信箱各状态封数。

mod common;

use common::{Mach, World};
use serde_json::{Value, json};
use std::io::Write;
use std::path::Path;
use std::process::Stdio;

fn run_pre_land(w: &World, repo: &Path, input: &Value) -> (i32, String, String) {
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

fn machine_id(w: &World, m: &Mach) -> String {
    w.aigit(&m.repo, &["upstream", "status", "--json"]).json["machine"]
        .as_str()
        .unwrap()
        .to_string()
}

fn send_mail_id(w: &World, change: &str, args: &[&str]) -> i64 {
    let mut full = vec!["upstream", "at", change, "--json", "--"];
    full.extend_from_slice(args);
    let r = w.aigit(&w.server, &full);
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    r.json["mail"].as_i64().unwrap()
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
    assert_eq!(
        entry["detail"]["message"], "aigit-upstream：在服务器 origin 上排队",
        "detail={entry}"
    );

    // 2. 换远端名 corp：WAITING、CANCEL_WAITING 与 NO_REMOTE_INFLIGHT 均不重复写插件名。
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
    let reply: Value = serde_json::from_str(out_wait.trim()).unwrap();
    assert_eq!(reply["decision"], "pending", "{reply}");
    assert_eq!(reply["reason"], "在服务器 corp 上排队", "{reply}");

    let rid = format!(
        "up/{}/{}/land/{}",
        machine_id(&w, &a),
        entry["entry"].as_i64().unwrap(),
        entry["version"].as_str().unwrap()
    );
    aigit_upstream::local::State::open(&a.repo.join(".git/aigit"))
        .unwrap()
        .note_want_cancel(&rid)
        .unwrap();
    let (code, out_cancel, _) = run_pre_land(&w, &a.repo, &ask);
    assert_eq!(code, 0);
    let reason_c = serde_json::from_str::<Value>(out_cancel.trim()).unwrap()["reason"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(
        !reason_c.contains("aigit-upstream") && reason_c.contains("corp"),
        "{reason_c}"
    );

    w.git(&a.repo, &["config", "--unset", "aigit-upstream.remote"]);
    let (code, out_nr, _) = run_pre_land(&w, &a.repo, &ask);
    assert_eq!(code, 0);
    let reason_nr = serde_json::from_str::<Value>(out_nr.trim()).unwrap()["reason"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(!reason_nr.contains("由 aigit-upstream"), "{reason_nr}");

    // 3. `pre-land` 失败退出（如服务器角色）：stderr 不自己再冠 `aigit-upstream：`。
    assert_eq!(
        w.aigit(&w.server, &["upstream", "install", "--server", "--json"])
            .code,
        0
    );
    let (code, _, err_srv) = run_pre_land(&w, &w.server, &ask);
    assert_ne!(code, 0);
    assert!(
        !err_srv.trim_start().starts_with("aigit-upstream："),
        "pre-land 失败 stderr 不应自带插件名前缀：{err_srv}"
    );
}

fn seed_three_mail_alarm_kinds(w: &World, a: &Mach, ca: &str) -> [String; 4] {
    let id_fail = send_mail_id(w, ca, &["no-such-cmd"]);
    w.sync(a);
    let id_stale_new = send_mail_id(w, ca, &["status"]);
    let id_stale_taken = send_mail_id(w, ca, &["status"]);
    let id_unknown = send_mail_id(w, ca, &["status"]);
    let old = aigit_plugin_kit::now() - 600;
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
    [
        format!("mail:failed:{id_fail}"),
        format!("mail:stale:{id_stale_new}"),
        format!("mail:stale:{id_stale_taken}"),
        format!("mail:unknown:{id_unknown}"),
    ]
}

#[test]
fn server_mail_alarms_use_machine_and_path_not_dir() {
    let w = World::new("align-mail-alarms");
    let srv_wt = w.root.join("srv-wt");
    w.ok(&w.server, &["connect", srv_wt.to_string_lossy().as_ref()]);
    assert_eq!(
        w.aigit(&w.server, &["upstream", "install", "--server", "--json"])
            .code,
        0
    );
    w.git(&w.server, &["config", "aigit-upstream.alarmAfter", "60"]);

    let a = w.machine("alpha");
    w.edit(&a, "f0.txt", 1, "m1");
    w.sync(&a);
    let ca = w.change(&a);
    let alpha_id = machine_id(&w, &a);
    let remote_dir = a.wt.canonicalize().unwrap().to_string_lossy().into_owned();
    let expected_loc = format!(
        "机器 {} 的目录 {remote_dir}",
        aigit_plugin_kit::short_id(&alpha_id)
    );
    let kinds = seed_three_mail_alarm_kinds(&w, &a, &ca);

    let st = w.aigit(&w.server, &["upstream", "status", "--json"]).json;
    let alarms = st["alarms"].as_array().unwrap();
    for kind in kinds {
        let alarm = alarms
            .iter()
            .find(|x| x["kind"] == kind)
            .unwrap_or_else(|| panic!("缺少警报 {kind}：{alarms:?}"));
        assert!(alarm.get("dir").is_none(), "{kind} 不得再带 dir：{alarm}");
        assert_eq!(alarm["machine"], alpha_id, "{kind}: {alarm}");
        assert_eq!(alarm["path"], remote_dir, "{kind}: {alarm}");
        let text = alarm["text"].as_str().unwrap_or("");
        assert!(text.contains(&expected_loc), "{kind}: {text}");
    }

    let srv_status = w.aigit(&srv_wt, &["status"]);
    assert_eq!(srv_status.code, 0, "{}", srv_status.err);
    assert!(
        !srv_status.out.contains("目录 alpha-w1："),
        "{}",
        srv_status.out
    );
    assert!(srv_status.out.contains(&expected_loc), "{}", srv_status.out);
}

fn assert_overview_text(
    text: &str,
    st_json: &Value,
    alpha_id: &str,
    beta_id: &str,
    targets: (&str, &str, &str),
) {
    let (short_a, short_b) = (
        aigit_plugin_kit::short_id(alpha_id),
        aigit_plugin_kit::short_id(beta_id),
    );
    let site_of = |mid: &str| {
        st_json["machines"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["machine"] == mid)
            .unwrap()["site"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let a_site = site_of(alpha_id);
    let b_site = site_of(beta_id);
    let a_line = text
        .lines()
        .find(|l| l.contains(short_a) && l.contains(&a_site))
        .unwrap_or_else(|| panic!("缺少 alpha 机器行：\n{text}"));
    assert!(
        a_line.contains("常驻") && a_line.contains("掉线") && a_line.contains("前同步"),
        "{a_line}"
    );
    let b_line = text
        .lines()
        .find(|l| l.contains(short_b) && l.contains(&b_site))
        .unwrap_or_else(|| panic!("缺少 beta 机器行：\n{text}"));
    assert!(
        b_line.contains("按需") && b_line.contains("未掉线") && b_line.contains("前同步"),
        "{b_line}"
    );

    let queue = st_json["queue"].as_array().unwrap();
    let entry_of = |kind: &str| {
        queue.iter().find(|e| e["kind"] == kind).unwrap()["entry"]
            .as_i64()
            .unwrap()
    };
    for (kind, label, short_m, target) in [
        ("land", "落地", short_a, targets.0),
        ("revert", "撤回", short_b, targets.1),
        ("rollback", "退回", short_b, targets.2),
    ] {
        let eid = entry_of(kind);
        let line = text
            .lines()
            .find(|l| l.contains(&format!("第 {eid} 号")))
            .unwrap_or_else(|| panic!("缺少 {kind} 队列行：\n{text}"));
        assert!(
            line.contains(short_m)
                && line.contains(label)
                && line.contains(aigit_plugin_kit::short_id(target))
                && line.contains("排队中")
                && line.contains("排了 "),
            "{kind} 队列行不全：{line}"
        );
    }
    assert!(
        text.lines().any(|l| l.starts_with("信箱：")
            && l.contains("待领 1")
            && l.contains("已取 1")
            && l.contains("完成 1")
            && l.contains("失败 1")),
        "缺少信箱各状态封数汇总：\n{text}"
    );
}

#[test]
fn server_status_shows_full_picture_machines_queue_and_mail_counts() {
    let w = World::new("align-srv-overview");
    assert_eq!(
        w.aigit(&w.server, &["upstream", "install", "--server", "--json"])
            .code,
        0
    );
    w.git(&w.server, &["config", "aigit-upstream.alarmAfter", "60"]);

    let empty_st = w.aigit(&w.server, &["upstream", "status", "--json"]);
    assert_eq!(empty_st.code, 0, "{} {}", empty_st.out, empty_st.err);
    assert_eq!(empty_st.json["queue"], json!([]), "{}", empty_st.out);
    assert!(!w.server.join("aigit/upstream").exists());

    let (a, b) = (w.machine("alpha"), w.machine("beta"));
    let (alpha_id, beta_id) = (machine_id(&w, &a), machine_id(&w, &b));

    w.edit(&a, "f0.txt", 1, "first-landed");
    w.ok(&a.wt, &["land", "--no-wait"]);
    w.local_queue_run(&a);
    w.sync(&a);
    w.sync(&b);
    w.server_queue_run();
    w.sync(&a);
    let landed_main = w.git(&w.server, &["rev-parse", common::MAIN]);
    let prev_main = w.git(&w.server, &["rev-parse", &format!("{}~1", common::MAIN)]);

    w.edit(&a, "f1.txt", 2, "pending-land");
    let land_ver = w.ok(&a.wt, &["land", "--no-wait"])["entry"]["version"]
        .as_str()
        .unwrap()
        .to_string();
    w.local_queue_run(&a);
    w.sync(&a);

    w.sync(&b);
    w.ok(&b.repo, &["revert", &landed_main, "--no-wait"]);
    w.ok(&b.repo, &["revert", "--to", &prev_main, "--no-wait"]);
    w.local_queue_run(&b);
    w.sync(&b);

    let ca = w.change(&a);
    let _ = send_mail_id(&w, &ca, &["status"]);
    w.sync(&a);
    let _ = send_mail_id(&w, &ca, &["no-such-cmd"]);
    w.sync(&a);
    let _ = send_mail_id(&w, &ca, &["status"]);
    let id_taken = send_mail_id(&w, &ca, &["status"]);
    rusqlite::Connection::open(w.server.join("aigit/upstream/mail.db"))
        .unwrap()
        .execute("UPDATE mail SET state='taken' WHERE id=?1", [id_taken])
        .unwrap();
    let old = aigit_plugin_kit::now() - 600;
    let srv_db = rusqlite::Connection::open(w.server.join("aigit/upstream/server.db")).unwrap();
    srv_db
        .execute(
            "UPDATE machines SET has_daemon=1, last_seen=?1 WHERE machine_id=?2",
            rusqlite::params![old, &alpha_id],
        )
        .unwrap();
    srv_db
        .execute(
            "UPDATE machines SET has_daemon=0 WHERE machine_id=?1",
            [&beta_id],
        )
        .unwrap();

    let st_json = w.aigit(&w.server, &["upstream", "status", "--json"]).json;
    let queue = st_json["queue"].as_array().unwrap();
    assert_eq!(queue.len(), 3, "只应列未结束请求：{queue:?}");
    assert_eq!(
        queue.iter().find(|e| e["kind"] == "land").unwrap()["machine"],
        alpha_id
    );
    assert_eq!(
        queue.iter().find(|e| e["kind"] == "revert").unwrap()["machine"],
        beta_id
    );
    assert_eq!(
        queue.iter().find(|e| e["kind"] == "rollback").unwrap()["machine"],
        beta_id
    );
    for state in ["done", "failed", "new", "taken"] {
        assert_eq!(st_json["mail_counts"][state], 1, "{state}: {st_json}");
    }

    let text = w.aigit(&w.server, &["upstream", "status"]).out;
    assert_overview_text(
        &text,
        &st_json,
        &alpha_id,
        &beta_id,
        (&land_ver, &landed_main, &prev_main),
    );
}

#[test]
fn connect_rejects_upstream_name_in_upstream_repo_and_allows_upstreamx() {
    let w = World::new("align-connect-upstream");
    let a = w.machine("alpha");
    w.sync(&a);
    assert!(
        !w.git(&a.repo, &["for-each-ref", "refs/aigit/upstream"])
            .is_empty(),
        "同步后客户端应有 refs/aigit/upstream/main"
    );

    let bad_dir = w.root.join("upstream");
    let bad = w.aigit(&a.repo, &["--json", "connect", bad_dir.to_str().unwrap()]);
    assert_eq!(bad.code, 1, "{} {}", bad.out, bad.err);
    assert_eq!(bad.json["error"], "name", "{}", bad.out);
    let msg = bad.json["message"].as_str().unwrap_or("");
    assert!(
        msg.contains("refs/aigit/upstream/main"),
        "拒绝信息应写明撞上的引用：{msg}"
    );
    assert!(!bad_dir.exists());

    let ok_dir = w.root.join("upstreamx");
    let ok = w.ok(&a.repo, &["connect", ok_dir.to_str().unwrap()]);
    assert_eq!(ok["branch"], "aigit/upstreamx", "{ok}");
    assert!(ok_dir.is_dir());
}

#[test]
fn machine_forget_deletes_machine_refs_and_keeps_other_machines() {
    let w = World::new("align-forget-refs");
    assert_eq!(
        w.aigit(&w.server, &["upstream", "install", "--server", "--json"])
            .code,
        0
    );
    let (a, b) = (w.machine("alpha"), w.machine("beta"));
    let (alpha_id, beta_id) = (machine_id(&w, &a), machine_id(&w, &b));

    // 两台机器各自在本地 main 分支提交并同步，在服务器上建出 `refs/aigit/upstream/in/<机器号>`。
    std::fs::write(a.repo.join("a-main.txt"), "from-alpha\n").unwrap();
    w.git(&a.repo, &["add", "a-main.txt"]);
    w.git(&a.repo, &["commit", "-q", "-m", "alpha-main"]);
    w.sync(&a);

    std::fs::write(b.repo.join("b-main.txt"), "from-beta\n").unwrap();
    w.git(&b.repo, &["add", "b-main.txt"]);
    w.git(&b.repo, &["commit", "-q", "-m", "beta-main"]);
    w.sync(&b);

    let main_tip = w.git(&w.server, &["rev-parse", common::MAIN]);
    let alpha_in = format!("refs/aigit/upstream/in/{alpha_id}");
    let beta_in = format!("refs/aigit/upstream/in/{beta_id}");
    let alpha_extra = format!("refs/aigit/upstream/extra/{alpha_id}");
    let beta_extra = format!("refs/aigit/upstream/extra/{beta_id}");
    let alpha_lookalike = format!("refs/aigit/upstream/in/{alpha_id}x");
    for extra in [&alpha_extra, &beta_extra, &alpha_lookalike] {
        w.git(&w.server, &["update-ref", extra, &main_tip]);
    }
    let refs_before = w.git(
        &w.server,
        &["for-each-ref", "--format=%(refname)", "refs/aigit/upstream"],
    );
    for r in [
        &alpha_in,
        &beta_in,
        &alpha_extra,
        &beta_extra,
        &alpha_lookalike,
    ] {
        assert!(
            refs_before.lines().any(|l| l == r),
            "缺少前置引用 {r}：{refs_before}"
        );
    }

    // forget alpha：alpha 名下全部引用删除，beta 与近似前缀引用保持不动。
    let fg = w.aigit(
        &w.server,
        &["upstream", "machine", "forget", &alpha_id[..8], "--json"],
    );
    assert_eq!(fg.code, 0, "{} {}", fg.out, fg.err);
    let deleted: Vec<&str> = fg.json["deleted_refs"]
        .as_array()
        .expect("forget JSON 应带 deleted_refs 数组")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(deleted.contains(&alpha_in.as_str()), "{deleted:?}");
    assert!(deleted.contains(&alpha_extra.as_str()), "{deleted:?}");
    assert_eq!(deleted.len(), 2, "{deleted:?}");

    let refs_after = w.git(
        &w.server,
        &["for-each-ref", "--format=%(refname)", "refs/aigit/upstream"],
    );
    let after_lines: Vec<&str> = refs_after.lines().collect();
    assert!(!after_lines.contains(&alpha_in.as_str()), "{after_lines:?}");
    assert!(
        !after_lines.contains(&alpha_extra.as_str()),
        "{after_lines:?}"
    );
    assert!(after_lines.contains(&beta_in.as_str()), "{after_lines:?}");
    assert!(
        after_lines.contains(&beta_extra.as_str()),
        "{after_lines:?}"
    );
    assert!(
        after_lines.contains(&alpha_lookalike.as_str()),
        "{after_lines:?}"
    );
}

#[test]
fn server_status_shows_forgotten_machine_queue_entries_grouped_by_machine() {
    let w = World::new("align-forgotten-queue");
    assert_eq!(
        w.aigit(&w.server, &["upstream", "install", "--server", "--json"])
            .code,
        0
    );
    let (a, b) = (w.machine("alpha"), w.machine("beta"));
    let (alpha_id, beta_id) = (machine_id(&w, &a), machine_id(&w, &b));

    // 交错排入 alpha #1、beta #2、alpha #3，验证按机器分组。
    w.edit(&a, "f0.txt", 1, "a1");
    w.ok(&a.wt, &["land", "--no-wait"]);
    w.local_queue_run(&a);
    w.sync(&a);

    w.edit(&b, "f1.txt", 1, "b1");
    w.ok(&b.wt, &["land", "--no-wait"]);
    w.local_queue_run(&b);
    w.sync(&b);

    let a2_wt = w.root.join("alpha-w2");
    w.ok(&a.repo, &["connect", a2_wt.to_str().unwrap()]);
    std::fs::write(a2_wt.join("f2.txt"), "a2\n").unwrap();
    w.ok(&a2_wt, &["land", "--no-wait"]);
    w.local_queue_run(&a);
    w.sync(&a);

    // 注销 alpha 后，它在服务器队列里未结束的两条请求仍必须出现在 status 中并标“已注销”。
    let fg = w.aigit(
        &w.server,
        &["upstream", "machine", "forget", &alpha_id[..8], "--json"],
    );
    assert_eq!(fg.code, 0, "{} {}", fg.out, fg.err);

    let st_json = w.aigit(&w.server, &["upstream", "status", "--json"]).json;
    let queue = st_json["queue"].as_array().unwrap();
    assert_eq!(queue.len(), 3, "已注销机器的在排条目必须仍可见：{queue:?}");
    let machines_order: Vec<&str> = queue
        .iter()
        .map(|e| e["machine"].as_str().unwrap())
        .collect();
    assert_eq!(
        machines_order,
        vec![beta_id.as_str(), alpha_id.as_str(), alpha_id.as_str()],
        "队列应按机器分组（先已登记再已注销）：{queue:?}"
    );
    assert_eq!(queue[0]["registered"], true, "{queue:?}");
    assert_eq!(queue[1]["registered"], false, "{queue:?}");
    assert_eq!(queue[2]["registered"], false, "{queue:?}");

    let text = w.aigit(&w.server, &["upstream", "status"]).out;
    let short_a = aigit_plugin_kit::short_id(&alpha_id);
    assert!(
        text.lines()
            .filter(|l| l.contains(short_a) && l.contains("已注销"))
            .count()
            == 2,
        "文本输出应为已注销机器的每条队列项标出“已注销”：\n{text}"
    );
}
