//! 真实进程在 Git 和 agent 调用处会合，直接试拿 check.lock 验证临界区。
#![cfg(unix)]

mod common;

use aigit_crosscheck::locks::dir_lock_key;
use aigit_plugin_kit::fsutil::probe_lock_busy;
use aigit_plugin_kit::testing::{WAIT_LIMIT, wait_child_output, wait_for, write_stdin};
use common::{CROSSCHECK, Lab};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};

fn conflict(name: &str) -> (Lab, PathBuf, PathBuf) {
    let lab = Lab::new(name);
    let (del, user) = publish_conflict(&lab);
    lab.install_mock_agent();
    (lab, del, user)
}

fn publish_conflict(lab: &Lab) -> (PathBuf, PathBuf) {
    let del = lab.connect("del");
    let user = lab.connect("user");
    lab.write(&del, "src/lib.rs", "pub fn keep_me() {}\n");
    lab.publish(&del);
    lab.write(&user, "src/use.rs", "fn call() { old_helper(); }\n");
    lab.publish(&user);
    lab.settle();
    (del, user)
}

// 只有带标签的检查才停。屏障期间其他进程仍调真正的 git。
fn wrap_git(lab: &Lab) {
    lab.write_exec(
        lab.bin_dir.join("git"),
        r#"#!/bin/sh
PATH=${PATH#*:}
if test -n "$CHECK_ID"; then
    case " $* " in
        *" diff -U0 "*) stage=diff ;;
        *" ls-tree -r -z "*) stage=tree ;;
        *" diff --name-only -z --no-renames "*) stage=rule ;;
        *" cat-file --batch "*)
            input=$(cat)
            case "$input" in *:Cargo.toml*) stage=pkg ;; *) stage=blob ;; esac ;;
        *) stage=other ;;
    esac
    if test "$COUNT_DIFF" = 1 && test "$stage" = diff; then
        count_file="$HOME/$CHECK_ID.diff.count"
        count=0
        test ! -f "$count_file" || count=$(cat "$count_file")
        count=$((count + 1))
        echo "$count" > "$count_file"
        stage="diff$count"
    fi
    echo "$stage" >> "$HOME/$CHECK_ID.log"
    block_stage=$stage
    case "$stage" in diff[0-9]*) block_stage=diff ;; esac
    case " $BLOCK_AT " in *" $block_stage "*)
        touch "$HOME/$CHECK_ID.$stage.ready"
        while test -d "$HOME" && ! test -e "$HOME/$CHECK_ID.$stage.go"; do sleep 0.01; done ;;
    esac
    if test "$stage" = pkg && test "$CHECK_ID" = failed; then
        touch "$HOME/failed.cat-file"
        exit 1
    fi
    if test -n "${input+x}"; then
        printf '%s\n' "$input" | git "$@"
        exit $?
    fi
fi
exec git "$@"
"#,
    );
}

fn start(lab: &Lab, op: &str, id: &str, block: &str) -> Child {
    start_with_env(lab, op, id, block, &[])
}

fn start_with_env(lab: &Lab, op: &str, id: &str, block: &str, env: &[(&str, &str)]) -> Child {
    let mut command = lab.command(CROSSCHECK, &lab.repo());
    command
        .env("AIGIT_EXE", &lab.aigit)
        .env("AIGIT_NO_RUNNER", "1")
        .env("CHECK_ID", id)
        .env("BLOCK_AT", block);
    for (key, value) in env {
        command.env(key, value);
    }
    let mut child = command
        .args([op, "--json"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let stdin = child.stdin.take().unwrap();
    if op == "on-event" {
        write_stdin(stdin, b"{\"kind\":\"version\"}\n");
    }
    child
}

fn wait_at(lab: &Lab, child: &mut Child, id: &str) {
    let ready = lab.root.join(format!("{id}.ready"));
    wait_for(&format!("{id} 进入屏障"), || {
        assert!(child.try_wait().unwrap().is_none(), "{id} 提前退出");
        ready.is_file()
    });
}

fn release(lab: &Lab, id: &str) {
    fs::write(lab.root.join(format!("{id}.go")), "").unwrap();
}

fn finish(child: Child) -> Value {
    let out = wait_child_output("crosscheck", child, WAIT_LIMIT);
    assert!(out.status.success(), "{out:?}");
    if out.stdout.is_empty() {
        return Value::Null;
    }
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["ok"], true, "{report}");
    report
}

fn finish_error(child: Child) -> Value {
    let out = wait_child_output("crosscheck", child, WAIT_LIMIT);
    assert!(!out.status.success(), "命令意外成功：{out:?}");
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["ok"], false, "{report}");
    report
}

fn busy(lab: &Lab) -> bool {
    probe_lock_busy(&lab.data_dir().join("crosscheck/check.lock")).unwrap()
}

fn dir_busy(lab: &Lab, dir: &Path) -> bool {
    let key = dir_lock_key(dir.to_str().unwrap());
    probe_lock_busy(
        &lab.data_dir()
            .join("crosscheck/tell-locks")
            .join(format!("{key}.lock")),
    )
    .unwrap()
}

fn state(lab: &Lab) -> Value {
    serde_json::from_slice(&fs::read(lab.data_dir().join("crosscheck/state.json")).unwrap())
        .unwrap()
}

#[test]
fn old_diff_cannot_restore_a_fixed_hit() {
    let (lab, _, user) = conflict("old-analysis");
    wrap_git(&lab);
    let mut old = start(&lab, "check", "old", "diff");
    wait_at(&lab, &mut old, "old.diff");
    let locked = busy(&lab);
    eprintln!("git diff -U0 屏障内 check.lock busy={locked}");
    if locked {
        release(&lab, "old.diff");
        finish(old);
        panic!("差分占用了写锁");
    }
    lab.write(&user, "src/use.rs", "fn call() { keep_me(); }\n");
    lab.publish(&user);
    let fresh = finish(start(&lab, "check", "fresh", ""));
    assert_eq!(fresh["active"], 0, "{fresh}");
    release(&lab, "old.diff");
    let retried = finish(old);
    assert_eq!(retried, fresh);
    assert_eq!(state(&lab)["hits"], json!([]));
    assert_eq!(state(&lab)["held"], json!([]));
    assert_eq!(lab.agent_log(), "");
}

#[test]
fn repeated_input_changes_stop_after_three_analyses() {
    let lab = Lab::new("bounded-analysis");
    let caller = lab.connect("caller");
    lab.write(
        &caller,
        "errors.txt",
        "E100 not found\nE200 denied\nE100 duplicate\n",
    );
    lab.publish(&caller);
    lab.settle();
    lab.install_mock_agent();
    lab.config("aigit-crosscheck.tell", "false");
    lab.config("aigit-crosscheck.unique.codes.paths", "errors.txt");
    let pattern = "aigit-crosscheck.unique.codes.pattern";
    lab.config(pattern, "^E999");
    wrap_git(&lab);

    let mut child = start_with_env(&lab, "check", "changing", "diff", &[("COUNT_DIFF", "1")]);
    for (attempt, next_pattern) in [(1, "^E100"), (2, "^E200"), (3, "^E100")] {
        let barrier = format!("changing.diff{attempt}");
        wait_at(&lab, &mut child, &barrier);
        lab.config(pattern, next_pattern);
        release(&lab, &barrier);
    }

    let report = finish_error(child);
    assert_eq!(report["error"], "changed", "{report}");
    assert!(report["message"].as_str().unwrap().contains("重算 3 次"));
    assert_eq!(
        fs::read_to_string(lab.root.join("changing.log"))
            .unwrap()
            .matches("diff")
            .count(),
        3
    );
    assert!(!lab.data_dir().join("crosscheck/state.json").exists());
    assert_eq!(lab.agent_log(), "");
}

#[test]
fn landing_during_analysis_sends_only_the_current_todo() {
    let (lab, del, user) = conflict("old-main");
    wrap_git(&lab);
    let mut child = start(&lab, "check", "old", "diff");
    wait_at(&lab, &mut child, "old.diff");
    let main = lab.land(&del);
    let tip = lab.aigit(&user, &["status"])["status"]["version"]["commit"].clone();
    release(&lab, "old.diff");
    let report = finish(child);
    assert_eq!(report["main"], main);
    assert_eq!(report["changes"], 1);
    assert_eq!(report["active"], 1);
    let log = lab.agent_log();
    assert_eq!(log.matches("--text").count(), 1, "{log}");
    assert!(
        log.contains("aigit-crosscheck:todo:src/use.rs --to-responsible --todo"),
        "{log}"
    );
    assert!(
        log.contains(&format!("--version {}", tip.as_str().unwrap())),
        "{log}"
    );
    assert!(!log.contains("--clear"), "{log}");
    assert_eq!(state(&lab)["hits"][0]["other_commit"], main);
}

#[test]
fn overlapping_cold_checks_share_valid_caches_and_merge_history_once() {
    let lab = Lab::new("cold-caches");
    let repo = lab.repo();
    lab.write(
        &repo,
        "Cargo.toml",
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n",
    );
    lab.git(&repo, &["add", "Cargo.toml"]);
    lab.git(&repo, &["commit", "-qm", "manifest"]);
    lab.aigit(&repo, &["status"]);
    publish_conflict(&lab);
    lab.config("aigit-crosscheck.tell", "false");
    wrap_git(&lab);
    let mut failed = start(&lab, "check", "failed", "tree pkg");
    let mut first = start(&lab, "check", "first", "tree pkg");
    let mut second = start(&lab, "check", "second", "tree pkg");
    for stage in ["tree", "pkg"] {
        let a = format!("first.{stage}");
        let b = format!("second.{stage}");
        let c = format!("failed.{stage}");
        wait_at(&lab, &mut first, &a);
        wait_at(&lab, &mut second, &b);
        wait_at(&lab, &mut failed, &c);
        assert!(!busy(&lab));
        release(&lab, &a);
        release(&lab, &b);
        if stage == "tree" {
            release(&lab, &c);
        }
    }
    let a = finish(first);
    let b = finish(second);
    assert_eq!(a["active"], 1, "{a}");
    assert_eq!(b["active"], 1, "{b}");
    assert_eq!(a["new"].as_u64().unwrap() + b["new"].as_u64().unwrap(), 1);
    // 第三方在已查到缓存缺失后才读失败，不能覆盖两个成功者写好的清单。
    release(&lab, "failed.pkg");
    assert_eq!(finish(failed)["new"], 0);
    assert!(lab.root.join("failed.cat-file").exists());
    let tree = lab.git(&repo, &["rev-parse", "refs/aigit/main^{tree}"]);
    let graph = aigit_graph::cache::read_snapshot(
        &lab.data_dir().join("graph"),
        &tree,
        aigit_graph::PARSER_VERSION,
    )
    .expect("完整的主干图快照");
    let pkg: Value =
        serde_json::from_slice(&fs::read(lab.data_dir().join("crosscheck/pkgmap.json")).unwrap())
            .unwrap();
    assert_eq!(
        pkg["manifests"],
        json!([["Cargo.toml", graph["Cargo.toml"].blob]])
    );
    assert_eq!(pkg["cargo_pkgs"][""]["pkg_name"], "demo");
    let hot = finish(start(&lab, "check", "hot", ""));
    assert_eq!(hot["active"], 1);
    let log = fs::read_to_string(lab.root.join("hot.log")).unwrap();
    assert!(!log.lines().any(|s| matches!(s, "tree" | "pkg")), "{log}");
    assert_eq!(lab.active().len(), 1);
}

#[test]
fn rule_aba_uses_only_the_sampled_pattern() {
    let lab = Lab::new("rule-aba");
    let w = lab.connect("caller");
    lab.write(
        &w,
        "errors.txt",
        "E100 not found\nE200 denied\nE100 duplicate\n",
    );
    lab.publish(&w);
    lab.settle();
    lab.install_mock_agent();
    lab.config("aigit-crosscheck.unique.codes.paths", "errors.txt");
    let key = "aigit-crosscheck.unique.codes.pattern";
    lab.config(key, "^E999");
    wrap_git(&lab);
    let mut child = start(&lab, "check", "aba", "diff rule");
    wait_at(&lab, &mut child, "aba.diff");
    lab.config(key, "^E100");
    release(&lab, "aba.diff");
    wait_at(&lab, &mut child, "aba.rule");
    lab.config(key, "^E999");
    release(&lab, "aba.rule");
    assert_eq!(finish(child)["active"], 0);
    assert_eq!(lab.agent_log(), "");

    // 配置确实换了则必须重算。中间值 B 本身能命中，不会因样本无效而空过。
    let mut next = start(&lab, "check", "swap", "diff");
    wait_at(&lab, &mut next, "swap.diff");
    lab.config(key, "^E100");
    release(&lab, "swap.diff");
    assert_eq!(finish(next)["active"], 1);
    assert_eq!(lab.active()[0]["key"], "E100");
    assert_eq!(lab.agent_log().matches("--todo").count(), 1);
}

#[test]
fn uninstall_overtakes_analysis_and_late_event_cannot_send() {
    let (lab, _, _) = conflict("uninstall-diff");
    lab.crosscheck(&["install"]);
    lab.settle();
    lab.check();
    wrap_git(&lab);
    let mut event = start(&lab, "on-event", "event", "diff");
    wait_at(&lab, &mut event, "event.diff");
    assert!(!busy(&lab));
    assert_eq!(
        finish(start(&lab, "uninstall", "remove", ""))["installed"],
        false
    );
    let cleared = lab.agent_log();
    assert!(cleared.contains("--clear"), "{cleared}");
    release(&lab, "event.diff");
    finish(event);
    assert_eq!(lab.agent_log(), cleared);
    assert_eq!(state(&lab)["told_keys"], json!({}));
    assert_eq!(state(&lab)["held"], json!([]));
}

#[test]
fn uninstall_invalidates_an_uninstalled_manual_check_already_analyzing() {
    let (lab, _, _) = conflict("uninstall-manual-check");
    lab.install_mock_agent();
    lab.check();
    assert!(lab.agent_log().contains("--text"));
    wrap_git(&lab);

    let mut check = start(&lab, "check", "manual", "diff");
    wait_at(&lab, &mut check, "manual.diff");
    assert!(!busy(&lab));
    let removal = finish(start(&lab, "uninstall", "remove", ""));
    assert_eq!(removal["installed"], false);
    let after_uninstall = lab.agent_log();
    assert!(after_uninstall.contains("--clear"), "{after_uninstall}");

    release(&lab, "manual.diff");
    let report = finish_error(check);
    assert_eq!(report["error"], "changed", "{report}");
    assert_eq!(lab.agent_log(), after_uninstall);
    assert_eq!(state(&lab)["told_keys"], json!({}));
    assert_eq!(
        fs::read_to_string(lab.data_dir().join("crosscheck/check.generation")).unwrap(),
        "1"
    );
}

fn block_tell(lab: &Lab) {
    lab.write_exec(
        lab.bin_dir.join("aigit-agent"),
        r#"#!/bin/sh
cat >/dev/null
echo "$*" >> "$HOME/agent.log"
if test "$BLOCK_AT" = tell; then
    touch "$HOME/sender.ready"
    while test -d "$HOME" && ! test -e "$HOME/sender.go"; do sleep 0.01; done
    touch "$HOME/replied"
fi
echo '{"ok":true}'
"#,
    );
}

#[test]
fn slow_tell_allows_analysis_but_serializes_uninstall_through_receipt() {
    let (lab, _, user) = conflict("slow-tell");
    lab.crosscheck(&["install"]);
    lab.settle();
    wrap_git(&lab);
    block_tell(&lab);
    let mut sender = start(&lab, "check", "sender", "tell");
    wait_at(&lab, &mut sender, "sender");
    assert!(!busy(&lab), "外部 tell 期间必须释放 check.lock");
    assert!(dir_busy(&lab, &user), "外部 tell 期间必须持有目录投递锁");
    let mut event = start(&lab, "on-event", "next", "diff");
    wait_at(&lab, &mut event, "next.diff");
    let mut removal = start(&lab, "uninstall", "remove", "");
    wait_for(
        "uninstall 已推进卸载代数并释放 check.lock 等目录锁",
        || {
            fs::read_to_string(lab.data_dir().join("crosscheck/check.generation"))
                .is_ok_and(|g| g.trim() == "1")
                && !busy(&lab)
        },
    );
    assert!(
        removal.try_wait().unwrap().is_none(),
        "uninstall 必须等在途同目录 tell 结束再执行 --clear"
    );
    assert!(
        !lab.agent_log().contains("--clear"),
        "在途 tell 未结束前不得提前发出 --clear"
    );
    release(&lab, "sender");
    assert_eq!(finish(sender)["active"], 1);
    assert_eq!(finish(removal)["installed"], false);
    release(&lab, "next.diff");
    finish(event);
    let log = lab.agent_log();
    assert!(
        log.rfind("--clear").unwrap() > log.rfind("--text").unwrap(),
        "{log}"
    );
    assert_eq!(state(&lab)["told_keys"], json!({}));
    assert_eq!(state(&lab)["held"], json!([]));
}

#[test]
fn interrupted_tell_leaves_a_key_for_the_next_clear() {
    let (lab, _, user) = conflict("interrupted-tell");
    block_tell(&lab);
    let mut child = start(&lab, "check", "sender", "tell");
    wait_at(&lab, &mut child, "sender");
    let user_key = user.canonicalize().unwrap();
    assert_eq!(
        state(&lab)["told_keys"][user_key.to_str().unwrap()],
        json!(["aigit-crosscheck:note:src/use.rs"])
    );
    child.kill().unwrap();
    assert!(!child.wait().unwrap().success());
    release(&lab, "sender");
    wait_for("agent 收到请求", || lab.root.join("replied").exists());
    lab.config("aigit-crosscheck.tell", "false");
    lab.check();
    lab.check();
    let log = lab.agent_log();
    assert_eq!(log.matches("--clear").count(), 1, "{log}");
    assert_eq!(state(&lab)["told_keys"], json!({}));
}

#[test]
fn tell_callback_can_read_but_cannot_wait_on_its_own_writer() {
    let (lab, _, user) = conflict("nested-tell");
    lab.crosscheck(&["install"]);
    lab.settle();
    lab.write_exec(
        lab.bin_dir.join("aigit-agent"),
        r#"#!/bin/sh
cat >/dev/null
"$AIGIT_EXE" --json crosscheck status > "$HOME/status.json" || exit 1
if "$AIGIT_EXE" --json crosscheck check > "$HOME/nested-check.json"; then exit 1; fi
if "$AIGIT_EXE" --json crosscheck uninstall > "$HOME/nested-uninstall.json"; then exit 1; fi
echo '{"ok":true}'
"#,
    );
    let report = finish(start(&lab, "check", "outer", ""));
    assert_eq!(report["active"], 1);
    let read = |name| -> Value {
        serde_json::from_slice(&fs::read(lab.root.join(name)).unwrap()).unwrap()
    };
    assert_eq!(read("status.json")["summary"]["active"], 1);
    let user_key = user.canonicalize().unwrap();
    let lock_key = dir_lock_key(user_key.to_str().unwrap());
    for name in ["nested-check.json", "nested-uninstall.json"] {
        let nested = read(name);
        assert_eq!(nested["error"], "nested", "{name}: {nested}");
        let msg = nested["message"].as_str().unwrap();
        assert!(
            msg.contains("tell-locks") && msg.contains(&lock_key),
            "{name}: {msg}"
        );
    }
    assert_eq!(lab.status()["installed"], true);
    assert_eq!(state(&lab)["held"], json!([]));
    assert_eq!(
        state(&lab)["told_keys"][user_key.to_str().unwrap()],
        json!(["aigit-crosscheck:note:src/use.rs"])
    );
}
