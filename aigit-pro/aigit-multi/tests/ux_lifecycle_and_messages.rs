//! 新用户多机体验端到端测试：
//! 1. `install` 装完自动起常驻、不靠本机事件自动收对端落地、未运行报 `not_running` 警报；
//! 2. `stop` / `start` 保留身份与配置、停用不被事件拉起、恢复自动补齐、都能重跑；
//! 3. `run` 前台启动行与已有常驻报 PID 退出 0；
//! 4. `merge_rules` 警报、未初始化提示 `aigit setup`、指纹改齐后下一轮自动重发现状单消警报；
//! 5. `--dry-run` 顺序、机器计数不含已注销另列已注销、进行中快照一致与“等下一轮推上去”；
//! 6. 让路提交三段格式（`git log --oneline` 只有标题、`interpret-trailers`、旧格式兼容）与只含让路的合并说明。

use crate::common::{
    Cluster, Machine, PausedRun, TestRepo, WAIT_LIMIT, find_alarm, multi_bin, spawn_daemon,
    wait_for_ok, wait_until,
};
use aigit_plugin_kit::platform;
use serde_json::json;
use std::fs;
use std::path::Path;
use std::time::Duration;

#[test]
fn install_starts_daemon_receives_peer_without_local_event_and_alerts_when_killed() {
    let cluster = Cluster::new("ux-install-live", &["alpha", "beta"]);
    let (a, b) = (&cluster.machines[0], &cluster.machines[1]);

    let inst_a = a.install_origin_live();
    let inst_b = b.install_origin_live();
    assert_eq!(inst_a["running"], true, "{inst_a}");
    assert_eq!(inst_b["running"], true, "{inst_b}");
    assert_eq!(a.status_json()["running"], true);
    assert_eq!(b.status_json()["running"], true);
    assert_eq!(b.status_json()["alarms"], json!([]));

    // 甲落地新文件，乙完全不触发本机事件，靠 install 拉起的常驻自动拿到甲的落地。
    let wa = a.connect("wa");
    let wb = b.connect("wb");
    a.write(&wa, "from_a_auto.txt", "auto landed on alpha\n");
    a.land(&wa);
    let target_main = a.main_commit();

    wait_until(
        "beta receives alpha landing without local event",
        WAIT_LIMIT,
        || b.main_commit() == target_main,
    );
    b.sync_workdir(&wb);
    assert_eq!(
        fs::read_to_string(wb.join("from_a_auto.txt")).unwrap(),
        "auto landed on alpha\n"
    );

    // 模拟常驻意外被杀（未停用）：multi status 不能只说“（一样）”，且 aigit status 插件警报也出这一条。
    let pid_b = b.daemon_pid().expect("beta daemon pid");
    assert!(platform::kill_pid(pid_b));
    wait_until("beta daemon dead", WAIT_LIMIT, || {
        b.status_json()["running"] == false
    });

    let st_b = b.status_json();
    let expected = "同步程序没在跑，收不到别的机器的新内容；运行 aigit multi start";
    assert_eq!(
        find_alarm(&st_b, "not_running").and_then(|x| x["text"].as_str()),
        Some(expected),
        "expected not_running alarm: {st_b}"
    );
    let rendered = aigit_multi::status::render(&st_b);
    assert!(rendered.contains(expected), "{rendered}");
    assert!(rendered.contains("上次同步时一样"), "{rendered}");

    let core_st = b.inner.aigit(b.repo(), &["status", "--json"]);
    let multi_alarms = core_st["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "multi")
        .and_then(|p| p["alarms"].as_array())
        .expect("multi plugin alarms in aigit status");
    assert!(
        multi_alarms
            .iter()
            .any(|x| x["kind"] == "not_running" && x["text"] == expected),
        "aigit status must surface not_running alarm: {core_st}"
    );

    cluster.stop_and_assert_clean();
}

#[test]
fn stop_blocks_event_respawn_without_alarm_and_start_catches_up_idempotently() {
    let cluster = Cluster::new("ux-stop-start", &["alpha", "beta"]);
    let (a, b) = (&cluster.machines[0], &cluster.machines[1]);
    a.install_origin_live();
    b.install_origin_live();

    // 停用乙：写 paused=true，等常驻放锁退出；重跑幂等。
    let s1 = b.stop_sync();
    assert_eq!(s1["paused"], true, "{s1}");
    assert_eq!(s1["running"], false, "{s1}");
    assert_eq!(s1["stopped"], true, "{s1}");
    let s2 = b.stop_sync();
    assert_eq!(s2["paused"], true, "{s2}");
    assert_eq!(s2["stopped"], false, "{s2}");
    assert_eq!(s2["changed"], false, "{s2}");

    let st_paused = b.status_json();
    assert_eq!(st_paused["paused"], true);
    assert_eq!(st_paused["running"], false);
    assert_eq!(st_paused["alarms"], json!([]), "paused must not alarm");
    let paused_text = aigit_multi::status::render(&st_paused);
    assert_eq!(
        paused_text
            .matches("已停（aigit multi start 恢复）")
            .count(),
        1,
        "paused hint must appear exactly once:\n{paused_text}"
    );
    let first_line = paused_text.lines().next().unwrap_or("");
    assert!(first_line.contains("已停"), "{paused_text}");
    assert!(
        !first_line.contains("aigit multi start"),
        "headline should not duplicate start command:\n{paused_text}"
    );

    // 停着期间乙触发真实本机事件（publish_live + plugin run），on-event 不得拉起常驻。
    let wa = a.connect("wa");
    let wb = b.connect("wb");
    b.write(&wb, "while_paused_b.txt", "beta offline work\n");
    b.publish_live(&wb);
    let pr = b.inner.aigit_raw(b.repo(), &["plugin", "run"], &[], None);
    assert_eq!(pr.code, 0, "{} {}", pr.out, pr.err);
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(
        b.status_json()["running"],
        false,
        "on-event must not respawn daemon while paused"
    );

    // 停着期间两边各自落地不同文件。
    b.land(&wb);
    a.write(&wa, "while_paused_a.txt", "alpha work\n");
    a.land(&wa);
    let a_main_before = a.main_commit();
    wait_until("alpha pushes its landing", WAIT_LIMIT, || {
        cluster
            .remote_refs()
            .get("refs/heads/main")
            .map(String::as_str)
            == Some(a_main_before.as_str())
    });
    assert_ne!(b.main_commit(), a_main_before);

    // 恢复乙：清 paused、拉起常驻，重跑 start 幂等，两边自动合并补齐。
    let r1 = b.start_sync();
    assert_eq!(r1["paused"], false, "{r1}");
    assert_eq!(r1["running"], true, "{r1}");
    assert_eq!(r1["started"], true, "{r1}");
    let r2 = b.start_sync();
    assert_eq!(r2["running"], true, "{r2}");
    assert_eq!(r2["started"], false, "{r2}");

    wait_until("both machines converge after start", WAIT_LIMIT, || {
        a.main_commit() == b.main_commit() && b.main_commit() != a_main_before
    });
    a.sync_workdir(&wa);
    b.sync_workdir(&wb);
    for wt in [&wa, &wb] {
        assert_eq!(
            fs::read_to_string(wt.join("while_paused_a.txt")).unwrap(),
            "alpha work\n"
        );
        assert_eq!(
            fs::read_to_string(wt.join("while_paused_b.txt")).unwrap(),
            "beta offline work\n"
        );
    }

    cluster.stop_and_assert_clean();
}

#[test]
fn foreground_run_prints_startup_line_and_second_run_reports_pid_exit_zero() {
    let cluster = Cluster::new("ux-run-speech", &["alpha"]);
    let a = &cluster.machines[0];
    a.install_origin();
    a.config_unset("aigit-multi.paused");
    a.config("aigit-multi.pollInterval", "7");

    let fg = spawn_daemon(a, &[]);
    wait_until("foreground daemon up", WAIT_LIMIT, || {
        a.status_json()["running"] == true && a.daemon_pid().is_some()
    });
    let pid = a.daemon_pid().unwrap();

    // 旧常驻发起的主干测试可能继承这些变量。前台 run 仍须报告 PID。
    let second = a.multi_env(
        &["run"],
        &[
            ("AIGIT_MULTI_BACKGROUND", "1"),
            ("AIGIT_MULTI_FROM_EVENT", "1"),
            ("AIGIT_MULTI_AFTER_INSTALL", "1"),
        ],
    );
    assert_eq!(second.code, 0, "{} {}", second.out, second.err);
    assert!(
        second
            .err
            .contains(&format!("同步程序已在运行（PID {pid}）")),
        "expected PID message on stderr, got stdout={:?} stderr={:?}",
        second.out,
        second.err
    );

    // 停掉前台常驻并检查它的 stderr 启动提示含远端、间隔、Ctrl-C。
    let _ = a.stop_sync();
    let out = fg.wait_output("foreground run exit", WAIT_LIMIT);
    assert!(out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("origin") && stderr.contains("7 秒") && stderr.contains("Ctrl-C"),
        "expected startup banner on stderr: {stderr}"
    );
    cluster.stop_and_assert_clean();
}

#[test]
fn merge_rules_install_hint_alarm_wording_and_auto_republish_on_fix() {
    // 1. 未初始化中心跑 install 应提示运行 aigit setup。
    let raw_repo = TestRepo::new("aigit-multi-uninit-msg", "raw", multi_bin());
    raw_repo.write(&raw_repo.repo, "f.txt", "hi\n");
    raw_repo.git(&raw_repo.repo, &["add", "-A"]);
    raw_repo.git(&raw_repo.repo, &["commit", "-q", "-m", "init"]);
    let aigit_exe = raw_repo.aigit.to_string_lossy().into_owned();
    let res = raw_repo.exec(
        multi_bin(),
        &raw_repo.repo,
        &["install", "origin", "--json"],
        &[("AIGIT_EXE", aigit_exe.as_str())],
        None,
    );
    assert_ne!(res.code, 0);
    assert_eq!(res.json["error"], "not_initialized");
    let msg = res.json["message"].as_str().unwrap_or("");
    assert!(
        msg.contains("aigit setup"),
        "uninitialized install must point to aigit setup: {msg}"
    );

    // 2. 两台合并规则不同 -> 报 merge_rules（带 aigit-mergedriver 与 aigit setup）；
    //    改齐合并配置后下一轮自动重发现状单，对端收到后警报消失。
    let cluster = Cluster::new("ux-merge-rules", &["alpha", "beta"]);
    let (a, b) = (&cluster.machines[0], &cluster.machines[1]);
    a.config("merge.conflictStyle", "diff3");
    a.install_origin_live();
    b.install_origin_live();

    wait_for_ok("both see merge_rules alarm", || {
        let sa = a.status_json();
        let sb = b.status_json();
        let has = |st: &serde_json::Value| {
            st["alarms"].as_array().is_some_and(|arr| {
                arr.iter().any(|x| {
                    x["kind"] == "merge_rules"
                        && x["text"].as_str().is_some_and(|t| {
                            t.contains("aigit-mergedriver") && t.contains("aigit setup")
                        })
                })
            })
        };
        if has(&sa) && has(&sb) {
            Ok(())
        } else {
            Err(format!("a={sa} b={sb}"))
        }
    });

    // 把乙的合并配置改成与甲一致：乙常驻下一轮自动重发现状单，甲随后消警报。
    b.config("merge.conflictStyle", "diff3");
    wait_for_ok("merge_rules alarm clears automatically on both", || {
        let sa = a.status_json();
        let sb = b.status_json();
        let clear = |st: &serde_json::Value| {
            st["alarms"]
                .as_array()
                .is_some_and(|arr| !arr.iter().any(|x| x["kind"] == "merge_rules"))
        };
        if clear(&sa) && clear(&sb) {
            Ok(())
        } else {
            Err(format!("a={} b={}", sa["alarms"], sb["alarms"]))
        }
    });

    cluster.stop_and_assert_clean();
}

#[test]
fn dry_run_order_and_machine_counts_exclude_forgotten() {
    // 1. 空远端 dry-run 顺序：写配置 -> 登记 -> 第一轮（推送主干）并启动常驻。
    let empty_c = Cluster::new_with_remote_main("ux-dry-order", &["alpha"], false);
    let ea = &empty_c.machines[0];
    let dry_empty = ea.multi(&["install", "origin", "--dry-run", "--json"]);
    assert_eq!(dry_empty.code, 0, "{} {}", dry_empty.out, dry_empty.err);
    let actions: Vec<&str> = dry_empty.json["actions"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    let idx_cfg = actions
        .iter()
        .position(|s| s.contains("写入 git 配置"))
        .unwrap();
    let idx_reg = actions.iter().position(|s| s.contains("登记到")).unwrap();
    let idx_push = actions
        .iter()
        .position(|s| s.contains("推送本机主干"))
        .unwrap();
    assert!(
        idx_cfg < idx_reg && idx_reg < idx_push,
        "dry-run order must match real install: {actions:?}"
    );
    empty_c.stop_and_assert_clean();

    // 2. 机器数不含已注销，另列“已注销 M 台”；卸载后重装不把旧自己算成已注销。
    let cluster = Cluster::new("ux-counts", &["alpha", "beta", "gamma"]);
    let (a, b, g) = (
        &cluster.machines[0],
        &cluster.machines[1],
        &cluster.machines[2],
    );
    let inst_a_txt = a.multi(&["install", "origin"]);
    assert_eq!(inst_a_txt.code, 0, "{} {}", inst_a_txt.out, inst_a_txt.err);
    assert!(
        inst_a_txt.out.contains("共 1 台（含本机）") && !inst_a_txt.out.contains("已注销"),
        "{}",
        inst_a_txt.out
    );
    a.stop_sync();
    b.install_origin();
    g.install_origin();
    assert_eq!(g.multi(&["uninstall", "--json"]).code, 0);

    // 乙卸载后重装：远端有 alpha(活)、beta(复活成活)、gamma(已注销) -> 共 2 台（含本机），已注销 1 台。
    assert_eq!(b.multi(&["uninstall", "--json"]).code, 0);
    let rejoin_txt = b.multi(&["install", "origin"]);
    assert_eq!(rejoin_txt.code, 0, "{} {}", rejoin_txt.out, rejoin_txt.err);
    assert!(
        rejoin_txt.out.contains("共 2 台（含本机），已注销 1 台"),
        "expected unified machine count on reinstall:\n{}",
        rejoin_txt.out
    );
    let st_txt = b.multi(&["status"]).out;
    assert!(
        st_txt.contains("共 2 台（含本机），已注销 1 台"),
        "expected unified machine count in status:\n{st_txt}"
    );
    cluster.stop_and_assert_clean();
}

#[test]
fn status_snapshot_consistent_in_progress_and_shows_wait_next_round_hint() {
    let cluster = Cluster::new("ux-snap-wait", &["alpha", "beta"]);
    let (a, b) = (&cluster.machines[0], &cluster.machines[1]);
    a.install_origin();
    b.install_origin();

    // 1. 本机有落地还没推上去且常驻在跑时说“等下一轮推上去”。
    let wb = b.connect("wb");
    b.write(&wb, "pending.txt", "waiting push\n");
    b.land(&wb);
    b.config_unset("aigit-multi.paused");
    {
        let _lock = aigit_plugin_kit::fsutil::try_lock_exclusive(
            &b.data_dir().join("multi").join("daemon.lock"),
        )
        .unwrap()
        .expect("lock daemon");
        let pending_txt = b.multi(&["status"]).out;
        assert!(
            pending_txt.contains("等下一轮推上去"),
            "expected pending push hint:\n{pending_txt}"
        );
    }

    // 2. 一轮进行中（拉了新共有主干但还没写完 state.json）：status 读上一轮快照不打架并标“这一轮进行中”。
    b.stop_sync();
    b.run_once_ok();
    let prev_shared = b.main_commit();
    a.run_once_ok();
    let wa = a.connect("wa");
    a.write(&wa, "new_on_a.txt", "from a\n");
    a.land(&wa);
    a.run_once_ok();
    let new_shared = a.main_commit();
    assert_ne!(new_shared, prev_shared);

    let paused = PausedRun::spawn(
        b,
        &["run", "--once", "--json"],
        "before_push:1",
        cluster.root.join("p-snap"),
        &[],
    );
    paused.wait_ready("snapshot pause reached");
    let mid_st = b.status_json();
    assert!(
        mid_st["current_round"].is_object(),
        "current_round should be active: {mid_st}"
    );
    assert_eq!(
        mid_st["trunk"]["shared"].as_str(),
        Some(prev_shared.as_str()),
        "in-progress round must show previous completed snapshot shared_main: {mid_st}"
    );
    assert_eq!(
        mid_st["trunk"]["synced_shared"].as_str(),
        Some(prev_shared.as_str()),
        "in-progress round must match synced_shared from same snapshot: {mid_st}"
    );
    let mid_txt = aigit_multi::status::render(&mid_st);
    assert!(mid_txt.contains("这一轮进行中"), "{mid_txt}");

    let out = paused.release_and_wait("snapshot round finish");
    assert!(out.status.success());
    let done_st = b.status_json();
    assert!(done_st["current_round"].is_null());
    assert_eq!(done_st["trunk"]["shared"], new_shared);
    assert_eq!(done_st["trunk"]["synced_shared"], new_shared);

    cluster.stop_and_assert_clean();
}

fn assert_yield_commit_format_and_trailers(
    b: &Machine,
    wb: &Path,
    yield_commit: &str,
    beta_short: &str,
) {
    // 1. git log --oneline 只有标题一行，不含正文也不含 Aigit-Multi-Yield。
    let oneline = b
        .inner
        .git(b.repo(), &["log", "-1", "--oneline", yield_commit]);
    assert_eq!(oneline.lines().count(), 1, "{oneline}");
    assert!(oneline.contains("让路："), "{oneline}");
    assert!(!oneline.contains("内容没丢"), "{oneline}");
    assert!(!oneline.contains("Aigit-Multi-Yield"), "{oneline}");

    // 2. 完整提交说明只写冲突原因（不重复写“内容没丢 / git show”），aigit status 固定加的那一行只出现一次。
    let full_msg = b
        .inner
        .git(b.repo(), &["show", "-s", "--format=%B", yield_commit]);
    assert!(
        !full_msg.contains("内容没丢") && !full_msg.contains("git show"),
        "yield commit body must not duplicate recovery hint:\n{full_msg}"
    );
    assert!(aigit_multi::yield_msg::is_own_yield_message(
        &full_msg,
        &b.machine_id()
    ));

    let wb_status = b
        .inner
        .aigit_plain(wb, &["status"], &[("AIGIT_NO_RUNNER", "1")], None);
    assert_eq!(wb_status.code, 0, "{} {}", wb_status.out, wb_status.err);
    assert_eq!(
        wb_status
            .out
            .matches(&format!("git show {beta_short}"))
            .count(),
        1,
        "aigit status must print recovery git show once:\n{}",
        wb_status.out
    );

    // 3. 让路说明本身用 git interpret-trailers --parse 认得出 Aigit-Multi-Yield 尾注。
    let formatted = aigit_multi::yield_msg::format_yield_message(
        &["shared.txt".into()],
        &b.machine_id(),
        &[beta_short],
    );
    let out = b.inner.exec(
        platform::git_program(),
        b.repo(),
        &["interpret-trailers", "--parse"],
        &[],
        Some(formatted.as_bytes()),
    );
    assert_eq!(out.code, 0, "{}", out.err);
    assert!(
        out.out
            .contains(&format!("Aigit-Multi-Yield: {}", b.machine_id())),
        "interpret-trailers must recognize yield trailer: {}",
        out.out
    );
}

#[test]
fn yield_commit_paragraphs_interpret_trailers_and_merge_subject() {
    let cluster = Cluster::new("ux-yield-msg", &["alpha", "beta"]);
    let (a, b) = (&cluster.machines[0], &cluster.machines[1]);
    a.install_origin();
    b.install_origin();

    let wa = a.connect("wa");
    let wb = b.connect("wb");
    a.write(&wa, "shared.txt", "alpha win\nbase line 2\n");
    a.land(&wa);
    a.run_once_ok();

    b.write(&wb, "shared.txt", "beta lose\nbase line 2\n");
    b.land(&wb);
    let beta_landing = b.main_commit();
    let beta_short = &beta_landing[..8];

    // 乙第 1 轮排入让路退回并落主干。
    let r1 = b.run_once_ok();
    assert_eq!(r1["yielded"], true, "{r1}");
    let yield_commit = b.main_commit();
    assert_yield_commit_format_and_trailers(b, &wb, &yield_commit, beta_short);

    // 4. 乙第 2 轮合并（只带进让路退回，0 次有效落地）：合并说明写“并入 beta 的让路退回”，不写“0 次落地”。
    let r2 = b.run_once_ok();
    assert_eq!(r2["merged_main"], true, "{r2}");
    let merge_commit = b.main_commit();
    let merge_subject = b
        .inner
        .git(b.repo(), &["show", "-s", "--format=%s", &merge_commit]);
    assert_eq!(merge_subject, "并入 beta 的让路退回");
    assert!(!merge_subject.contains("0 次落地"), "{merge_subject}");

    // 5. 抢输让路收敛后，aigit multi status 仍给出一行近期让路提示（含落地号、目录与 git show），胜出方甲不出现。
    a.run_once_ok();
    let st_b = b.status_json();
    let recent_b = st_b["recent_yields"].as_array().expect("recent_yields");
    assert_eq!(recent_b.len(), 1, "{st_b}");
    assert_eq!(recent_b[0]["landing"], beta_landing);
    assert!(
        recent_b[0]["dir"]
            .as_str()
            .is_some_and(|d| d.ends_with("wb")),
        "{st_b}"
    );
    let rendered_b = aigit_multi::status::render(&st_b);
    assert!(
        rendered_b.contains("近期让路：")
            && rendered_b.contains(beta_short)
            && rendered_b.contains("wb")
            && rendered_b.contains(&format!("git show {beta_short}")),
        "expected recent yield line in beta multi status:\n{rendered_b}"
    );
    let st_a = a.status_json();
    assert_eq!(st_a["recent_yields"], json!([]), "{st_a}");
    assert!(
        !aigit_multi::status::render(&st_a).contains("近期让路"),
        "winner must not show recent yield line"
    );

    cluster.stop_and_assert_clean();
}
