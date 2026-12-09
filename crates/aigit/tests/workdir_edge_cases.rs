//! Edge cases for read-only request reconciliation (#13), workdir local state (#9),
//! and unified change-origin tracking (#19).
mod common;

use common::{Lab, MAIN, landed};
use serde_json::json;
use std::fs;

/// Create a landing commit directly on `refs/aigit/main` without going through
/// the center's queue (simulating remote fetch/push to `refs/aigit/main`).
fn advance_main_with_landing(lab: &Lab, change: &str, version: &str) -> String {
    let repo = lab.repo();
    let main = lab.main();
    let tree = lab.git(&repo, &["rev-parse", &format!("{version}^{{tree}}")]);
    let msg = format!("external land\n\nAigit-Change: {change}\nAigit-Version: {version}\n");
    let commit = lab.git(&repo, &["commit-tree", &tree, "-p", &main, "-m", &msg]);
    lab.git(&repo, &["update-ref", MAIN, &commit]);
    commit
}

// #13: 只读请求 changes / show / latest 在 refs/aigit/main 被外部更新后自动核对主干。
#[test]
fn readonly_requests_reconcile_main_updates() {
    for op in ["changes", "show", "latest"] {
        let lab = Lab::new(&format!("ro-rec-{op}"));
        lab.no_follow();
        let w = lab.connect("w1");
        lab.set_line(&w, "f.txt", 2, "two");
        let p = lab.quiet(&w, &["publish"]);
        let change = lab.change(&w);
        let version = p["published"].as_str().unwrap().to_string();

        // Advance `refs/aigit/main` directly with a landing commit (SQLite `last_main` is stale).
        let landed_main = advance_main_with_landing(&lab, &change, &version);

        match op {
            "changes" => {
                let r = lab.request(json!({"op": "changes", "all": false}));
                assert_eq!(r.code, 0, "{}", r.out);
                let items = r.json["changes"].as_array().unwrap();
                assert_eq!(items.len(), 1, "{items:?}");
                assert_eq!(items[0]["landed"], 1, "changes must reconcile: {}", r.out);
            }
            "show" => {
                let r = lab.request(json!({"op": "show", "id": change}));
                assert_eq!(r.code, 0, "{}", r.out);
                assert_eq!(r.json["main"], landed_main.as_str(), "{}", r.out);
                assert_eq!(
                    r.json["landed"][0]["main"],
                    landed_main.as_str(),
                    "show must reconcile: {}",
                    r.out
                );
            }
            "latest" => {
                // Close the change first, then put a revert commit directly on `refs/aigit/main`
                // so reconciling reopens the change; `latest` must observe the reopened state.
                let r = lab.request(json!({"op": "show", "id": change}));
                assert_eq!(r.code, 0, "{}", r.out);
                let r = lab.request(json!({"op": "close", "change": change, "reason": "landed"}));
                assert_eq!(r.code, 0, "{}", r.out);

                let repo = lab.repo();
                let prev_tree =
                    lab.git(&repo, &["rev-parse", &format!("{landed_main}~1^{{tree}}")]);
                let msg = format!("external revert\n\nAigit-Revert: {landed_main}\n");
                let rev = lab.git(
                    &repo,
                    &["commit-tree", &prev_tree, "-p", &landed_main, "-m", &msg],
                );
                lab.git(&repo, &["update-ref", MAIN, &rev]);

                let r = lab.request(json!({"op": "latest", "ids": [change]}));
                assert_eq!(r.code, 0, "{}", r.out);
                assert_eq!(
                    r.json["changes"][0]["change"]["state"], "open",
                    "latest must reconcile reopened change: {}",
                    r.out
                );
            }
            _ => unreachable!(),
        }
    }
}

// #9-1: 改动被外部 close 后，工作目录文件未再修改时再次 publish 应另开新改动，不能卡死在 published: null。
#[test]
fn publish_recovers_after_external_close_without_new_edits() {
    let lab = Lab::new("pub-ext-close");
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "two");
    let first = lab.ok(&w, &["publish"]);
    let c1 = first["status"]["change"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(first["published"].is_string(), "{first}");

    // Close the change from outside without touching `w`.
    lab.ok(&lab.repo(), &["close", &c1]);

    // Running `publish` again without editing any file must open a new change.
    let second = lab.ok(&w, &["publish"]);
    assert!(
        second["published"].is_string(),
        "must publish a new change instead of getting stuck: {second}"
    );
    let c2 = second["status"]["change"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_ne!(c2, c1, "must open a fresh change: {second}");
    assert_eq!(second["status"]["change"]["state"], "open", "{second}");
}

// #9-2: 改动已被外部关闭，或首次发布崩溃从未入库时，文件回到主干内容后不能误报 closed。
#[test]
fn end_if_done_does_not_misreport_closed_for_already_closed_or_missing_change() {
    // Case A: closed from elsewhere, then files reverted to match main.
    let lab = Lab::new("done-already-closed");
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "two");
    lab.ok(&w, &["publish"]);
    let c1 = lab.change(&w);
    lab.ok(&lab.repo(), &["close", &c1]);
    lab.set_line(&w, "f.txt", 2, "2");

    let r = lab.ok(&w, &["publish"]);
    assert!(
        r["closed"].is_null(),
        "must not misreport closing an already-closed change: {r}"
    );
    assert!(r["published"].is_null(), "{r}");
    assert!(r["status"].is_null(), "local state must be forgotten: {r}");

    // Case B: local state remembers a change id that never reached the center.
    let lab = Lab::new("done-missing-change");
    let w = lab.connect("w1");
    let gitdir = lab.git(&w, &["rev-parse", "--absolute-git-dir"]);
    std::fs::write(
        std::path::Path::new(&gitdir).join("aigit-work.json"),
        r#"{"change":"0123456789abcdef0123456789abcdef"}"#,
    )
    .unwrap();

    let r = lab.ok(&w, &["sync"]);
    assert!(
        r["closed"].is_null(),
        "must not misreport closing a nonexistent change: {r}"
    );
    assert!(r["status"].is_null(), "local state must be forgotten: {r}");
}

// #9-3: `base()` 因用户手动切走 HEAD 清理 `merging` 时，同步按冲突标记清理 `unresolved`，不再永久阻塞跟随。
#[test]
fn base_clearing_merging_also_clears_resolved_unresolved_list() {
    let lab = Lab::new("base-clear-unres");
    lab.no_follow();
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    // Advance main once so there is an earlier ancestor M0 before M1.
    let m0 = lab.main();
    lab.write(&w2, "seed.txt", "seed\n");
    lab.ok(&w2, &["land"]);
    lab.ok(&w1, &["sync"]);

    // Create a conflict on f.txt line 5 and run `aigit merge` in w1 to populate merging + unresolved.
    lab.set_line(&w1, "f.txt", 5, "w1 five");
    lab.set_line(&w2, "f.txt", 5, "w2 five");
    lab.ok(&w2, &["land"]);
    let merged = lab.ok(&w1, &["merge"]);
    assert_eq!(merged["unresolved"], json!(["f.txt"]), "{merged}");

    // User manually resets w1 back to M0 (not a descendant of merging.head), wiping conflict markers.
    lab.git(&w1, &["reset", "-q", "--hard", &m0]);

    let st = lab.ok(&w1, &["status"]);
    assert_eq!(
        st["unresolved"],
        json!([]),
        "unresolved must be cleared once markers are gone and merging is discarded: {st}"
    );

    // Re-enable follow: a new landing must now be able to spread into w1 (not stuck in midway()).
    lab.git(&lab.repo(), &["config", "--unset", "aigit.follow"]);
    lab.write(&w2, "after.txt", "after\n");
    lab.ok(&w2, &["land"]);
    lab.settle();
    assert_eq!(
        lab.git(&w1, &["rev-parse", "HEAD"]),
        lab.main(),
        "w1 must no longer be blocked from catching up"
    );
}

// #19-1: 发布不再写 meta["dir:*"]。落地关闭后再 revert 重开的改动不属于哪个目录
// （`origins.attached` 在关闭时清掉，revert 不置回，wdfixk M1/M2），删掉原来的目录
// 也不会把它当“目录没了”关掉；哪个目录再发它一版才又归那个目录。
#[test]
fn origins_only_no_dir_meta_and_reopened_change_stays_open_when_gone() {
    let lab = Lab::new("origins-only");
    let repo = lab.repo();
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "two");
    lab.ok(&w, &["publish"]);

    // No `dir:*` rows should be written to `meta` on publish either.
    let db = rusqlite::Connection::open(lab.data().join("state.db")).unwrap();
    let dir_meta_count: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM meta WHERE key LIKE 'dir:%'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(dir_meta_count, 0, "CLI must not write meta[\"dir:*\"]");
    drop(db);

    let landed = lab.ok(&w, &["land"]);
    let change = landed["entry"]["change"].as_str().unwrap().to_string();
    lab.settle();

    // Revert the landing so the change reopens even after `forget()` ran on `w`.
    let rev = lab.ok(&repo, &["revert", &change]);
    assert_eq!(rev["entry"]["state"], "landed", "{rev}");
    lab.settle();
    let st = lab.request(json!({"op": "status", "change": change}));
    assert_eq!(st.json["change"]["state"], "open", "{}", st.out);

    // Removing the worktree leaves the reopened change open: no directory has it.
    lab.git(
        &repo,
        &["worktree", "remove", "--force", w.to_str().unwrap()],
    );
    lab.ok(&repo, &["status"]);
    let st = lab.request(json!({"op": "status", "change": change}));
    assert_eq!(
        st.json["change"]["state"], "open",
        "a reopened change nobody took up again is not closed as gone: {}",
        st.out
    );
}

// #19-2: 旧中心里已有的 meta["dir:<change>"]（新版 JSON 和早于 a7409bf 的纯路径）在首次打开时一次性迁入 origins 并清掉。
#[test]
fn legacy_dir_meta_migrates_into_origins_and_clears_meta() {
    let lab = Lab::new("origins-migrate");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    let w2 = lab.connect("w2");
    lab.set_line(&w1, "f.txt", 2, "one");
    lab.set_line(&w2, "f.txt", 8, "two");
    lab.ok(&w1, &["publish"]);
    lab.ok(&w2, &["publish"]);
    let c1 = lab.change(&w1);
    let c2 = lab.change(&w2);
    let gitdir1 = lab.git(&w1, &["rev-parse", "--absolute-git-dir"]);
    let gitdir2 = lab.git(&w2, &["rev-parse", "--absolute-git-dir"]);
    let dir_id1 = std::fs::read_to_string(std::path::Path::new(&gitdir1).join("aigit-dir-id"))
        .unwrap()
        .trim()
        .to_string();

    // Simulate an old center: clear `origins` and `dir_meta_migrated` and insert both
    // legacy `meta["dir:*"]` formats plus an orphan row for a nonexistent change.
    let db = rusqlite::Connection::open(lab.data().join("state.db")).unwrap();
    db.execute("DELETE FROM origins", []).unwrap();
    db.execute("DELETE FROM meta WHERE key='dir_meta_migrated'", [])
        .unwrap();
    db.execute(
        "INSERT OR REPLACE INTO meta(key, value) VALUES(?1, ?2)",
        rusqlite::params![
            format!("dir:{c1}"),
            json!({"dir": "worktrees/w1", "id": dir_id1}).to_string()
        ],
    )
    .unwrap();
    db.execute(
        "INSERT OR REPLACE INTO meta(key, value) VALUES(?1, ?2)",
        rusqlite::params![format!("dir:{c2}"), gitdir2],
    )
    .unwrap();
    db.execute(
        "INSERT OR REPLACE INTO meta(key, value) VALUES('dir:deadbeefdeadbeef', '{\"dir\":\"worktrees/missing\"}')",
        [],
    )
    .unwrap();
    drop(db);

    // Any command triggers migration via `close_gone`; both open changes stay open while dirs exist.
    lab.ok(&repo, &["ls"]);
    let db = rusqlite::Connection::open(lab.data().join("state.db")).unwrap();
    let remaining_meta: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM meta WHERE key LIKE 'dir:%'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let migrated_origins: i64 = db
        .query_row("SELECT COUNT(*) FROM origins", [], |r| r.get(0))
        .unwrap();
    assert_eq!(remaining_meta, 0, "legacy dir:* meta must be cleaned up");
    assert_eq!(
        migrated_origins, 2,
        "only existing changes should migrate into origins"
    );
    drop(db);

    // Removing both worktrees closes both migrated changes as `gone`.
    for w in [&w1, &w2] {
        lab.git(
            &repo,
            &["worktree", "remove", "--force", w.to_str().unwrap()],
        );
    }
    for c in [&c1, &c2] {
        let st = lab.request(json!({"op": "status", "change": c}));
        assert_eq!(st.json["change"]["state"], "closed", "{}", st.out);
        assert_eq!(st.json["change"]["close_reason"], "gone", "{}", st.out);
    }
}

// #19-3: `aigit dirs` 对未传 `--title` 的改动显示中心标题（不为 null），且不把外部已关闭的改动报为进行中。
#[test]
fn dirs_shows_kernel_title_and_hides_externally_closed_changes() {
    let lab = Lab::new("dirs-truth");
    let repo = lab.repo();
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "two");
    lab.ok(&w, &["publish"]);
    let change = lab.change(&w);

    let row_of = |listed: &serde_json::Value| {
        listed["dirs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| std::path::Path::new(r["dir"].as_str().unwrap_or("")) == w)
            .cloned()
            .unwrap()
    };

    // Without `--title`, `aigit dirs` must still display the change's title from the center (`w1`).
    let listed = lab.ok(&repo, &["dirs"]);
    let row = row_of(&listed);
    assert_eq!(row["change"], change.as_str(), "{row}");
    assert_eq!(
        row["title"], "w1",
        "dirs must fill title from center when --title was not passed: {row}"
    );

    // After closing externally, `aigit dirs` must not claim the closed change is still active.
    lab.ok(&repo, &["close", &change]);
    let listed = lab.ok(&repo, &["dirs"]);
    let row = row_of(&listed);
    assert!(
        row["change"].is_null(),
        "dirs must not show externally closed change as active: {row}"
    );
    assert!(row["title"].is_null(), "{row}");
}

// M20: `aigit merge` 解完冲突后只跑 `aigit publish`（不跑 `sync`）也能完成 `finalize` 清掉 `merging`，
// 不挡住后续 `spread`/`#30` 与主检出 `mirror::follow`；`merging` 未收尾时 `status` JSON 与文本都要显式报告。
#[test]
fn resolved_merge_finished_by_publish_and_pending_merging_shown_in_status() {
    // Case A: main checkout resolves conflict with `merge` -> edit -> `publish` -> `enqueue` -> `queue run`.
    let lab = Lab::new("m20-main-publish-after-merge");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    lab.set_line(&repo, "f.txt", 5, "main five");
    lab.set_line(&w1, "f.txt", 5, "w1 five");
    assert!(landed(&lab.ok(&w1, &["land"])));
    lab.settle();

    let merged = lab.ok(&repo, &["merge"]);
    assert_eq!(merged["unresolved"], json!(["f.txt"]), "{merged}");
    assert!(
        merged["merging"].is_string(),
        "merge must report merging in JSON: {merged}"
    );

    // Resolve markers and run ONLY `publish` (no `sync`).
    lab.set_line(&repo, "f.txt", 5, "both five");
    let pub_r = lab.ok(&repo, &["publish"]);
    assert!(
        pub_r["merging"].is_null(),
        "publish after resolving merge must finalize merging: {pub_r}"
    );
    assert_eq!(pub_r["unresolved"], json!([]), "{pub_r}");
    assert_eq!(pub_r["behind"], false, "{pub_r}");

    // Enqueue and run queue: main checkout catches up cleanly, closes change (#30), no branch_apart.
    let c1 = pub_r["status"]["change"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let v = pub_r["published"].as_str().unwrap().to_string();
    let enq = lab.request(json!({"op": "enqueue", "change": c1, "version": v}));
    assert_eq!(enq.code, 0, "{}", enq.out);
    lab.quiet(&repo, &["queue", "run"]);

    let st = lab.ok(&repo, &["status", "--no-plugins"]);
    assert!(st["merging"].is_null(), "{st}");
    assert!(
        st["status"].is_null(),
        "change must auto-close via #30: {st}"
    );
    assert_eq!(st["mirror"]["state"], "level", "{st}");
    assert_eq!(
        lab.ok(&repo, &["show", &c1])["change"]["close_reason"],
        "landed"
    );

    // Case B: interrupted merge (`merge_index` failpoint leaves `merging` with empty `unresolved`):
    // `status` JSON and text both report `merging`, and idle `catch_up` can finish it.
    let lab = Lab::new("m20-status-merging");
    lab.no_follow();
    let repo = lab.repo();
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    lab.set_line(&w1, "f.txt", 2, "w1-two");
    lab.set_line(&w2, "f.txt", 9, "w2-nine");
    assert!(landed(&lab.ok(&w2, &["land"])));
    let m1 = lab.main();

    let died = lab.run(&w1, &["sync"], &[("AIGIT_FAILPOINT", "merge_index")], None);
    assert_eq!(died.code, 86, "{} {}", died.out, died.err);

    let st = lab.ok(&w1, &["status", "--no-plugins"]);
    assert_eq!(
        st["merging"],
        json!(m1),
        "status JSON must expose pending merging commit: {st}"
    );
    let txt = lab.text(&w1, &["status", "--no-plugins"]);
    assert!(
        txt.contains("HEAD 还没跟上") && txt.contains("aigit sync"),
        "status text must mention pending merging: {txt}"
    );

    // Re-enabling follow and advancing main lets catch_up finalize the resolved merging state.
    lab.git(&repo, &["config", "--unset", "aigit.follow"]);
    lab.write(&w2, "extra.txt", "extra\n");
    assert!(landed(&lab.ok(&w2, &["land"])));
    lab.settle();
    assert_eq!(lab.git(&w1, &["rev-parse", "HEAD"]), lab.main());
    assert!(lab.ok(&w1, &["status", "--no-plugins"])["merging"].is_null());
}

// L13: `git worktree move` 移动工作目录后，`show.dir.gone` 必须按 `<git_dir>/gitdir` 的实际路径判为 `false`；
// 真正删掉移动后的目录后，`show.dir.gone` 才为 `true`。
#[test]
fn show_dir_gone_follows_git_worktree_move() {
    let lab = Lab::new("l13-worktree-move");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    lab.set_line(&w1, "f.txt", 2, "moved-edit");
    lab.ok(&w1, &["publish"]);
    let c1 = lab.change(&w1);

    let w1_moved = lab.root.join("w1-moved");
    lab.git(
        &repo,
        &[
            "worktree",
            "move",
            w1.to_str().unwrap(),
            w1_moved.to_str().unwrap(),
        ],
    );

    let shown = lab.ok(&repo, &["show", &c1]);
    assert_eq!(shown["change"]["state"], "open", "{shown}");
    assert_eq!(
        shown["dir"]["gone"], false,
        "dir.gone must be false after git worktree move: {shown}"
    );

    // Deleting the moved directory without pruning must now report dir.gone = true.
    fs::remove_dir_all(&w1_moved).unwrap();
    let shown_after_rm = lab.ok(&repo, &["show", &c1]);
    assert_eq!(
        shown_after_rm["dir"]["gone"], true,
        "dir.gone must be true after removing moved worktree directory: {shown_after_rm}"
    );
}

// #20: 多提交 cherry-pick/revert 留下的 sequencer 目录应被 workdir::git_busy 识别，
// 阻止 publish/sync 闯入半途的 git 操作。
#[test]
fn sequencer_blocks_publish_and_sync() {
    let lab = Lab::new("git-busy-sequencer");
    let w1 = lab.connect("w1");
    let gitdir = std::path::PathBuf::from(lab.git(&w1, &["rev-parse", "--absolute-git-dir"]));
    let seq = gitdir.join("sequencer");
    fs::create_dir_all(&seq).unwrap();

    for cmd in ["publish", "sync"] {
        let r = lab.run(&w1, &[cmd, "--json"], &[], None);
        assert_eq!(r.code, 1, "{cmd}: {}", r.out);
        assert_eq!(r.json["error"], "git_busy", "{cmd}: {}", r.out);
        assert_eq!(r.json["data"]["operation"], "sequencer", "{cmd}: {}", r.out);
    }

    fs::remove_dir_all(&seq).unwrap();
    lab.set_line(&w1, "f.txt", 2, "after-sequencer");
    let ok = lab.ok(&w1, &["publish"]);
    assert!(ok["published"].is_string(), "{ok}");
}
