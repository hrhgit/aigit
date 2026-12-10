//! Guards keeping main from being spread into busy, edited, conflicting, or
//! blocked work directories (docs/core/workdir.md;
//! docs/core/acceptance.md #54, #55, #57, #82).
mod common;

use common::{Lab, landed, strings};
use serde_json::Value;
use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

fn head(lab: &Lab, dir: &Path) -> String {
    lab.git(dir, &["rev-parse", "HEAD"])
}

fn land(lab: &Lab, dir: &Path) {
    assert!(landed(&lab.ok(dir, &["land"])));
    lab.settle();
}

fn versions(lab: &Lab, dir: &Path) -> Value {
    lab.quiet(dir, &["status"])["status"]["versions"].clone()
}

fn brought(run: &Value) -> Vec<String> {
    let name = |dir: String| dir.rsplit(['/', '\\']).next().unwrap_or("").to_string();
    strings(&run["brought"]).into_iter().map(name).collect()
}

// 54. 主干改到的文件里，有这个目录自己也改了的（哪怕改的是另一处、sync 能合上）：
//     整个目录不动，别的文件也不更新。留给它自己 sync。
#[test]
fn a_file_changed_here_too_keeps_the_whole_directory_back() {
    let lab = Lab::new("s-own");
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    let start = lab.main();
    lab.set_line(&w2, "f.txt", 9, "nine here");
    lab.set_line(&w1, "f.txt", 2, "two");
    lab.write(&w1, "new.txt", "new\n");
    land(&lab, &w1);
    assert_eq!(head(&lab, &w2), start);
    assert_eq!(lab.line(&w2, "f.txt", 2), "2");
    assert!(!w2.join("new.txt").exists(), "all of main or none of it");
    assert_eq!(lab.status(&w2), " M f.txt");
    let st = lab.ok(&w2, &["status"]);
    assert_eq!(st["behind"], true, "{st}");
    assert_eq!(st["caught_up_from"], Value::Null, "{st}");

    let r = lab.ok(&w2, &["sync"]);
    assert_eq!(r["merged"], true, "{r}");
    assert_eq!(lab.line(&w2, "f.txt", 2), "two");
    assert_eq!(lab.line(&w2, "f.txt", 9), "nine here");
    assert_eq!(lab.read(&w2, "new.txt"), "new\n");
}

// 54. 主干删掉了这个目录改过的文件：合不到一起，不动。
#[test]
fn what_conflicts_with_main_is_left_to_whoever_works_there() {
    let lab = Lab::new("s-conflict");
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    let start = lab.main();
    lab.write(&w2, "g.txt", "changed here\n");
    fs::remove_file(w1.join("g.txt")).unwrap();
    lab.write(&w1, "new.txt", "new\n");
    land(&lab, &w1);
    assert_eq!(head(&lab, &w2), start);
    assert!(!w2.join("new.txt").exists());
    assert_eq!(lab.read(&w2, "g.txt"), "changed here\n");
    let blocked = lab.run(&w2, &["sync"], &[], None);
    assert_eq!(blocked.code, 1, "{} {}", blocked.out, blocked.err);
    assert_eq!(strings(&blocked.json["pending"]), ["g.txt"]);
}

// 55. 那里正有命令在跑：不持全局锁空等，立刻跳过且不推进 spread_seen；命令放开锁后下一次铺主干即跟上，铺完后不再反复试。
#[test]
fn a_directory_is_not_moved_under_a_command_running_in_it() {
    let lab = Lab::new("s-busy");
    let repo = lab.repo();
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    let start = lab.main();
    let gate = lab.root.join("gate");
    fs::create_dir_all(&gate).unwrap();
    let pause = format!("report={}", gate.display());
    std::thread::scope(|s| {
        let looking = s.spawn(|| {
            lab.run(
                &w2,
                &["status"],
                &[
                    ("AIGIT_NO_RUNNER", "1"),
                    ("AIGIT_TEST_PAUSE", pause.as_str()),
                ],
                None,
            )
        });
        lab.wait_until("the command to be in the directory", || {
            gate.join("reached").exists() || looking.is_finished()
        });
        assert!(
            gate.join("reached").exists(),
            "pause point report was never reached"
        );
        lab.set_line(&w1, "f.txt", 2, "two");
        lab.quiet(&w1, &["land", "--no-wait"]);
        let waited = Instant::now();
        let run = lab.ok(&repo, &["queue", "run"]);
        assert_eq!(brought(&run), ["w1"], "{run}");
        assert!(
            waited.elapsed() < Duration::from_secs(2),
            "spread must not hold spread.lock spinning 2s (took {:?})",
            waited.elapsed()
        );
        assert_eq!(head(&lab, &w2), start);
        assert_eq!(lab.line(&w2, "f.txt", 2), "2");
        fs::write(gate.join("go"), "").unwrap();
        let r = looking.join().unwrap();
        assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    });
    let again = lab.ok(&repo, &["queue", "run"]);
    assert_eq!(
        brought(&again),
        ["w2"],
        "spread_seen stayed behind after lock skip so next run catches w2 up: {again}"
    );
    let settled = lab.ok(&repo, &["queue", "run"]);
    assert_eq!(
        brought(&settled),
        [""; 0],
        "not tried again once spread_seen caught up"
    );
    let st = lab.ok(&w2, &["status"]);
    assert_eq!(st["behind"], false);
    assert!(
        st["catch_up_error"].is_null(),
        "Busy never writes catch_up_error: {st}"
    );
    lab.set_line(&w1, "f.txt", 3, "three");
    land(&lab, &w1);
    assert_eq!(head(&lab, &w2), lab.main());
    assert_eq!(lab.line(&w2, "f.txt", 3), "three");
}

// 55. 正忙的目录跳过后不记 catch_up_error，空闲后下一次主干推进或 sync 即跟上。
#[test]
fn a_busy_directory_skips_immediately_and_catches_up_next_round() {
    let lab = Lab::new("s-busy-skip");
    let repo = lab.repo();
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    let start = lab.main();
    let gate = lab.root.join("gate");
    fs::create_dir_all(&gate).unwrap();
    let pause = format!("report={}", gate.display());
    std::thread::scope(|s| {
        let looking = s.spawn(|| {
            lab.run(
                &w2,
                &["status"],
                &[("AIGIT_TEST_PAUSE", pause.as_str())],
                None,
            )
        });
        lab.wait_until("the command to be in the directory", || {
            gate.join("reached").exists() || looking.is_finished()
        });
        assert!(gate.join("reached").exists());
        lab.set_line(&w1, "f.txt", 2, "two");
        lab.quiet(&w1, &["land", "--no-wait"]);
        let started = Instant::now();
        let run = lab.ok(&repo, &["queue", "run"]);
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "{:?}",
            started.elapsed()
        );
        assert_eq!(brought(&run), ["w1"], "{run}");
        assert_eq!(head(&lab, &w2), start);
        fs::write(gate.join("go"), "").unwrap();
        assert_eq!(looking.join().unwrap().code, 0);
    });
    assert!(lab.ok(&w2, &["status"])["catch_up_error"].is_null());
    lab.ok(&w2, &["sync"]);
    assert_eq!(head(&lab, &w2), lab.main());
    assert_eq!(lab.line(&w2, "f.txt", 2), "two");
}

// 55. git 的操作做到一半（没做完的 merge），或者冲突标记还没解：不动。做完之后，主干下次再动时跟上。
#[test]
fn a_directory_half_way_through_something_is_left_alone() {
    let lab = Lab::new("s-midway");
    let (w1, w2, w3) = (lab.connect("w1"), lab.connect("w2"), lab.connect("w3"));
    lab.write(&w2, "side.txt", "side\n");
    lab.git(&w2, &["add", "-A"]);
    lab.git(&w2, &["commit", "-q", "-m", "side"]);
    lab.git(&w2, &["branch", "side"]);
    lab.git(&w2, &["reset", "-q", "--hard", "HEAD~1"]);
    lab.git(&w2, &["merge", "-q", "--no-commit", "--no-ff", "side"]);
    lab.set_line(&w3, "f.txt", 5, "five here");
    lab.set_line(&w1, "f.txt", 5, "five landed");
    land(&lab, &w1);
    assert_eq!(strings(&lab.ok(&w3, &["merge"])["unresolved"]), ["f.txt"]);
    let (at2, at3) = (head(&lab, &w2), head(&lab, &w3));

    lab.write(&w1, "new.txt", "new\n");
    land(&lab, &w1);
    for (w, at) in [(&w2, &at2), (&w3, &at3)] {
        assert_eq!(&head(&lab, w), at);
        assert!(!w.join("new.txt").exists());
    }
    assert!(lab.read(&w3, "f.txt").contains("<<<<<<<"));

    lab.git(&w2, &["merge", "--abort"]);
    lab.set_line(&w3, "f.txt", 5, "five settled");
    lab.ok(&w3, &["sync"]);
    lab.write(&w1, "more.txt", "more\n");
    land(&lab, &w1);
    assert_eq!(head(&lab, &w2), lab.main());
    assert_eq!(lab.read(&w2, "more.txt"), "more\n");
    assert_eq!(lab.read(&w3, "more.txt"), "more\n");
    assert_eq!(lab.line(&w3, "f.txt", 5), "five settled");
}

// 55. 这个目录自己的落地请求还在队列里等：不动它，等落地的那条命令（或者下一条）自己并。
#[test]
fn a_directory_whose_landing_is_waiting_is_left_alone() {
    let lab = Lab::new("s-queued");
    lab.hook("cat > /dev/null; exit 0");
    let repo = lab.repo();
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    lab.set_line(&w1, "f.txt", 2, "two");
    lab.quiet(&w1, &["land", "--no-wait"]);
    let gate = lab.root.join("gate");
    fs::create_dir_all(&gate).unwrap();
    let pause = format!("spread={}", gate.display());
    let based = std::thread::scope(|s| {
        let running = s.spawn(|| {
            lab.run(
                &repo,
                &["queue", "run"],
                &[("AIGIT_TEST_PAUSE", pause.as_str())],
                None,
            )
        });
        lab.wait_until("the runner to come to the directories", || {
            gate.join("reached").exists() || running.is_finished()
        });
        assert!(
            gate.join("reached").exists(),
            "pause point spread was never reached"
        );
        lab.write(&w2, "mine.txt", "mine\n");
        let queued = lab.quiet(&w2, &["land", "--no-wait"]);
        let change = queued["entry"]["change"].as_str().unwrap().to_string();
        let based = (head(&lab, &w2), versions(&lab, &w2), change);
        lab.write(&repo, "outside.txt", "by hand\n");
        lab.git(&repo, &["add", "-A"]);
        lab.git(&repo, &["commit", "-q", "-m", "by hand"]);
        lab.quiet(&repo, &["status"]);
        assert_eq!(lab.main(), lab.branch_main());
        assert_ne!(lab.main(), based.0);
        let _ = fs::remove_file(gate.join("reached"));
        fs::write(gate.join("go"), "").unwrap();
        // Main moved while Round 1 paused at `spread`, so `run_queue` loops for
        // a second `spread` round; let that round pass the pause point too.
        lab.wait_until("second spread round or completion", || {
            gate.join("reached").exists() || running.is_finished()
        });
        if gate.join("reached").exists() {
            fs::write(gate.join("go"), "").unwrap();
        }
        let r = running.join().unwrap();
        assert_eq!(r.code, 0, "{} {}", r.out, r.err);
        assert_eq!(brought(&r.json), ["w1"], "{}", r.out);
        based
    });
    let (at, recorded, change) = based;
    assert_eq!(head(&lab, &w2), at, "left alone while its landing waits");
    assert!(!w2.join("outside.txt").exists());
    assert_eq!(versions(&lab, &w2), recorded);
    let run = lab.ok(&repo, &["queue", "run"]);
    assert_eq!(brought(&run), ["w1", "w2"], "{run}");
    assert_eq!(head(&lab, &w2), lab.main());
    assert_eq!(lab.read(&w2, "outside.txt"), "by hand\n");
    let shown = lab.ok(&repo, &["show", &change]);
    assert_eq!(shown["versions"], recorded, "nothing was recorded for it");
    assert_eq!(shown["change"]["state"], "closed", "{shown}");
}

// 55. 等落地的那条命令刚被告知落地了、还没接着往下做：这个目录算有命令在用，不动它，由那条命令自己并。
#[test]
fn a_directory_whose_command_waits_for_its_landing_is_left_to_it() {
    let lab = Lab::new("s-waiting");
    lab.hook("cat > /dev/null; exit 0");
    let repo = lab.repo();
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    let start = lab.main();
    let gate = lab.root.join("gate");
    fs::create_dir_all(&gate).unwrap();
    let pause = format!("work_landed={}", gate.display());
    lab.write(&w2, "mine.txt", "mine\n");
    std::thread::scope(|s| {
        let landing = s.spawn(|| {
            let envs = [
                ("AIGIT_TEST_PAUSE", pause.as_str()),
                ("AIGIT_NO_RUNNER", "1"),
            ];
            lab.run(&w2, &["land"], &envs, None)
        });
        lab.wait_until("its request to be in the queue", || {
            !lab.quiet(&repo, &["queue", "ls", "--all"])["entries"]
                .as_array()
                .is_none_or(Vec::is_empty)
                || landing.is_finished()
        });
        lab.set_line(&w1, "f.txt", 2, "two");
        lab.quiet(&w1, &["land", "--no-wait"]);
        let run = lab.ok(&repo, &["queue", "run"]);
        assert_eq!(run["processed"], 2, "{run}");
        assert_eq!(brought(&run), ["w1"], "{run}");
        lab.wait_until("w2 land to reach work_landed pause", || {
            gate.join("reached").exists() || landing.is_finished()
        });
        assert!(gate.join("reached").exists(), "it was told, and waits");
        assert_eq!(head(&lab, &w2), start);
        assert_eq!(lab.line(&w2, "f.txt", 2), "2");
        fs::write(gate.join("go"), "").unwrap();
        let r = landing.join().unwrap();
        assert_eq!(r.code, 0, "{} {}", r.out, r.err);
        assert_eq!(r.json["work"]["merged"], true, "{}", r.out);
        assert_eq!(r.json["work"]["caught_up_from"], Value::Null, "{}", r.out);
        assert_eq!(r.json["work"]["closed"], "landed", "{}", r.out);
    });
    assert_eq!(head(&lab, &w2), lab.main());
    assert_eq!(lab.line(&w2, "f.txt", 2), "two");
    assert_eq!(lab.status(&w2), "");
}

// 57. 这个目录里有个被 git 忽略的文件，正好在主干新增文件的位置上：不盖它，整个目录不动。
//     在这里运行 sync 会说是哪个文件；挪走之后，主干下次再动时跟上。
#[test]
fn an_ignored_file_in_the_way_keeps_the_directory_back() {
    let lab = Lab::new("s-ignored");
    let repo = lab.repo();
    lab.write(&repo, ".gitignore", "local.txt\n");
    lab.git(&repo, &["add", ".gitignore"]);
    lab.git(&repo, &["commit", "-q", "-m", "ignore"]);
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    let start = lab.main();
    lab.write(&w2, "local.txt", "kept here only\n");
    lab.write(&w1, "local.txt", "landed\n");
    lab.write(&w1, "new.txt", "new\n");
    lab.git(&w1, &["add", "-f", "local.txt"]);
    land(&lab, &w1);
    assert_eq!(lab.on_main("local.txt"), "landed");
    assert_eq!(head(&lab, &w2), start);
    assert_eq!(lab.read(&w2, "local.txt"), "kept here only\n");
    assert!(!w2.join("new.txt").exists(), "all of main or none of it");
    let r = lab.run(&w2, &["sync"], &[], None);
    assert_eq!(r.json["error"], "changed", "{}", r.out);
    assert_eq!(strings(&r.json["data"]["ignored"]), ["local.txt"]);

    fs::rename(w2.join("local.txt"), lab.root.join("aside.txt")).unwrap();
    lab.write(&w1, "more.txt", "more\n");
    land(&lab, &w1);
    assert_eq!(head(&lab, &w2), lab.main());
    assert_eq!(lab.read(&w2, "local.txt"), "landed\n");
    assert_eq!(lab.read(&w2, "more.txt"), "more\n");
}

// 82. 挡在路上的文件名字不是 UTF-8（没法按名字向 git 问它是不是被忽略的）：算挡路，
//     不盖它，整个目录不动。旁边有没有别的文件、别的文件是不是被忽略的，都一样。
#[cfg(unix)]
fn odd_name_in_the_way(name: &str, ignore: &[u8], beside: Option<(&str, bool)>, told: usize) {
    use std::os::unix::ffi::OsStrExt;
    let lab = Lab::new(name);
    let repo = lab.repo();
    fs::write(repo.join(".gitignore"), ignore).unwrap();
    fs::create_dir_all(repo.join("foo")).unwrap();
    if let Some((beside, true)) = beside {
        lab.write(&repo, beside, "beside\n");
    }
    lab.git(&repo, &["add", "-A"]);
    lab.git(&repo, &["commit", "-q", "-m", "ignore"]);
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    let start = lab.main();
    fs::create_dir_all(w2.join("foo")).unwrap();
    let odd = w2.join("foo").join(std::ffi::OsStr::from_bytes(b"\xff"));
    fs::write(&odd, "kept here only\n").unwrap();
    if let Some((beside, false)) = beside {
        lab.write(&w2, beside, "beside\n");
    }
    let _ = fs::remove_dir_all(w1.join("foo"));
    lab.write(&w1, "foo", "a file now\n");
    land(&lab, &w1);
    assert_eq!(lab.on_main("foo"), "a file now");
    assert_eq!(head(&lab, &w2), start);
    assert_eq!(fs::read_to_string(&odd).unwrap(), "kept here only\n");
    let r = lab.run(&w2, &["sync"], &[], None);
    assert_eq!(r.json["error"], "changed", "{}", r.out);
    let said = strings(&r.json["data"]["ignored"]);
    assert_eq!(said.len(), told, "{}", r.out);
    assert!(
        said.iter().any(|path| path.starts_with("foo/\u{fffd}")),
        "{}",
        r.out
    );
    assert_eq!(fs::read_to_string(&odd).unwrap(), "kept here only\n");
}

#[cfg(unix)]
#[test]
fn a_file_in_the_way_whose_name_is_not_text_is_not_written_over() {
    odd_name_in_the_way("s-odd", b"foo/\xff\n", None, 1);
}

#[cfg(unix)]
#[test]
fn nor_is_it_beside_a_file_git_ignores() {
    let ignore = b"foo/\xff\n*.log\n";
    odd_name_in_the_way("s-odd-ignored", ignore, Some(("foo/kept.log", false)), 2);
}

#[cfg(unix)]
#[test]
fn nor_is_it_beside_a_file_everyone_has() {
    odd_name_in_the_way(
        "s-odd-tracked",
        b"foo/\xff\n",
        Some(("foo/plain.txt", true)),
        1,
    );
}

// 并发 git commit 与 spread 竞争 refs/heads/aigit/<目录>：
// 不做 4×20ms 自旋重试，也不往当前命令的 stderr 漏出 cannot lock ref 或写 catch_up_error；
// 该目录保留并发提交，下次 sync 干净合入主干。
#[test]
fn concurrent_git_commit_during_spread_defers_cleanly_without_stderr_leak() {
    let lab = Lab::new("s-race-commit");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    let web = lab.connect("web");

    // Land from w1 with follow off so w1 is already at main and `spread` only touches `web`.
    lab.no_follow();
    lab.set_line(&w1, "f.txt", 2, "two");
    assert!(landed(&lab.ok(&w1, &["land"])));
    lab.settle();
    let main = lab.main();
    assert_eq!(head(&lab, &w1), main);

    // Re-enable follow and trigger `queue run` (`spread`) paused right before `move_head` in `web`.
    lab.git(&repo, &["config", "aigit.follow", "true"]);
    let gate = lab.root.join("gate-move-head");
    fs::create_dir_all(&gate).unwrap();
    let pause = format!("finalize_move_head={}", gate.display());

    let web_commit = std::thread::scope(|s| {
        let running = s.spawn(|| {
            let envs = [
                ("AIGIT_TEST_PAUSE", pause.as_str()),
                ("AIGIT_NO_RUNNER", "1"),
            ];
            lab.run(&repo, &["queue", "run"], &envs, None)
        });
        lab.wait_until("spread to pause right before move_head", || {
            gate.join("reached").exists() || running.is_finished()
        });
        assert!(
            gate.join("reached").exists(),
            "pause point finalize_move_head was never reached"
        );
        // Move refs/heads/aigit/web concurrently via plain `git commit` while `spread` is mid-finalize.
        lab.write(&web, "web_local.txt", "from web\n");
        lab.git(&web, &["add", "web_local.txt"]);
        lab.git(&web, &["commit", "-q", "-m", "concurrent web commit"]);
        let committed = head(&lab, &web);

        fs::write(gate.join("go"), "").unwrap();
        let r = running.join().unwrap();
        assert_eq!(r.code, 0, "out={} err={}", r.out, r.err);
        assert!(
            r.err.trim().is_empty(),
            "spread must not leak ref-lock contention to stderr: {}",
            r.err
        );
        assert_eq!(brought(&r.json), [""; 0], "{}", r.out);
        committed
    });

    // `web` preserved its concurrent commit and has no spurious `catch_up_error`;
    // next `sync` joins `web_commit` and `main` cleanly.
    assert_eq!(head(&lab, &web), web_commit);
    assert!(lab.quiet(&web, &["status"])["catch_up_error"].is_null());
    let synced = lab.quiet(&web, &["sync"]);
    assert_eq!(synced["behind"], false, "{synced}");
    assert_eq!(lab.line(&web, "f.txt", 2), "two");
    assert_eq!(lab.read(&web, "web_local.txt"), "from web\n");
    let web_head = head(&lab, &web);
    assert_eq!(
        lab.git_code(&web, &["merge-base", "--is-ancestor", &main, &web_head])
            .0,
        0,
        "web HEAD must contain main"
    );
    assert_eq!(
        lab.git_code(
            &web,
            &["merge-base", "--is-ancestor", &web_commit, &web_head]
        )
        .0,
        0,
        "web HEAD must preserve concurrent git commit"
    );
}

// 别的目录的引用锁被 git 占着（.lock 存在）：spread 不向当前命令的 stderr 漏出报错；
// 锁释放后该目录自行 sync 恢复。
#[test]
fn spread_ref_lock_contention_does_not_leak_stderr() {
    let lab = Lab::new("s-ref-lock");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    let web = lab.connect("web");

    lab.no_follow();
    lab.set_line(&w1, "f.txt", 2, "two");
    assert!(landed(&lab.ok(&w1, &["land"])));
    lab.settle();

    // Hold refs/heads/aigit/web.lock for the full `PATIENCE` window.
    let ref_lock = repo.join(".git/refs/heads/aigit/web.lock");
    fs::create_dir_all(ref_lock.parent().unwrap()).unwrap();
    fs::write(&ref_lock, "").unwrap();

    lab.git(&repo, &["config", "aigit.follow", "true"]);
    let r = lab.run(&repo, &["queue", "run"], &[("AIGIT_NO_RUNNER", "1")], None);
    fs::remove_file(&ref_lock).unwrap();

    assert_eq!(r.code, 0, "out={} err={}", r.out, r.err);
    assert!(
        r.err.trim().is_empty(),
        "another workdir's ref lock must not leak to stderr: {}",
        r.err
    );
    assert_eq!(brought(&r.json), [""; 0], "{}", r.out);

    // Once the lock is gone, `web` catches up cleanly on `sync`.
    let synced = lab.ok(&web, &["sync"]);
    assert_eq!(synced["behind"], false, "{synced}");
    assert_eq!(lab.line(&web, "f.txt", 2), "two");
}

// 别的目录自动跟主干遇到非瞬时错误：不漏到当前命令 stderr，记到那个目录自己的状态（catch_up_error），
// 修好并 sync 后清除。
#[test]
fn spread_error_is_recorded_in_target_workdir_status_not_stderr() {
    let lab = Lab::new("s-dir-err");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    let web = lab.connect("web");

    // Force `wd.snapshot()` inside `web`'s `catch_up` to fail by placing a directory at `aigit-index`.
    let web_gitdir = std::path::PathBuf::from(lab.git(&web, &["rev-parse", "--absolute-git-dir"]));
    let blocker = web_gitdir.join("aigit-index");
    let _ = fs::remove_file(&blocker);
    fs::create_dir_all(&blocker).unwrap();

    lab.set_line(&w1, "f.txt", 2, "two");
    lab.quiet(&w1, &["land", "--no-wait"]);
    let r = lab.run(&repo, &["queue", "run"], &[("AIGIT_NO_RUNNER", "1")], None);
    assert_eq!(r.code, 0, "out={} err={}", r.out, r.err);
    assert!(
        r.err.trim().is_empty(),
        "target workdir catch_up error must not leak to queue run stderr: {}",
        r.err
    );

    // The error lives in `web`'s own status (both JSON and text).
    let st = lab.quiet(&web, &["status"]);
    assert!(
        st["catch_up_error"].as_str().is_some_and(|m| !m.is_empty()),
        "expected catch_up_error in web status: {st}"
    );
    assert!(
        lab.text(&web, &["status"]).contains("上次自动跟主干没成功"),
        "expected catch_up_error in web text status"
    );

    // Remove blocker and sync `web`: succeeds and clears `catch_up_error`.
    fs::remove_dir_all(&blocker).unwrap();
    let synced = lab.quiet(&web, &["sync"]);
    assert_eq!(synced["behind"], false, "{synced}");
    assert!(synced["catch_up_error"].is_null(), "{synced}");
    assert!(lab.quiet(&web, &["status"])["catch_up_error"].is_null());
}
