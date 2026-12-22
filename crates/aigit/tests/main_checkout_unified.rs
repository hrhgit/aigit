//! Section 3 tests: single path for bringing a checked-out `main` worktree up
//! to main (`mirror::align` and `workdir::spread` behave identically — preserving
//! non-conflicting staged index edits and recording `branch_note` when blocked),
//! and unified `ignored_in_the_way` formatting across `sync`, `followCommand`,
//! and `main` branch follow.
mod common;

use common::Lab;
use serde_json::json;
use std::fs;
use std::path::Path;

fn head(lab: &Lab, dir: &Path) -> String {
    lab.git(dir, &["rev-parse", "HEAD"])
}

fn staged_files(lab: &Lab, dir: &Path) -> Vec<String> {
    lab.git(dir, &["diff", "--cached", "--name-only"])
        .lines()
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect()
}

/// Run `queue run` while holding `repo`'s `aigit-work.lock` until the runner
/// reaches `test_pause("spread")`, so `mirror::align` skips `repo` and
/// `workdir::spread` is the path that brings `repo` (checked out on `main`)
/// forward.
fn run_spread_only_on_main_checkout(lab: &Lab) -> serde_json::Value {
    let repo = lab.repo();
    let lock_path = repo.join(".git").join("aigit-work.lock");
    let held = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&lock_path)
        .unwrap();
    held.lock().unwrap();

    let gate = lab.root.join("spread-gate");
    fs::create_dir_all(&gate).unwrap();
    let pause = format!("spread={}", gate.display());

    std::thread::scope(|s| {
        let runner = s.spawn(|| {
            lab.run(
                &repo,
                &["queue", "run"],
                &[("AIGIT_TEST_PAUSE", pause.as_str())],
                None,
            )
        });
        lab.wait_until("runner reached spread pause", || {
            gate.join("reached").exists() || runner.is_finished()
        });
        assert!(
            gate.join("reached").exists(),
            "spread pause was not reached"
        );
        // Release `repo`'s lock now so `spread` processes `repo`.
        drop(held);
        let _ = fs::remove_file(gate.join("reached"));
        fs::write(gate.join("go"), "").unwrap();
        // Release any subsequent spread round if needed.
        while !runner.is_finished() {
            if gate.join("reached").exists() {
                let _ = fs::remove_file(gate.join("reached"));
                fs::write(gate.join("go"), "").unwrap();
            }
            std::thread::yield_now();
        }
        let r = runner.join().unwrap();
        assert_eq!(r.code, 0, "{} {}", r.out, r.err);
        r.json
    })
}

// A.1-2: 带已暂存修改（不冲突）的已接入 main 检出，经 mirror::align 和
// workdir::spread 两条路跟上主干，结果完全一样——都保留已暂存修改。
#[test]
fn enlisted_main_checkout_preserves_staged_edits_via_both_align_and_spread() {
    // Path 1: mirror::align (foreground status)
    {
        let lab = Lab::new("main-staged-align");
        let repo = lab.repo();
        lab.quiet(&repo, &["connect", repo.to_str().unwrap()]);
        let w1 = lab.connect("w1");

        lab.write(&repo, "staged.txt", "staged content\n");
        lab.git(&repo, &["add", "staged.txt"]);
        assert_eq!(staged_files(&lab, &repo), vec!["staged.txt"]);

        lab.write(&w1, "other.txt", "from w1\n");
        lab.quiet(&w1, &["land", "--no-wait"]);
        assert_ne!(lab.branch_main(), lab.main());

        lab.quiet(&repo, &["status"]);
        assert_eq!(head(&lab, &repo), lab.main());
        assert_eq!(lab.branch_main(), lab.main());
        assert_eq!(lab.read(&repo, "other.txt"), "from w1\n");
        assert_eq!(
            staged_files(&lab, &repo),
            vec!["staged.txt"],
            "mirror::align must preserve non-conflicting staged index edits"
        );
    }

    // Path 2: workdir::spread (when align skipped busy repo before spread)
    {
        let lab = Lab::new("main-staged-spread");
        let repo = lab.repo();
        lab.quiet(&repo, &["connect", repo.to_str().unwrap()]);
        let w1 = lab.connect("w1");

        lab.write(&repo, "staged.txt", "staged content\n");
        lab.git(&repo, &["add", "staged.txt"]);
        assert_eq!(staged_files(&lab, &repo), vec!["staged.txt"]);

        lab.write(&w1, "other.txt", "from w1\n");
        lab.quiet(&w1, &["land", "--no-wait"]);
        assert_ne!(lab.branch_main(), lab.main());

        let run = run_spread_only_on_main_checkout(&lab);
        assert_eq!(head(&lab, &repo), lab.main(), "run={run}");
        assert_eq!(lab.branch_main(), lab.main(), "run={run}");
        assert_eq!(lab.read(&repo, "other.txt"), "from w1\n");
        assert_eq!(
            staged_files(&lab, &repo),
            vec!["staged.txt"],
            "workdir::spread must preserve non-conflicting staged index edits identically to mirror::align"
        );
    }
}

// A.1-2: 已接入的 main 检出被冲突改动挡住时，经 mirror::align 和 workdir::spread
// 两条路都一样记下 branch_note，让 `op: "main"` / `aigit status` 报出来。
#[test]
fn blocked_enlisted_main_checkout_records_branch_note_via_both_align_and_spread() {
    for via_spread in [false, true] {
        let tag = if via_spread {
            "main-blocked-spread"
        } else {
            "main-blocked-align"
        };
        let lab = Lab::new(tag);
        let repo = lab.repo();
        lab.quiet(&repo, &["connect", repo.to_str().unwrap()]);
        let w1 = lab.connect("w1");

        lab.set_line(&repo, "f.txt", 2, "local main edit");
        lab.set_line(&w1, "f.txt", 2, "w1 landed edit");
        let m0 = lab.branch_main();
        lab.quiet(&w1, &["land", "--no-wait"]);
        assert_ne!(lab.main(), m0);

        if via_spread {
            run_spread_only_on_main_checkout(&lab);
        } else {
            lab.quiet(&repo, &["status"]);
        }

        assert_eq!(lab.branch_main(), m0, "{tag}: branch must stay at m0");
        let mirror = lab.request(json!({"op": "main"})).json["mirror"].clone();
        assert_eq!(
            mirror["state"], "blocked",
            "{tag}: expected blocked mirror note, got {mirror}"
        );
        assert!(
            mirror["why"].as_str().is_some_and(|w| !w.is_empty()),
            "{tag}: expected non-empty mirror.why, got {mirror}"
        );
    }
}

// A.1-4: “被忽略的文件挡路”清单由一个函数出：超过 20 个说“还有 N 个”，
// 非 UTF-8 文件名单独说明；sync、followCommand、main 分支跟随三处一致。
#[test]
fn ignored_in_the_way_format_is_consistent_for_over_20_and_non_utf8() {
    let lab = Lab::new("ignored-fmt-20");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    let w2 = lab.connect("w2");
    let w3 = lab.connect("w3");

    // Have w1 land 22 files under `blk/`, THEN add `blk/` to `.git/info/exclude`
    // and place 22 ignored files in `repo`, `w2`, and `w3`.
    for i in 0..22 {
        let rel = format!("blk/f{i:02}.txt");
        lab.write(&w1, &rel, "from-main\n");
    }
    lab.quiet(&w1, &["land", "--no-wait"]);

    let exclude = repo.join(".git/info/exclude");
    fs::create_dir_all(exclude.parent().unwrap()).unwrap();
    fs::write(&exclude, "blk/\n").unwrap();
    for i in 0..22 {
        let rel = format!("blk/f{i:02}.txt");
        lab.write(&repo, &rel, "ignored-repo\n");
        lab.write(&w2, &rel, "ignored-w2\n");
        lab.write(&w3, &rel, "ignored-w3\n");
    }

    // 1. mirror::align (main checkout blocked by 22 ignored files)
    lab.quiet(&repo, &["status"]);
    let main_why = lab.request(json!({"op": "main"})).json["mirror"]["why"]
        .as_str()
        .unwrap_or("")
        .to_string();
    assert!(
        main_why.contains("还有 2 个"),
        "mirror::align must list at most 20 and mention remaining count: {main_why}"
    );

    // 2. sync in w2 (apply path)
    let sync_r = lab.run(&w2, &["sync"], &[("AIGIT_NO_RUNNER", "1")], None);
    assert_ne!(sync_r.code, 0, "sync must fail: {}", sync_r.out);
    let sync_msg = sync_r.json["message"].as_str().unwrap_or("");
    assert!(
        sync_msg.contains("还有 2 个"),
        "sync must mention remaining count: {sync_msg}"
    );
    assert_eq!(sync_r.json["data"]["ignored_count"], 22, "{}", sync_r.out);

    // 3. followCommand path in w3
    lab.git(&repo, &["config", "extensions.worktreeConfig", "true"]);
    lab.git(
        &w3,
        &["config", "--worktree", "aigit.followCommand", "true"],
    );
    lab.ok(&repo, &["queue", "run"]);
    let st3 = lab.quiet(&w3, &["status"]);
    let follow_err = st3["catch_up_error"].as_str().unwrap_or("");
    assert!(
        follow_err.contains("还有 2 个"),
        "followCommand must mention remaining count: {follow_err}"
    );

    // Non-UTF-8 filename explanation on Unix across mirror::align and followCommand.
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;

        let lab_u = Lab::new("ignored-fmt-nonutf8");
        let repo_u = lab_u.repo();
        let u1 = lab_u.connect("u1");
        let u2 = lab_u.connect("u2");

        // Place a directory `sub/` containing a non-UTF-8 file in repo_u and u2;
        // u1 lands a regular file named `sub`.
        fs::create_dir_all(repo_u.join("sub")).unwrap();
        fs::create_dir_all(u2.join("sub")).unwrap();
        let bad = OsString::from_vec(b"bad-\xff.bin".to_vec());
        fs::write(repo_u.join("sub").join(&bad), b"x").unwrap();
        fs::write(u2.join("sub").join(&bad), b"x").unwrap();

        lab_u.write(&u1, "sub", "now a file\n");
        lab_u.quiet(&u1, &["land", "--no-wait"]);

        // Ignore `sub/` in info/exclude so `snapshot()` skips the non-UTF-8 file
        // and `follow_by` / `mirror::align` hit `ignored_in_the_way`.
        let excl_u = repo_u.join(".git/info/exclude");
        fs::create_dir_all(excl_u.parent().unwrap()).unwrap();
        fs::write(&excl_u, "sub/\n").unwrap();

        // mirror::align
        lab_u.quiet(&repo_u, &["status"]);
        let m_why = lab_u.request(json!({"op": "main"})).json["mirror"]["why"]
            .as_str()
            .unwrap_or("")
            .to_string();
        assert!(
            m_why.contains("UTF-8"),
            "mirror::align must explicitly explain non-UTF-8 blocking file: {m_why}"
        );

        // followCommand
        lab_u.git(&repo_u, &["config", "extensions.worktreeConfig", "true"]);
        lab_u.git(
            &u2,
            &["config", "--worktree", "aigit.followCommand", "true"],
        );
        lab_u.ok(&repo_u, &["queue", "run"]);
        let u2_err = lab_u.quiet(&u2, &["status"])["catch_up_error"]
            .as_str()
            .unwrap_or("")
            .to_string();
        assert!(
            u2_err.contains("UTF-8"),
            "followCommand must explicitly explain non-UTF-8 blocking file: {u2_err}"
        );
    }
}
