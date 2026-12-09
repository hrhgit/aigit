//! Workdir `--title` / `--label` handling across external close (review #17, M15, M16),
//! clearing labels on `WorkDir::forget()` (review #23), empty `--title ""` (L6),
//! and stale/`worked_here()` description recovery (L12).
mod common;

use common::{Lab, landed};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};

fn work_json_path(lab: &Lab, dir: &Path) -> PathBuf {
    PathBuf::from(lab.git(dir, &["rev-parse", "--absolute-git-dir"])).join("aigit-work.json")
}

fn read_work_json(lab: &Lab, dir: &Path) -> Value {
    serde_json::from_slice(&fs::read(work_json_path(lab, dir)).unwrap()).unwrap()
}

// #23 + L7: 改动经阻塞 land、`#30` catch_up、`close`、`new`、`abandon` 结束后，
// 旧标签必须全部清空，不能泄漏到同目录的下一个新改动。
#[test]
fn forget_clears_labels_across_land_catch_up_close_new_and_abandon() {
    let lab = Lab::new("labels-after-forget");
    let w1 = lab.connect("w1");

    // Case A: blocking `land`.
    lab.set_line(&w1, "f.txt", 2, "two");
    lab.ok(&w1, &["publish", "--label", "env=prod", "--label", "a=1"]);
    assert!(landed(&lab.ok(&w1, &["land"])));
    lab.settle();

    lab.write(&w1, "g.txt", "next change\n");
    let pub2 = lab.ok(&w1, &["publish"]);
    let c2 = pub2["status"]["change"]["id"].as_str().unwrap().to_string();
    let shown = lab.ok(&lab.repo(), &["show", &c2]);
    assert_eq!(
        shown["version"]["labels"],
        json!({}),
        "labels from previous landed change must not leak into next change: {shown}"
    );

    // Case B: `#30` auto-close via `catch_up`.
    lab.set_line(&w1, "f.txt", 3, "three");
    lab.ok(&w1, &["publish", "--label", "tier=canary"]);
    lab.quiet(&w1, &["land", "--no-wait"]);
    lab.ok(&lab.repo(), &["queue", "run"]);

    lab.write(&w1, "h.txt", "after catchup\n");
    let pub3 = lab.ok(&w1, &["publish"]);
    let c3 = pub3["status"]["change"]["id"].as_str().unwrap().to_string();
    let shown3 = lab.ok(&lab.repo(), &["show", &c3]);
    assert_eq!(
        shown3["version"]["labels"],
        json!({}),
        "labels after catch_up auto-close must not leak: {shown3}"
    );

    // Case C: `aigit close`.
    lab.ok(&w1, &["publish", "--label", "via=close"]);
    lab.ok(&w1, &["close"]);
    lab.write(&w1, "i.txt", "after close\n");
    let c4 = lab.ok(&w1, &["publish"])["status"]["change"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        lab.ok(&lab.repo(), &["show", &c4])["version"]["labels"],
        json!({})
    );

    // Case D: `aigit new`.
    lab.ok(&w1, &["publish", "--label", "via=new"]);
    lab.ok(&w1, &["new"]);
    let c5 = lab.ok(&w1, &["publish"])["status"]["change"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        lab.ok(&lab.repo(), &["show", &c5])["version"]["labels"],
        json!({})
    );

    // Case E: `aigit abandon`.
    lab.ok(&w1, &["publish", "--label", "via=abandon"]);
    lab.ok(&w1, &["abandon"]);
    lab.write(&w1, "j.txt", "after abandon\n");
    let c6 = lab.ok(&w1, &["publish"])["status"]["change"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        lab.ok(&lab.repo(), &["show", &c6])["version"]["labels"],
        json!({})
    );
}

// #17 + #23 + L7: 改动被外部关闭后，本次 `publish`/`sync` 显式传入的 `--title` 和 `--label`
// 必须应用到新开的改动上，而旧改动遗留的标题和标签必须被清除；无文件改动时经 `CenterState::Closed`
// 提前识别，不给已关闭的旧改动留下孤儿版本引用。
#[test]
fn explicit_title_and_labels_survive_externally_closed_change() {
    let lab = Lab::new("title-after-ext-close");
    let repo = lab.repo();
    let w1 = lab.connect("w1");

    // 1. `publish` after external close with new edits.
    lab.set_line(&w1, "f.txt", 2, "two");
    lab.ok(
        &w1,
        &["publish", "--title", "old-title", "--label", "old=1"],
    );
    let c1 = lab.change(&w1);
    lab.ok(&repo, &["close", &c1]);

    lab.set_line(&w1, "f.txt", 3, "three");
    let p2 = lab.ok(
        &w1,
        &["publish", "--title", "fresh-title", "--label", "fresh=2"],
    );
    let c2 = p2["status"]["change"]["id"].as_str().unwrap().to_string();
    assert_ne!(c2, c1);
    assert_eq!(
        p2["status"]["change"]["title"], "fresh-title",
        "explicit --title must not be wiped by forget(): {p2}"
    );
    assert_eq!(
        p2["status"]["version"]["labels"],
        json!({"fresh": "2"}),
        "old labels must be cleared while new --label survives: {p2}"
    );

    // 2. `publish` after external close WITHOUT new file edits (CenterState::Closed path).
    let c2_refs_before = lab.git(&repo, &["for-each-ref", &format!("refs/aigit/v/{c2}/")]);
    lab.ok(&repo, &["close", &c2]);
    let p3 = lab.ok(
        &w1,
        &["publish", "--title", "fresh-no-edit", "--label", "k=v"],
    );
    let c3 = p3["status"]["change"]["id"].as_str().unwrap().to_string();
    assert_ne!(c3, c2);
    assert_eq!(
        p3["status"]["change"]["title"], "fresh-no-edit",
        "explicit --title on unchanged files after external close must survive: {p3}"
    );
    assert_eq!(p3["status"]["version"]["labels"], json!({"k": "v"}), "{p3}");
    let c2_refs_after = lab.git(&repo, &["for-each-ref", &format!("refs/aigit/v/{c2}/")]);
    assert_eq!(
        c2_refs_after, c2_refs_before,
        "CenterState::Closed must not leave an orphan ref under closed change {c2}"
    );

    // 3. `sync` after external close (adopt path).
    lab.ok(&repo, &["close", &c3]);
    let s4 = lab.ok(
        &w1,
        &["sync", "--title", "fresh-sync", "--label", "mode=sync"],
    );
    let c4 = s4["status"]["change"]["id"].as_str().unwrap().to_string();
    assert_ne!(c4, c3);
    assert_eq!(
        s4["status"]["change"]["title"], "fresh-sync",
        "explicit --title on sync after external close must survive: {s4}"
    );
    assert_eq!(
        s4["status"]["version"]["labels"],
        json!({"mode": "sync"}),
        "{s4}"
    );
}

// M15: `land` 暂停期间外部关闭+新建文件、`sync` 合并窗口外部关闭、`end_if_done` 撤回文件、
// 干净目录失败 `land` 都不能把旧 `--title`/`--label` 复活或泄漏进 `aigit-work.json`。
#[test]
fn describe_flags_never_resurrect_or_leak_into_clean_or_unrelated_changes() {
    let lab = Lab::new("m15-no-leak");
    let repo = lab.repo();
    let w1 = lab.connect("w1");

    // 1. Blocking `land --title ... --label ...` paused at `landed` while c1 is closed
    //    externally and a brand-new unrelated file is created.
    //    Drive `queue run` explicitly without `AIGIT_TEST_PAUSE` so `queue/runner.rs`'s
    //    own `"landed"` pause point is not triggered in the background runner.
    lab.set_line(&w1, "f.txt", 2, "two");
    let gate = lab.root.join("land-gate");
    fs::create_dir_all(&gate).unwrap();
    let pause = format!("landed={}", gate.display());
    let land_res = std::thread::scope(|s| {
        let landing = s.spawn(|| {
            lab.run(
                &w1,
                &[
                    "land",
                    "--title",
                    "LANDED-TITLE",
                    "--label",
                    "landed=secret",
                ],
                &[
                    ("AIGIT_NO_RUNNER", "1"),
                    ("AIGIT_TEST_PAUSE", pause.as_str()),
                ],
                None,
            )
        });
        lab.wait_until("land enqueued request", || {
            !lab.quiet(&repo, &["queue", "ls"])["entries"]
                .as_array()
                .unwrap()
                .is_empty()
                || landing.is_finished()
        });
        lab.quiet(&repo, &["queue", "run"]);
        lab.wait_until("land paused after landing", || {
            gate.join("reached").exists() || landing.is_finished()
        });
        assert!(
            gate.join("reached").exists(),
            "landed pause must be reached"
        );
        let cid = read_work_json(&lab, &w1)["change"]
            .as_str()
            .unwrap()
            .to_string();
        lab.ok(&repo, &["close", &cid]);
        lab.write(&w1, "brand_new.txt", "unrelated\n");
        fs::write(gate.join("go"), "").unwrap();
        landing.join().unwrap()
    });
    assert_eq!(land_res.code, 0, "{} {}", land_res.out, land_res.err);
    lab.settle();
    let new_change = lab.ok(&w1, &["status"]);
    assert_ne!(
        new_change["status"]["change"]["title"], "LANDED-TITLE",
        "post-land sync must not hijack brand_new change with landed title: {new_change}"
    );
    assert_eq!(
        new_change["status"]["version"]["labels"],
        json!({}),
        "post-land sync must not leak landed labels into brand_new change: {new_change}"
    );

    // 2. `sync --title ... --label ...` paused at `merge` while c2 is externally closed.
    let w2 = lab.connect("w2");
    let w3 = lab.connect("w3");
    lab.set_line(&w2, "f.txt", 9, "nine");
    let gate2 = lab.root.join("merge-gate");
    fs::create_dir_all(&gate2).unwrap();
    let pause2 = format!("merge={}", gate2.display());
    // Advance main on a different line of `f.txt` so `spread` leaves `w2` behind
    // and `w2 sync` enters the `merge` pause after publishing v1.
    lab.set_line(&w3, "f.txt", 1, "one-w3");
    assert!(landed(&lab.ok(&w3, &["land"])));
    lab.settle();
    let sync_res = std::thread::scope(|s| {
        let syncing = s.spawn(|| {
            lab.run(
                &w2,
                &["sync", "--title", "SYNC-LEAK", "--label", "sl=1"],
                &[("AIGIT_TEST_PAUSE", pause2.as_str())],
                None,
            )
        });
        lab.wait_until("sync paused at merge", || {
            gate2.join("reached").exists() || syncing.is_finished()
        });
        assert!(
            gate2.join("reached").exists(),
            "merge pause must be reached"
        );
        let cid2 = read_work_json(&lab, &w2)["change"]
            .as_str()
            .unwrap()
            .to_string();
        lab.ok(&repo, &["close", &cid2]);
        fs::write(gate2.join("go"), "").unwrap();
        syncing.join().unwrap()
    });
    assert_eq!(sync_res.code, 0, "{} {}", sync_res.out, sync_res.err);
    assert_ne!(
        sync_res.json["status"]["change"]["title"], "SYNC-LEAK",
        "post-merge round must not resurrect SYNC-LEAK after external close: {}",
        sync_res.out
    );
    assert_eq!(
        sync_res.json["status"]["version"]["labels"],
        json!({}),
        "post-merge round must not resurrect sl=1 after external close: {}",
        sync_res.out
    );
    // Revert w2's edit and verify clean workdir holds no leaked title/labels.
    lab.ok(&w2, &["abandon"]);

    // 3. `end_if_done`: edits reverted back to main, both open and externally closed.
    for ext_close in [false, true] {
        lab.set_line(&w2, "f.txt", 4, "four");
        lab.ok(&w2, &["publish"]);
        let cid = lab.change(&w2);
        if ext_close {
            lab.ok(&repo, &["close", &cid]);
        }
        lab.git(&w2, &["checkout", "-q", "--", "f.txt"]);
        lab.ok(&w2, &["publish", "--title", "LEAK-END", "--label", "le=1"]);
        let st = read_work_json(&lab, &w2);
        assert!(st["change"].is_null(), "ext_close={ext_close}: {st}");
        assert!(st["title"].is_null(), "ext_close={ext_close}: {st}");
        assert_eq!(st["labels"], json!({}), "ext_close={ext_close}: {st}");
    }

    // 4. Clean directory running failing `land --title FAIL-LAND --label fl=1`.
    let failed = lab.run(
        &w2,
        &["land", "--title", "FAIL-LAND", "--label", "fl=1"],
        &[],
        None,
    );
    assert_eq!(failed.code, 1, "{}", failed.out);
    assert_eq!(failed.json["error"], "nothing", "{}", failed.out);
    let st = read_work_json(&lab, &w2);
    assert!(st["title"].is_null(), "failed land leaked title: {st}");
    assert_eq!(st["labels"], json!({}), "failed land leaked labels: {st}");
}

// M16: 被拒或失败的命令不得把 `--title`/`--label` 写进 `aigit-work.json`，
// 更不能把从未用过 aigit 的普通 `git worktree` 错标成 `is_ours` 导致后续 `spread` 篡改其工作树。
#[test]
fn failed_command_with_describe_does_not_enlist_plain_worktree_or_pollute_state() {
    let lab = Lab::new("m16-plain-wt");
    let repo = lab.repo();
    let plain = lab.root.join("plain");
    lab.git(
        &repo,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "plain",
            plain.to_str().unwrap(),
        ],
    );
    let wf = work_json_path(&lab, &plain);
    assert!(
        !wf.exists(),
        "plain worktree starts without aigit-work.json"
    );

    let failed = lab.run(
        &plain,
        &[
            "publish",
            "--path",
            "../outside",
            "--title",
            "DIRTY-TITLE",
            "--label",
            "d=1",
        ],
        &[],
        None,
    );
    assert_eq!(failed.code, 1, "{}", failed.out);
    assert_eq!(failed.json["error"], "path", "{}", failed.out);
    assert!(
        !wf.exists(),
        "failed publish must not create aigit-work.json on a plain git worktree"
    );

    // Another workdir lands a new file: spread must leave the plain worktree untouched.
    let w1 = lab.connect("w1");
    lab.write(&w1, "from_w1.txt", "hello\n");
    lab.quiet(&w1, &["land", "--no-wait"]);
    lab.ok(&repo, &["queue", "run"]);
    assert!(
        !plain.join("from_w1.txt").exists(),
        "spread must not touch plain git worktree after failed publish"
    );

    // On an enlisted workdir, a crashed snapshot must not persist new title/labels either.
    lab.set_line(&w1, "f.txt", 2, "two");
    lab.ok(&w1, &["publish", "--title", "KEEP", "--label", "k=keep"]);
    lab.set_line(&w1, "f.txt", 3, "three");
    let crashed = lab.run(
        &w1,
        &["publish", "--title", "CRASHED", "--label", "k=bad"],
        &[("AIGIT_FAILPOINT", "publish_full_index")],
        None,
    );
    assert_eq!(crashed.code, 86);
    let st = read_work_json(&lab, &w1);
    assert_eq!(st["title"], "KEEP", "{st}");
    assert_eq!(st["labels"], json!({"k": "keep"}), "{st}");
}

// L6: `--title ""` 与 `aigit new ""` 一致，都在 `aigit-work.json` 中归一化存 `null`
// 并将中心标题恢复为默认分支/目录名。
#[test]
fn empty_title_flag_normalizes_to_null_like_new_empty() {
    let lab = Lab::new("l6-empty-title");
    let w1 = lab.connect("w1");
    lab.set_line(&w1, "f.txt", 2, "two");
    lab.ok(&w1, &["publish", "--title", "custom-title"]);
    assert_eq!(read_work_json(&lab, &w1)["title"], "custom-title");

    let cleared = lab.ok(&w1, &["publish", "--title", ""]);
    assert!(
        cleared["published"].is_string(),
        "empty --title must force publish: {cleared}"
    );
    assert_eq!(cleared["status"]["change"]["title"], "w1", "{cleared}");
    assert!(
        read_work_json(&lab, &w1)["title"].is_null(),
        "--title \"\" must store null in aigit-work.json: {}",
        read_work_json(&lab, &w1)
    );

    lab.ok(&w1, &["new", ""]);
    assert!(read_work_json(&lab, &w1)["title"].is_null());
}

// L12: (a) 同树 `stale` 断电恢复遇显式 `--title`/`--label` 时继续发布，不静默丢弃；
// (b) `aigit-work.json` 丢失经 `worked_here()` 恢复后从中心回填原 `title` 与 `labels`。
#[test]
fn stale_same_tree_honors_describe_and_worked_here_backfills_title_and_labels() {
    let lab = Lab::new("l12-recover-describe");
    let repo = lab.repo();
    let w1 = lab.connect("w1");

    // L12a: same-tree stale recovery with explicit --title / --label.
    lab.set_line(&w1, "f.txt", 2, "v1");
    lab.ok(&w1, &["publish", "--title", "first", "--label", "stage=1"]);
    let wf = work_json_path(&lab, &w1);
    let saved_v1 = fs::read(&wf).unwrap();
    lab.set_line(&w1, "f.txt", 2, "v2");
    lab.ok(&w1, &["publish", "--title", "second", "--label", "stage=2"]);
    // Rewind aigit-work.json back to v1 while files stay at v2's exact tree.
    fs::write(&wf, &saved_v1).unwrap();

    let updated = lab.ok(
        &w1,
        &[
            "publish",
            "--title",
            "recovered-title",
            "--label",
            "rec=yes",
        ],
    );
    assert!(
        updated["published"].is_string(),
        "same-tree stale recovery with explicit describe must publish: {updated}"
    );
    assert_eq!(
        updated["status"]["change"]["title"], "recovered-title",
        "{updated}"
    );
    assert_eq!(
        updated["status"]["version"]["labels"]["rec"], "yes",
        "{updated}"
    );

    // L12b: `aigit-work.json` lost -> `worked_here()` backfills title & labels from center.
    let w2 = lab.connect("w2");
    lab.set_line(&w2, "f.txt", 4, "w2-v1");
    lab.ok(
        &w2,
        &[
            "publish",
            "--title",
            "IMPORTANT-TITLE",
            "--label",
            "env=prod",
        ],
    );
    let wf2 = work_json_path(&lab, &w2);
    fs::remove_file(&wf2).unwrap();

    lab.ok(&w2, &["status"]);
    let recovered = read_work_json(&lab, &w2);
    assert_eq!(recovered["title"], "IMPORTANT-TITLE", "{recovered}");
    assert_eq!(recovered["labels"], json!({"env": "prod"}), "{recovered}");

    // Next plain publish preserves title & labels instead of clobbering with `w2` / `{}`.
    lab.set_line(&w2, "f.txt", 5, "w2-v2");
    let pub2 = lab.ok(&w2, &["publish"]);
    let c2 = pub2["status"]["change"]["id"].as_str().unwrap().to_string();
    let shown = lab.ok(&repo, &["show", &c2]);
    assert_eq!(shown["change"]["title"], "IMPORTANT-TITLE", "{shown}");
    assert_eq!(
        shown["version"]["labels"],
        json!({"env": "prod"}),
        "{shown}"
    );
}
