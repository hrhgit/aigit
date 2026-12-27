//! Integration tests for CLI UX fixes from multiux3:
//! - Finding 4-4: `aigit dirs --status` text displays reverted landings with shared wording
//! - Finding 4-6: `aigit revert <change-id>` falls back to trunk git history for remote landings
//! - Finding 4-1: `aigit status` text reports uncommitted working-tree edits read-only
//! - Finding 4-2: `aigit land` / `aigit revert` wait briefly for main checkout alignment
mod common;

use common::{Lab, landed};
use serde_json::json;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn git_stdin(lab: &Lab, dir: &Path, args: &[&str], stdin: &str) -> String {
    let mut child = Command::new("git")
        .current_dir(dir)
        .env("HOME", &lab.root)
        .env("GIT_CONFIG_GLOBAL", lab.root.join("gitconfig"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(stdin.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim_end().to_string()
}

/// Build a commit on `parent` setting `path` to `content` with `msg`.
fn commit_file(lab: &Lab, parent: &str, path: &str, content: &str, msg: &str) -> String {
    let repo = lab.repo();
    let blob = git_stdin(lab, &repo, &["hash-object", "-w", "--stdin"], content);
    let entries = lab.git(&repo, &["ls-tree", parent]);
    let mut lines: Vec<String> = entries
        .lines()
        .filter(|l| !l.ends_with(&format!("\t{path}")))
        .map(str::to_string)
        .collect();
    lines.push(format!("100644 blob {blob}\t{path}"));
    let tree = git_stdin(lab, &repo, &["mktree"], &(lines.join("\n") + "\n"));
    lab.git(&repo, &["commit-tree", &tree, "-p", parent, "-m", msg])
}

/// Create a remote landing commit (whose version never existed in this center's
/// `changes`/`versions` tables) and advance shared trunk to it via `op: "advance"`.
fn advance_remote_landing(
    lab: &Lab,
    parent: &str,
    path: &str,
    content: &str,
    title: &str,
    change: &str,
    version: &str,
) -> String {
    let msg = format!("{title}\n\nAigit-Change: {change}\nAigit-Version: {version}\n");
    let commit = commit_file(lab, parent, path, content, &msg);
    let adv = lab.request(json!({
        "op": "advance",
        "commit": commit,
        "shared": true,
    }));
    assert_eq!(adv.code, 0, "advance shared: {} {}", adv.out, adv.err);
    commit
}

fn work_gitdir(lab: &Lab, dir: &Path) -> PathBuf {
    PathBuf::from(lab.git(dir, &["rev-parse", "--absolute-git-dir"]))
}

// Finding 4-4: `aigit dirs --status` text shows reverted landing counts, newest
// title, landing/revert commits, and reason using the same wording as `status`.
#[test]
fn dirs_status_text_shows_reverted_landings_with_status_wording() {
    let lab = Lab::new("dirs-reverted-text");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    let w2 = lab.connect("w2");

    // First reverted landing in w1 (default reason).
    lab.write(&w1, "first.txt", "one\n");
    let land1 = lab.ok(&w1, &["land", "-m", "first landing"]);
    let l1 = land1["entry"]["candidate"].as_str().unwrap().to_string();
    lab.settle();
    let rev1 = lab.ok(&repo, &["revert", &l1]);
    let r1 = rev1["entry"]["candidate"].as_str().unwrap().to_string();
    lab.settle();

    // Wait for w1 to auto-close so it has NO active change (the post-revert idle state).
    lab.wait_until("w1 catches up and closes", || {
        lab.quiet(&w1, &["status", "--no-plugins"])["status"].is_null()
    });

    let dirs1 = lab.text(&repo, &["dirs", "--status"]);
    let expected1 = format!(
        "被撤回的落地（共 1 次）：“first landing”（落地 {}） 被 {} 撤回",
        &l1[..8],
        &r1[..8]
    );
    assert!(
        dirs1.contains(&expected1),
        "single reverted landing missing in dirs --status:\n{dirs1}"
    );
    assert!(
        !dirs1.contains("已撤回"),
        "dirs --status must match status wording without '已撤回':\n{dirs1}"
    );

    // Second reverted landing in w1 with multi-paragraph yield reason.
    let before_l2 = lab.main();
    lab.write(&w1, "second.txt", "two\n");
    let land2 = lab.ok(&w1, &["land", "-m", "desktop sets port to 9002"]);
    let l2 = land2["entry"]["candidate"].as_str().unwrap().to_string();
    lab.settle();
    let yield_msg = "让路：和共有主干上先到的落地改了同一处（second.txt），本机这几次落地先撤下\n\n内容没丢，在原来的落地提交里。\n\nAigit-Multi-Yield: m-test";
    let rev2 = lab.ok(&repo, &["revert", "--to", &before_l2, "-m", yield_msg]);
    let r2 = rev2["entry"]["candidate"].as_str().unwrap().to_string();
    lab.settle();
    lab.wait_until("w1 catches up after yield", || {
        lab.quiet(&w1, &["status", "--no-plugins"])["status"].is_null()
    });

    // Compare headline wording between `w1` `status` and `repo` `dirs --status`.
    let w1_status = lab.text(&w1, &["status", "--no-plugins"]);
    let dirs2 = lab.text(&repo, &["dirs", "--status"]);
    let shared_headline = format!(
        "“desktop sets port to 9002”（落地 {}） 被 {} 撤回：让路：和共有主干上先到的落地改了同一处（second.txt），本机这几次落地先撤下",
        &l2[..8],
        &r2[..8]
    );
    assert!(
        w1_status.contains(&shared_headline),
        "status missing headline:\n{w1_status}"
    );
    assert!(
        dirs2.contains(&format!("被撤回的落地（共 2 次，最新）：{shared_headline}")),
        "dirs --status missing shared summary:\n{dirs2}"
    );
    assert!(
        !dirs2.contains("Aigit-Multi-Yield"),
        "dirs --status must strip Aigit-* trailers:\n{dirs2}"
    );

    // Clean peer w2 has no reverted line.
    let w2_section = dirs2
        .split(&w2.to_string_lossy().into_owned())
        .nth(1)
        .expect("w2 present in dirs --status");
    assert!(
        !w2_section.contains("被撤回的落地"),
        "clean dir w2 must not show reverted line:\n{dirs2}"
    );
}

// Finding 4-6: `aigit revert <change-id>` falls back to reachable trunk git
// history when the change never existed in the local center (remote landing),
// handles side-branch merges, skips already-reverted landings, detects prefix
// ambiguity, and gives clear guidance when truly not found.
#[test]
fn revert_by_change_id_falls_back_to_trunk_for_remote_landings() {
    let lab = Lab::new("revert-remote-cid");
    let repo = lab.repo();

    // 1. Remote landing directly on first-parent trunk line (never published here).
    let base0 = lab.main();
    let cid1 = "91c0852d111111111111111111111111";
    let ver1 = "aaaa111111111111111111111111111111111111";
    let l1 = advance_remote_landing(
        &lab,
        &base0,
        "remote1.txt",
        "from desktop\n",
        "desktop adds remote1",
        cid1,
        ver1,
    );
    // Confirm local center does NOT know `cid1` via `op: "changes"`.
    let lookup = lab.request(json!({"op": "changes", "ids": [cid1]}));
    assert_eq!(lookup.json["changes"][0]["ok"], false, "{}", lookup.out);

    // Revert by 8-char uppercase prefix succeeds via trunk fallback!
    let r1 = lab.ok(&repo, &["revert", "91C0852D", "-m", "undo remote1"]);
    assert_eq!(r1["entry"]["state"], "landed", "{r1}");
    assert_eq!(r1["entry"]["reverts"], l1.as_str(), "{r1}");
    assert!(!repo.join("remote1.txt").exists());

    // Reverting the same already-reverted remote change again reports `not_found`.
    let r1_again = lab.run(&repo, &["revert", &cid1[..8]], &[], None);
    assert_ne!(r1_again.code, 0, "{}", r1_again.out);
    assert_eq!(r1_again.json["error"], "not_found", "{}", r1_again.out);
    assert_eq!(
        r1_again.json["message"], "主干上没有这次落地",
        "{}",
        r1_again.out
    );

    // 2. Remote landing on a merged side branch (not on `--first-parent` line).
    let before_merge = lab.main();
    let cid_side = "b2d4e6f8222222222222222222222222";
    let ver_side = "bbbb222222222222222222222222222222222222";
    let side_msg =
        format!("side remote landing\n\nAigit-Change: {cid_side}\nAigit-Version: {ver_side}\n");
    let side_commit = commit_file(&lab, &before_merge, "side.txt", "side\n", &side_msg);
    let local_main_commit = commit_file(&lab, &before_merge, "local_other.txt", "local\n", "local");
    let side_tree = lab.git(&repo, &["rev-parse", &format!("{side_commit}^{{tree}}")]);
    let merge_commit = lab.git(
        &repo,
        &[
            "commit-tree",
            &side_tree,
            "-p",
            &local_main_commit,
            "-p",
            &side_commit,
            "-m",
            "merge remote side branch",
        ],
    );
    let adv_merge = lab.request(json!({
        "op": "advance",
        "commit": merge_commit,
        "shared": true,
    }));
    assert_eq!(adv_merge.code, 0, "{} {}", adv_merge.out, adv_merge.err);

    let r_side = lab.ok(&repo, &["revert", &cid_side[..8]]);
    assert_eq!(r_side["entry"]["state"], "landed", "{r_side}");
    assert_eq!(r_side["entry"]["reverts"], side_commit.as_str(), "{r_side}");
    assert!(!repo.join("side.txt").exists());

    // 3. Remote change with two landings (L_old live, L_new already reverted):
    //    reverting by change ID skips L_new and reverts L_old.
    let m_cur = lab.main();
    let cid_multi = "c3e50719333333333333333333333333";
    let l_old = advance_remote_landing(
        &lab,
        &m_cur,
        "multi_old.txt",
        "v1\n",
        "multi v1",
        cid_multi,
        "cccc111111111111111111111111111111111111",
    );
    let l_new = advance_remote_landing(
        &lab,
        &l_old,
        "multi_new.txt",
        "v2\n",
        "multi v2",
        cid_multi,
        "cccc222222222222222222222222222222222222",
    );
    let r_new = lab.ok(&repo, &["revert", &l_new]);
    assert_eq!(r_new["entry"]["state"], "landed", "{r_new}");
    let r_old = lab.ok(&repo, &["revert", &cid_multi[..8]]);
    assert_eq!(r_old["entry"]["state"], "landed", "{r_old}");
    assert_eq!(r_old["entry"]["reverts"], l_old.as_str(), "{r_old}");
    assert!(!repo.join("multi_old.txt").exists());

    // 4. Ambiguous prefix across two remote changes returns `usage` with candidates.
    let m_cur = lab.main();
    let amb1 = "face1111000000000000000000000001";
    let amb2 = "face2222000000000000000000000002";
    let la1 = advance_remote_landing(
        &lab,
        &m_cur,
        "amb1.txt",
        "1\n",
        "amb1",
        amb1,
        "dddd111111111111111111111111111111111111",
    );
    let _la2 = advance_remote_landing(
        &lab,
        &la1,
        "amb2.txt",
        "2\n",
        "amb2",
        amb2,
        "dddd222222222222222222222222222222222222",
    );
    let amb = lab.run(&repo, &["revert", "face"], &[], None);
    assert_ne!(amb.code, 0, "{}", amb.out);
    assert_eq!(amb.json["error"], "usage", "{}", amb.out);
    assert_eq!(amb.json["data"]["candidates"], json!([amb1, amb2]));

    // 5. Commit mentioning `Aigit-Change:` only in body text is ignored, and
    //    truly nonexistent change ID gives clear guidance to pass landing commit SHA.
    let m_cur = lab.main();
    let quoted_msg = "note about change\n\nAigit-Change: deadbeef99999999\nAigit-Version: 0000\n\nnot a trailer block\n";
    let quoted = commit_file(&lab, &m_cur, "quote.txt", "q\n", quoted_msg);
    let adv_q = lab.request(json!({"op": "advance", "commit": quoted, "shared": true}));
    assert_eq!(adv_q.code, 0, "{} {}", adv_q.out, adv_q.err);

    let miss = lab.run(&repo, &["revert", "deadbeef"], &[], None);
    assert_ne!(miss.code, 0, "{}", miss.out);
    assert_eq!(miss.json["error"], "not_found", "{}", miss.out);
    let msg = miss.json["message"].as_str().unwrap_or("");
    assert!(
        msg.contains("git log") && msg.contains("aigit revert <落地提交号>"),
        "not_found message must guide user to landing commit SHA: {msg}"
    );
}

// Finding 4-1: aigit status reports unrecorded working-tree edits
// read-only without false positives after aigit land.
#[test]
fn status_reports_uncommitted_edits_readonly_without_false_positives() {
    let lab = Lab::new("status-uncommitted");
    let w = lab.connect("w1");
    let gd = work_gitdir(&lab, &w);
    let wf = gd.join("aigit-work.json");
    let idx = gd.join("index");

    // 1. Clean worktree says "这个目录没有进行中的改动。".
    let clean = lab.text(&w, &["status", "--no-plugins"]);
    assert!(clean.contains("这个目录没有进行中的改动。"), "{clean}");
    assert!(!clean.contains("没提交的修改"), "{clean}");

    // 2. An unrecorded edit on 1 tracked file -> clear record-gap line, strictly read-only.
    lab.set_line(&w, "f.txt", 2, "edited-uncommitted");
    let wf_before = fs::read(&wf).unwrap();
    let idx_before = fs::read(&idx).unwrap();
    let dirty1 = lab.text(&w, &["status", "--no-plugins"]);
    assert!(
        dirty1.contains("有 1 个文件的改动还没记下：f.txt。"),
        "{dirty1}"
    );
    assert!(!dirty1.contains("没有进行中的改动"), "{dirty1}");
    assert_eq!(
        fs::read(&wf).unwrap(),
        wf_before,
        "aigit-work.json untouched"
    );
    assert_eq!(fs::read(&idx).unwrap(), idx_before, "git index untouched");

    // 3. Add 1 untracked file + 1 staged file -> counts 3 files accurately.
    lab.write(&w, "untracked.txt", "u\n");
    lab.write(&w, "staged.txt", "s\n");
    lab.git(&w, &["add", "staged.txt"]);
    let dirty3 = lab.text(&w, &["status", "--no-plugins"]);
    assert!(
        dirty3.contains("有 3 个文件的改动还没记下：f.txt、staged.txt、untracked.txt。"),
        "{dirty3}"
    );

    // 4. JSON carries the exact record-gap count and paths.
    let json_dirty = lab.ok(&w, &["status", "--no-plugins"]);
    assert_eq!(json_dirty["record"]["state"], "gap", "{json_dirty}");
    assert_eq!(json_dirty["record"]["count"], 3, "{json_dirty}");
    assert_eq!(
        json_dirty["record"]["files"],
        json!(["f.txt", "staged.txt", "untracked.txt"]),
        "{json_dirty}"
    );

    // 5. After `aigit land`, index entries written by `read-tree` have zero stat
    //    fields — `aigit status` must NOT false-positive as dirty.
    assert!(landed(&lab.ok(&w, &["land", "-m", "land all three"])));
    let after_land = lab.text(&w, &["status", "--no-plugins"]);
    assert!(
        after_land.contains("这个目录没有进行中的改动。"),
        "must not false-positive after land:\n{after_land}"
    );
    assert!(
        !after_land.contains("没提交的修改"),
        "must not false-positive after land:\n{after_land}"
    );
}

#[test]
fn status_reports_record_gap_inside_an_open_change() {
    let lab = Lab::new("status-record-gap-open");
    let work = lab.connect("w1");
    lab.set_line(&work, "f.txt", 2, "published");
    lab.quiet(&work, &["publish"]);
    lab.set_line(&work, "f.txt", 2, "changed-again");

    let text = lab.text(&work, &["status", "--no-plugins"]);
    assert!(
        text.contains("有 1 个文件的改动还没记下：f.txt。"),
        "{text}"
    );

    let json = lab.ok(&work, &["status", "--no-plugins"]);
    assert_eq!(json["status"]["change"]["state"], "open", "{json}");
    assert_eq!(json["record"]["state"], "gap", "{json}");
    assert_eq!(json["record"]["count"], 1, "{json}");
    assert_eq!(json["record"]["files"], json!(["f.txt"]), "{json}");
}

// Finding 4-2: `aigit land` and `aigit revert` wait briefly for main checkout
// alignment before returning, and report honestly when main checkout is blocked
// or still aligning.
#[test]
fn land_and_revert_align_main_checkout_before_return_and_report_when_delayed() {
    let lab = Lab::new("land-revert-align");
    let repo = lab.repo();
    let w1 = lab.connect("w1");

    // 1. `aigit land` from w1: IMMEDIATELY on return (no settle()), main branch
    //    and main checkout files are already aligned!
    lab.write(&w1, "m2_reopen.txt", "hello world\n");
    let land_r = lab.ok(&w1, &["land", "-m", "add m2_reopen"]);
    assert_eq!(land_r["entry"]["state"], "landed", "{land_r}");
    let l1 = lab.main();
    assert_eq!(
        lab.branch_main(),
        l1,
        "refs/heads/main must already match refs/aigit/main when `aigit land` returns"
    );
    assert_eq!(lab.read(&repo, "m2_reopen.txt"), "hello world\n");
    assert_eq!(land_r["mirror"]["state"], "level", "{land_r}");

    // 2. `aigit revert` from main checkout `repo` itself: IMMEDIATELY on return
    //    (no settle()), main branch is aligned and reverted file is already gone!
    let rev_r = lab.ok(&repo, &["revert", &l1]);
    assert_eq!(rev_r["entry"]["state"], "landed", "{rev_r}");
    let rev_main = lab.main();
    assert_eq!(
        lab.branch_main(),
        rev_main,
        "refs/heads/main must already match refs/aigit/main when `aigit revert` returns"
    );
    assert!(
        !repo.join("m2_reopen.txt").exists(),
        "reverted file must already be gone from main checkout when `aigit revert` returns"
    );
    assert_eq!(rev_r["mirror"]["state"], "level", "{rev_r}");

    // 3. `aigit revert` when main checkout is held by `aigit hold`: returns
    //    immediately (no timeout stall) and honestly states main checkout is still aligning.
    lab.write(&w1, "held_case.txt", "v1\n");
    let land2 = lab.ok(&w1, &["land", "-m", "add held_case"]);
    let l2 = land2["entry"]["candidate"].as_str().unwrap().to_string();
    assert_eq!(lab.branch_main(), l2);

    lab.ok(&repo, &["hold", "busy-test"]);
    let start = std::time::Instant::now();
    let rev_held_text = lab.text(&repo, &["revert", &l2]);
    assert!(
        start.elapsed().as_millis() < 1200,
        "held main checkout must not stall waiting for alignment: {:?}",
        start.elapsed()
    );
    assert!(
        rev_held_text.contains("主检出还在对齐（分支 main 当前在"),
        "revert text must honestly report main checkout still aligning:\n{rev_held_text}"
    );
    lab.ok(&repo, &["hold", "busy-test", "--release"]);
    lab.settle();
    assert_eq!(lab.branch_main(), lab.main());

    // 4. `aigit revert` when main checkout has a conflicting dirty edit: reports
    //    the dirty main checkout hint instead of "主检出还在对齐".
    lab.set_line(&w1, "f.txt", 3, "w1-line3");
    let land3 = lab.ok(&w1, &["land", "-m", "edit line3"]);
    let l3 = land3["entry"]["candidate"].as_str().unwrap().to_string();
    assert_eq!(lab.branch_main(), l3);

    lab.set_line(&repo, "f.txt", 3, "dirty-main-line3");
    let rev_dirty_text = lab.text(&w1, &["revert", &l3]);
    assert!(
        rev_dirty_text.contains("有没提交的修改"),
        "revert text must report dirty main checkout:\n{rev_dirty_text}"
    );
    assert!(
        !rev_dirty_text.contains("主检出还在对齐"),
        "blocked main checkout must not say still aligning:\n{rev_dirty_text}"
    );

    // 5. With `aigit.follow = false`, `land` does NOT print "主检出还在对齐".
    lab.git(&repo, &["checkout", "--", "f.txt"]);
    lab.settle();
    lab.no_follow();
    lab.write(&w1, "nofollow.txt", "nf\n");
    let nf_text = lab.text(&w1, &["land", "-m", "no follow"]);
    assert!(
        !nf_text.contains("主检出还在对齐"),
        "aigit.follow=false must not claim main checkout is aligning:\n{nf_text}"
    );
}
