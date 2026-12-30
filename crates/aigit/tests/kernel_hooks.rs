//! Pre-land hooks: voided answers when main moves, allow/deny/crash/timeout,
//! pending/retry, output flood, cancellation while asking, and nested `land`
//! (docs/core/acceptance/README.md #5, #6, #20, #62, #65, #87; docs/core/merge.md,
//! docs/core/plugins.md).

use crate::common::{self, Lab, MAIN, queued, strings};
use serde_json::Value;
use std::time::{Duration, Instant};

// 5. hook 回答之后主干变了，这次回答不能用。
#[test]
fn hook_answer_is_void_when_main_moved() {
    let lab = Lab::new("moved");
    // The first time it is asked, the hook moves main itself, then allows.
    lab.hook(
        r#"cat > /dev/null
if [ ! -f "$AIGIT_DIR/moved" ]; then
  : > "$AIGIT_DIR/moved"
  main=$(git rev-parse refs/aigit/main)
  export GIT_INDEX_FILE="$AIGIT_DIR/hook-index"
  git read-tree "$main"
  blob=$(echo outside | git hash-object -w --stdin)
  git update-index --add --cacheinfo 100644,"$blob",outside.txt
  commit=$(echo "outside commit" | git commit-tree "$(git write-tree)" -p "$main")
  git update-ref refs/aigit/main "$commit" "$main"
  git pack-refs --all --prune
fi
exit 0"#,
    );
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "two");
    let r = lab.ok(&w, &["land"]);
    assert_eq!(r["entry"]["state"], "landed");
    assert_eq!(
        r["entry"]["attempts"], 2,
        "the candidate was built again on the new main"
    );
    // The refs were packed away meanwhile: main is still read where it is,
    // and no candidate is left behind.
    let refs = lab.git(&lab.repo(), &["for-each-ref", "refs/aigit/cand"]);
    assert_eq!(refs, "");

    let log = lab.git(&lab.repo(), &["log", "--format=%s", MAIN]);
    assert_eq!(
        log.lines().collect::<Vec<_>>(),
        ["w1", "outside commit", "init"]
    );
    assert_eq!(lab.on_main("outside.txt"), "outside");
    assert_eq!(lab.main_line("f.txt", 2), "two");
    let change = r["entry"]["change"].as_str().unwrap();
    assert_eq!(lab.count("candidate", Some(change)), 2);
    assert_eq!(lab.count("landed", Some(change)), 1);
    assert_eq!(lab.read(&w, "outside.txt"), "outside\n");
}

// 6. hook 不放行就不落地；没有 hook 不拦。
#[test]
fn hook_decides() {
    let lab = Lab::new("hook");
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "two");
    let start = lab.main();

    lab.hook("cat > /dev/null; echo '缺测试' >&2; exit 1");
    let denied = lab.run(&w, &["land", "--label", "agent=codex"], &[], None);
    assert_eq!(denied.code, 1);
    assert_eq!(denied.json["error"], "rejected");
    assert_eq!(denied.json["data"]["entry"]["reason"], "hook");
    assert!(
        denied.json["data"]["entry"]["detail"]["message"]
            .as_str()
            .unwrap()
            .contains("缺测试")
    );
    assert_eq!(lab.main(), start);
    lab.settle();

    // What the hook is told.
    lab.hook(r#"cat > "$AIGIT_DIR/seen.json"; exit 0"#);
    let r = lab.ok(&w, &["land"]);
    assert_eq!(r["entry"]["state"], "landed");
    lab.settle();
    let seen: Value =
        serde_json::from_str(&std::fs::read_to_string(lab.data().join("seen.json")).unwrap())
            .unwrap();
    assert_eq!(seen["stage"], "land");
    assert_eq!(seen["change"]["id"], r["entry"]["change"]);
    assert_eq!(seen["change"]["name"], "tester");
    assert_eq!(seen["change"]["labels"]["agent"], "codex");
    assert_eq!(seen["version"], r["entry"]["version"]);
    assert_eq!(seen["main"], start);
    assert_eq!(seen["candidate"], lab.main());
    assert_eq!(strings(&seen["paths"]), ["f.txt"]);

    // No hook: nothing in the way.
    std::fs::remove_file(lab.data().join("hooks").join("pre-land")).unwrap();
    lab.set_line(&w, "f.txt", 3, "three");
    assert_eq!(lab.ok(&w, &["land"])["entry"]["state"], "landed");
    assert_eq!(lab.main_line("f.txt", 3), "three");
}

// 6. hook 自己坏了（崩溃、命令找不到、超时）不算不放行：照样落地，警报写明是谁、为什么。
#[test]
fn a_broken_hook_does_not_stop_landings() {
    let lab = Lab::new("broken-hook");
    let w = lab.connect("w1");
    lab.git(&lab.repo(), &["config", "aigit.hookTimeout", "1"]);
    for (line, body, kind) in [
        (2, "cat > /dev/null; kill -9 $$", "crash"),
        (3, "cat > /dev/null; no-such-command-here", "crash"),
        (4, "cat > /dev/null; sleep 30", "timeout"),
    ] {
        lab.hook(body);
        lab.set_line(&w, "f.txt", line, kind);
        let began = Instant::now();
        let text = lab.text(&w, &["land"]);
        assert!(text.contains("这次没检查就放行"), "{text}");
        assert!(began.elapsed() < Duration::from_secs(15));
        assert_eq!(lab.main_line("f.txt", line), kind);
        let alarms = lab.ok(&lab.repo(), &["queue", "ls"])["alarms"].clone();
        assert_eq!(alarms[0]["kind"], kind, "{alarms}");
        assert_eq!(alarms[0]["passed"], true, "{alarms}");
        lab.settle();
    }
    lab.hook("cat > /dev/null; exit 0");
    lab.set_line(&w, "f.txt", 5, "ok");
    assert!(!lab.text(&w, &["land"]).contains("没检查就放行"));
    assert_eq!(
        lab.ok(&lab.repo(), &["queue", "ls"])["alarms"],
        serde_json::json!([])
    );
}

// hook 说“还要等”：这个请求停在一边，不挡后面的；重问后放行。
#[test]
fn hook_can_say_wait() {
    let lab = Lab::new("pending");
    lab.hook(
        r#"input=$(cat)
case "$input" in
  *f.txt*) [ -f "$AIGIT_DIR/approved" ] || { echo '{"decision":"pending","reason":"等负责人批"}'; exit 0; } ;;
esac
exit 0"#,
    );
    let w1 = lab.connect("w1");
    let w2 = lab.connect("w2");
    lab.set_line(&w1, "f.txt", 2, "two");
    lab.write(&w2, "g.txt", "g2\n");

    let held = lab.run(&w1, &["land"], &[], None);
    assert_eq!(held.code, 2, "{} {}", held.out, held.err);
    assert_eq!(held.json["entry"]["state"], "waiting");
    assert_eq!(held.json["entry"]["detail"]["message"], "等负责人批");
    let id = held.json["entry"]["entry"].as_i64().unwrap();

    assert_eq!(
        lab.ok(&w2, &["land"])["entry"]["state"],
        "landed",
        "a waiting request does not block others"
    );
    assert_eq!(lab.on_main("g.txt"), "g2");
    assert_eq!(lab.main_line("f.txt", 2), "2");
    lab.settle();

    std::fs::write(lab.data().join("approved"), "").unwrap();
    lab.ok(&lab.repo(), &["queue", "retry", &id.to_string()]);
    lab.wait_until("the retried request to land", || {
        lab.entry(id)["state"] == "landed"
    });
    lab.settle();
    assert_eq!(lab.main_line("f.txt", 2), "two");
    assert_eq!(lab.on_main("g.txt"), "g2");
    // Nothing of the wait is left on the landed request (`queue/state.rs`).
    let landed = lab.entry(id);
    assert_eq!(landed["reason"], "", "{landed}");
    assert!(landed["detail"].is_null(), "{landed}");
    assert!(landed["candidate"].is_string(), "{landed}");
    // Runner's `catch_up` brought main into `w1` and closed the landed change.
    let change = landed["change"].as_str().unwrap();
    let shown = lab.ok(&lab.repo(), &["show", change]);
    assert_eq!(shown["change"]["state"], "closed", "{shown}");
    assert_eq!(shown["change"]["close_reason"], "landed", "{shown}");
    let after = lab.ok(&w1, &["sync"]);
    assert!(after["status"].is_null(), "{after}");
}

// 87. hook 还在跑的时候请求被取消了：没人要它的回答了，把它停下，不等它跑完。
#[test]
fn a_hook_whose_answer_is_no_longer_wanted_is_stopped() {
    let lab = Lab::new("cancel-asking");
    lab.hook("cat > /dev/null; : > \"$AIGIT_DIR/started\"; sleep 30");
    let (_w, change, entry) = queued(&lab, "w1", 2, "two");
    let id = entry["entry"].as_i64().unwrap();
    let began = Instant::now();
    std::thread::scope(|s| {
        let running = s.spawn(|| lab.run(&lab.repo(), &["queue", "run"], &[], None));
        lab.wait_until("the hook to be asked", || {
            lab.data().join("started").exists() || running.is_finished()
        });
        let canceled = lab.ok(&lab.repo(), &["queue", "cancel", &id.to_string()]);
        assert_eq!(canceled["state"], "canceled", "{canceled}");
        let r = running.join().unwrap();
        assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    });
    let took = began.elapsed();
    assert!(took < Duration::from_secs(15), "{took:?}");
    assert_eq!(lab.entry(id)["state"], "canceled");
    assert_eq!(lab.commits_on_main(), 1);
    assert_eq!(lab.count("canceled", Some(&change)), 1);
}

// hook 的输出没完没了：到上限就停掉它，按它坏了算，照样落地，不留文件。
#[test]
fn a_hook_that_floods_is_stopped() {
    let lab = Lab::new("flood");
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "two");
    // The hook stops by itself after 64 MB and then says no. If nothing stops
    // it earlier this test fails, but it can never fill a disk.
    lab.hook("cat > /dev/null; yes aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa | head -c 67108864; exit 1");
    let began = Instant::now();
    let r = lab.run(&w, &["land"], &[], None);
    let entry = &r.json["entry"];
    assert_eq!(entry["state"], "landed", "{}", r.out);
    assert_eq!(entry["checks"][0]["infra"], "flood", "{entry}");
    assert!(began.elapsed() < Duration::from_secs(30));
    let left: Vec<String> = std::fs::read_dir(lab.data())
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("hook-"))
        .collect();
    assert!(left.is_empty(), "{left:?}");
    assert_eq!(lab.commits_on_main(), 2);
}

// pre-land hook 里运行等落地的 aigit land：它等的是正在等这个 hook 的队列，等不到。直接拒绝，不等到 hook 超时。
// 加 --no-wait 的可以：请求排在后面，这一个落完再处理。
#[test]
fn land_run_by_the_pre_land_hook_does_not_wait_for_the_queue() {
    let lab = Lab::new("hook-land");
    // Were it to wait after all, the hook is stopped after this long.
    lab.git(&lab.repo(), &["config", "aigit.hookTimeout", "20"]);
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    lab.write(&w2, "other.txt", "other\n");
    let said = lab.root.join("said.txt");
    let aigit = common::aigit_bin();
    let (dir, said_in) = (w2.display(), said.display());
    lab.hook(&format!(
        "cat > /dev/null\n'{aigit}' -C '{dir}' --json land > '{said_in}' 2>&1\n'{aigit}' -C '{dir}' --json land --no-wait >> '{said_in}' 2>&1\nexit 0"
    ));
    lab.set_line(&w1, "f.txt", 2, "two");
    let started = Instant::now();
    let r = lab.ok(&w1, &["land"]);
    assert_eq!(r["entry"]["state"], "landed", "{r}");
    assert!(started.elapsed() < Duration::from_secs(15), "nobody waited");
    lab.settle();
    let said = std::fs::read_to_string(&said).unwrap();
    assert!(said.contains("\"error\":\"nested\""), "{said}");
    assert_eq!(lab.read(&lab.repo(), "other.txt"), "other\n", "{said}");
}

// pre-land hook 输出带非 UTF-8 字节的 deny / pending JSON（退出码 0）或非零 stderr 时，
// 绝不因读成空串而 fail-open 放行，stderr 诊断文本也保留。
#[test]
fn non_utf8_pre_land_output_never_fails_open() {
    let lab = Lab::new("hook-nonutf8");
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "two");
    let start = lab.main();

    // Exit 0 with deny JSON containing invalid UTF-8 byte 0xff in reason.
    lab.hook(r#"cat > /dev/null; printf '{"decision":"deny","reason":"bad \377 deny"}\n'; exit 0"#);
    let denied = lab.run(&w, &["land"], &[], None);
    assert_eq!(denied.code, 1, "{}", denied.out);
    assert_eq!(denied.json["error"], "rejected", "{}", denied.out);
    assert!(
        denied.json["data"]["entry"]["detail"]["message"]
            .as_str()
            .unwrap()
            .contains("bad "),
        "{}",
        denied.out
    );
    assert_eq!(lab.main(), start);
    lab.settle();

    // Exit 0 with pending JSON containing invalid UTF-8 byte 0xfe in reason.
    lab.hook(
        r#"cat > /dev/null; printf '{"decision":"pending","reason":"wait \376 review"}\n'; exit 0"#,
    );
    let held = lab.run(&w, &["land"], &[], None);
    assert_eq!(held.code, 2, "{}", held.out);
    assert_eq!(held.json["entry"]["state"], "waiting", "{}", held.out);
    assert!(
        held.json["entry"]["detail"]["message"]
            .as_str()
            .unwrap()
            .contains("review"),
        "{}",
        held.out
    );
    assert_eq!(lab.main(), start);
    lab.settle();

    // Non-zero exit with non-UTF-8 stderr preserves diagnostic text.
    let id = held.json["entry"]["entry"].as_i64().unwrap();
    lab.ok(&lab.repo(), &["queue", "cancel", &id.to_string()]);
    lab.hook(r#"cat > /dev/null; printf 'compile \377 failed\n' >&2; exit 1"#);
    let failed = lab.run(&w, &["land"], &[], None);
    assert_eq!(failed.code, 1, "{}", failed.out);
    assert!(
        failed.json["data"]["entry"]["detail"]["message"]
            .as_str()
            .unwrap()
            .contains("failed"),
        "{}",
        failed.out
    );
    assert_eq!(lab.main(), start);
}

// 崩溃恢复或取消活跃条目时，残留的 refs/aigit/cand/<id> 被清理干净。
#[test]
fn orphaned_candidate_refs_are_cleaned_on_crash_recovery_and_cancel() {
    // Case 1: enqueue crashes right after creating candidate ref, then entry is canceled.
    let lab = Lab::new("cand-cancel");
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "two");
    let died = lab.run(
        &w,
        &["land", "--no-wait"],
        &[
            ("AIGIT_FAILPOINT", "after_candidate"),
            ("AIGIT_NO_RUNNER", "1"),
        ],
        None,
    );
    assert_eq!(died.code, 86);
    let id = 1i64;
    let cand_ref = format!("refs/aigit/cand/{id}");
    assert!(
        !lab.git(&lab.repo(), &["for-each-ref", &cand_ref])
            .is_empty()
    );

    let canceled = lab.ok(&lab.repo(), &["queue", "cancel", &id.to_string()]);
    assert_eq!(canceled["state"], "canceled", "{canceled}");
    assert_eq!(
        lab.git(&lab.repo(), &["for-each-ref", &cand_ref]),
        "",
        "cancel cleaned orphaned candidate ref"
    );

    // Case 2: enqueue crashes after creating candidate ref, then deny hook runs and clears it.
    let lab2 = Lab::new("cand-recover");
    let w2 = lab2.connect("w1");
    lab2.set_line(&w2, "f.txt", 2, "two");
    let died2 = lab2.run(
        &w2,
        &["land", "--no-wait"],
        &[
            ("AIGIT_FAILPOINT", "after_candidate"),
            ("AIGIT_NO_RUNNER", "1"),
        ],
        None,
    );
    assert_eq!(died2.code, 86);
    let cand_ref2 = "refs/aigit/cand/1";
    assert!(
        !lab2
            .git(&lab2.repo(), &["for-each-ref", cand_ref2])
            .is_empty()
    );

    // Deny on recovery so the entry ends rejected and cleans its candidate ref.
    lab2.hook("cat > /dev/null; exit 1");
    lab2.ok(&lab2.repo(), &["queue", "run"]);
    assert_eq!(
        lab2.git(&lab2.repo(), &["for-each-ref", "refs/aigit/cand"]),
        ""
    );
}

// pre-land 的 JSON 回答里 decision 不是 allow、deny、pending，或者答 pending 却退出非 0：
// 它没有说清楚，按它坏了算，照样落地并说明。
#[test]
fn a_decision_that_is_not_one_of_the_three_counts_as_a_broken_hook() {
    for (tag, script, word) in [
        (
            "unknown",
            r#"cat > /dev/null; echo '{"decision":"approve","reason":"好"}'; exit 0"#,
            "approve",
        ),
        (
            "not-text",
            r#"cat > /dev/null; echo '{"decision":true}'; exit 0"#,
            "decision",
        ),
        (
            "pending-failed",
            r#"cat > /dev/null; echo '{"decision":"pending","reason":"等"}'; echo 坏了 >&2; exit 3"#,
            "坏了",
        ),
    ] {
        let lab = Lab::new(&format!("decision-{tag}"));
        lab.hook(script);
        let (_w, _change, entry) = queued(&lab, "w1", 2, "two");
        let id = entry["entry"].as_i64().unwrap();
        lab.ok(&lab.repo(), &["queue", "run"]);
        let e = lab.entry(id);
        assert_eq!(e["state"], "landed", "{tag}: {e}");
        let check = &e["checks"][0];
        assert_eq!(check["infra"], "bad_answer", "{tag}: {e}");
        let said = check["message"].as_str().unwrap_or("");
        assert!(said.contains(word), "{tag}: {e}");
    }
}

// 86. 马上就答的程序不用等满一步（20 毫秒）：连续问多次，不会每次干等满一步。
#[test]
fn a_program_that_answers_at_once_is_not_waited_for_a_whole_step() {
    let lab = Lab::new("fast-hook");
    lab.hook("cat > /dev/null; exit 0");
    let w = lab.connect("w1");
    let began = Instant::now();
    for i in 1..=5 {
        lab.set_line(&w, "f.txt", 2, &format!("v{i}"));
        let r = lab.ok(&w, &["land"]);
        assert_eq!(r["entry"]["state"], "landed", "{r}");
    }
    assert!(
        began.elapsed() < Duration::from_secs(15),
        "fast hooks took {:?}",
        began.elapsed()
    );
}

#[test]
fn queue_run_reports_running_when_entry_lock_is_held_and_queue_has_no_askable_work() {
    let lab = Lab::new("runner-entry-busy");
    let locks_dir = lab.data().join("runner-locks");
    std::fs::create_dir_all(&locks_dir).unwrap();
    let held_path = locks_dir.join("99.lock");
    let held = std::fs::File::create(&held_path).unwrap();
    held.lock().unwrap();

    let busy = lab.quiet(&lab.repo(), &["queue", "run"]);
    assert_eq!(busy["running"], true, "{busy}");
    assert_eq!(busy["processed"], 0, "{busy}");
    assert!(held_path.exists());

    let _ = held.unlock();
    drop(held);
    let idle = lab.quiet(&lab.repo(), &["queue", "run"]);
    assert_eq!(idle["running"], false, "{idle}");
    assert_eq!(idle["processed"], 0, "{idle}");
    assert!(!held_path.exists(), "released entry lock should be swept");
}
