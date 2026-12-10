//! Post-commit hook recovery, journal error handling, and commit encoding
//! preservation (`crates/aigit/src/mainhook/`).
mod common;

use common::{Lab, MAIN, landed, parents};
use std::fs;
use std::path::Path;
use std::process::Command;

fn git_full(lab: &Lab, dir: &Path, args: &[&str], envs: &[(&str, &str)]) -> (i32, String, String) {
    let mut c = Command::new("git");
    c.current_dir(dir)
        .args(args)
        .env("HOME", &lab.root)
        .env("GIT_CONFIG_GLOBAL", lab.root.join("gitconfig"))
        .env("GIT_CONFIG_NOSYSTEM", "1");
    c.env("PATH", common::test_path([lab.root.join("bin")]));
    for k in [
        "AIGIT_NESTED",
        "AIGIT_TEST_PAUSE",
        "GIT_DIR",
        "GIT_INDEX_FILE",
    ] {
        c.env_remove(k);
    }
    for (k, v) in envs {
        c.env(k, v);
    }
    let out = c.output().unwrap();
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn ahead_lab(name: &str) -> (Lab, String, String) {
    let lab = Lab::new(name);
    let start = lab.main();
    let w1 = lab.connect("w1");
    lab.no_follow();
    lab.set_line(&w1, "f.txt", 2, "two");
    assert!(landed(&lab.ok(&w1, &["land"])));
    lab.settle();
    let landing = lab.main();
    assert_eq!(lab.branch_main(), start);
    (lab, start, landing)
}

// #3: mainhook::recover 遇 update-ref 失败（如锁竞争）时保留恢复日志，待下次重试并完成分支推进。
#[test]
fn recover_keeps_journal_on_update_ref_failure_and_succeeds_on_retry() {
    let (lab, _, landing) = ahead_lab("mh-rec-lock");
    let repo = lab.repo();
    lab.write(&repo, "own.txt", "own\n");
    lab.git(&repo, &["add", "own.txt"]);
    let (code, out, err) = git_full(
        &lab,
        &repo,
        &["commit", "-m", "own"],
        &[("AIGIT_FAILPOINT", "main_hook_before_ref")],
    );
    assert_eq!(code, 0, "{out} {err}");
    let journal = lab.data().join("mainhook.json");
    assert!(journal.is_file());
    let unmoved = lab.branch_main();

    // Simulate transient ref-lock contention when the next aigit command runs recover().
    let lock = repo.join(".git/refs/heads/main.lock");
    fs::write(&lock, "").unwrap();
    let w2 = lab.connect("w2");
    let blocked = lab.run(&w2, &["status"], &[], None);
    assert_eq!(blocked.code, 0, "{} {}", blocked.out, blocked.err);
    assert!(
        blocked.err.contains("恢复主干分支"),
        "must report recovery failure: {}",
        blocked.err
    );
    assert!(
        journal.is_file(),
        "journal must be preserved after update-ref failure"
    );
    assert_eq!(lab.branch_main(), unmoved);
    assert_eq!(
        lab.main(),
        landing,
        "must not align stale branch before recovery"
    );

    // Once the lock clears, the next command completes the ref move and clears the journal.
    fs::remove_file(&lock).unwrap();
    lab.ok(&w2, &["status"]);
    assert!(!journal.exists(), "journal should clear after recovery");
    let recovered = lab.branch_main();
    assert_eq!(parents(&lab, &recovered), [landing.as_str()]);
    assert_eq!(lab.main(), recovered);
    assert_eq!(lab.line(&repo, "f.txt", 2), "two");
    assert_eq!(lab.read(&repo, "own.txt"), "own\n");
    assert_eq!(lab.status(&repo), "");
}

// #10(a): save_journal 失败时必须回滚 read-tree，不留下与 HEAD 失步的工作树和索引。
#[test]
fn replay_rolls_back_read_tree_when_saving_journal_fails() {
    let (lab, _, landing) = ahead_lab("mh-jfail");
    let repo = lab.repo();
    lab.write(&repo, "own.txt", "own\n");
    lab.git(&repo, &["add", "own.txt"]);

    // Make writing `mainhook.json.tmp` fail with EISDIR.
    let blocker = lab.data().join("mainhook.json.tmp");
    fs::create_dir(&blocker).unwrap();
    let (code, out, err) = git_full(&lab, &repo, &["commit", "-m", "own"], &[]);
    assert_eq!(code, 0, "{out} {err}");
    assert!(err.contains("aigit:"), "hook should report error: {err}");
    assert!(!lab.data().join("mainhook.json").exists());
    assert_ne!(parents(&lab, &lab.branch_main()), [landing.as_str()]);
    // Working tree and index must be rolled back to HEAD (not left at onto_tree).
    assert_eq!(lab.line(&repo, "f.txt", 2), "2");
    assert_eq!(lab.status(&repo), "");
}

// #10(b): update-ref 因临时锁失败且分支仍在 head 时，保留 mainhook.json 与 onto_tree，交由下次 recover 完成。
#[test]
fn replay_transient_update_ref_lock_keeps_journal_for_recover() {
    let (lab, _, landing) = ahead_lab("mh-ref-lock");
    let repo = lab.repo();
    lab.write(&repo, "own.txt", "own\n");
    lab.git(&repo, &["add", "own.txt"]);
    let gate = lab.root.join("gate");
    fs::create_dir_all(&gate).unwrap();
    let pause = format!("main_hook_move={}", gate.display());
    let lock = repo.join(".git/refs/heads/main.lock");

    std::thread::scope(|s| {
        let committing = s.spawn(|| {
            git_full(
                &lab,
                &repo,
                &["commit", "-m", "own"],
                &[("AIGIT_TEST_PAUSE", pause.as_str())],
            )
        });
        lab.wait_until("main-hook pause", || {
            gate.join("reached").exists() || committing.is_finished()
        });
        assert!(gate.join("reached").exists());
        fs::write(&lock, "").unwrap();
        fs::write(gate.join("go"), "").unwrap();
        let (code, out, err) = committing.join().unwrap();
        assert_eq!(code, 0, "{out} {err}");
        assert!(err.contains("移动分支"), "{err}");
    });

    let journal = lab.data().join("mainhook.json");
    assert!(journal.is_file(), "journal must stay for recover()");
    assert_eq!(lab.line(&repo, "f.txt", 2), "two");

    // Removing the lock and running any aigit command finishes the move cleanly.
    fs::remove_file(&lock).unwrap();
    let w2 = lab.connect("w2");
    lab.ok(&w2, &["status"]);
    assert!(!journal.exists());
    assert_eq!(parents(&lab, &lab.branch_main()), [landing.as_str()]);
    assert_eq!(lab.main(), lab.branch_main());
    assert_eq!(lab.status(&repo), "");
}

// #40: 仓库配了非 UTF-8 的 i18n.commitEncoding 时，重放原本 UTF-8 提交不能贴上仓库编码头。
#[test]
fn utf8_commit_replay_does_not_inherit_repo_commit_encoding() {
    let (lab, _, landing) = ahead_lab("mh-utf8-enc");
    let repo = lab.repo();
    lab.git(&repo, &["config", "i18n.commitEncoding", "ISO-8859-1"]);
    lab.write(&repo, "utf8.txt", "u\n");
    lab.git(&repo, &["add", "utf8.txt"]);
    let msg = "中文 café\n";
    let msg_file = lab.root.join("utf8.msg");
    fs::write(&msg_file, msg.as_bytes()).unwrap();
    let (code, out, err) = git_full(
        &lab,
        &repo,
        &[
            "-c",
            "i18n.commitEncoding=UTF-8",
            "commit",
            "-F",
            msg_file.to_str().unwrap(),
        ],
        &[],
    );
    assert_eq!(code, 0, "{out} {err}");
    let rebased = lab.branch_main();
    assert_eq!(parents(&lab, &rebased), [landing.as_str()]);

    let raw = Command::new("git")
        .current_dir(&repo)
        .args(["cat-file", "commit", &rebased])
        .output()
        .unwrap()
        .stdout;
    let pos = raw.windows(2).position(|w| w == b"\n\n").unwrap();
    let header = std::str::from_utf8(&raw[..pos]).unwrap();
    assert!(
        !header.lines().any(|l| l.starts_with("encoding ")),
        "UTF-8 commit must not inherit repo i18n.commitEncoding:\n{header}"
    );
    assert_eq!(&raw[pos + 2..], msg.as_bytes());
}

// W11.5: post-commit 崩溃后用户运行 git reset --hard HEAD 使工作树不再是 pending.to 时，
// 恢复必须拒绝移动分支并输出警告、清掉 mainhook.json，不留下反向暂存脏状态。
#[test]
fn recover_refuses_to_move_branch_when_worktree_reset_after_crash() {
    let (lab, _, landing) = ahead_lab("w11-mh-reset");
    let repo = lab.repo();
    let w2 = lab.connect("w2");
    lab.write(&repo, "own.txt", "own\n");
    lab.git(&repo, &["add", "own.txt"]);
    let (code, out, err) = git_full(
        &lab,
        &repo,
        &["commit", "-m", "own"],
        &[("AIGIT_FAILPOINT", "main_hook_before_ref")],
    );
    assert_eq!(code, 0, "{out} {err}");
    let journal = lab.data().join("mainhook.json");
    assert!(journal.is_file());
    let unmoved = lab.branch_main();
    assert_ne!(parents(&lab, &unmoved), [landing.as_str()]);

    // User resets worktree back to HEAD (`from`), discarding the `to` checkout.
    lab.git(&repo, &["reset", "-q", "--hard", "HEAD"]);
    assert_eq!(lab.line(&repo, "f.txt", 2), "2");
    assert_eq!(lab.status(&repo), "");

    let st = lab.run(&w2, &["status", "--no-plugins"], &[], None);
    assert_eq!(st.code, 0, "{} {}", st.out, st.err);
    assert!(
        st.err.contains("恢复日志") || st.err.contains("不再移动分支"),
        "must warn when worktree no longer matches pending.to: {}",
        st.err
    );
    assert!(!journal.exists(), "stale journal must be cleared");
    assert_eq!(
        lab.branch_main(),
        unmoved,
        "branch must NOT be moved to pending.to after user reset worktree"
    );
    assert_eq!(
        lab.status(&repo),
        "",
        "repo worktree must stay clean without staged reversal"
    );
}

// 安装主检出钩子只装 post-commit、写 aigit.mainHookChained；重跑 init 清掉旧版留下的
// reference-transaction（有串联原钩子则还原），不动用户自己的钩子；core.hooksPath 只提 post-commit。
#[test]
fn init_installs_post_commit_only_and_strips_legacy_ref_transaction_hook() {
    let lab = Lab::empty("w11-mh-cfg");
    let repo = lab.repo();
    lab.git(
        &lab.root,
        &["init", "-q", "-b", "main", repo.to_str().unwrap()],
    );
    lab.write(&repo, "f.txt", "1\n");
    lab.git(&repo, &["add", "-A"]);
    lab.git(&repo, &["commit", "-q", "-m", "init"]);

    lab.ok(&repo, &["init"]);
    assert_eq!(
        lab.git(&repo, &["config", "--local", "aigit.mainHookChained"]),
        "none"
    );
    assert!(repo.join(".git/hooks/post-commit").is_file());
    let ref_hook = repo.join(".git/hooks/reference-transaction");
    assert!(
        !ref_hook.exists(),
        "new init must not install reference-transaction hook"
    );

    // 1. Legacy standalone aigit reference-transaction hook is removed on re-init.
    let legacy = "#!/bin/sh\n# aigit-moved-hook\nexit 0\n";
    fs::write(&ref_hook, legacy).unwrap();
    lab.git(
        &repo,
        &[
            "config",
            "--local",
            "aigit.mainHookChained",
            "reference-transaction",
        ],
    );
    lab.ok(&repo, &["init"]);
    assert!(
        !ref_hook.exists(),
        "re-init must delete legacy standalone aigit reference-transaction hook"
    );
    assert_eq!(
        lab.git(&repo, &["config", "--local", "aigit.mainHookChained"]),
        "none"
    );

    // 2. Legacy chained aigit reference-transaction hook restores the user's original hook.
    let orig_body = "#!/bin/sh\n# user own ref hook\nexit 0\n";
    let orig_backup = repo.join(".git/hooks/reference-transaction.aigit-orig");
    fs::write(&orig_backup, orig_body).unwrap();
    fs::write(
        &ref_hook,
        "#!/bin/sh\n# aigit-moved-hook\norig=\"$hook_dir/\"'reference-transaction.aigit-orig'\nexit 0\n",
    )
    .unwrap();
    lab.ok(&repo, &["init"]);
    assert_eq!(
        fs::read_to_string(&ref_hook).unwrap(),
        orig_body,
        "re-init must restore chained original reference-transaction hook"
    );
    assert!(!orig_backup.exists(), "backup file must be moved back");

    // 3. Re-init again leaves the restored non-aigit user hook untouched.
    lab.ok(&repo, &["init"]);
    assert_eq!(fs::read_to_string(&ref_hook).unwrap(), orig_body);

    // 4. Setting core.hooksPath: init JSON and status text name post-commit only.
    let custom = lab.root.join("custom-hooks");
    fs::create_dir_all(&custom).unwrap();
    lab.git(
        &repo,
        &["config", "core.hooksPath", custom.to_str().unwrap()],
    );
    let init_skip = lab.ok(&repo, &["init"]);
    let why = init_skip["main_hook"]["why"].as_str().unwrap();
    assert!(
        why.contains("主检出钩子")
            && why.contains("post-commit")
            && !why.contains("reference-transaction"),
        "init why must list post-commit only: {why}"
    );
    let st_text = lab.text(&repo, &["status", "--no-plugins"]);
    assert!(
        st_text.contains("主检出钩子")
            && st_text.contains("post-commit")
            && !st_text.contains("reference-transaction"),
        "status text must list post-commit only: {st_text}"
    );
}

// 连续两次 git 提交中间夹着新落地（中间没跑 aigit 命令）：两笔提交都顺序接到最新主干后面。
#[test]
fn consecutive_commits_with_interleaved_landings_both_rebase() {
    let (lab, _, m1) = ahead_lab("mh-consec");
    let repo = lab.repo();
    let w2 = lab.connect("w2");
    lab.write(&repo, "c1.txt", "c1\n");
    lab.git(&repo, &["add", "c1.txt"]);
    let (code, out, err) = git_full(&lab, &repo, &["commit", "-m", "c1"], &[]);
    assert_eq!(code, 0, "{out} {err}");
    let c1_rebased = lab.branch_main();
    assert_eq!(parents(&lab, &c1_rebased), [m1.as_str()]);

    lab.write(&w2, "m2.txt", "m2\n");
    lab.git(&w2, &["add", "m2.txt"]);
    let m2_tree = lab.git(&w2, &["write-tree"]);
    let m2 = lab.git(&repo, &["commit-tree", &m2_tree, "-p", &m1, "-m", "m2"]);
    lab.git(&repo, &["update-ref", MAIN, &m2, &m1]);
    assert_eq!(lab.main(), m2);

    lab.write(&repo, "c2.txt", "c2\n");
    lab.git(&repo, &["add", "c2.txt"]);
    let (code, out, err) = git_full(&lab, &repo, &["commit", "-m", "c2"], &[]);
    assert_eq!(code, 0, "{out} {err}");
    let c2_rebased = lab.branch_main();
    let c1_parent = parents(&lab, &c2_rebased);
    assert_eq!(c1_parent.len(), 1);
    assert_eq!(parents(&lab, &c1_parent[0]), [m2.as_str()]);
    assert_eq!(lab.read(&repo, "m2.txt"), "m2\n");
    assert_eq!(lab.read(&repo, "c1.txt"), "c1\n");
    assert_eq!(lab.read(&repo, "c2.txt"), "c2\n");
    assert_eq!(lab.status(&repo), "");
}

// 带非 UTF-8 commitEncoding（如 ISO-8859-1）的提交变基后保留编码头和原始消息字节。
#[test]
fn non_utf8_encoding_commit_is_rebased_preserving_raw_bytes() {
    let (lab, _, landing) = ahead_lab("mh-encoding");
    let repo = lab.repo();
    lab.write(&repo, "enc.txt", "enc\n");
    lab.git(&repo, &["add", "enc.txt"]);
    let msg_file = lab.root.join("latin1.msg");
    fs::write(&msg_file, b"caf\xe9\n").unwrap();
    let (code, out, err) = git_full(
        &lab,
        &repo,
        &[
            "-c",
            "i18n.commitEncoding=ISO-8859-1",
            "commit",
            "-F",
            msg_file.to_str().unwrap(),
        ],
        &[],
    );
    assert_eq!(code, 0, "{out} {err}");
    let rebased = lab.branch_main();
    assert_eq!(parents(&lab, &rebased), [landing.as_str()]);

    let raw = Command::new("git")
        .current_dir(&repo)
        .args(["cat-file", "commit", &rebased])
        .output()
        .unwrap()
        .stdout;
    assert!(
        raw.windows(b"encoding ISO-8859-1".len())
            .any(|w| w == b"encoding ISO-8859-1"),
        "{:?}",
        String::from_utf8_lossy(&raw)
    );
    assert!(
        raw.ends_with(b"\n\ncaf\xe9\n"),
        "{:?}",
        String::from_utf8_lossy(&raw)
    );
}

// main-hook 在 read-tree 之后、update-ref 之前崩溃：留下恢复日志，下一条 aigit 命令自动补完分支移动。
#[test]
fn main_hook_crash_before_update_ref_recovers_on_next_command() {
    let (lab, _, landing) = ahead_lab("mh-crash");
    let repo = lab.repo();
    lab.write(&repo, "own.txt", "own\n");
    lab.git(&repo, &["add", "own.txt"]);
    let (code, out, err) = git_full(
        &lab,
        &repo,
        &["commit", "-m", "own"],
        &[("AIGIT_FAILPOINT", "main_hook_before_ref")],
    );
    assert_eq!(code, 0, "{out} {err}");
    assert!(lab.data().join("mainhook.json").is_file());
    let unmoved = lab.branch_main();
    assert_ne!(parents(&lab, &unmoved), [landing.as_str()]);

    let w2 = lab.connect("w2");
    lab.ok(&w2, &["status"]);
    assert!(!lab.data().join("mainhook.json").exists());
    let recovered = lab.branch_main();
    assert_eq!(parents(&lab, &recovered), [landing.as_str()]);
    assert_eq!(lab.line(&repo, "f.txt", 2), "two");
    assert_eq!(lab.read(&repo, "own.txt"), "own\n");
    assert_eq!(lab.status(&repo), "");
}

// 138. 另一个工作树检出 main 时共用同一份钩子。
#[test]
fn linked_worktree_on_main_shares_the_hook() {
    let (lab, _, landing) = ahead_lab("mh-linked");
    let repo = lab.repo();
    lab.git(&repo, &["switch", "-q", "-c", "elsewhere"]);
    let wt = lab.root.join("wt-main");
    lab.git(
        &repo,
        &["worktree", "add", "-q", wt.to_str().unwrap(), "main"],
    );
    lab.write(&wt, "from-wt.txt", "wt\n");
    lab.git(&wt, &["add", "from-wt.txt"]);
    let (code, out, err) = git_full(&lab, &wt, &["commit", "-m", "in linked wt"], &[]);
    assert_eq!(code, 0, "{out} {err}");
    assert_eq!(parents(&lab, &lab.branch_main()), [landing]);
    assert_eq!(lab.line(&wt, "f.txt", 2), "two");
    assert_eq!(lab.status(&wt), "");
}
