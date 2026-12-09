//! Regression tests for M9, M10, M19, L3, followups 130 (`followCommand` error
//! isolation), followups 144 (`work_landed` vs `runner_landed` pause points),
//! and followups 147 (missing/unmounted worktree guard in snapshots and `settle`).
mod common;

use common::{AIGIT, Lab, MAIN, write_exec};
use serde_json::{Value, json};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn head(lab: &Lab, dir: &Path) -> String {
    lab.git(dir, &["rev-parse", "HEAD"])
}

fn work_json(lab: &Lab, dir: &Path) -> Value {
    let gitdir = lab.git(dir, &["rev-parse", "--absolute-git-dir"]);
    let text = fs::read_to_string(Path::new(&gitdir).join("aigit-work.json")).unwrap();
    serde_json::from_str(&text).unwrap()
}

// M9 (#10): 即使 `spread_seen == main`（例如主检出曾被 `hold` 或曾被 `branch_note(blocked)` 挡住），
// 主检出撤回修改后由 `follow` 快进时仍必须就地自动关闭空改动。
#[test]
fn main_checkout_reverted_edit_closes_when_spread_seen_already_matches_main() {
    // (a) Held main checkout released after `spread` already wrote `spread_seen == main`.
    {
        let lab = Lab::new("m9-hold-empty");
        let repo = lab.repo();
        let w2 = lab.connect("w2");
        lab.set_line(&repo, "f.txt", 2, "temp");
        lab.quiet(&repo, &["publish"]);
        let c1 = lab.change(&repo);
        lab.git(&repo, &["checkout", "-q", "--", "f.txt"]);
        lab.quiet(&repo, &["hold", "--key", "h", "--for", "600"]);

        lab.write(&w2, "other.txt", "other\n");
        lab.quiet(&w2, &["land", "--no-wait"]);
        lab.quiet(&repo, &["queue", "run"]);

        lab.quiet(&repo, &["hold", "--key", "h", "--release"]);
        lab.quiet(&repo, &["ls"]);
        assert_eq!(lab.branch_main(), lab.main());
        let shown = lab.ok(&repo, &["show", &c1]);
        assert_eq!(shown["change"]["state"], "closed", "{shown}");
        assert_eq!(shown["change"]["close_reason"], "empty", "{shown}");
    }

    // (b) Blocked by `branch_note(blocked)` with `spread_seen == main`, then local edit reverted + `queue run`.
    {
        let lab = Lab::new("m9-blocked-empty");
        let repo = lab.repo();
        let w2 = lab.connect("w2");
        lab.set_line(&repo, "f.txt", 5, "conflict-local");
        lab.quiet(&repo, &["publish"]);
        let c1 = lab.change(&repo);

        lab.set_line(&w2, "f.txt", 5, "conflict-landed");
        lab.quiet(&w2, &["land", "--no-wait"]);
        lab.quiet(&repo, &["queue", "run"]);
        assert_ne!(lab.branch_main(), lab.main());

        lab.git(&repo, &["checkout", "-q", "--", "f.txt"]);
        lab.quiet(&repo, &["queue", "run"]);
        assert_eq!(lab.branch_main(), lab.main());
        let shown = lab.ok(&repo, &["show", &c1]);
        assert_eq!(shown["change"]["state"], "closed", "{shown}");
        assert_eq!(shown["change"]["close_reason"], "empty", "{shown}");
    }
}

// M9: `spread` 对已经在最新主干上的活跃目录不做全量 `snapshot()`，不破坏其 `index_trust`，
// 使随后的 `publish --path` 保持 `"paths"` 快路径。
#[test]
fn spread_skips_already_at_main_workdirs_preserving_index_trust() {
    let lab = Lab::new("m9-preserve-trust");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    let w2 = lab.connect("w2");

    // Advance main with follow=false so `spread_seen` stays behind, then sync `w2` to M1.
    lab.git(&repo, &["config", "aigit.follow", "false"]);
    lab.write(&w1, "shared.txt", "v1\n");
    lab.quiet(&w1, &["land", "--no-wait"]);
    lab.quiet(&repo, &["queue", "run"]);
    lab.quiet(&w2, &["sync"]);

    // Open a change in `w2` (establishes `index_trust`), then make a new unpublished edit.
    lab.set_line(&w2, "f.txt", 2, "warm");
    lab.quiet(&w2, &["publish"]);
    lab.set_line(&w2, "f.txt", 3, "unpublished-edit");

    // Re-enable follow and run `queue run` (`spread` visits `w2` which is already at M1).
    lab.git(&repo, &["config", "aigit.follow", "true"]);
    lab.quiet(&repo, &["queue", "run"]);

    // `w2`'s `publish --path f.txt` must still take the fast `"paths"` path (trust intact).
    let pub_r = lab.quiet(&w2, &["publish", "--path", "f.txt"]);
    assert_eq!(
        pub_r["snapshot"], "paths",
        "M9: spread must not scan or invalidate index_trust of an already-at-main workdir: {pub_r}"
    );
}

// M10: 单独 `op:advance`、无本地 `main` 分支时的外部推进、以及 `request --stream` 保持打开期间
// 的 `op:advance`，都由同一规则发现并触发 `spread`。
#[test]
fn advance_no_main_branch_and_stream_all_trigger_spread() {
    // (a) Standalone `aigit request '{"op":"advance"}'` (live runner) triggers align + spread.
    {
        let lab = Lab::new("m10-standalone-advance");
        let repo = lab.repo();
        let w1 = lab.connect("w1");
        let m0 = lab.main();
        let tree = lab.git(&repo, &["rev-parse", &format!("{m0}^{{tree}}")]);
        let m1 = lab.git(&repo, &["commit-tree", &tree, "-p", &m0, "-m", "ext-1"]);

        let req = json!({"op": "advance", "commit": m1}).to_string();
        let r = lab.run(&repo, &["request"], &[], Some(&req));
        assert_eq!(r.code, 0, "{} {}", r.out, r.err);
        assert_eq!(r.json["advanced"], true, "{}", r.out);
        assert_eq!(
            lab.branch_main(),
            m1,
            "branch aligns immediately on advance"
        );

        lab.wait_until("w1 catches up after standalone advance", || {
            head(&lab, &w1) == m1
        });
        lab.settle();
    }

    // (b) No local `main` branch (`refs/heads/main` deleted): both `op:advance` and
    // external `update-ref` + `op:main` still trigger `spread`.
    {
        let lab = Lab::new("m10-no-main-branch");
        let repo = lab.repo();
        let w1 = lab.connect("w1");
        lab.git(&repo, &["checkout", "-q", "--detach"]);
        lab.git(&repo, &["branch", "-D", "main"]);
        let m0 = lab.main();
        let tree = lab.git(&repo, &["rev-parse", &format!("{m0}^{{tree}}")]);
        let m1 = lab.git(&repo, &["commit-tree", &tree, "-p", &m0, "-m", "ext-nb-1"]);

        let req = json!({"op": "advance", "commit": m1}).to_string();
        let r = lab.run(&repo, &["request"], &[], Some(&req));
        assert_eq!(r.code, 0, "{} {}", r.out, r.err);
        lab.wait_until("w1 catches up after advance without main branch", || {
            head(&lab, &w1) == m1
        });
        lab.settle();

        // Also external update-ref + op:main without local main branch.
        let m2 = lab.git(&repo, &["commit-tree", &tree, "-p", &m1, "-m", "ext-nb-2"]);
        lab.git(&repo, &["update-ref", MAIN, &m2, &m1]);
        let r2 = lab.run(&repo, &["request"], &[], Some(r#"{"op":"main"}"#));
        assert_eq!(r2.code, 0, "{} {}", r2.out, r2.err);
        lab.wait_until(
            "w1 catches up after update-ref + op:main without main branch",
            || head(&lab, &w1) == m2,
        );
        lab.settle();
    }

    // (c) `aigit request --stream` kept open on stdin: `op:advance` triggers spread BEFORE EOF.
    {
        let lab = Lab::new("m10-stream-advance");
        let repo = lab.repo();
        let w1 = lab.connect("w1");
        let m0 = lab.main();
        let tree = lab.git(&repo, &["rev-parse", &format!("{m0}^{{tree}}")]);
        let m1 = lab.git(
            &repo,
            &["commit-tree", &tree, "-p", &m0, "-m", "ext-stream"],
        );

        let mut cmd = Command::new(AIGIT);
        cmd.current_dir(&repo)
            .args(["request", "--stream"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for (k, v) in &lab.env {
            cmd.env(k, v);
        }
        cmd.env_remove("AIGIT_NO_RUNNER");
        let mut child = cmd.spawn().unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let mut stdout = BufReader::new(child.stdout.take().unwrap());

        writeln!(stdin, "{}", json!({"op": "advance", "commit": m1})).unwrap();
        stdin.flush().unwrap();
        let mut line = String::new();
        stdout.read_line(&mut line).unwrap();
        let ans: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(ans["ok"], true, "{ans}");
        assert_eq!(ans["advanced"], true, "{ans}");

        // Keep `stdin` open while verifying `w1` catches up!
        lab.wait_until(
            "w1 catches up while request --stream stdin is still open",
            || head(&lab, &w1) == m1,
        );
        drop(stdin);
        let status = child.wait().unwrap();
        assert!(status.success());
        lab.settle();
    }
}

// M19: 目录被 `aigit hold` 占着时，`spread` 首轮跳过，不持 `spread.lock` 空转满 2 秒。
#[test]
fn held_workdir_does_not_spin_spread_for_patience_window() {
    let lab = Lab::new("m19-hold-no-spin");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    let w2 = lab.connect("w2");
    let start = lab.main();
    lab.quiet(&w2, &["hold", "--key", "build", "--for", "600"]);

    lab.set_line(&w1, "f.txt", 2, "fast");
    lab.quiet(&w1, &["land", "--no-wait"]);

    let began = Instant::now();
    let run = lab.quiet(&repo, &["queue", "run"]);
    let elapsed = began.elapsed();
    assert_eq!(run["processed"], 1, "{run}");
    assert_eq!(head(&lab, &w2), start, "held w2 must stay untouched");
    assert!(
        elapsed < Duration::from_millis(1500),
        "M19: queue run must skip held workdir immediately instead of spinning 2s (took {elapsed:?})"
    );
}

// L3: 外部非快进重写 `refs/aigit/main`（`git update-ref` 到分叉提交）时，
// 不自动登记 `spread`，不对停在旧主干的空闲工作目录自动建合并提交。
#[test]
fn external_non_ff_main_rewrite_does_not_auto_merge_idle_workdirs() {
    let lab = Lab::new("l3-non-ff-rewrite");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    let w2 = lab.connect("w2");
    let m0 = lab.main();

    lab.set_line(&w1, "f.txt", 2, "m1");
    lab.ok(&w1, &["land"]);
    lab.settle();
    let m1 = lab.main();
    assert_eq!(head(&lab, &w2), m1);

    // Construct a diverged commit m_div based on m0 (not a descendant of m1).
    let t0 = lab.git(&repo, &["rev-parse", &format!("{m0}^{{tree}}")]);
    let m_div = lab.git(&repo, &["commit-tree", &t0, "-p", &m0, "-m", "diverged"]);
    lab.git(&repo, &["update-ref", MAIN, &m_div, &m1]);

    // Normal command sees non-ff external rewrite; must NOT auto-owe spread or merge w2.
    lab.ok(&repo, &["ls"]);
    // Wait until no background runner holds runner.lock (none should have been spawned).
    lab.wait_until("no background runner running", || {
        fs::File::open(lab.data().join("runner.lock")).map_or(true, |f| f.try_lock().is_ok())
    });
    let db = rusqlite::Connection::open(lab.data().join("state.db")).unwrap();
    let owed: Option<String> = db
        .query_row("SELECT value FROM meta WHERE key='spread_owed'", [], |r| {
            r.get(0)
        })
        .ok()
        .filter(|s: &String| !s.is_empty());
    assert_eq!(
        owed, None,
        "L3: external non-ff rewrite must not set spread_owed"
    );
    assert_eq!(
        head(&lab, &w2),
        m1,
        "L3: idle w2 must not get an unsolicited merge commit on external non-ff rewrite"
    );
    assert_eq!(lab.branch_main(), m1);
}

// Followups 130: `aigit.followCommand` 失败或未把文件写成主干样子时，
// 不向 `queue run` 的 stderr 漏报错，错误收进目标目录的 `catch_up_error`（JSON 与文本状态）。
#[test]
fn follow_command_failure_records_catch_up_error_without_stderr_leak() {
    for (name, script, expect_substr) in [
        ("f130-exit1", "#!/bin/sh\necho boom >&2\nexit 1\n", "boom"),
        (
            "f130-noop",
            "#!/bin/sh\ncat >/dev/null\nexit 0\n",
            "不是主干的样子",
        ),
    ] {
        let lab = Lab::new(name);
        let repo = lab.repo();
        let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
        let fake = lab.root.join("fake-follow.sh");
        write_exec(&fake, script);
        lab.git(&repo, &["config", "extensions.worktreeConfig", "true"]);
        let line = format!("'{}'", fake.display());
        lab.git(&w2, &["config", "--worktree", "aigit.followCommand", &line]);

        lab.set_line(&w1, "f.txt", 2, "two");
        lab.quiet(&w1, &["land", "--no-wait"]);
        let r = lab.run(&repo, &["queue", "run"], &[("AIGIT_NO_RUNNER", "1")], None);
        assert_eq!(r.code, 0, "{} {}", r.out, r.err);
        assert!(
            r.err.trim().is_empty(),
            "{name}: followCommand error must not leak to queue run stderr: {}",
            r.err
        );

        let st = lab.quiet(&w2, &["status"]);
        let err_msg = st["catch_up_error"].as_str().unwrap_or("");
        assert!(
            err_msg.contains(expect_substr),
            "{name}: expected `{expect_substr}` in catch_up_error, got: {st}"
        );
        assert!(
            lab.text(&w2, &["status"]).contains("上次自动跟主干没成功"),
            "{name}: expected catch_up_error in text status"
        );

        // `sync` succeeds and clears `catch_up_error`.
        let synced = lab.quiet(&w2, &["sync"]);
        assert_eq!(synced["behind"], false, "{synced}");
        assert!(synced["catch_up_error"].is_null(), "{synced}");
    }
}

// Followups 144: `work_landed`（前台 `land`）与 `runner_landed`（后台 `queue run`）拆名，
// 前台 `land` 设 `AIGIT_TEST_PAUSE=work_landed=...` 且允许拉起后台 runner 时不再被后台吃掉门闩。
#[test]
fn foreground_land_work_landed_pause_is_not_consumed_by_background_runner() {
    let lab = Lab::new("f144-pause-names");
    let w1 = lab.connect("w1");
    lab.set_line(&w1, "f.txt", 2, "two");

    let gate = lab.root.join("gate-work-landed");
    fs::create_dir_all(&gate).unwrap();
    let pause = format!("work_landed={}", gate.display());

    let res = std::thread::scope(|s| {
        // Notice NO `AIGIT_NO_RUNNER`: foreground `land` spawns background `queue run`
        // which inherits `AIGIT_TEST_PAUSE=work_landed=...` and must NOT pause on it.
        let landing = s.spawn(|| {
            lab.run(
                &w1,
                &["land"],
                &[("AIGIT_TEST_PAUSE", pause.as_str())],
                None,
            )
        });
        lab.wait_until("foreground land reached work_landed", || {
            gate.join("reached").exists() || landing.is_finished()
        });
        assert!(
            gate.join("reached").exists(),
            "foreground land must reach work_landed while background runner finishes landing"
        );
        assert_eq!(lab.main_line("f.txt", 2), "two");
        fs::write(gate.join("go"), "").unwrap();
        landing.join().unwrap()
    });
    assert_eq!(res.code, 0, "{} {}", res.out, res.err);
    assert_eq!(res.json["entry"]["state"], "landed", "{}", res.out);
    lab.settle();
}

// Followups 147: 跟主干时工作树消失（根目录无 `.git` / 模拟 FUSE 卸载）时，
// 快照拒绝下结论并保留 `following` 状态、不把文件当全删、不漏 stderr；工作树回来后接着做完。
#[test]
fn missing_worktree_during_settle_preserves_following_and_recovers_on_return() {
    let lab = Lab::new("f147-missing-wt");
    let repo = lab.repo();
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    let start = lab.main();
    let stash_dir: PathBuf = lab.root.join("w2-unmounted-stash");

    // Fake `followCommand`: applies main's diff (like cow lower swap), then moves all
    // files INCLUDING `.git` out of `w2` to simulate an unmount right before `settle`.
    let fake = lab.root.join("unmount-after-swap.sh");
    let script = format!(
        r#"#!/bin/sh
input=$(cat)
old=$(printf '%s' "$input" | sed -n 's/.*"old_main":"\([0-9a-f]*\)".*/\1/p')
new=$(printf '%s' "$input" | sed -n 's/.*"new_main":"\([0-9a-f]*\)".*/\1/p')
paths=$(printf '%s' "$input" | sed -n 's/.*"paths":\[\([^]]*\)\].*/\1/p' | tr ',' ' ' | tr -d '"')
git diff --binary "$old" "$new" -- $paths | git apply || exit 1
if [ ! -e '{flag}' ]; then
    mkdir -p '{stash}'
    mv .git '{stash}/.git'
    for f in *; do
        [ -e "$f" ] && mv "$f" '{stash}/'
    done
    : > '{flag}'
fi
echo '{{"ok":true}}'
"#,
        stash = stash_dir.display(),
        flag = lab.root.join("unmounted-once").display(),
    );
    write_exec(&fake, &script);
    lab.git(&repo, &["config", "extensions.worktreeConfig", "true"]);
    let line = format!("'{}'", fake.display());
    lab.git(&w2, &["config", "--worktree", "aigit.followCommand", &line]);

    // Land round 1: `followCommand` applies change then simulates unmount before `settle`.
    lab.set_line(&w1, "f.txt", 2, "round-1");
    lab.quiet(&w1, &["land", "--no-wait"]);
    let qr1 = lab.run(&repo, &["queue", "run"], &[("AIGIT_NO_RUNNER", "1")], None);
    assert_eq!(qr1.code, 0, "{} {}", qr1.out, qr1.err);
    assert!(
        qr1.err.trim().is_empty(),
        "missing worktree during settle must not leak stderr: {}",
        qr1.err
    );
    let m1 = lab.main();

    // `following` MUST still be preserved in w2's gitdir state (NOT cleared!),
    // `catch_up_error` recorded, and HEAD still at `start`.
    let w2_gitdir = repo.join(".git/worktrees/w2");
    let st_raw: Value =
        serde_json::from_str(&fs::read_to_string(w2_gitdir.join("aigit-work.json")).unwrap())
            .unwrap();
    assert_eq!(
        st_raw["following"]["main"],
        m1.as_str(),
        "F147: `following` must be preserved when worktree disappeared before settle: {st_raw}"
    );
    assert!(
        st_raw["catch_up_error"]
            .as_str()
            .is_some_and(|s| s.contains("不在")),
        "F147: expected worktree_missing catch_up_error: {st_raw}"
    );

    // Another landing while w2 is still unmounted: spread skips w2 without touching `following`.
    lab.set_line(&w1, "f.txt", 3, "round-2");
    lab.quiet(&w1, &["land", "--no-wait"]);
    let qr2 = lab.run(&repo, &["queue", "run"], &[("AIGIT_NO_RUNNER", "1")], None);
    assert_eq!(qr2.code, 0, "{} {}", qr2.out, qr2.err);
    assert!(qr2.err.trim().is_empty(), "{}", qr2.err);
    let st_raw2: Value =
        serde_json::from_str(&fs::read_to_string(w2_gitdir.join("aigit-work.json")).unwrap())
            .unwrap();
    assert_eq!(
        st_raw2["following"]["main"],
        m1.as_str(),
        "F147: `following` must stay preserved while unmounted: {st_raw2}"
    );

    // Remount w2 (restore `.git` and files containing m1's contents).
    fs::rename(stash_dir.join(".git"), w2.join(".git")).unwrap();
    for entry in fs::read_dir(&stash_dir).unwrap() {
        let entry = entry.unwrap();
        fs::rename(entry.path(), w2.join(entry.file_name())).unwrap();
    }
    assert_eq!(head(&lab, &w2), start);

    // Land round 3: spread settles m1's `following` AND catches up all the way to m3!
    lab.set_line(&w1, "f.txt", 4, "round-3");
    lab.quiet(&w1, &["land", "--no-wait"]);
    let qr3 = lab.run(&repo, &["queue", "run"], &[("AIGIT_NO_RUNNER", "1")], None);
    assert_eq!(qr3.code, 0, "{} {}", qr3.out, qr3.err);
    assert!(qr3.err.trim().is_empty(), "{}", qr3.err);

    let m3 = lab.main();
    assert_eq!(
        head(&lab, &w2),
        m3,
        "F147: w2 must recover and catch up to m3"
    );
    assert_eq!(lab.line(&w2, "f.txt", 2), "round-1");
    assert_eq!(lab.line(&w2, "f.txt", 3), "round-2");
    assert_eq!(lab.line(&w2, "f.txt", 4), "round-3");
    assert!(work_json(&lab, &w2).get("following").is_none());
    assert!(lab.quiet(&w2, &["status"])["catch_up_error"].is_null());
}

// L3 热路径：`main == branch && spread_seen == main` 时，`mirror::align` 复用 `take_in`
// 刚读到的 `refs/aigit/main`，`AIGIT_NO_LIB=1` 下 `aigit queue ls` 只查一次 `refs/aigit/main`。
#[test]
fn align_hot_path_reads_main_ref_once_in_no_lib_mode() {
    let lab = Lab::new("l3-hot-path");
    let repo = lab.repo();
    lab.quiet(&repo, &["queue", "run"]);

    let trace = lab.root.join("trace-l3");
    fs::create_dir_all(&trace).unwrap();
    let r = lab.run(
        &repo,
        &["queue", "ls"],
        &[
            ("AIGIT_NO_RUNNER", "1"),
            ("AIGIT_NO_LIB", "1"),
            ("GIT_TRACE2_EVENT", trace.to_str().unwrap()),
        ],
        None,
    );
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);

    let mut main_ref_reads = 0usize;
    for entry in fs::read_dir(&trace).unwrap() {
        for line in fs::read_to_string(entry.unwrap().path()).unwrap().lines() {
            let ev: Value = serde_json::from_str(line).unwrap();
            if ev["event"] == "start"
                && ev["argv"]
                    .as_array()
                    .is_some_and(|a| a.iter().any(|v| v.as_str() == Some(MAIN)))
            {
                main_ref_reads += 1;
            }
        }
    }
    assert_eq!(
        main_ref_reads, 1,
        "L3: mirror::align hot path must not re-read refs/aigit/main"
    );
}
