//! 安装/卸载生命周期锁与重入边界的跨进程屏障测试（无固定 sleep）：
//! 1. 卸载先撤清提醒再撤登记：清理期间仍保持登记、阻断并发手动检查与事件，结束后已撤登记且允许手动检查；
//! 2. 并发卸载持 manage.lock 等目录 A 时，A 回调同步调 install/uninstall 立刻报 nested 不成环，原卸载完成；
//! 3. 显式 AIGIT_LOCKS 持 check.lock / manage.lock 时报 nested 且不改写坏状态或 .seq；
//! 4. 普通并发检查与安装期间事件互不误伤。
#![cfg(unix)]

use crate::common::Lab;
use crate::common::barrier::{
    check_lock_busy, dir_lock_busy, dir_seq, finish, finish_error, release, start, state, wait_at,
};
use aigit_crosscheck::locks::dir_lock_key;
use aigit_plugin_kit::fsutil;
use aigit_plugin_kit::testing::wait_for;
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};

fn wire_path(dir: &Path) -> String {
    dir.canonicalize().unwrap().to_string_lossy().into_owned()
}

fn two_key_conflict(name: &str) -> (Lab, PathBuf) {
    let lab = Lab::new(name);
    let setup = lab.connect("setup");
    lab.write(
        &setup,
        "src/lib.rs",
        "pub fn old_helper() {}\npub fn old_helper_two() {}\npub fn keep_me() {}\n",
    );
    lab.publish(&setup);
    lab.land(&setup);

    let del = lab.connect("del");
    let user = lab.connect("user");
    lab.write(&del, "src/lib.rs", "pub fn keep_me() {}\n");
    lab.publish(&del);
    lab.write(&user, "src/a.rs", "fn a() { old_helper(); }\n");
    lab.write(&user, "src/b.rs", "fn b() { old_helper_two(); }\n");
    lab.publish(&user);
    lab.crosscheck(&["install"]);
    lab.settle();
    (lab, user)
}

#[test]
fn uninstall_clears_before_unregister_and_blocks_mid_uninstall_checks() {
    let (lab, user) = two_key_conflict("uninstall-clear-first");

    // 分别阻塞 sender 的 src/a.rs 发送，以及 uninstall 的 src/a.rs --clear（验证清理中仍登记）。
    lab.write_exec(
        lab.bin_dir.join("aigit-agent"),
        r#"#!/bin/sh
cat >/dev/null
printf 'tag=%s args=%s\n' "${CALL_TAG:-uninstall}" "$*" >> "$HOME/agent.log"
if test "$CALL_TAG" = sender; then
    case " $* " in
        *" aigit-crosscheck:note:src/a.rs "*)
            touch "$HOME/send_a.ready"
            while test -d "$HOME" && ! test -e "$HOME/send_a.go"; do sleep 0.01; done ;;
    esac
elif test "$CALL_TAG" = uninstall; then
    case " $* " in
        *" aigit-crosscheck:note:src/a.rs --clear"*)
            touch "$HOME/clear_a.ready"
            while test -d "$HOME" && ! test -e "$HOME/clear_a.go"; do sleep 0.01; done ;;
    esac
fi
echo '{"ok":true}'
"#,
    );

    let mut sender = start(&lab, "check", &[("CALL_TAG", "sender")]);
    wait_at(&lab, &mut sender, "send_a");
    assert!(!check_lock_busy(&lab));
    assert!(dir_lock_busy(&lab, &user));

    let mut removal = start(&lab, "uninstall", &[("CALL_TAG", "uninstall")]);
    wait_for("uninstall 已推进代数并等目录锁", || {
        fs::read_to_string(lab.data_dir().join("crosscheck/check.generation"))
            .is_ok_and(|g| g.trim() == "1")
            && !check_lock_busy(&lab)
    });
    assert!(removal.try_wait().unwrap().is_none());
    assert!(!lab.agent_log().contains("--clear"));
    assert_eq!(
        lab.status()["installed"],
        true,
        "卸载清理完成前必须保留登记，避免清理中断丢重试入口"
    );

    // 卸载等待目录 A 期间启动手动 check 与新 on-event：均不得推进 seq 或发提醒。
    let seq_before = dir_seq(&lab, &user);
    let log_before = lab.agent_log();
    let mid = finish_error(start(&lab, "check", &[("CALL_TAG", "mid_uninstall")]));
    assert_eq!(mid["error"], "changed", "{mid}");
    assert_eq!(
        finish(start(&lab, "on-event", &[("CALL_TAG", "mid_event")])),
        Value::Null
    );
    assert_eq!(dir_seq(&lab, &user), seq_before);
    assert_eq!(lab.agent_log(), log_before);

    // 放行 sender，uninstall 进入 --clear 屏障：此时仍保持已登记且 check.lock 空闲。
    release(&lab, "send_a");
    assert_eq!(finish(sender)["active"], 2);
    wait_at(&lab, &mut removal, "clear_a");
    assert!(!check_lock_busy(&lab));
    assert!(dir_lock_busy(&lab, &user));
    assert_eq!(
        lab.status()["installed"],
        true,
        "执行 --clear 期间插件仍应处于已登记状态"
    );

    // 放行 --clear，卸载撤掉全部提醒后再撤登记。
    release(&lab, "clear_a");
    assert_eq!(finish(removal)["installed"], false);

    let log = lab.agent_log();
    assert!(
        !log.contains("tag=sender args=tell --key aigit-crosscheck:note:src/b.rs"),
        "卸载后迟到计划不得发送余下键：{log}"
    );
    assert!(
        !log.contains("tag=mid_uninstall") && !log.contains("tag=mid_event"),
        "卸载期间的新检查与事件不得发任何提醒：{log}"
    );
    let last_text = log.rfind("--text").unwrap();
    let first_clear = log.find("--clear").unwrap();
    assert!(first_clear > last_text, "清理必须排在所有发送之后：{log}");
    assert!(
        log.contains("aigit-crosscheck:note:src/a.rs --clear")
            && log.contains("aigit-crosscheck:note:src/b.rs --clear"),
        "{log}"
    );
    assert_eq!(state(&lab)["told_keys"], json!({}));
    assert_eq!(state(&lab)["held"], json!([]));
    assert_eq!(lab.status()["installed"], false);

    // 卸载完全结束并释放生命周期锁后，未安装状态下的手动检查仍可照常运行。
    let post = finish(start(&lab, "check", &[("CALL_TAG", "post_uninstall")]));
    assert_eq!(post["active"], 2, "{post}");
    assert_eq!(lab.status()["installed"], false);
    assert!(
        lab.agent_log()
            .contains("tag=post_uninstall args=tell --key aigit-crosscheck:note:src/a.rs")
    );
    assert_eq!(
        state(&lab)["told_keys"][wire_path(&user)],
        json!([
            "aigit-crosscheck:note:src/a.rs",
            "aigit-crosscheck:note:src/b.rs"
        ])
    );
}

#[test]
fn reentrant_install_and_uninstall_during_concurrent_uninstall_fail_nested() {
    let (lab, user) = two_key_conflict("reentrant-manage-cycle");

    // 进程 A 的外部 tell 先停在屏障，等并发进程 U（uninstall）拿住 manage.lock 并等 A 后，
    // A 的回调再同步调用 install 与 uninstall，验证命中目录锁祖先立即报 nested 不死锁且 U 完成。
    lab.write_exec(
        lab.bin_dir.join("aigit-agent"),
        r#"#!/bin/sh
cat >/dev/null
printf 'tag=%s args=%s\n' "${CALL_TAG:-uninstall}" "$*" >> "$HOME/agent.log"
if test "$CALL_TAG" = sender; then
    case " $* " in
        *" aigit-crosscheck:note:src/a.rs "*)
            touch "$HOME/send_a.ready"
            while test -d "$HOME" && ! test -e "$HOME/send_a.go"; do sleep 0.01; done
            if "$AIGIT_EXE" --json crosscheck install > "$HOME/nested-install.json"; then exit 1; fi
            if "$AIGIT_EXE" --json crosscheck uninstall > "$HOME/nested-uninstall.json"; then exit 1; fi ;;
    esac
fi
echo '{"ok":true}'
"#,
    );

    let mut sender = start(&lab, "check", &[("CALL_TAG", "sender")]);
    wait_at(&lab, &mut sender, "send_a");
    assert!(dir_lock_busy(&lab, &user));

    let mut removal = start(&lab, "uninstall", &[("CALL_TAG", "uninstall")]);
    wait_for(
        "并发 uninstall 已持 manage.lock 并推进代数等待目录 A",
        || {
            fs::read_to_string(lab.data_dir().join("crosscheck/check.generation"))
                .is_ok_and(|g| g.trim() == "1")
                && !check_lock_busy(&lab)
        },
    );
    assert!(removal.try_wait().unwrap().is_none());

    // 放行 A：回调里的 install/uninstall 必须立刻报 nested，而不是阻塞在 U 的 manage.lock 上形成环。
    release(&lab, "send_a");
    assert_eq!(finish(sender)["active"], 2);
    assert_eq!(finish(removal)["installed"], false);

    let lock_key = dir_lock_key(user.to_str().unwrap());
    for file in ["nested-install.json", "nested-uninstall.json"] {
        let report: Value =
            serde_json::from_slice(&fs::read(lab.root.join(file)).unwrap()).unwrap();
        assert_eq!(report["ok"], false, "{file}: {report}");
        assert_eq!(report["error"], "nested", "{file}: {report}");
        let msg = report["message"].as_str().unwrap();
        assert!(
            msg.contains("tell-locks") && msg.contains(&lock_key),
            "{file}: {msg}"
        );
    }
    assert_eq!(lab.status()["installed"], false);
    assert_eq!(state(&lab)["told_keys"], json!({}));
    assert_eq!(state(&lab)["held"], json!([]));
}

#[test]
fn explicit_aigit_locks_self_lock_fails_fast_without_hanging() {
    let lab = Lab::new("self-lock-explicit");
    let state_dir = lab.data_dir().join("crosscheck");
    let check_lock = state_dir.join("check.lock");
    let check_env = json!([{"pid": std::process::id(), "path": check_lock}]).to_string();
    for op in ["check", "install", "uninstall"] {
        let report = finish_error(start(&lab, op, &[("AIGIT_LOCKS", &check_env)]));
        assert_eq!(report["error"], "nested", "{op}: {report}");
        assert!(report["message"].as_str().unwrap().contains("check.lock"));
    }

    // 命中祖先持有的 manage.lock 时报 nested，且不触碰损坏状态隔离、.seq 或投递。
    fs::create_dir_all(&state_dir).unwrap();
    fs::write(state_dir.join("state.json"), "{truncated").unwrap();
    let manage_lock = state_dir.join("manage.lock");
    let manage_env = json!([{"pid": std::process::id(), "path": manage_lock}]).to_string();
    let manage_report = finish_error(start(&lab, "check", &[("AIGIT_LOCKS", &manage_env)]));
    assert_eq!(manage_report["error"], "nested", "{manage_report}");
    assert!(
        manage_report["message"]
            .as_str()
            .unwrap()
            .contains("manage.lock")
    );
    assert_eq!(
        fs::read_to_string(state_dir.join("state.json")).unwrap(),
        "{truncated"
    );
    assert!(!state_dir.join("state.json.bad").exists());
    assert!(!state_dir.join("tell-locks").exists());
    assert_eq!(lab.agent_log(), "");

    let bad = finish_error(start(&lab, "check", &[("AIGIT_LOCKS", "{truncated")]));
    assert_eq!(bad["error"], "nested", "{bad}");
}

#[test]
fn concurrent_checks_and_events_during_install_are_not_blocked() {
    let (lab, user) = two_key_conflict("concurrent-checks-install");
    lab.install_mock_agent();

    // 模拟 install 持有 manage.lock（但不持 uninstall.lock）期间：
    // 并发 on-event 不应被吞掉，多个并发手动 check 也不应互相误判 changed。
    let manage_guard =
        fsutil::lock_exclusive(&lab.data_dir().join("crosscheck/manage.lock")).unwrap();
    let ev = start(&lab, "on-event", &[]);
    let c1 = start(&lab, "check", &[]);
    let c2 = start(&lab, "check", &[]);
    assert_eq!(finish(ev), Value::Null);
    assert_eq!(finish(c1)["active"], 2);
    assert_eq!(finish(c2)["active"], 2);
    drop(manage_guard);

    assert!(
        lab.agent_log().contains("aigit-crosscheck:note:src/a.rs")
            && lab.agent_log().contains("aigit-crosscheck:note:src/b.rs")
    );
    assert_eq!(
        state(&lab)["told_keys"][wire_path(&user)],
        json!([
            "aigit-crosscheck:note:src/a.rs",
            "aigit-crosscheck:note:src/b.rs"
        ])
    );
}
