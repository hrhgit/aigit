//! 外部 `tell` 移出 `check.lock` 后的按目录并发投递与恢复屏障测试（无固定 sleep）：
//! 1. 慢目录 A 阻塞外部 `tell` 期间，`check.lock` 已释放，目录 B 提醒与状态提交先完成；
//! 2. 慢目录 A 阻塞期间，`tell=false` 检查可立即提交状态并有序等待清理；
//! 3. 同目录计划更新后，迟到旧计划跳过后续调用且迟到失败回执不覆盖新状态；
//! 4. 损坏状态恢复走锁外 `agent status` 与按目录锁 `--clear`，`status` 只读行为不变。
#![cfg(unix)]

use crate::common::Lab;
use crate::common::barrier::{
    check_lock_busy, dir_lock_busy, dir_seq, finish, release, start, state, wait_at,
};
use aigit_test_kit::wait_for;
use serde_json::json;
use std::fs;
use std::path::Path;

fn wire_path(dir: &Path) -> String {
    dir.canonicalize().unwrap().to_string_lossy().into_owned()
}

#[test]
fn slow_dir_a_tell_releases_check_lock_so_dir_b_and_state_commit_finish_first() {
    let lab = Lab::new("slow-a-fast-b");
    let del = lab.connect("del");
    let dir_a = lab.connect("dir_a");
    let dir_b = lab.connect("dir_b");
    lab.write(&del, "src/lib.rs", "pub fn keep_me() {}\n");
    lab.publish(&del);
    lab.write(&dir_a, "src/use_a.rs", "fn a() { old_helper(); }\n");
    lab.publish(&dir_a);
    lab.settle();

    // 仅对 BLOCK_DIR（目录 A）的首次 --text 设屏障；目录 B 直接放行。
    lab.write_exec(
        lab.bin_dir.join("aigit-agent"),
        r#"#!/bin/sh
cat >/dev/null
printf 'cwd=%s args=%s\n' "$PWD" "$*" >> "$HOME/agent.log"
if test -n "$BLOCK_TAG" && test "$PWD" = "$BLOCK_DIR"; then
    touch "$HOME/$BLOCK_TAG.ready"
    while test -d "$HOME" && ! test -e "$HOME/$BLOCK_TAG.go"; do sleep 0.01; done
fi
echo '{"ok":true}'
"#,
    );

    let mut sender_a = start(
        &lab,
        "check",
        &[("BLOCK_TAG", "slow_a"), ("BLOCK_DIR", &wire_path(&dir_a))],
    );
    wait_at(&lab, &mut sender_a, "slow_a");
    assert!(
        !check_lock_busy(&lab),
        "慢目录 A 投递期间 check.lock 必须空闲"
    );
    assert!(dir_lock_busy(&lab, &dir_a), "目录 A 投递锁必须被占用");
    assert!(!dir_lock_busy(&lab, &dir_b), "目录 B 投递锁必须空闲");

    // 保持目录 A 阻塞，给目录 B 新增冲突并启动新检查。
    lab.write(&dir_b, "src/use_b.rs", "fn b() { old_helper(); }\n");
    lab.publish(&dir_b);
    lab.settle();
    let check_b = start(&lab, "check", &[]);

    // 放行目录 A 之前，目录 B 的状态提交、外部 tell 与回执写回都已先完成，且 check.lock 已放开。
    wait_for(
        "目录 B 提醒在目录 A 阻塞期间先送达并释放 check.lock",
        || {
            let log = lab.agent_log();
            let st = state(&lab);
            log.contains("aigit-crosscheck:note:src/use_b.rs")
                && st["told_keys"][wire_path(&dir_b)]
                    == json!(["aigit-crosscheck:note:src/use_b.rs"])
                && st["hits"]
                    .as_array()
                    .is_some_and(|hits| hits.iter().filter(|h| h["active"] == true).count() == 2)
                && !check_lock_busy(&lab)
        },
    );
    assert!(
        sender_a.try_wait().unwrap().is_none(),
        "目录 A 仍应停在屏障内"
    );

    release(&lab, "slow_a");
    assert_eq!(finish(sender_a)["active"], 1);
    assert_eq!(finish(check_b)["active"], 2);
    let final_st = state(&lab);
    assert_eq!(
        final_st["told_keys"][wire_path(&dir_a)],
        json!(["aigit-crosscheck:note:src/use_a.rs"])
    );
    assert_eq!(
        final_st["told_keys"][wire_path(&dir_b)],
        json!(["aigit-crosscheck:note:src/use_b.rs"])
    );
    assert_eq!(final_st["held"], json!([]));
}

#[test]
fn slow_dir_a_tell_does_not_block_no_tell_state_commit_and_orders_clear() {
    let lab = Lab::new("slow-a-no-tell-commit");
    let del = lab.connect("del");
    let dir_a = lab.connect("dir_a");
    lab.write(&del, "src/lib.rs", "pub fn keep_me() {}\n");
    lab.publish(&del);
    lab.write(&dir_a, "src/use_a.rs", "fn a() { old_helper(); }\n");
    lab.publish(&dir_a);
    lab.settle();

    lab.write_exec(
        lab.bin_dir.join("aigit-agent"),
        r#"#!/bin/sh
cat >/dev/null
printf 'tag=%s args=%s\n' "${CALL_TAG:-clear}" "$*" >> "$HOME/agent.log"
if test "$CALL_TAG" = slow; then
    touch "$HOME/slow_a.ready"
    while test -d "$HOME" && ! test -e "$HOME/slow_a.go"; do sleep 0.01; done
fi
echo '{"ok":true}'
"#,
    );

    let mut sender = start(&lab, "check", &[("CALL_TAG", "slow")]);
    wait_at(&lab, &mut sender, "slow_a");
    assert!(!check_lock_busy(&lab));
    assert!(dir_lock_busy(&lab, &dir_a));

    lab.config("aigit-crosscheck.tell", "false");
    lab.config("aigit-crosscheck.unique.bad.paths", "errors.txt");
    lab.config("aigit-crosscheck.unique.bad.pattern", "(");
    let mut no_tell = start(&lab, "check", &[("CALL_TAG", "clear")]);

    wait_for(
        "tell=false 检查在慢目录 A 阻塞期间已完成状态提交",
        || {
            dir_seq(&lab, &dir_a) == 2
                && state(&lab)["problems"]
                    .as_array()
                    .is_some_and(|p| p.len() == 1)
        },
    );
    assert!(no_tell.try_wait().unwrap().is_none());
    assert!(!lab.agent_log().contains("--clear"));

    release(&lab, "slow_a");
    assert_eq!(finish(sender)["active"], 1);
    assert_eq!(finish(no_tell)["problems"].as_array().unwrap().len(), 1);

    let log = lab.agent_log();
    assert!(
        log.rfind("--clear").unwrap() > log.rfind("--text").unwrap(),
        "{log}"
    );
    assert_eq!(state(&lab)["told_keys"], json!({}));
    assert_eq!(state(&lab)["held"], json!([]));
}

#[test]
fn stale_plan_skips_remaining_calls_and_late_failure_receipt_cannot_overwrite_newer_clear() {
    let lab = Lab::new("stale-receipt-clear");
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
    lab.settle();

    // 旧计划在发送后还要撤掉上次的键。批量发送阻塞时新计划接手，旧计划不可再撤。
    lab.install_mock_agent();
    let main = lab.git(&lab.repo(), &["rev-parse", "refs/aigit/main"]);
    let seed = json!({"version":1,"seq":0,"main":main,"items":[{
        "about":{"dir":wire_path(&user)},"need":"know","paths":["src/old.rs"],
        "key":"aigit-crosscheck:note:src/old.rs","text":"old"
    }]});
    let result = lab.aigit_raw(
        &lab.repo(),
        &["fix", "sync", "--source", "crosscheck"],
        &[],
        Some(seed.to_string().as_bytes()),
    );
    assert_eq!(result.code, 0, "{}", result.out);
    fs::remove_file(lab.root.join("agent.log")).unwrap();
    lab.mock_agent_with_hook(
        r#"printf 'tag=%s args=%s stdin=%s\n' "${CALL_TAG:-new}" "$*" "$stdin" >> "$HOME/agent.log"
if test "$CALL_TAG" = old; then
    touch "$HOME/old_a.ready"
    while test -d "$HOME" && ! test -e "$HOME/old_a.go"; do sleep 0.01; done
    exit 1
fi
"#,
    );

    let mut old = start(&lab, "check", &[("CALL_TAG", "old")]);
    wait_at(&lab, &mut old, "old_a");
    assert!(!check_lock_busy(&lab));
    assert!(dir_lock_busy(&lab, &user));

    lab.write(&user, "src/a.rs", "fn a() { keep_me(); }\n");
    lab.write(&user, "src/b.rs", "fn b() { keep_me(); }\n");
    lab.publish(&user);
    lab.settle();
    let mut fresh = start(&lab, "check", &[("CALL_TAG", "fresh")]);

    wait_for("新检查已提交清理计划", || {
        dir_seq(&lab, &user) == 2
            && state(&lab)["hits"]
                .as_array()
                .is_some_and(|hits| hits.iter().all(|h| h["active"] == false))
    });
    assert!(fresh.try_wait().unwrap().is_none());
    assert!(!lab.agent_log().contains("--clear"));

    release(&lab, "old_a");
    assert_eq!(finish(old)["active"], 2);
    assert_eq!(finish(fresh)["active"], 0);

    let log = lab.agent_log();
    let calls: Vec<_> = log.lines().collect();
    assert_eq!(calls.len(), 2, "旧计划失效后必须跳过余下外部调用：{log}");
    assert!(calls[0].contains("tag=old args=tell --batch"), "{log}");
    assert_eq!(calls[0].matches("--text").count(), 2, "{log}");
    assert!(calls[1].contains("tag=fresh args=tell --batch"), "{log}");
    for path in ["a.rs", "b.rs", "old.rs"] {
        assert!(
            calls[1].contains(&format!(r#""aigit-crosscheck:note:src/{path}","--clear""#)),
            "{log}"
        );
    }
    let final_st = state(&lab);
    assert_eq!(final_st["told_keys"], json!({}));
    assert_eq!(final_st["held"], json!([]));
}

#[test]
fn late_failing_receipt_on_same_hit_cannot_overwrite_newer_success() {
    let lab = Lab::new("stale-fail-same-hit");
    let del = lab.connect("del");
    let user = lab.connect("user");
    lab.write(&del, "src/lib.rs", "pub fn keep_me() {}\n");
    lab.publish(&del);
    lab.write(&user, "src/use.rs", "fn call() { old_helper(); }\n");
    lab.publish(&user);
    lab.settle();

    lab.write_exec(
        lab.bin_dir.join("aigit-agent"),
        r#"#!/bin/sh
cat >/dev/null
printf 'tag=%s args=%s\n' "${CALL_TAG:-new}" "$*" >> "$HOME/agent.log"
if test "$CALL_TAG" = old; then
    touch "$HOME/old.ready"
    while test -d "$HOME" && ! test -e "$HOME/old.go"; do sleep 0.01; done
    exit 1
fi
echo '{"ok":true}'
"#,
    );

    let mut old = start(&lab, "check", &[("CALL_TAG", "old")]);
    wait_at(&lab, &mut old, "old");

    let retry = start(&lab, "check", &[("CALL_TAG", "retry")]);
    wait_for("retry 已推进同目录序号", || {
        dir_seq(&lab, &user) == 2
    });

    release(&lab, "old");
    assert_eq!(finish(old)["active"], 1);
    assert_eq!(finish(retry)["active"], 1);

    let final_st = state(&lab);
    assert_eq!(
        final_st["told_keys"][wire_path(&user)],
        json!(["aigit-crosscheck:note:src/use.rs"])
    );
    assert_eq!(
        final_st["held"],
        json!([]),
        "迟到的旧失败回执不得把新成功覆盖成 tell_failed"
    );
}

#[test]
fn corrupt_state_recovery_uses_lock_free_agent_status_and_per_dir_clear_lock() {
    let lab = Lab::new("corrupt-recovery-locks");
    let b = lab.connect("b");
    let state_dir = lab.data_dir().join("crosscheck");
    fs::create_dir_all(&state_dir).unwrap();
    fs::write(state_dir.join("state.json"), "{truncated").unwrap();

    let st_before = lab.status();
    assert_eq!(st_before["recovered"], true, "{st_before}");
    assert!(!state_dir.join("state.json.bad").exists());

    let status_json = json!({
        "ok": true,
        "dirs": [{
            "dir": wire_path(&b),
            "held": [{
                "dir": wire_path(&b),
                "key": "aigit-crosscheck:todo:src/orphan.rs",
                "todo": true,
                "paths": ["src/orphan.rs"],
                "text": "old",
                "reason": "waiting",
                "since": 1
            }]
        }],
        "held": []
    });
    lab.write_exec(
        lab.bin_dir.join("aigit-agent"),
        &format!(
            r#"#!/bin/sh
if [ "$1" = "status" ]; then
    touch "$HOME/recover_status.ready"
    while test -d "$HOME" && ! test -e "$HOME/recover_status.go"; do sleep 0.01; done
    printf '%s\n' '{}'
    exit 0
fi
cat >/dev/null
printf 'cwd=%s args=%s\n' "$PWD" "$*" >> "$HOME/agent.log"
touch "$HOME/recover_clear.ready"
while test -d "$HOME" && ! test -e "$HOME/recover_clear.go"; do sleep 0.01; done
echo '{{"ok":true}}'
"#,
            status_json
        ),
    );

    let mut child = start(&lab, "check", &[]);
    wait_at(&lab, &mut child, "recover_status");
    assert!(
        !check_lock_busy(&lab),
        "损坏恢复调 agent status 时不得持有 check.lock"
    );
    release(&lab, "recover_status");

    wait_at(&lab, &mut child, "recover_clear");
    assert!(
        !check_lock_busy(&lab),
        "损坏恢复清孤儿提醒时不得持有 check.lock"
    );
    assert!(
        dir_lock_busy(&lab, &b),
        "损坏恢复清孤儿提醒必须持有目标目录锁"
    );
    assert!(state_dir.join("state.json.bad").exists());
    release(&lab, "recover_clear");

    assert_eq!(finish(child)["ok"], true);
    assert!(
        lab.agent_log()
            .contains("args=tell --key aigit-crosscheck:todo:src/orphan.rs --clear")
    );
    assert_eq!(lab.status()["recovered"], true);
    assert_eq!(state(&lab)["told_keys"], json!({}));
}
