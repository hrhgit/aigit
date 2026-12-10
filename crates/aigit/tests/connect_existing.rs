//! Connecting existing worktrees (`aigit connect <existing-path>`, Section 五):
//! - existing linked worktree and main checkout enlist without fast-forward or opening a change;
//! - idempotent re-run reports `"已接上"` without duplicating `dir_connected`;
//! - existing non-worktree path is rejected cleanly without conversion;
//! - off-main baseline catches up cleanly on subsequent `aigit sync`;
//! - full from-scratch end-to-end scenario verifying read-only `status`.
mod common;

use common::{Lab, landed};
use std::fs;
use std::path::{Path, PathBuf};

fn work_json(lab: &Lab, dir: &Path) -> PathBuf {
    PathBuf::from(lab.git(dir, &["rev-parse", "--absolute-git-dir"])).join("aigit-work.json")
}

fn db(lab: &Lab) -> rusqlite::Connection {
    rusqlite::Connection::open(lab.data().join("state.db")).unwrap()
}

fn data_version(conn: &rusqlite::Connection) -> i64 {
    conn.query_row("PRAGMA data_version", [], |r| r.get(0))
        .unwrap()
}

#[test]
fn connect_enlists_existing_linked_worktree_and_main_checkout_idempotently() {
    let lab = Lab::new("conn-existing-idem");
    let repo = lab.repo();

    // 1. Existing main checkout (not enlisted yet).
    assert!(!work_json(&lab, &repo).exists());
    let head_main = lab.git(&repo, &["rev-parse", "HEAD"]);
    let r_main = lab.ok(&repo, &["connect", "."]);
    assert_eq!(r_main["existing"], true, "{r_main}");
    assert_eq!(r_main["already_connected"], false, "{r_main}");
    assert_eq!(r_main["base"], head_main.as_str(), "{r_main}");
    assert_eq!(r_main["branch"], "main", "{r_main}");
    assert!(work_json(&lab, &repo).exists());

    // Re-running connect on main checkout is a no-op saying "已接上".
    let r_main2 = lab.ok(&repo, &["connect", "."]);
    assert_eq!(r_main2["already_connected"], true, "{r_main2}");
    let text_again = lab.text(&repo, &["connect", "."]);
    assert!(text_again.contains("已接上"), "{text_again}");

    // 2. Existing manually created linked worktree (even with reserved name `main`? using `feat`).
    let manual = lab.root.join("manual-wt");
    lab.git(
        &repo,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "feat/existing",
            manual.to_str().unwrap(),
        ],
    );
    assert!(!work_json(&lab, &manual).exists());
    let r_wt = lab.ok(&repo, &["connect", manual.to_str().unwrap()]);
    assert_eq!(r_wt["existing"], true, "{r_wt}");
    assert_eq!(r_wt["already_connected"], false, "{r_wt}");
    assert_eq!(r_wt["branch"], "feat/existing", "{r_wt}");
    assert!(work_json(&lab, &manual).exists());
    assert!(lab.ok(&manual, &["status"])["status"].is_null());

    // Re-running emits no duplicate `dir_connected`.
    let r_wt2 = lab.ok(&repo, &["connect", manual.to_str().unwrap()]);
    assert_eq!(r_wt2["already_connected"], true, "{r_wt2}");

    let evs = lab.ok(&repo, &["events", "--kind", "dir_connected"])["events"]
        .as_array()
        .cloned()
        .unwrap();
    assert_eq!(
        evs.len(),
        2,
        "expected exactly 2 dir_connected events: {evs:?}"
    );
}

#[test]
fn connect_rejects_existing_non_worktree_path_without_converting() {
    let lab = Lab::new("conn-existing-reject");
    let repo = lab.repo();

    // Plain directory.
    let plain = lab.root.join("plain-dir");
    fs::create_dir_all(&plain).unwrap();
    fs::write(plain.join("keep.txt"), "untouched\n").unwrap();
    let r_plain = lab.run(&repo, &["connect", plain.to_str().unwrap()], &[], None);
    assert_eq!(r_plain.code, 1, "{}", r_plain.out);
    assert_eq!(r_plain.json["error"], "not_a_workdir", "{}", r_plain.out);
    assert!(!plain.join(".git").exists(), "must not convert plain dir");

    // Plain file.
    let file = lab.root.join("plain.txt");
    fs::write(&file, "file\n").unwrap();
    let r_file = lab.run(&repo, &["connect", file.to_str().unwrap()], &[], None);
    assert_eq!(r_file.code, 1, "{}", r_file.out);
    assert_eq!(r_file.json["error"], "not_a_workdir", "{}", r_file.out);

    // Worktree of a completely different repository.
    let other_repo = lab.root.join("other-repo");
    fs::create_dir_all(&other_repo).unwrap();
    lab.git(&other_repo, &["init", "-q", "-b", "main"]);
    fs::write(other_repo.join("x.txt"), "x\n").unwrap();
    lab.git(&other_repo, &["add", "x.txt"]);
    lab.git(&other_repo, &["commit", "-q", "-m", "other"]);
    let r_other = lab.run(&repo, &["connect", other_repo.to_str().unwrap()], &[], None);
    assert_eq!(r_other.code, 1, "{}", r_other.out);
    assert_eq!(r_other.json["error"], "not_a_workdir", "{}", r_other.out);
    assert!(!other_repo.join(".git/aigit-work.json").exists());
}

#[test]
fn connect_existing_with_off_main_baseline_catches_up_on_sync() {
    let lab = Lab::new("conn-off-main");
    lab.no_follow();
    let repo = lab.repo();
    let m0 = lab.main();

    // Advance main to M1 via another connected worktree.
    let w_adv = lab.connect("adv");
    lab.write(&w_adv, "from_main.txt", "main-m1\n");
    assert!(landed(&lab.ok(&w_adv, &["land"])));
    lab.settle();
    let m1 = lab.main();
    assert_ne!(m0, m1);

    // Case A: existing worktree at older ancestor commit M0.
    let wt_old = lab.root.join("wt-old");
    lab.git(
        &repo,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "old-branch",
            wt_old.to_str().unwrap(),
            &m0,
        ],
    );
    let conn_a = lab.ok(&repo, &["connect", wt_old.to_str().unwrap()]);
    assert_eq!(conn_a["base"], m0.as_str(), "{conn_a}");
    assert_eq!(
        lab.git(&wt_old, &["rev-parse", "HEAD"]),
        m0,
        "must not fast-forward on connect"
    );
    let st_a = lab.ok(&wt_old, &["status"]);
    assert!(
        st_a["status"].is_null(),
        "must not open change on connect: {st_a}"
    );
    assert_eq!(st_a["behind"], true, "{st_a}");
    let sync_a = lab.ok(&wt_old, &["sync"]);
    assert_eq!(sync_a["base"], m1.as_str(), "{sync_a}");
    assert_eq!(sync_a["behind"], false, "{sync_a}");
    assert_eq!(lab.read(&wt_old, "from_main.txt"), "main-m1\n");

    // Case B: existing worktree on a diverged branch (own commit on top of M0, not on main).
    let wt_div = lab.root.join("wt-div");
    lab.git(
        &repo,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "div-branch",
            wt_div.to_str().unwrap(),
            &m0,
        ],
    );
    lab.write(&wt_div, "local_feat.txt", "feature\n");
    lab.git(&wt_div, &["add", "local_feat.txt"]);
    lab.git(&wt_div, &["commit", "-q", "-m", "local feature"]);
    let div_head = lab.git(&wt_div, &["rev-parse", "HEAD"]);
    let conn_b = lab.ok(&repo, &["connect", wt_div.to_str().unwrap()]);
    assert_eq!(conn_b["base"], div_head.as_str(), "{conn_b}");
    assert_eq!(lab.git(&wt_div, &["rev-parse", "HEAD"]), div_head);
    assert!(lab.ok(&wt_div, &["status"])["status"].is_null());

    // Subsequent `sync` publishes local commit, merges M1 via catch-up, and reaches main.
    let sync_b = lab.ok(&wt_div, &["sync"]);
    assert_eq!(sync_b["base"], m1.as_str(), "{sync_b}");
    assert_eq!(sync_b["behind"], false, "{sync_b}");
    assert_eq!(lab.read(&wt_div, "from_main.txt"), "main-m1\n");
    assert_eq!(lab.read(&wt_div, "local_feat.txt"), "feature\n");
    assert_eq!(sync_b["commits_under_catch_up"]["count"], 1, "{sync_b}");
}

/// Required end-to-end scenario from scratch:
/// init center -> manually create git worktrees -> `aigit connect` -> publish ->
/// land -> sync -> verify `status` does not write `aigit-work.json` or `state.db`.
#[test]
fn from_scratch_connect_existing_publish_land_sync_and_readonly_status() {
    let lab = Lab::empty("from-scratch-e2e");
    let repo = lab.repo();
    fs::create_dir_all(&repo).unwrap();
    lab.git(&repo, &["init", "-q", "-b", "main"]);
    lab.write(&repo, "f.txt", "line1\nline2\nline3\n");
    lab.git(&repo, &["add", "f.txt"]);
    lab.git(&repo, &["commit", "-q", "-m", "initial"]);

    // 1. Initialize center.
    lab.quiet(&repo, &["init"]);
    lab.quiet(&repo, &["queue", "run"]);

    // 2. Manually create two git worktrees and enlist both via `aigit connect`.
    let w1 = lab.root.join("manual-w1");
    let w2 = lab.root.join("manual-w2");
    lab.git(
        &repo,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "work/one",
            w1.to_str().unwrap(),
        ],
    );
    lab.git(
        &repo,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "work/two",
            w2.to_str().unwrap(),
        ],
    );
    assert_eq!(
        lab.quiet(&repo, &["connect", w1.to_str().unwrap()])["existing"],
        true
    );
    assert_eq!(
        lab.quiet(&repo, &["connect", w2.to_str().unwrap()])["existing"],
        true
    );

    // 3. Edit and publish in w1, then check read-only `status` does not write work.json.
    lab.write(&w1, "f.txt", "line1\nline2-by-w1\nline3\n");
    let pub1 = lab.ok(&w1, &["publish", "--title", "e2e edit"]);
    assert!(pub1["published"].is_string(), "{pub1}");
    let wf1 = work_json(&lab, &w1);
    let wf1_before = fs::read(&wf1).unwrap();
    let st_pub = lab.quiet(&w1, &["status", "--no-plugins"]);
    assert_eq!(st_pub["status"]["change"]["title"], "e2e edit");
    assert_eq!(fs::read(&wf1).unwrap(), wf1_before);

    // 4. Land w1, sync w2 to catch up, and verify `status` writes neither disk file nor DB.
    assert!(landed(&lab.ok(&w1, &["land", "-m", "land e2e"])));
    lab.settle();
    let synced_w2 = lab.ok(&w2, &["sync"]);
    assert_eq!(synced_w2["behind"], false, "{synced_w2}");
    assert_eq!(lab.read(&w2, "f.txt"), "line1\nline2-by-w1\nline3\n");

    let wf2 = work_json(&lab, &w2);
    let wf2_before = fs::read(&wf2).unwrap();
    let conn = db(&lab);
    let dv_before = data_version(&conn);
    let st_w2 = lab.quiet(&w2, &["status", "--no-plugins"]);
    assert_eq!(st_w2["behind"], false, "{st_w2}");
    assert_eq!(
        fs::read(&wf2).unwrap(),
        wf2_before,
        "status must not write aigit-work.json"
    );
    assert_eq!(
        data_version(&conn),
        dv_before,
        "status must not write state.db"
    );
}

#[test]
fn init_and_connect_disable_maintenance_auto_and_keep_user_value() {
    let lab = Lab::empty("maint-auto-config");
    let repo = lab.repo();
    fs::create_dir_all(&repo).unwrap();
    lab.git(&repo, &["init", "-q", "-b", "main"]);
    lab.write(&repo, "f.txt", "1\n");
    lab.git(&repo, &["add", "f.txt"]);

    let commit_runs_maintenance = |dir: &Path, trace_name: &str, msg: &str| -> bool {
        let trace = lab.root.join(trace_name);
        let _ = fs::remove_file(&trace);
        let out = lab
            .command("git", dir)
            .args(["commit", "-q", "--allow-empty", "-m", msg])
            .env("GIT_TRACE2_EVENT", &trace)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        fs::read_to_string(&trace)
            .unwrap_or_default()
            .lines()
            .any(|l| l.contains("\"child_start\"") && l.contains("\"maintenance\""))
    };

    // Baseline: plain git commit launches `git maintenance run --auto`.
    assert!(
        commit_runs_maintenance(&repo, "trace-before.jsonl", "before-init"),
        "expected git commit to trigger maintenance before aigit init"
    );

    // 1. `aigit init` writes `maintenance.auto = false` and stops commit from launching it.
    lab.quiet(&repo, &["init"]);
    lab.quiet(&repo, &["queue", "run"]);
    assert_eq!(
        lab.git(&repo, &["config", "--local", "--get", "maintenance.auto"]),
        "false"
    );
    assert!(
        !commit_runs_maintenance(&repo, "trace-after.jsonl", "after-init"),
        "git commit must not trigger maintenance after aigit init"
    );

    // 2. Re-running `init` and `connect` (new and existing) fills in a missing `maintenance.auto`.
    lab.git(&repo, &["config", "--local", "--unset", "maintenance.auto"]);
    lab.quiet(&repo, &["init"]);
    assert_eq!(
        lab.git(&repo, &["config", "--local", "--get", "maintenance.auto"]),
        "false"
    );

    lab.git(&repo, &["config", "--local", "--unset", "maintenance.auto"]);
    let w1 = lab.connect("w1");
    assert_eq!(
        lab.git(&repo, &["config", "--local", "--get", "maintenance.auto"]),
        "false"
    );

    lab.git(&repo, &["config", "--local", "--unset", "maintenance.auto"]);
    lab.quiet(&repo, &["connect", w1.to_str().unwrap()]);
    assert_eq!(
        lab.git(&repo, &["config", "--local", "--get", "maintenance.auto"]),
        "false"
    );

    // 3. Explicit user value in local config is preserved and never mentioned in `status`.
    lab.git(&repo, &["config", "--local", "maintenance.auto", "true"]);
    lab.quiet(&repo, &["init"]);
    lab.quiet(&repo, &["connect", w1.to_str().unwrap()]);
    assert_eq!(
        lab.git(&repo, &["config", "--local", "--get", "maintenance.auto"]),
        "true"
    );
    let st_text = lab.text(&repo, &["status", "--no-plugins"]);
    assert!(!st_text.contains("maintenance"), "{st_text}");

    // 4. Explicit user value in global config is not shadowed by local config.
    let lab2 = Lab::empty("maint-auto-global");
    let gcfg = lab2.root.join("gitconfig");
    let old = fs::read_to_string(&gcfg).unwrap();
    fs::write(&gcfg, format!("{old}\n[maintenance]\n\tauto = true\n")).unwrap();
    let repo2 = lab2.repo();
    fs::create_dir_all(&repo2).unwrap();
    lab2.git(&repo2, &["init", "-q", "-b", "main"]);
    lab2.write(&repo2, "f.txt", "1\n");
    lab2.git(&repo2, &["add", "f.txt"]);
    lab2.git(&repo2, &["commit", "-q", "-m", "init"]);
    lab2.quiet(&repo2, &["init"]);
    lab2.quiet(&repo2, &["queue", "run"]);
    lab2.connect("w1");
    let (code, _) = lab2.git_code(&repo2, &["config", "--local", "--get", "maintenance.auto"]);
    assert_ne!(code, 0, "must not write local maintenance.auto over global");
    assert_eq!(
        lab2.git(&repo2, &["config", "--get", "maintenance.auto"]),
        "true"
    );
}

#[test]
fn connect_relative_parent_path_prints_simplified_absolute_path() {
    let lab = Lab::new("conn-simplified-path");
    let repo = lab.repo();

    let text = lab.text(&repo, &["connect", "../w1"]);
    let expected = lab.root.join("w1");
    let expected_str = expected.to_string_lossy();
    assert!(
        text.contains(&format!("已建好工作目录 {expected_str}（分支 aigit/w1）")),
        "connect output must simplify '../w1' to '{expected_str}':\n{text}"
    );
    assert!(
        !text.contains(".."),
        "connect output must not contain '..':\n{text}"
    );

    // JSON `path` also simplifies `..` (including with `worktree.useRelativePaths = true`).
    lab.git(&repo, &["config", "worktree.useRelativePaths", "true"]);
    let r2 = lab.ok(&repo, &["connect", "../w2"]);
    let expected2 = lab.root.join("w2");
    assert_eq!(r2["path"], expected2.to_string_lossy().as_ref(), "{r2}");
    assert!(!r2["path"].as_str().unwrap().contains(".."), "{r2}");
}
