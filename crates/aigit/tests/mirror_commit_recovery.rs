//! Post-commit hook recovery, journal error handling, and commit encoding
//! preservation (`crates/aigit/src/mainhook.rs`).
mod common;

use common::{Lab, landed, parents};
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
