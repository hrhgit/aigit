mod common;
#[path = "runner_wakeup/slow_follow_events.rs"]
mod slow_follow_events;

use common::{Lab, write_exec};
use serde_json::{Value, json};
use std::fs;
use std::path::Path;

fn head(lab: &Lab, dir: &Path) -> String {
    lab.git(dir, &["rev-parse", "HEAD"])
}

fn lock_free(lab: &Lab, name: &str) -> bool {
    let path = lab.data().join(name);
    let Ok(file) = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)
    else {
        return false;
    };
    file.try_lock().is_ok()
}

fn runner_lock_free(lab: &Lab) -> bool {
    lock_free(lab, "runner.lock")
}

fn run_enqueue_wakeup_rounds(tag: &str, rounds: usize) {
    let lab = Lab::new(tag);
    let repo = lab.repo();
    lab.hook("exit 0");
    let w1 = lab.connect("w1");
    let w2 = lab.connect("w2");

    for i in 0..rounds {
        lab.write(&w1, "a.txt", &format!("a-{i}\n"));
        let e1 = lab.quiet(&w1, &["land", "--no-wait"])["entry"]["entry"]
            .as_i64()
            .unwrap();
        lab.write(&w2, "b.txt", &format!("b-{i}\n"));
        // Publish w2 ahead of time so the concurrent `land --no-wait` finishes
        // right next to the runner dropping `runner.lock`.
        lab.quiet(&w2, &["publish"]);

        let e2 = std::thread::scope(|s| {
            let runner = s.spawn(|| lab.ok(&repo, &["queue", "run"]));
            // Sweep thread scheduling jitter across the runner's lock-release window.
            for _ in 0..(i % 5) {
                std::thread::yield_now();
            }
            let r2 = lab.ok(&w2, &["land", "--no-wait"]);
            let _ = runner.join().unwrap();
            r2["entry"]["entry"].as_i64().unwrap()
        });

        // Do NOT call `lab.settle()` (which would start a fresh runner); wait
        // only for whatever runner is already active or was kicked to finish.
        lab.wait_until(&format!("{tag} round {i} queue wakeup settled"), || {
            runner_lock_free(&lab)
                && lab.entry(e1)["state"] == "landed"
                && lab.entry(e2)["state"] == "landed"
                && lab.branch_main() == lab.main()
                && head(&lab, &w1) == lab.main()
                && head(&lab, &w2) == lab.main()
        });
        assert!(
            !lab.data().join("runner.kick").exists(),
            "runner.kick must not exist"
        );
        lab.wait_idle();
    }
}

fn run_unlock_wakeup_rounds(tag: &str, rounds: usize) {
    let lab = Lab::new(tag);
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    let w2 = lab.connect("w2");
    let w2_gitdir = std::path::PathBuf::from(
        lab.git(&w2, &["rev-parse", "--path-format=absolute", "--git-dir"]),
    );
    let lock_path = w2_gitdir.join("aigit-work.lock");

    for i in 0..rounds {
        let held = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&lock_path)
            .unwrap();
        held.lock().unwrap();

        lab.write(&w1, "a.txt", &format!("unlock-{i}\n"));
        lab.quiet(&w1, &["land", "--no-wait"]);
        let target = lab.main();

        std::thread::scope(|s| {
            let runner = s.spawn(|| lab.ok(&repo, &["queue", "run"]));
            for _ in 0..(i % 4) {
                std::thread::yield_now();
            }
            drop(held);
            lab.ok(&w2, &["status"]);
            let _ = runner.join().unwrap();
        });

        lab.wait_until(
            &format!("{tag} round {i} busy-unlock wakeup settled"),
            || {
                runner_lock_free(&lab)
                    && lab.main() == target
                    && lab.branch_main() == target
                    && head(&lab, &w1) == target
                    && head(&lab, &w2) == target
            },
        );
        assert!(
            !lab.data().join("runner.kick").exists(),
            "runner.kick must not exist"
        );
        lab.wait_idle();
    }
}

// 200 次交错并发压测（100 次入队交错 + 100 次释放工作目录锁交错）：
// 命令退出和后台 `queue run` 退出反复撞在一起；删掉 `runner.kick`、只靠放锁后
// 照真实状态复查，一次都不丢唤醒，也不留孤儿 `runner.kick` 文件。
#[test]
fn concurrent_command_and_runner_exit_200_rounds_no_lost_wakeup() {
    std::thread::scope(|s| {
        let a = s.spawn(|| run_enqueue_wakeup_rounds("wakeup-enq-1", 50));
        let b = s.spawn(|| run_enqueue_wakeup_rounds("wakeup-enq-2", 50));
        let c = s.spawn(|| run_unlock_wakeup_rounds("wakeup-unl-1", 50));
        let d = s.spawn(|| run_unlock_wakeup_rounds("wakeup-unl-2", 50));
        a.join().unwrap();
        b.join().unwrap();
        c.join().unwrap();
        d.join().unwrap();
    });
}

// A.3-6: `spread_seen` 已等于当前主干时，接入一个落后于主干的已有工作目录，
// `connect` 会清掉 `spread_seen`，下一次后台处理自动把它带到主干。
#[test]
fn connect_existing_behind_main_clears_spread_seen_and_catches_up() {
    let lab = Lab::new("connect-clears-spread");
    let repo = lab.repo();
    let w1 = lab.connect("w1");

    // Create a plain git worktree at initial m0 BEFORE main advances.
    let m0 = lab.main();
    let w2 = lab.root.join("w2");
    lab.git(
        &repo,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "aigit/w2",
            w2.to_str().unwrap(),
            &m0,
        ],
    );

    // Advance main and settle so `spread_seen == m1`.
    lab.write(&w1, "ahead.txt", "ahead\n");
    lab.ok(&w1, &["land"]);
    lab.settle();
    let m1 = lab.main();
    assert_ne!(m0, m1);
    assert_eq!(head(&lab, &w2), m0);

    // Enlist the outdated worktree; main does NOT move again.
    lab.ok(&repo, &["connect", w2.to_str().unwrap()]);
    lab.wait_until("newly connected workdir catches up to main", || {
        head(&lab, &w2) == m1
    });
    assert_eq!(lab.read(&w2, "ahead.txt"), "ahead\n");
}

// A.2-4: `plugin run` 在 `prepare()` 前先核对旧版/升级排他 `event.lock` 以及全部已登记订阅者锁；
// 全忙时直接退出，不做 `prepare()`（不对齐 `main` 分支，也不关已消失目录的改动）；
// 但只要有空闲订阅者，就正常执行并向空闲订阅者投递。
#[test]
fn plugin_run_takes_lock_before_prepare() {
    let lab = Lab::new("plugin-run-lock-first");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    let w2 = lab.connect("w2");
    lab.write(&w2, "gone.txt", "gone\n");
    lab.quiet(&w2, &["publish"]);
    let gone_change = lab.change(&w2);

    // Advance refs/aigit/main via raw enqueue (with runner suppressed) without aligning branch main.
    lab.write(&w1, "m.txt", "m\n");
    let pub1 = lab.quiet(&w1, &["publish"]);
    let ver1 = pub1["published"].as_str().unwrap().to_string();
    let c1 = lab.change(&w1);
    fs::remove_dir_all(&w2).unwrap();
    let enq = lab.request(json!({"op": "enqueue", "change": c1, "version": ver1}));
    assert_eq!(enq.code, 0, "{}", enq.out);
    let m_after = lab.main();
    let b_before = lab.branch_main();
    assert_ne!(m_after, b_before);

    // 1. Exclusive `event.lock` held (pre-upgrade `plugin run` / `init --upgrade`):
    //    exits before `prepare()`.
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(lab.data().join("event.lock"))
        .unwrap();
    lock.lock().unwrap();

    let run = lab.quiet(&repo, &["plugin", "run"]);
    assert_eq!(run["running"], true, "{run}");
    assert_eq!(run["told"], json!({}), "{run}");
    assert_eq!(
        lab.branch_main(),
        b_before,
        "plugin run aligned main while exclusive event.lock was held"
    );
    let ch = lab.request(json!({"op": "changes", "ids": [gone_change]}));
    assert_eq!(ch.code, 0, "{}", ch.out);
    assert_eq!(ch.json["changes"][0]["state"], "open", "{}", ch.out);
    drop(lock);

    // 2. All configured subscribers busy (only `watch` registered, its per-subscriber lock held):
    //    also exits before `prepare()` without aligning `main` or closing gone changes.
    lab.plugin("watch", "cat >/dev/null");
    lab.quiet(&repo, &["plugin", "add", "watch", "--on-event"]);
    let locks_dir = lab.data().join("event-locks");
    fs::create_dir_all(&locks_dir).unwrap();
    let sub_lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(locks_dir.join("p-watch-7761746368.event.lock"))
        .unwrap();
    sub_lock.lock().unwrap();

    let run_sub = lab.quiet(&repo, &["plugin", "run"]);
    assert_eq!(run_sub["running"], true, "{run_sub}");
    assert_eq!(run_sub["told"], json!({}), "{run_sub}");
    assert_eq!(
        lab.branch_main(),
        b_before,
        "plugin run aligned main while all subscriber locks were held"
    );
    let ch2 = lab.request(json!({"op": "changes", "ids": [gone_change]}));
    assert_eq!(ch2.json["changes"][0]["state"], "open", "{}", ch2.out);

    // 3. Adding an idle peer while `watch` is still busy lets `plugin run` proceed and deliver.
    let fast_log = lab.root.join("fast.log");
    lab.plugin("fast", &format!("cat >> '{}'", fast_log.display()));
    lab.quiet(&repo, &["plugin", "add", "fast", "--on-event"]);
    let run_peer = lab.quiet(&repo, &["plugin", "run"]);
    assert_eq!(run_peer["running"], true, "{run_peer}");
    assert!(
        run_peer["told"].get("aigit-fast").is_some(),
        "idle peer must be served while watch is busy: {run_peer}"
    );
    drop(sub_lock);
}

// A.2-10: `queue run` 的 `processed` 只数真问过 `pre-land` 检查程序的次数；
// 空转或没有 `pre-land` 时 `processed == 0`，不触发 `git maintenance run --auto`。
#[test]
fn queue_run_processed_counts_only_real_pre_land_checks_and_skips_idle_maintenance() {
    let lab = Lab::new("queue-processed-count");
    let repo = lab.repo();
    let w1 = lab.connect("w1");

    // Configure an invalid maintenance hook so any actual `git maintenance run --auto`
    // call would fail and write an entry into `queue.log`.
    lab.git(&repo, &["config", "maintenance.auto", "true"]);
    lab.git(&repo, &["config", "maintenance.gc.enabled", "true"]);
    lab.git(&repo, &["config", "gc.auto", "1"]);
    lab.git(&repo, &["config", "gc.pruneExpire", "not-a-valid-date"]);

    // 1. Empty queue: processed == 0, no maintenance logged.
    let idle = lab.ok(&repo, &["queue", "run"]);
    assert_eq!(idle["processed"], 0, "{idle}");
    assert!(
        !lab.data().join("queue.log").exists(),
        "idle queue run should not invoke git maintenance"
    );

    // 2. Entry without any pre-land hook: `op: "queue"` inside `queue run` lands
    // it without asking any check program, so `processed` is still 0.
    lab.write(&w1, "a.txt", "a\n");
    let pub1 = lab.quiet(&w1, &["publish"]);
    let ver1 = pub1["published"].as_str().unwrap().to_string();
    let enq = lab.request(json!({"op": "enqueue", "change": lab.change(&w1), "version": ver1}));
    assert_eq!(enq.code, 0, "{}", enq.out);
    let no_hook = lab.ok(&repo, &["queue", "run"]);
    assert_eq!(no_hook["processed"], 0, "{no_hook}");
    assert!(
        !lab.data().join("queue.log").exists(),
        "hookless pass should not count as processed or trigger maintenance"
    );

    // 3. Entry with a real pre-land hook: `processed` is 1.
    lab.hook("exit 0");
    lab.write(&w1, "b.txt", "b\n");
    lab.quiet(&w1, &["land", "--no-wait"]);
    let with_hook = lab.ok(&repo, &["queue", "run"]);
    assert_eq!(with_hook["processed"], 1, "{with_hook}");
}

/// Gives `dir` a `followCommand` that, on its first call only, says it
/// started, runs `nested`, and waits for `<gate>/go` (at most 30 seconds, so
/// a broken run fails instead of hanging) before writing; then it notes that
/// it returned. Later calls write at once. Writing applies main's change to
/// the paths it is told.
fn slow_follow(lab: &Lab, dir: &Path, gate: &Path, nested: &str) {
    fs::create_dir_all(gate).unwrap();
    fs::write(gate.join("hold"), "").unwrap();
    let script = format!(
        r#"#!/bin/sh
g='{gate}'
input=$(cat)
if [ -e "$g/hold" ]; then
  rm -f "$g/hold"
  : > "$g/started"
  {nested}
  i=0
  while [ ! -e "$g/go" ] && [ $i -lt 1500 ]; do sleep 0.02; i=$((i+1)); done
  : > "$g/returned"
fi
old=$(printf '%s' "$input" | sed -n 's/.*"old_main":"\([0-9a-f]*\)".*/\1/p')
new=$(printf '%s' "$input" | sed -n 's/.*"new_main":"\([0-9a-f]*\)".*/\1/p')
paths=$(printf '%s' "$input" | sed -n 's/.*"paths":\[\([^]]*\)\].*/\1/p' | tr ',' ' ' | tr -d '"')
[ -n "$paths" ] || exit 0
git diff --binary "$old" "$new" -- $paths | git apply
"#,
        gate = gate.display()
    );
    let program = gate.join("follow");
    write_exec(&program, &script);
    lab.git(
        &lab.repo(),
        &["config", "extensions.worktreeConfig", "true"],
    );
    let line = format!("'{}'", program.display());
    lab.git(dir, &["config", "--worktree", "aigit.followCommand", &line]);
}

/// Wait for `done` while the slow `followCommand` has not returned: what is
/// waited for must happen before it does.
fn before_follow_returns(lab: &Lab, gate: &Path, what: &str, mut done: impl FnMut() -> bool) {
    lab.wait_until(what, || {
        let ready = done();
        assert!(
            !gate.join("returned").exists(),
            "{what}: only after followCommand returned"
        );
        ready
    });
}

// 12. 问检查的处理程序同一时刻只有一个，它只管问检查：一个目录的外部跟随停在屏障时，
//     另一条要检查的请求照样先问、先落地；两次落地的事件也各自送到，不等跟随做完。
//     放开以后那个目录跟上两次落地。
#[test]
fn a_slow_follow_command_holds_up_neither_the_next_check_nor_events() {
    let lab = Lab::new("slow-follow-check");
    let repo = lab.repo();
    lab.hook("cat > /dev/null; exit 0");
    let got = lab.root.join("got-events");
    lab.plugin("rec", &format!("cat >> '{}'", got.display()));
    lab.name_plugin("aigit.onEvent", "rec");
    let (w1, w2, w3) = (lab.connect("w1"), lab.connect("w2"), lab.connect("w3"));
    let gate = lab.root.join("gate");
    slow_follow(&lab, &w3, &gate, "");
    lab.write(&w1, "a.txt", "a\n");
    let e1 = lab.quiet(&w1, &["land", "--no-wait"])["entry"]["entry"]
        .as_i64()
        .unwrap();

    std::thread::scope(|s| {
        let runner = s.spawn(|| lab.run(&repo, &["queue", "run"], &[], None));
        let release = slow_follow_events::ReleaseGate(&gate);
        lab.wait_until("the walk to stop in w3's followCommand", || {
            gate.join("started").exists()
        });
        let ent1 = lab.entry(e1);
        assert_eq!(ent1["state"], "landed", "{ent1}");
        let c1 = ent1["candidate"].as_str().unwrap().to_string();
        before_follow_returns(&lab, &gate, "the first landing's event handed over", || {
            slow_follow_events::landed_event_received(&got, e1, &c1)
        });
        before_follow_returns(
            &lab,
            &gate,
            "the first event delivery finishes before the second landing",
            || slow_follow_events::event_locks_free(&lab),
        );
        lab.write(&w2, "b.txt", "b\n");
        let e2 = lab.ok(&w2, &["land", "--no-wait"])["entry"]["entry"]
            .as_i64()
            .unwrap();
        let mut c2 = String::new();
        before_follow_returns(&lab, &gate, "the second check asked and landed", || {
            let ent = lab.entry(e2);
            if ent["state"] == "landed" {
                c2 = ent["candidate"].as_str().unwrap().to_string();
                true
            } else {
                false
            }
        });
        assert_ne!(c2, c1);
        before_follow_returns(
            &lab,
            &gate,
            "the second landing's event handed over",
            || slow_follow_events::landed_event_received(&got, e2, &c2),
        );
        drop(release);
        let r = runner.join().unwrap();
        assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    });
    lab.settle();
    assert_eq!(head(&lab, &w3), lab.main());
    assert_eq!(lab.read(&w3, "a.txt"), "a\n");
    assert_eq!(lab.read(&w3, "b.txt"), "b\n");
    assert_eq!(lab.commits_on_main(), 3);
}

// 12. 外部跟随里同步等一条要检查的落地：检查由另一个处理程序去问，等得到结果，
//     不会等到超时（检查程序里这样等仍立刻报 nested，见 nested_locks.rs）。
#[test]
fn a_follow_command_can_wait_for_a_landing_that_needs_a_check() {
    let lab = Lab::new("follow-waits-check");
    let repo = lab.repo();
    lab.hook("cat > /dev/null; exit 0");
    let (w1, w2, w3) = (lab.connect("w1"), lab.connect("w2"), lab.connect("w3"));
    let gate = lab.root.join("gate");
    lab.write(&w2, "b.txt", "b\n");
    let nested = format!(
        "printf '%s' \"$AIGIT_LOCKS\" > \"$g/locks\"\n  \
         \"$AIGIT_EXE\" -C '{w2}' --json land --no-wait > \"$g/enq\" 2>&1\n  \
         \"$AIGIT_EXE\" -C '{w2}' --json queue wait 2 --timeout 20 > \"$g/waited\" 2>&1\n  \
         : > \"$g/go\"",
        w2 = w2.display()
    );
    slow_follow(&lab, &w3, &gate, &nested);
    lab.write(&w1, "a.txt", "a\n");
    lab.quiet(&w1, &["land", "--no-wait"]);

    let run = lab.ok(&repo, &["queue", "run"]);
    let read = |name: &str| fs::read_to_string(gate.join(name)).unwrap_or_default();
    let enq: Value = serde_json::from_str(read("enq").trim()).unwrap_or(Value::Null);
    // Only the locks really held are handed down: the walk's and w3's own.
    let locks = read("locks");
    assert!(locks.contains("spread.lock"), "{locks}");
    assert!(locks.contains("aigit-work.lock"), "{locks}");
    assert!(!locks.contains("runner.lock"), "{locks}");
    assert_eq!(enq["entry"]["entry"], 2, "{}", read("enq"));
    let waited: Value = serde_json::from_str(read("waited").trim()).unwrap_or(Value::Null);
    assert_eq!(
        waited["entry"]["state"],
        "landed",
        "{run} {}",
        read("waited")
    );
    lab.settle();
    assert_eq!(head(&lab, &w3), lab.main());
    assert_eq!(lab.read(&w3, "b.txt"), "b\n");
    assert_eq!(lab.commits_on_main(), 3);
}

// 55. 占位放开后主动跑 queue run，主干没再动也补看这个目录。这时另一个处理程序正在
//     走访（停在别的目录的外部跟随里）：这次 queue run 交给它，它放开走访权后再走一遍。
#[test]
fn queue_run_while_another_walks_hands_a_released_directory_to_it() {
    let lab = Lab::new("release-while-walking");
    let repo = lab.repo();
    let (w1, w2, w3) = (lab.connect("w1"), lab.connect("w2"), lab.connect("w3"));
    let gate = lab.root.join("gate");
    slow_follow(&lab, &w3, &gate, "");
    lab.ok(&w2, &["hold", "build"]);
    lab.set_line(&w1, "f.txt", 2, "two");
    lab.quiet(&w1, &["land", "--no-wait"]);

    std::thread::scope(|s| {
        let runner = s.spawn(|| lab.run(&repo, &["queue", "run"], &[], None));
        lab.wait_until("the walk to stop in w3's followCommand", || {
            gate.join("started").exists()
        });
        assert_ne!(head(&lab, &w2), lab.main(), "a held directory is skipped");
        lab.ok(&w2, &["hold", "--release", "build"]);
        let again = lab.ok(&repo, &["queue", "run"]);
        assert_eq!(again["running"], true, "{again}");
        assert_ne!(
            head(&lab, &w2),
            lab.main(),
            "nobody walks while it is walked"
        );
        fs::write(gate.join("go"), "").unwrap();
        let r = runner.join().unwrap();
        assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    });
    assert_eq!(head(&lab, &w2), lab.main(), "the walker walked once more");
    assert_eq!(lab.line(&w2, "f.txt", 2), "two");
    assert_eq!(lab.commits_on_main(), 2);
}
