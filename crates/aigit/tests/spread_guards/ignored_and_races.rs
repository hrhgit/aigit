//! Spread guards for ignored/non-UTF-8 files, concurrent git commits, ref lock
//! contention, and non-transient target workdir errors (docs/core/acceptance/README.md
//! #57, #82).
use super::*;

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
#[cfg(all(unix, not(target_os = "macos")))]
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

#[cfg(all(unix, not(target_os = "macos")))]
#[test]
fn a_file_in_the_way_whose_name_is_not_text_is_not_written_over() {
    odd_name_in_the_way("s-odd", b"foo/\xff\n", None, 1);
}

#[cfg(all(unix, not(target_os = "macos")))]
#[test]
fn nor_is_it_beside_a_file_git_ignores() {
    let ignore = b"foo/\xff\n*.log\n";
    odd_name_in_the_way("s-odd-ignored", ignore, Some(("foo/kept.log", false)), 2);
}

#[cfg(all(unix, not(target_os = "macos")))]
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
    assert_eq!(lab.status(&web), "", "the commit took the staged peer edit");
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
