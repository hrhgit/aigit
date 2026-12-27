//! Default-level integration tests for ux4 / wdux / multiux3 CLI UX and performance fixes.

use crate::common::{self, Lab, landed};
use std::fs;
use std::path::Path;

fn add_note(lab: &Lab, commit: &str, msg: &str) {
    let repo = lab.repo();
    lab.git(
        &repo,
        &["notes", "--ref=aigit", "add", "-f", "-m", msg, commit],
    );
}

fn append_note(lab: &Lab, commit: &str, msg: &str) {
    let repo = lab.repo();
    lab.git(
        &repo,
        &["notes", "--ref=aigit", "append", "-m", msg, commit],
    );
}

// Item 1 (4.1): `status --all` `main_note` with `outcome == fail` shows first paragraph of body
// (up to 5 lines + overflow pointer to `git notes --ref aigit show <commit>`),
// uniformly for all sources; non-fail notes stay single-line.
#[test]
fn item1_main_note_fail_shows_first_paragraph_and_overflow() {
    let lab = Lab::new("uxcli-item1-notes");
    let w1 = lab.connect("w1");
    lab.set_line(&w1, "f.txt", 2, "broken");
    assert!(landed(&lab.ok(&w1, &["land", "-m", "break"])));
    lab.settle();
    let tip = lab.main();
    let short = &tip[..8];

    let tests_fail =
        format!("tests: fail\n- all：失败，源自 {short}\nculprit: {tip}\n\n第二段详情不该出现");
    add_note(&lab, &tip, &tests_fail);
    append_note(
        &lab,
        &tip,
        "lint: fail\n- err 1\n- err 2\n- err 3\n- err 4\n- err 5\n- err 6\n- err 7\n\nsecond para",
    );
    append_note(&lab, &tip, "bench: ok\n- 12ms detail hidden");

    let brief = lab.text(&w1, &["status", "--no-plugins"]);
    assert!(
        brief.contains("tests: fail") && brief.contains("lint: fail"),
        "{brief}"
    );
    assert!(
        !brief.contains("culprit:") && !brief.contains("- err 1"),
        "{brief}"
    );
    assert!(!brief.contains("已通知"), "{brief}");
    let text = lab.text(&w1, &["status", "--no-plugins", "--all"]);
    assert!(
        text.contains(&format!("主干 {short} 上有说明：tests: fail")),
        "{text}"
    );
    assert!(
        text.contains(&format!("  - all：失败，源自 {short}")),
        "{text}"
    );
    assert!(text.contains(&format!("  culprit: {tip}")), "{text}");
    assert!(!text.contains("第二段详情不该出现"), "{text}");

    assert!(
        text.contains(&format!("主干 {short} 上有说明：lint: fail")),
        "{text}"
    );
    assert!(text.contains("  - err 5"), "{text}");
    assert!(!text.contains("  - err 6"), "{text}");
    assert!(
        text.contains(&format!("  还有 2 行，git notes --ref aigit show {short}")),
        "{text}"
    );
    assert!(!text.contains("second para"), "{text}");

    assert!(text.contains("bench: ok"), "{text}");
    assert!(!text.contains("12ms detail hidden"), "{text}");
}

// Items 2, 3, 4 (3.1, 3.2, 3.4): readable conflict marker labels (branch / HEAD / diff3),
// truthful single-listing merge/sync output, and disk marker check in `aigit status`.
#[test]
fn item2_3_4_merge_markers_labels_disk_check_and_dedup() {
    let lab = Lab::new("uxcli-item234-merge");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    let w2 = lab.connect("w2");

    lab.set_line(&w1, "f.txt", 2, "from-w1");
    lab.set_line(&w1, "g.txt", 1, "g-from-w1");
    lab.set_line(&w2, "f.txt", 2, "from-w2");
    lab.set_line(&w2, "g.txt", 1, "g-from-w2");
    lab.ok(&w2, &["publish"]);
    assert!(landed(&lab.ok(&w1, &["land", "-m", "w1 edits both"])));
    lab.settle();
    let main_short = &lab.main()[..8];

    // Item 4: `aigit sync` lists conflict files once (no duplicate `和主干冲突：`).
    let sync_out = lab.run(&w2, &["sync"], &[], None);
    assert_ne!(sync_out.code, 0);
    let sync_txt = lab.text(&w2, &["sync"]);
    assert!(
        sync_txt.contains("主干有新内容和这里的修改冲突，没有并入：f.txt、g.txt"),
        "{sync_txt}"
    );
    assert!(
        !sync_txt.contains("和主干冲突："),
        "must not list main conflict twice:\n{sync_txt}"
    );

    // Item 4: `aigit merge` does NOT say "已把新内容并进文件。" and lists conflict files once.
    let merge_txt = lab.text(&w2, &["merge"]);
    assert!(!merge_txt.contains("已把新内容并进文件"), "{merge_txt}");
    assert!(
        merge_txt.contains("已把冲突标记写进文件，解完运行 aigit sync：f.txt、g.txt"),
        "{merge_txt}"
    );
    assert!(
        !merge_txt.contains("和主干冲突："),
        "must not list main conflict twice:\n{merge_txt}"
    );

    // Item 2: markers show readable branch and `main (<short>)`, not 40-hex OIDs.
    let f_body = lab.read(&w2, "f.txt");
    assert!(f_body.contains("<<<<<<< aigit/w2\n"), "{f_body}");
    assert!(
        f_body.contains(&format!(">>>>>>> main ({main_short})\n")),
        "{f_body}"
    );

    // Item 3: partial resolution lists only remaining conflicted file; full resolution says ready to sync.
    let st_both = lab.text(&w2, &["status", "--no-plugins"]);
    assert!(
        st_both.contains("这些文件里有冲突标记要解，解完运行 aigit sync：f.txt、g.txt"),
        "{st_both}"
    );
    assert!(!st_both.contains("和主干冲突："), "{st_both}");

    lab.write(&w2, "f.txt", "1\nresolved-f\n3\n4\n5\n6\n7\n8\n9\n10\n");
    let st_one = lab.text(&w2, &["status", "--no-plugins"]);
    assert!(
        st_one.contains("这些文件里有冲突标记要解，解完运行 aigit sync：g.txt"),
        "{st_one}"
    );
    assert!(!st_one.contains("f.txt"), "{st_one}");

    lab.write(&w2, "g.txt", "resolved-g\n");
    let st_done = lab.text(&w2, &["status", "--no-plugins"]);
    assert!(
        st_done.contains("冲突标记已去掉，运行 aigit sync 收尾。"),
        "{st_done}"
    );
    assert!(!st_done.contains("这些文件里有冲突标记要解"), "{st_done}");
    // JSON `unresolved` still preserves recorded state (read-only compatibility).
    let st_json = lab.ok(&w2, &["status", "--no-plugins"]);
    assert_eq!(
        st_json["unresolved"].as_array().unwrap().len(),
        2,
        "{st_json}"
    );

    // Finalizing sync succeeds cleanly.
    lab.ok(&w2, &["sync"]);
    assert!(landed(&lab.ok(&w2, &["land", "-m", "resolved both"])));
    lab.settle();

    // Item 2 (diff3 + detached HEAD): `HEAD`, `base (<short>)`, `main (<short>)`.
    lab.git(&repo, &["config", "merge.conflictStyle", "diff3"]);
    let w3 = lab.connect("w3");
    let base_short = &lab.main()[..8];
    lab.git(&w3, &["checkout", "-q", "--detach"]);
    lab.set_line(&w3, "f.txt", 4, "w3-detached-line4");
    lab.set_line(&w1, "f.txt", 4, "w1-line4");
    assert!(landed(&lab.ok(&w1, &["land", "-m", "w1 line4"])));
    lab.settle();
    let tip_short = &lab.main()[..8];
    let _ = lab.text(&w3, &["merge"]);
    let diff3_body = lab.read(&w3, "f.txt");
    assert!(diff3_body.contains("<<<<<<< HEAD\n"), "{diff3_body}");
    assert!(
        diff3_body.contains(&format!("||||||| base ({base_short})\n")),
        "{diff3_body}"
    );
    assert!(
        diff3_body.contains(&format!(">>>>>>> main ({tip_short})\n")),
        "{diff3_body}"
    );
}

// Item 5 (3.3, 3.5): default-title `-m` hint on `aigit land`, omitted with `-m` or `git commit`,
// plus newcomer-friendly catch-up commit wording.
#[test]
fn item5_land_default_title_hint_and_catch_up_wording() {
    let lab = Lab::new("uxcli-item5-land");
    let w1 = lab.connect("w1");
    let w2 = lab.connect("w2");

    // 3.3: uncommitted edit landed without `-m` hints about `-m` / `git commit`.
    lab.set_line(&w1, "f.txt", 2, "no-msg");
    let land_default = lab.text(&w1, &["land"]);
    assert!(
        land_default.contains("主干提交用了改动标题“w1”"),
        "{land_default}"
    );
    assert!(land_default.contains("aigit land -m"), "{land_default}");
    lab.settle();

    // With `-m`, no default-title hint.
    lab.set_line(&w1, "f.txt", 3, "with-msg");
    let land_m = lab.text(&w1, &["land", "-m", "explicit message"]);
    assert!(!land_m.contains("未写提交说明"), "{land_m}");
    lab.settle();

    // With `git commit`, no default-title hint.
    lab.set_line(&w1, "f.txt", 4, "committed");
    lab.git(&w1, &["add", "f.txt"]);
    lab.git(&w1, &["commit", "-q", "-m", "committed edit"]);
    let land_commit = lab.text(&w1, &["land"]);
    assert!(!land_commit.contains("未写提交说明"), "{land_commit}");
    lab.settle();

    // 3.5: commits under catch-up use plain wording.
    lab.write(&w2, "w2_own.txt", "own\n");
    lab.git(&w2, &["add", "w2_own.txt"]);
    lab.git(&w2, &["commit", "-q", "-m", "w2 own commit"]);
    let own_short = &lab.git(&w2, &["rev-parse", "HEAD"])[..7];
    lab.set_line(&w1, "f.txt", 5, "w1-other");
    assert!(landed(&lab.ok(&w1, &["land", "-m", "w1 other"])));
    lab.settle();
    let st = lab.text(&w2, &["status", "--no-plugins"]);
    assert!(
        st.contains(&format!(
            "主干已并入当前分支，你的未落地提交 {own_short} 仍在分支历史里，照常 aigit land 即可"
        )),
        "{st}"
    );
}

// Items 6 & 14 (4.3, multiux3 4-5): old reverts collapse after a newer live landing
// in both `status` and `dirs --status` (`--all`/`--all-reverted`/`--json` keep all),
// and yield-revert body already containing `git show <landing>` is not duplicated.
#[test]
fn item6_14_old_reverts_collapse_and_yield_guidance_dedup() {
    let lab = Lab::new("uxcli-item6-14-rev");
    let repo = lab.repo();
    let w1 = lab.connect("w1");

    // 1. Yield-revert whose body already mentions `git show <landing>` prints it only once.
    let before1 = lab.main();
    lab.write(&w1, "a.txt", "v1\n");
    let l1 = lab.ok(&w1, &["land", "-m", "set port 9002"])["entry"]["candidate"]
        .as_str()
        .unwrap()
        .to_string();
    lab.settle();
    let l1_short = &l1[..8];
    let yield_msg = format!(
        "让路：冲突先撤下\n\n内容没丢，在原来的落地提交 {l1_short} 里，`git show {l1_short}` 可看，要的话在新主干上重做\n\nAigit-Multi-Yield: m-1"
    );
    assert!(landed(
        &lab.ok(&repo, &["revert", "--to", &before1, "-m", &yield_msg])
    ));
    lab.settle();

    let st_before = lab.text(&w1, &["status", "--no-plugins"]);
    assert_eq!(
        st_before.matches(&format!("git show {l1_short}")).count(),
        1,
        "git show guidance must appear once:\n{st_before}"
    );
    assert!(!st_before.contains("原内容未丢："), "{st_before}");

    // 2. Directory lands a newer change -> old revert collapses to a 1-line count in status & dirs --status.
    lab.write(&w1, "good.txt", "ok\n");
    assert!(landed(&lab.ok(&w1, &["land", "-m", "good fix"])));
    lab.settle();

    let st_collapsed = lab.text(&w1, &["status", "--no-plugins"]);
    assert!(
        st_collapsed.contains(
            "这个目录之前有 1 次落地被撤回（之后已有新落地），用 aigit status --all 看全部。"
        ),
        "{st_collapsed}"
    );
    assert!(!st_collapsed.contains("set port 9002"), "{st_collapsed}");

    let dirs_collapsed = lab.text(&repo, &["dirs", "--status"]);
    assert!(
        dirs_collapsed.contains("之前有 1 次落地被撤回（之后已有新落地）"),
        "{dirs_collapsed}"
    );
    assert!(
        !dirs_collapsed.contains("set port 9002"),
        "{dirs_collapsed}"
    );

    // `--all`, `--all-reverted`, and `--json` still return the full list.
    for flag in ["--all", "--all-reverted"] {
        let st_all = lab.text(&w1, &["status", "--no-plugins", flag]);
        assert!(st_all.contains("set port 9002"), "{flag}:\n{st_all}");
    }
    let st_json = lab.ok(&w1, &["status", "--no-plugins"]);
    assert_eq!(
        st_json["reverted"].as_array().unwrap().len(),
        1,
        "{st_json}"
    );
    assert_eq!(st_json["reverted"][0]["superseded"], true, "{st_json}");
    assert_eq!(st_json["reverted_superseded"], 1, "{st_json}");

    // 3. A newer revert AFTER the live landing stays expanded while the older one stays collapsed.
    lab.write(&w1, "b.txt", "bad2\n");
    let l2 = lab.ok(&w1, &["land", "-m", "second bad landing"])["entry"]["candidate"]
        .as_str()
        .unwrap()
        .to_string();
    lab.settle();
    assert!(landed(
        &lab.ok(&repo, &["revert", &l2, "-m", "bad2 broke ci"])
    ));
    lab.settle();

    let st_mixed = lab.text(&w1, &["status", "--no-plugins"]);
    assert!(st_mixed.contains("second bad landing"), "{st_mixed}");
    assert!(!st_mixed.contains("set port 9002"), "{st_mixed}");
    assert!(
        st_mixed.contains("另有 1 次较早的撤回（之后已有新落地），用 aigit status --all 看全部。"),
        "{st_mixed}"
    );
}

// Item 7 (4.4): `aigit revert` blocking list displays landing commit subject, not default dir title.
#[test]
fn item7_revert_blocking_shows_landing_commit_subject() {
    let lab = Lab::new("uxcli-item7-blocking");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    let w2 = lab.connect("w2");

    lab.set_line(&w1, "f.txt", 2, "first");
    let l1 = lab.ok(&w1, &["land", "-m", "first change"])["entry"]["candidate"]
        .as_str()
        .unwrap()
        .to_string();
    lab.settle();

    // w2 publishes with default title (`w2`), then lands with explicit `-m` commit title.
    lab.set_line(&w2, "f.txt", 2, "second");
    lab.ok(&w2, &["publish"]);
    assert!(landed(
        &lab.ok(&w2, &["land", "-m", "Add power() to calc.py"])
    ));
    lab.settle();

    let res = lab.run(&repo, &["revert", &l1], &[], None);
    assert_ne!(res.code, 0, "{}", res.out);
    assert_eq!(
        res.json["data"]["blocking"][0]["title"], "Add power() to calc.py",
        "{}",
        res.out
    );
    let detail = res.json["data"]["detail"].as_str().unwrap_or("");
    assert!(detail.contains("Add power() to calc.py"), "{detail}");
    assert!(!detail.contains(" w2\n"), "{detail}");
}

// Item 8 (5.1): uncommitted local edits blocking auto-follow are named in `aigit status`
// and consistently in `aigit dirs --status` without rescanning, and cleared on `sync`.
#[test]
fn item8_uncommitted_edit_blocking_follow_in_status_and_dirs() {
    let lab = Lab::new("uxcli-item8-blocked");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    let w2 = lab.connect("w2");

    // 1. Non-conflicting edit on same file `f.txt`.
    lab.set_line(&w2, "f.txt", 8, "w2-local-line8");
    lab.set_line(&w1, "f.txt", 1, "w1-trunk-line1");
    assert!(landed(&lab.ok(&w1, &["land", "-m", "w1 line1"])));
    lab.settle();

    let st1 = lab.text(&w2, &["status", "--no-plugins"]);
    assert!(
        st1.contains(
            "主干的新内容改到了这里也在改的文件，没有自动并入：f.txt。运行 aigit sync 并入。"
        ),
        "{st1}"
    );
    let dirs1 = lab.text(&repo, &["dirs", "--status"]);
    assert!(dirs1.contains("有没提交的修改（未发布为改动）"), "{dirs1}");
    assert!(
        dirs1.contains(
            "主干的新内容改到了这里也在改的文件，没有自动并入：f.txt。运行 aigit sync 并入。"
        ),
        "{dirs1}"
    );
    let st1_json = lab.ok(&w2, &["status", "--no-plugins"]);
    assert_eq!(
        st1_json["catch_up_blocked"],
        serde_json::json!(["f.txt"]),
        "{st1_json}"
    );
    assert_eq!(st1_json["catch_up_blocked_conflict"], false, "{st1_json}");

    // 2. Conflicting edit on same line of `f.txt`.
    lab.set_line(&w1, "f.txt", 8, "w1-conflict-line8");
    assert!(landed(&lab.ok(&w1, &["land", "-m", "w1 conflict line8"])));
    lab.settle();

    let st2 = lab.text(&w2, &["status", "--no-plugins"]);
    assert!(
        st2.contains("主干有新内容和这里的修改冲突，没有自动并入：f.txt"),
        "{st2}"
    );
    assert!(
        st2.contains("运行 aigit merge 把冲突写进文件来解。"),
        "{st2}"
    );
    let dirs2 = lab.text(&repo, &["dirs", "--status"]);
    assert!(dirs2.contains("有没提交的修改（未发布为改动）"), "{dirs2}");
    assert!(
        dirs2.contains("主干有新内容和这里的修改冲突，没有自动并入：f.txt"),
        "{dirs2}"
    );

    // 3. Clearing via merge + resolve + sync clears `catch_up_blocked`.
    lab.ok(&w2, &["merge"]);
    lab.set_line(&w2, "f.txt", 8, "resolved-line8");
    lab.ok(&w2, &["sync"]);
    let st3_json = lab.ok(&w2, &["status", "--no-plugins"]);
    assert_eq!(
        st3_json["catch_up_blocked"],
        serde_json::json!([]),
        "{st3_json}"
    );
}

// Items 9, 10, 11 (6.1, 6.2, 6.5): unknown commands, `ls --all` close reasons, localized help & clap errors.
#[test]
fn item9_10_11_unknown_cmd_ls_close_reasons_and_help() {
    let lab = Lab::new("uxcli-item9-10-11");
    let repo = lab.repo();

    // Item 9: `aigit log` & typo `aigit statu` vs plugin-like missing command.
    let log_r = lab.run(&repo, &["log"], &[], None);
    assert_ne!(log_r.code, 0);
    assert_eq!(log_r.json["error"], "plugin_not_found");
    let log_msg = log_r.json["message"].as_str().unwrap();
    assert!(
        log_msg.contains("'log' 不是 aigit 的命令，见 aigit --help")
            && log_msg.contains("git log")
            && log_msg.contains("aigit events")
            && log_msg.contains("aigit ls --all")
            && !log_msg.contains("aigit.pluginPath"),
        "{log_msg}"
    );

    let typo_r = lab.run(&repo, &["statu"], &[], None);
    let typo_msg = typo_r.json["message"].as_str().unwrap();
    assert!(
        typo_msg.contains("最相近的命令：status") && !typo_msg.contains("aigit.pluginPath"),
        "{typo_msg}"
    );

    // Item 10: `aigit ls --all` distinguishes [已落地], [已撤回], [已放弃], [已关闭].
    let (w1, w2, w3, w4) = (
        lab.connect("w1"),
        lab.connect("w2"),
        lab.connect("w3"),
        lab.connect("w4"),
    );
    lab.write(&w1, "a.txt", "a\n");
    assert!(landed(&lab.ok(&w1, &["land", "-m", "landed one"])));
    lab.settle();

    lab.write(&w2, "b.txt", "b\n");
    let l2 = lab.ok(&w2, &["land", "-m", "reverted one"])["entry"]["candidate"]
        .as_str()
        .unwrap()
        .to_string();
    lab.settle();
    assert!(landed(&lab.ok(&repo, &["revert", &l2])));
    lab.settle();

    lab.write(&w3, "c.txt", "c\n");
    lab.ok(&w3, &["publish", "--title", "abandoned-item"]);
    lab.ok(&w3, &["abandon"]);

    lab.write(&w4, "d.txt", "d\n");
    lab.ok(&w4, &["publish", "--title", "closed-item"]);
    lab.ok(&w4, &["close"]);

    let ls_txt = lab.text(&repo, &["ls", "--all"]);
    assert!(ls_txt.contains("[已落地]"), "{ls_txt}");
    assert!(ls_txt.contains("[已撤回]"), "{ls_txt}");
    assert!(ls_txt.contains("[已放弃]"), "{ls_txt}");
    assert!(ls_txt.contains("[已关闭]"), "{ls_txt}");
    let ls_json = lab.ok(&repo, &["ls", "--all"]);
    let reasons: Vec<&str> = ls_json["changes"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|c| c["close_reason"].as_str())
        .collect();
    for expected in ["landed", "reverted", "abandoned", "closed"] {
        assert!(
            reasons.contains(&expected),
            "missing {expected} in {ls_json}"
        );
    }

    // Item 11: `--help` & missing required arg error.
    let help = lab.text(&repo, &["--help"]);
    assert!(
        help.contains("新建工作目录，或接上这个仓库已有的工作树"),
        "{help}"
    );
    assert!(help.contains("状态汇报"), "{help}");
    assert!(help.contains("显示帮助信息"), "{help}");
    assert!(help.contains("显示版本号"), "{help}");
    assert!(
        !help.contains("Print help") && !help.contains("Print version"),
        "{help}"
    );

    let show_err = lab.text(&repo, &["show"]);
    assert!(show_err.contains("缺少必填参数：<ID>"), "{show_err}");
    assert!(show_err.contains("用法：aigit show <ID>"), "{show_err}");
}

fn assert_nonzero_stat(lab: &Lab, dir: &Path, path: &str) {
    let diff = lab.git(dir, &["diff-files", "--name-only"]);
    assert!(
        !diff.lines().any(|l| l == path),
        "`git diff-files` false-positive on {path} in {}:\n{diff}",
        dir.display()
    );
    let dbg = lab.git(dir, &["ls-files", "--debug", path]);
    assert!(!dbg.contains("ctime: 0:0"), "zero ctime on {path}:\n{dbg}");
    assert!(!dbg.contains("mtime: 0:0"), "zero mtime on {path}:\n{dbg}");
    assert!(!dbg.contains("size: 0\t"), "zero size on {path}:\n{dbg}");
}

// Items 12 & 13: real stat fields populated in `<gitdir>/index` after `land`/`sync`/`spread`/`abandon`
// (without staging unrelated dirty files), and parallel `spread` updates multiple worktrees cleanly.
#[test]
fn item12_13_index_stat_refreshed_and_parallel_spread() {
    let lab = Lab::new("uxcli-item12-13");
    let w1 = lab.connect("w1");
    let w2 = lab.connect("w2");
    let w3 = lab.connect("w3");
    let w4 = lab.connect("w4");

    // Unrelated dirty file in w2 must NOT be staged when spread refreshes stat.
    lab.write(&w2, "local_dirty.txt", "keep-unstaged\n");
    lab.set_line(&w2, "g.txt", 1, "g-dirty-unstaged");

    // Uncommitted edit in w1 landed via `aigit land` -> real stat in w1, and parallel spread to w2/w3/w4.
    lab.set_line(&w1, "f.txt", 2, "landed-v2");
    assert!(landed(&lab.ok(&w1, &["land", "-m", "update f.txt"])));
    lab.settle();

    assert_nonzero_stat(&lab, &w1, "f.txt");
    assert_nonzero_stat(&lab, &w2, "f.txt");
    assert_nonzero_stat(&lab, &w3, "f.txt");
    assert_nonzero_stat(&lab, &w4, "f.txt");

    // Verify unrelated dirty files in w2 stayed unstaged.
    let porcelain = lab.git(&w2, &["status", "--porcelain"]);
    assert!(
        porcelain.contains(" M g.txt"),
        "g.txt must stay unstaged:\n{porcelain}"
    );
    assert!(porcelain.contains("?? local_dirty.txt"), "{porcelain}");
    assert!(
        !porcelain.contains("f.txt"),
        "f.txt must be clean:\n{porcelain}"
    );

    // `aigit abandon` also leaves real stat on reset files.
    lab.set_line(&w3, "f.txt", 3, "to-abandon");
    lab.ok(&w3, &["publish"]);
    common::next_second();
    lab.ok(&w3, &["abandon"]);
    assert_nonzero_stat(&lab, &w3, "f.txt");
    assert_eq!(
        fs::read_to_string(w3.join("f.txt")).unwrap(),
        lab.read(&w1, "f.txt")
    );
}
