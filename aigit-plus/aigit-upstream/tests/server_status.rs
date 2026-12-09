//! 服务器状态进 `aigit status`（fmreview M15 剩余部分）：
//! - `aigit upstream install --server` 只登记到 `aigit.status`，不设 `aigit.landHere false`，不影响服务器正常落地；
//! - 在服务器的工作目录里跑 `aigit status`（及 `--json`），能直接看到失败/中断/滞留信箱、机器掉线、
//!   `duplicate_machine` 与 `apart` 警报，全部读本地库、不连网、不拖慢 `aigit status`。

mod common;

use common::World;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

fn git_opt(w: &World, dir: &Path, args: &[&str]) -> (bool, String) {
    let out = w
        .cmd(Path::new("git"), dir)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).trim_end().to_string(),
    )
}

fn attach_server_wt(w: &World) -> PathBuf {
    let wt = w.root.join("srv-wt");
    w.ok(&w.server, &["connect", wt.to_string_lossy().as_ref()]);
    wt
}

fn upstream_plugin(status_json: &Value) -> &Value {
    status_json["plugins"]
        .as_array()
        .expect("aigit status --json 应含 plugins 数组")
        .iter()
        .find(|p| p["name"] == "upstream")
        .expect("plugins 中应有 upstream 一项")
}

fn alarm_kinds(plugin: &Value) -> Vec<String> {
    plugin["alarms"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|a| a["kind"].as_str().map(String::from))
        .collect()
}

#[test]
fn server_install_registers_only_status_and_keeps_local_landing_working() {
    let w = World::new("srv-install");
    let srv_wt = attach_server_wt(&w);
    let a = w.machine("alpha");

    // 没装前 status 报告 installed: false，且不凭空建 server.db / mail.db。
    let before = w.aigit(&w.server, &["upstream", "status", "--json"]);
    assert_eq!(before.code, 0, "{} {}", before.out, before.err);
    assert_eq!(before.json["installed"], false, "{}", before.out);
    assert!(!w.server.join("aigit/upstream/server.db").exists());
    assert!(!w.server.join("aigit/upstream/mail.db").exists());

    // 客户端仓库手工配有 aigit-upstream.remote 时，install --server 拒绝并报 role_conflict。
    let bad = w.aigit(&a.repo, &["upstream", "install", "--server", "--json"]);
    assert_ne!(bad.code, 0, "客户端不应接受 install --server：{}", bad.out);
    assert_eq!(bad.json["error"], "role_conflict", "{}", bad.out);

    // 服务器 install --server 只登记 aigit.status，不设 aigit.landHere false 也不登记 pre-land / on-event。
    let inst = w.aigit(&w.server, &["upstream", "install", "--server", "--json"]);
    assert_eq!(inst.code, 0, "{} {}", inst.out, inst.err);
    assert_eq!(inst.json["ok"], true);
    assert_eq!(inst.json["installed"], true);
    assert_eq!(inst.json["role"], "server");

    let status_cfg = w.git(&w.server, &["config", "--get-all", "aigit.status"]);
    assert!(
        status_cfg.lines().any(|l| l.trim() == "upstream"),
        "aigit.status 应含 upstream：{status_cfg}"
    );
    let pre = git_opt(&w, &w.server, &["config", "--get-all", "aigit.preLand"]);
    assert!(!pre.0 || !pre.1.lines().any(|l| l.trim() == "upstream"));
    let ev = git_opt(&w, &w.server, &["config", "--get-all", "aigit.onEvent"]);
    assert!(!ev.0 || !ev.1.lines().any(|l| l.trim() == "upstream"));
    let lh = git_opt(
        &w,
        &w.server,
        &["config", "--local", "--get", "aigit.landHere"],
    );
    assert!(
        !lh.0,
        "install --server 不得设 aigit.landHere false：{}",
        lh.1
    );

    let after = w.aigit(&w.server, &["upstream", "status", "--json"]);
    assert_eq!(after.json["installed"], true, "{}", after.out);

    // 服务器上的工作目录仍能正常落地，且 aigit status 能查到 upstream 插件。
    std::fs::write(srv_wt.join("srv.txt"), "hello\n").unwrap();
    w.ok(&srv_wt, &["publish"]);
    w.ok(&srv_wt, &["land", "--no-wait"]);
    w.server_queue_run();
    assert_eq!(
        w.git(&w.server, &["show", &format!("{}:srv.txt", common::MAIN)]),
        "hello"
    );

    let st = w.ok(&srv_wt, &["status"]);
    let up = upstream_plugin(&st);
    assert_eq!(up["ok"], true, "{up}");
    assert_eq!(up["alarm_count"], 0, "{up}");

    // uninstall 拿掉 aigit.status。
    let un = w.aigit(&w.server, &["upstream", "uninstall", "--json"]);
    assert_eq!(un.code, 0, "{} {}", un.out, un.err);
    let st_after = w.ok(&srv_wt, &["status"]);
    assert!(
        st_after["plugins"]
            .as_array()
            .is_none_or(|a| !a.iter().any(|p| p["name"] == "upstream")),
        "uninstall 后 aigit status 不应再问 upstream：{st_after}"
    );
}

#[test]
fn server_aigit_status_surfaces_mail_offline_duplicate_and_apart_alarms() {
    let w = World::new("srv-status-alarms");
    let srv_wt = attach_server_wt(&w);
    let inst = w.aigit(&w.server, &["upstream", "install", "--server", "--json"]);
    assert_eq!(inst.code, 0, "{} {}", inst.out, inst.err);
    w.git(&w.server, &["config", "aigit-upstream.alarmAfter", "60"]);

    let a = w.machine("alpha");
    w.edit(&a, "f0.txt", 1, "alpha-1");
    w.sync(&a);
    let ca = w.change(&a);
    let alpha_id = w.aigit(&a.repo, &["upstream", "status", "--json"]).json["machine"]
        .as_str()
        .unwrap()
        .to_string();

    // 初始健康：aigit status 查到 upstream 且无警报。
    let st0 = w.ok(&srv_wt, &["status"]);
    let up0 = upstream_plugin(&st0);
    assert_eq!(up0["ok"], true, "{up0}");
    assert_eq!(up0["alarm_count"], 0, "{up0}");

    // 1. 失败信 + 滞留信进入服务器 aigit status。
    let m_fail = w.aigit(
        &w.server,
        &["upstream", "at", &ca, "--json", "--", "no-such-aigit-cmd"],
    );
    assert_eq!(m_fail.code, 0, "{} {}", m_fail.out, m_fail.err);
    let id_fail = m_fail.json["mail"].as_i64().unwrap();
    w.sync(&a);

    let m_stale = w.aigit(
        &w.server,
        &["upstream", "at", &ca, "--json", "--", "status"],
    );
    assert_eq!(m_stale.code, 0, "{} {}", m_stale.out, m_stale.err);
    let id_stale = m_stale.json["mail"].as_i64().unwrap();
    let old = aigit_plugin_kit::now() - 600;
    {
        let conn = rusqlite::Connection::open(w.server.join("aigit/upstream/mail.db")).unwrap();
        conn.execute(
            "UPDATE mail SET created=?1 WHERE id=?2",
            rusqlite::params![old, id_stale],
        )
        .unwrap();
    }

    let st_mail = w.ok(&srv_wt, &["status"]);
    let kinds_mail = alarm_kinds(upstream_plugin(&st_mail));
    assert!(
        kinds_mail.contains(&format!("mail:failed:{id_fail}")),
        "服务器 aigit status 应暴露失败信：{kinds_mail:?}"
    );
    assert!(
        kinds_mail.contains(&format!("mail:stale:{id_stale}")),
        "服务器 aigit status 应暴露滞留信：{kinds_mail:?}"
    );
    let human_mail = w.aigit(&srv_wt, &["status"]);
    assert_eq!(human_mail.code, 0);
    assert!(
        human_mail.out.contains("警报：") && human_mail.out.contains("aigit-upstream："),
        "给人看的 aigit status 应显示 aigit-upstream 警报：{}",
        human_mail.out
    );

    // 清理两封信（跑掉 stale 信 + dismiss failed 信）以便后续验证清晰。
    w.sync(&a);
    let d_fail = w.aigit(
        &w.server,
        &[
            "upstream",
            "dismiss",
            &format!("mail:failed:{id_fail}"),
            "--json",
        ],
    );
    assert_eq!(d_fail.code, 0, "{} {}", d_fail.out, d_fail.err);

    // 2. 机器掉线（常驻模式）：超过 alarmAfter 未同步 -> machine_offline:<alpha_id>，不可 dismiss；重连后自动清除。
    {
        let conn = rusqlite::Connection::open(w.server.join("aigit/upstream/server.db")).unwrap();
        conn.execute(
            "UPDATE machines SET last_seen=?1, has_daemon=1 WHERE machine_id=?2",
            rusqlite::params![old, &alpha_id],
        )
        .unwrap();
    }
    let st_off = w.ok(&srv_wt, &["status"]);
    let kinds_off = alarm_kinds(upstream_plugin(&st_off));
    let off_kind = format!("machine_offline:{alpha_id}");
    assert!(
        kinds_off.contains(&off_kind),
        "机器掉线应进入服务器 aigit status：{kinds_off:?}"
    );
    let d_off = w.aigit(&w.server, &["upstream", "dismiss", &off_kind, "--json"]);
    assert_ne!(d_off.code, 0);
    assert_eq!(d_off.json["error"], "cannot_dismiss", "{}", d_off.out);

    w.sync(&a);
    let st_back = w.ok(&srv_wt, &["status"]);
    let kinds_back = alarm_kinds(upstream_plugin(&st_back));
    assert!(
        !kinds_back.contains(&off_kind),
        "机器重新同步后 machine_offline 应自动清除：{kinds_back:?}"
    );

    // 3. duplicate_machine：另一台机器复用了 alpha 的机器号，两边来回交替（A->B->A） -> 服务器报警且可 dismiss。
    let b = w.machine("beta");
    {
        let conn = rusqlite::Connection::open(b.repo.join(".git/aigit/state.db")).unwrap();
        conn.execute(
            "INSERT INTO meta(key, value) VALUES('machine', ?1) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            rusqlite::params![&alpha_id],
        )
        .unwrap();
    }
    // 第一次从 beta 同步视为单次搬家（A->B），随后 alpha 再次同步（B->A）立刻判拷贝报 duplicate_machine。
    w.sync(&b);
    let dup_run = w.aigit(&a.repo, &["upstream", "--json"]);
    assert_ne!(dup_run.code, 0, "两地交替同号应被拒绝：{}", dup_run.out);
    let dup_kind = format!("duplicate_machine:{alpha_id}");
    let st_dup = w.ok(&srv_wt, &["status"]);
    let kinds_dup = alarm_kinds(upstream_plugin(&st_dup));
    assert!(
        kinds_dup.contains(&dup_kind),
        "duplicate_machine 应进入服务器 aigit status：{kinds_dup:?}"
    );
    let d_dup = w.aigit(&w.server, &["upstream", "dismiss", &dup_kind, "--json"]);
    assert_eq!(d_dup.code, 0, "{} {}", d_dup.out, d_dup.err);
    let st_dup_after = w.ok(&srv_wt, &["status"]);
    assert!(
        !alarm_kinds(upstream_plugin(&st_dup_after)).contains(&dup_kind),
        "dismiss 后 duplicate_machine 应消失"
    );
    // 清理 beta 的克隆历史以便步骤 4 中 alpha 恢复正常同步。
    let _ = w.aigit(
        &w.server,
        &["upstream", "machine", "forget", &alpha_id[..8], "--json"],
    );
    w.sync(&a);

    // 4. apart：alpha 的 main 分支和服务器主干冲突 -> 服务器报警 apart:<alpha_id>，不可 dismiss；reset + 同步后自动清除。
    std::fs::write(srv_wt.join("f1.txt"), "server-conflict\n").unwrap();
    w.ok(&srv_wt, &["publish"]);
    w.ok(&srv_wt, &["land", "--no-wait"]);
    w.server_queue_run();

    std::fs::write(a.repo.join("f1.txt"), "alpha-conflict\n").unwrap();
    w.git(&a.repo, &["add", "f1.txt"]);
    w.git(&a.repo, &["commit", "-q", "-m", "alpha-main-conflict"]);
    w.sync(&a);

    let apart_kind = format!("apart:{alpha_id}");
    let st_apart = w.ok(&srv_wt, &["status"]);
    let kinds_apart = alarm_kinds(upstream_plugin(&st_apart));
    assert!(
        kinds_apart.contains(&apart_kind),
        "主干冲突/分叉应进入服务器 aigit status：{kinds_apart:?}"
    );
    let d_apart = w.aigit(&w.server, &["upstream", "dismiss", &apart_kind, "--json"]);
    assert_ne!(d_apart.code, 0);
    assert_eq!(d_apart.json["error"], "cannot_dismiss", "{}", d_apart.out);

    let rst = w.aigit(&a.repo, &["upstream", "reset", "--json"]);
    assert_eq!(rst.code, 0, "{} {}", rst.out, rst.err);
    w.sync(&a);
    let st_clear = w.ok(&srv_wt, &["status"]);
    let kinds_clear = alarm_kinds(upstream_plugin(&st_clear));
    assert!(
        !kinds_clear.contains(&apart_kind),
        "客户端 reset 并同步后服务器 apart 警报应自动清除：{kinds_clear:?}"
    );

    // 5. 时间限制：不连网、读本地库，单次 aigit status 远低于 2s 默认超时。
    let t0 = Instant::now();
    let st_fast = w.ok(&srv_wt, &["status"]);
    let elapsed = t0.elapsed();
    assert_eq!(upstream_plugin(&st_fast)["ok"], true);
    assert!(
        elapsed < Duration::from_secs(2),
        "带服务器 upstream 插件的 aigit status 不得超时：{elapsed:?}"
    );
}
