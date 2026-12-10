//! Keeping the branch `main` and main level: following landings, taking git
//! commits into main (main only moves forward; resets/rewrites on the branch
//! never move main back), joining or settling divergence, toggling
//! `aigit.follow`, and centers without remembered state
//! (docs/core/main-branch.md; docs/core/acceptance.md #29, #30, #40, #41, #48, #49, #113).
mod common;

use common::{Lab, MAIN, landed, mirror, moves_of_main, parents, strings};
use serde_json::{Value, json};

// 别处落地之后，检出了 main 分支的目录自己跟上：分支、HEAD、文件一起往前，没提交的修改留着。
// 之后在那里落地的只是它自己的修改。
#[test]
fn a_landing_reaches_the_directory_on_the_branch() {
    let lab = Lab::new("m-follow");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    lab.write(&repo, "g.txt", "local\n");
    lab.set_line(&w1, "f.txt", 2, "two");
    lab.write(&w1, "new.txt", "new\n");
    assert!(landed(&lab.ok(&w1, &["land"])));
    lab.settle();
    assert_eq!(lab.branch(&repo), "refs/heads/main");
    assert_eq!(lab.branch_main(), lab.main());
    assert_eq!(lab.git(&repo, &["rev-parse", "HEAD"]), lab.main());
    assert_eq!(lab.line(&repo, "f.txt", 2), "two");
    assert_eq!(lab.read(&repo, "new.txt"), "new\n");
    assert_eq!(lab.read(&repo, "g.txt"), "local\n");
    assert_eq!(
        lab.status(&repo),
        " M g.txt",
        "git sees the local edit only"
    );
    let moved = lab.git(&repo, &["reflog", "show", "-1", "--format=%gs", "HEAD"]);
    assert!(
        moved.starts_with("aigit"),
        "git's record says who moved it: {moved}"
    );
    let st = lab.ok(&repo, &["status"]);
    assert_eq!(st["behind"], false, "{st}");
    assert_eq!(st["mirror"]["state"], "level", "{st}");
    assert_eq!(st["mirror"]["branch"], "main", "{st}");
    assert_eq!(st["mirror"]["at"], lab.main().as_str(), "{st}");

    // What lands from here is its own edit, and nothing of what git brought.
    let r = lab.ok(&repo, &["land", "-m", "本地的"]);
    assert!(landed(&r), "{r}");
    let files = lab.git(&repo, &["show", "--format=", "--name-only", MAIN]);
    assert_eq!(files, "g.txt");
    assert_eq!(lab.branch_main(), lab.main());
    assert_eq!(lab.status(&repo), "");
    assert_eq!(
        lab.git(&repo, &["rev-list", "--merges", "--count", MAIN]),
        "0"
    );
}

// 那个目录里有没提交的修改正好挡着：git 不肯前进，aigit 不硬来，分支留在原地，说明原因。
// 在那里像任何目录一样 sync、merge 之后就对齐了。
#[test]
fn an_edit_in_the_way_keeps_the_branch_back() {
    let lab = Lab::new("m-held");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    let start = lab.main();
    lab.set_line(&repo, "f.txt", 5, "local five");
    lab.set_line(&w1, "f.txt", 5, "landed five");
    assert!(landed(&lab.ok(&w1, &["land"])));
    lab.settle();
    assert_eq!(lab.branch_main(), start);
    assert_eq!(lab.line(&repo, "f.txt", 5), "local five");
    assert_eq!(lab.status(&repo), " M f.txt");
    let m = mirror(&lab, &w1);
    assert_eq!(m["state"], "blocked", "{m}");
    assert_eq!(m["dirty"], true, "{m}");
    assert_eq!(m["alarm"], false, "{m}");
    let why = m["why"].as_str().unwrap_or("");
    assert!(why.contains("f.txt"), "git's own words are passed on: {m}");
    let said = lab.text(&w1, &["status"]);
    assert!(
        said.contains("主检出") && said.contains("有没提交的修改") && said.contains("aigit sync"),
        "{said}"
    );
    assert!(!said.contains("警报："), "{said}");

    // Settled there the way any directory takes main in.
    let st_r = lab.run(&repo, &["sync"], &[], None);
    assert_eq!(st_r.code, 1, "{} {}", st_r.out, st_r.err);
    let st = st_r.json;
    assert_eq!(strings(&st["pending"]), ["f.txt"]);
    assert_eq!(lab.branch_main(), start);
    let st = lab.ok(&repo, &["merge"]);
    assert_eq!(strings(&st["unresolved"]), ["f.txt"]);
    lab.write(&repo, "f.txt", &common::LINES.replace("5\n", "both five\n"));
    let st = lab.ok(&repo, &["sync"]);
    assert_eq!(st["behind"], false, "{st}");
    assert_eq!(st["mirror"]["state"], "level", "{st}");
    assert_eq!(lab.branch_main(), lab.main());
    assert_eq!(lab.status(&repo), " M f.txt");
    assert!(landed(&lab.ok(&repo, &["land"])));
    assert_eq!(lab.main_line("f.txt", 5), "both five");
    assert_eq!(lab.branch_main(), lab.main());
    assert_eq!(lab.status(&repo), "");
    lab.ok(&w1, &["sync"]);
    assert_eq!(lab.line(&w1, "f.txt", 5), "both five");
}

// 挡着的修改丢掉之后：不是每个命令都去问 git 一遍，下一次处理队列的时候再带。
#[test]
fn the_branch_is_brought_forward_once_the_way_is_clear() {
    let lab = Lab::new("m-clear");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    let start = lab.main();
    lab.set_line(&repo, "f.txt", 5, "local five");
    lab.set_line(&w1, "f.txt", 5, "landed five");
    assert!(landed(&lab.ok(&w1, &["land"])));
    lab.settle();
    assert_eq!(lab.branch_main(), start);

    lab.git(&repo, &["checkout", "-q", "--", "f.txt"]);
    lab.ok(&w1, &["status"]);
    assert_eq!(
        lab.branch_main(),
        start,
        "what git refused for these two positions is not asked again by every command"
    );
    lab.ok(&repo, &["queue", "run"]);
    assert_eq!(lab.branch_main(), lab.main());
    assert_eq!(lab.line(&repo, "f.txt", 5), "landed five");
    assert_eq!(lab.status(&repo), "");
    assert_eq!(mirror(&lab, &w1)["state"], "level");
}

// 在 main 分支上用 git 提交：下一个 aigit 命令把它收进主干，就是那个提交本身，不问 hook。
#[test]
fn a_commit_made_with_git_is_on_main_at_the_next_command() {
    let lab = Lab::new("m-commit");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    let asked = lab.root.join("asked");
    lab.hook(&format!(
        "cat > /dev/null; echo asked >> '{}'; exit 0",
        asked.display()
    ));
    lab.set_line(&repo, "f.txt", 9, "nine");
    lab.git(&repo, &["commit", "-q", "-am", "by hand"]);
    let own = lab.branch_main();
    assert_ne!(lab.main(), own, "git alone moves nothing of ours");

    let st = lab.ok(&w1, &["sync"]);
    assert_eq!(lab.main(), own, "main is that very commit");
    assert_eq!(st["merged"], true, "{st}");
    assert_eq!(st["mirror"]["state"], "level", "{st}");
    assert_eq!(lab.line(&w1, "f.txt", 9), "nine");
    assert!(!asked.exists(), "the hook is asked about landings only");
    let moved = moves_of_main(&lab);
    assert_eq!(moved.len(), 1, "{moved:?}");
    let previous = parents(&lab, &own);
    assert_eq!(
        moved[0]["data"],
        json!({"from": previous[0], "to": own, "external": 1, "rewritten": false})
    );

    // A landing after it is asked about, and goes on top.
    lab.settle();
    lab.set_line(&w1, "f.txt", 2, "two");
    assert!(landed(&lab.ok(&w1, &["land"])));
    lab.settle();
    assert!(asked.exists());
    let log = lab.git(&repo, &["log", "--format=%s", MAIN]);
    assert_eq!(log.lines().collect::<Vec<_>>(), ["w1", "by hand", "init"]);
    assert_eq!(lab.branch_main(), lab.main());
    assert_eq!(lab.line(&repo, "f.txt", 2), "two");
    assert_eq!(lab.status(&repo), "");
}

fn expect_rewrite_notice(err: &str, old: &str, new: &str) {
    let want = format!(
        "aigit: main 分支被退回或改写过（{} → {}）。主干只往前加，不跟着退；要撤回落地用 aigit revert <落地提交>，要回到某个提交用 aigit revert --to <提交>。",
        &old[..12],
        &new[..12]
    );
    assert_eq!(
        err.matches(&want).count(),
        1,
        "want `{want}` once in:\n{err}"
    );
}

// main 分支被 git reset / 兼容 amend / 兼容 rebase 时，主干只往前加：
// reset 带回分支；不冲突的 amend、rebase 并成合并提交，每次挪动 stderr 恰好说一次。
#[test]
fn reset_and_compatible_rewrites_keep_main_moving_forward() {
    // 1. `git reset --hard <old>`: main stays forward, branch is brought back, notice printed once.
    let lab = Lab::new("m-fwd-reset");
    let repo = lab.repo();
    let start = lab.main();
    lab.set_line(&repo, "f.txt", 9, "nine");
    lab.git(&repo, &["commit", "-q", "-am", "by hand"]);
    lab.ok(&repo, &["ls"]);
    let kept = lab.main();
    assert_eq!(lab.branch_main(), kept);

    lab.git(&repo, &["reset", "-q", "--hard", &start]);
    let r1 = lab.run(&repo, &["ls"], &[], None);
    assert_eq!(r1.code, 0, "{} {}", r1.out, r1.err);
    expect_rewrite_notice(&r1.err, &kept, &start);
    assert_eq!(lab.main(), kept, "main must stay at kept");
    assert_eq!(
        lab.branch_main(),
        kept,
        "branch must be brought back to main"
    );
    assert_eq!(lab.main_line("f.txt", 9), "nine");
    assert_eq!(lab.line(&repo, "f.txt", 9), "nine");
    assert_eq!(mirror(&lab, &repo)["state"], "level");
    let r2 = lab.run(&repo, &["ls"], &[], None);
    assert!(
        !r2.err.contains("分支被退回或改写过"),
        "notice must not repeat: {}",
        r2.err
    );

    // 2. Compatible `git commit --amend`: joined into a merge commit on main, notice printed once.
    lab.git(&repo, &["commit", "-q", "--amend", "-m", "said again"]);
    let amended = lab.branch_main();
    assert_ne!(amended, kept);
    let r1 = lab.run(&repo, &["ls"], &[], None);
    assert_eq!(r1.code, 0, "{} {}", r1.out, r1.err);
    expect_rewrite_notice(&r1.err, &kept, &amended);
    let merged = lab.main();
    assert_eq!(parents(&lab, &merged), vec![kept.clone(), amended.clone()]);
    assert_eq!(lab.branch_main(), merged);
    assert_eq!(lab.main_line("f.txt", 9), "nine");
    let last = moves_of_main(&lab).pop().unwrap();
    assert_eq!(last["data"]["rewritten"], false, "{last}");
    let r2 = lab.run(&repo, &["ls"], &[], None);
    assert!(!r2.err.contains("分支被退回或改写过"), "{}", r2.err);

    // 3. `git rebase` creating diverged non-conflicting history: merged on main, notice once.
    let lab_r = Lab::new("m-fwd-rebase");
    let repo_r = lab_r.repo();
    let start_r = lab_r.main();
    lab_r.set_line(&repo_r, "f.txt", 3, "three");
    lab_r.git(&repo_r, &["commit", "-q", "-am", "commit-3"]);
    lab_r.set_line(&repo_r, "f.txt", 8, "eight");
    lab_r.git(&repo_r, &["commit", "-q", "-am", "commit-8"]);
    lab_r.ok(&repo_r, &["ls"]);
    let before_r = lab_r.main();

    lab_r.git(&repo_r, &["rebase", "-q", "--onto", &start_r, "HEAD~1"]);
    let rebased = lab_r.branch_main();
    assert_ne!(rebased, before_r);
    let r1 = lab_r.run(&repo_r, &["ls"], &[], None);
    assert_eq!(r1.code, 0, "{} {}", r1.out, r1.err);
    expect_rewrite_notice(&r1.err, &before_r, &rebased);
    let joined_r = lab_r.main();
    assert_eq!(
        parents(&lab_r, &joined_r),
        vec![before_r.clone(), rebased.clone()]
    );
    assert_eq!(lab_r.branch_main(), joined_r);
    assert_eq!(lab_r.main_line("f.txt", 3), "three");
    assert_eq!(lab_r.main_line("f.txt", 8), "eight");
}

// 改写分支造成冲突或携带落地说明行时：不动主干，分别记成 conflict / landing_outside，
// 且 stderr 提示只说一次（主干继续前进也不重复说）。
#[test]
fn conflicting_and_landing_amend_are_reported_once() {
    // 1. Conflicting `git commit --amend`: recorded as `conflict` + `branch_apart`, notice once.
    let lab_c = Lab::new("m-fwd-conflict");
    let repo_c = lab_c.repo();
    lab_c.set_line(&repo_c, "f.txt", 9, "nine");
    lab_c.git(&repo_c, &["commit", "-q", "-am", "first nine"]);
    lab_c.ok(&repo_c, &["ls"]);
    let before_c = lab_c.main();

    lab_c.set_line(&repo_c, "f.txt", 9, "amended nine");
    lab_c.git(
        &repo_c,
        &["commit", "-q", "--amend", "-am", "conflict amend"],
    );
    let bad = lab_c.branch_main();
    let r1 = lab_c.run(&repo_c, &["status", "--no-plugins"], &[], None);
    assert_eq!(r1.code, 0, "{} {}", r1.out, r1.err);
    expect_rewrite_notice(&r1.err, &before_c, &bad);
    assert_eq!(lab_c.main(), before_c);
    assert_eq!(lab_c.branch_main(), bad);
    assert_eq!(r1.json["mirror"]["state"], "conflict", "{}", r1.out);
    assert_eq!(strings(&r1.json["mirror"]["paths"]), ["f.txt"]);
    let conflicts: Vec<_> = lab_c
        .events()
        .into_iter()
        .filter(|e| e["kind"] == "branch_apart" && e["data"]["kind"] == "conflict")
        .collect();
    assert_eq!(conflicts.len(), 1, "{conflicts:?}");
    let r2 = lab_c.run(&repo_c, &["status", "--no-plugins"], &[], None);
    assert!(!r2.err.contains("分支被退回或改写过"), "{}", r2.err);
    // Even after main advances via another landing, the same branch tip does not re-warn.
    let w_c = lab_c.connect("wc");
    lab_c.set_line(&w_c, "f.txt", 2, "two");
    assert!(landed(&lab_c.ok(&w_c, &["land"])));
    lab_c.settle();
    let r3 = lab_c.run(&repo_c, &["status", "--no-plugins"], &[], None);
    assert!(!r3.err.contains("分支被退回或改写过"), "{}", r3.err);
    assert_eq!(r3.json["mirror"]["state"], "conflict", "{}", r3.out);

    // 2. `git commit --amend` on a landing commit (keeping Aigit-* trailers): `landing_outside`.
    let lab_l = Lab::new("m-fwd-landing-amend");
    let repo_l = lab_l.repo();
    let w_l = lab_l.connect("wl");
    lab_l.set_line(&w_l, "f.txt", 2, "two");
    assert!(landed(&lab_l.ok(&w_l, &["land"])));
    lab_l.settle();
    let landed_commit = lab_l.main();
    assert_eq!(lab_l.branch_main(), landed_commit);
    lab_l.git(
        &repo_l,
        &[
            "commit",
            "-q",
            "--amend",
            "--no-edit",
            "--date=2001-01-01T00:00:00",
        ],
    );
    let amended_land = lab_l.branch_main();
    let r1 = lab_l.run(&repo_l, &["status", "--no-plugins"], &[], None);
    assert_eq!(r1.code, 0, "{} {}", r1.out, r1.err);
    expect_rewrite_notice(&r1.err, &landed_commit, &amended_land);
    assert_eq!(lab_l.main(), landed_commit);
    assert_eq!(r1.json["mirror"]["state"], "apart", "{}", r1.out);
    assert_eq!(r1.json["mirror"]["reason"], "landing_outside", "{}", r1.out);
}

// 两边都有新提交、合得上：主干上多一个合并提交（主干在前），落地记录不动，分支跟到这个提交上。
#[test]
fn what_both_have_new_is_joined_on_main() {
    let lab = Lab::new("m-join");
    let repo = lab.repo();
    // Test mirror::align joining diverged histories (e.g. from pull or with mainHook off).
    lab.git(&repo, &["config", "aigit.mainHook", "false"]);
    let w1 = lab.connect("w1");
    // An edit here keeps the branch back while a landing goes by...
    lab.set_line(&repo, "f.txt", 9, "nine");
    lab.set_line(&w1, "f.txt", 2, "two");
    let r = lab.ok(&w1, &["land"]);
    assert!(landed(&r), "{r}");
    let change = r["entry"]["change"].as_str().unwrap().to_string();
    lab.settle();
    let landing = lab.main();
    assert_ne!(lab.branch_main(), landing);
    // ...and is then committed with git: each has something the other lacks.
    lab.git(&repo, &["commit", "-q", "-am", "by hand"]);
    let own = lab.branch_main();

    lab.ok(&w1, &["sync"]);
    let joined = lab.main();
    assert_eq!(
        parents(&lab, &joined),
        [landing.clone(), own.clone()],
        "main first"
    );
    assert_eq!(lab.main_line("f.txt", 2), "two");
    assert_eq!(lab.main_line("f.txt", 9), "nine");
    let line = lab.git(&repo, &["rev-list", "--first-parent", MAIN]);
    assert_eq!(
        line.lines().nth(1),
        Some(landing.as_str()),
        "main's own line goes on from the landing"
    );
    let shown = lab.ok(&repo, &["show", &change]);
    assert_eq!(shown["landed"].as_array().unwrap().len(), 1, "{shown}");
    assert_eq!(shown["landed"][0]["main"], landing.as_str(), "{shown}");
    assert_eq!(lab.count("landed", Some(&change)), 1);
    let moves = moves_of_main(&lab);
    assert!(
        moves.iter().all(|e| e["data"]["rewritten"] == false),
        "{moves:?}"
    );
    // The branch and its directory are on the joining commit.
    assert_eq!(lab.branch_main(), joined);
    assert_eq!(lab.status(&repo), "");
    assert_eq!(lab.line(&repo, "f.txt", 2), "two");
    assert_eq!(lab.line(&w1, "f.txt", 9), "nine");
    assert_eq!(mirror(&lab, &w1)["state"], "level");
}

// 两边都有新提交、合不上：什么都不动，说一次。在 main 分支的目录里用 git 合并、解决、提交，
// 主干收下这个结果，落地记录还在。
#[test]
fn what_cannot_be_joined_is_settled_on_the_branch() {
    let lab = Lab::new("m-conflict");
    let repo = lab.repo();
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    lab.set_line(&repo, "f.txt", 5, "local five");
    lab.set_line(&w1, "f.txt", 5, "landed five");
    let r = lab.ok(&w1, &["land"]);
    assert!(landed(&r), "{r}");
    let change = r["entry"]["change"].as_str().unwrap().to_string();
    lab.settle();
    let landing = lab.main();
    lab.git(&repo, &["commit", "-q", "-am", "by hand"]);
    let own = lab.branch_main();

    let m = mirror(&lab, &w1);
    assert_eq!(m["state"], "conflict", "{m}");
    assert_eq!(strings(&m["paths"]), ["f.txt"]);
    assert_eq!(lab.main(), landing, "nothing was moved");
    assert_eq!(lab.branch_main(), own);
    // Earlier `land` emitted one `blocked` event; committing now emitted one `conflict` event.
    let conflicts: Vec<_> = lab
        .events()
        .into_iter()
        .filter(|e| e["kind"] == "branch_apart" && e["data"]["kind"] == "conflict")
        .collect();
    assert_eq!(conflicts.len(), 1, "{conflicts:?}");
    let apart = &conflicts[0];
    assert_eq!(apart["change"], Value::Null);
    assert_eq!(
        apart["data"],
        json!({"name": "main", "at": own, "main": landing, "kind": "conflict", "paths": ["f.txt"]})
    );
    let said = lab.text(&w1, &["status"]);
    assert!(said.contains("git merge aigit/main"), "{said}");
    let told = lab.text(&repo, &["events"]);
    assert!(told.contains("冲突，没有并入主干：f.txt"), "{told}");
    // Said once, however far main moves on meanwhile.
    let total_before = lab.count("branch_apart", None);
    lab.set_line(&w2, "f.txt", 9, "nine");
    assert!(landed(&lab.ok(&w2, &["land"])));
    lab.settle();
    assert_eq!(mirror(&lab, &w1)["state"], "conflict");
    assert_eq!(lab.count("branch_apart", None), total_before);
    assert_eq!(lab.branch_main(), own);
    let before = lab.main();

    // Settled with git, where the branch is checked out.
    let (code, _) = lab.git_code(&repo, &["merge", "-q", "aigit/main"]);
    assert_ne!(code, 0, "git finds the same conflict");
    let fixed = common::LINES
        .replace("5\n", "both five\n")
        .replace("9\n", "nine\n");
    lab.write(&repo, "f.txt", &fixed);
    lab.git(&repo, &["commit", "-q", "-am", "settled"]);
    let settled = lab.branch_main();

    let m = mirror(&lab, &w1);
    assert_eq!(m["state"], "level", "{m}");
    let main = lab.main();
    assert_eq!(parents(&lab, &main), [before.clone(), settled.clone()]);
    assert_eq!(lab.main_line("f.txt", 5), "both five");
    assert_eq!(lab.main_line("f.txt", 9), "nine");
    assert_eq!(
        lab.git(&repo, &["rev-parse", &format!("{main}^{{tree}}")]),
        lab.git(&repo, &["rev-parse", &format!("{settled}^{{tree}}")]),
        "main says what was settled, and nothing else"
    );
    let shown = lab.ok(&repo, &["show", &change]);
    assert_eq!(shown["landed"][0]["main"], landing.as_str(), "{shown}");
    let moves = moves_of_main(&lab);
    assert!(
        moves.iter().all(|e| e["data"]["rewritten"] == false),
        "{moves:?}"
    );
    assert_eq!(lab.branch_main(), main);
    assert_eq!(lab.status(&repo), "");
}

// aigit.follow=false：落地不往分支带，git 那边的提交照样收进主干。打开之后，下一个命令就带上。
#[test]
fn following_can_be_switched_off() {
    let lab = Lab::new("m-off");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    let start = lab.main();
    lab.git(&repo, &["config", "aigit.follow", "false"]);
    // Keep the commit below un-rebased so mirror::align joins it with a merge commit.
    lab.git(&repo, &["config", "aigit.mainHook", "false"]);
    lab.set_line(&w1, "f.txt", 2, "two");
    assert!(landed(&lab.ok(&w1, &["land"])));
    lab.settle();
    assert_eq!(lab.branch_main(), start);
    assert_eq!(lab.line(&repo, "f.txt", 2), "2");
    let m = mirror(&lab, &w1);
    assert_eq!(m["state"], "behind", "{m}");
    assert_eq!(m["follow"], false, "{m}");
    assert!(m["why"].is_null(), "nothing was tried: {m}");

    // What git does there still comes into main.
    lab.set_line(&repo, "f.txt", 9, "nine");
    lab.git(&repo, &["commit", "-q", "-am", "by hand"]);
    let own = lab.branch_main();
    lab.ok(&w1, &["sync"]);
    assert_eq!(lab.main_line("f.txt", 9), "nine");
    assert_eq!(parents(&lab, &lab.main())[1], own);
    assert_eq!(lab.branch_main(), own, "still not moved by us");

    // Switched on, the next command brings it forward.
    lab.git(&repo, &["config", "--unset", "aigit.follow"]);
    lab.ok(&w1, &["status"]);
    assert_eq!(lab.branch_main(), lab.main());
    assert_eq!(lab.line(&repo, "f.txt", 2), "two");
    assert_eq!(lab.status(&repo), "");
}

// 不知道上次对齐在哪（旧版本建的中心第一次用上这个版本）：按两边谁包含谁来定。
#[test]
fn with_nothing_remembered_the_two_are_told_apart_by_what_they_hold() {
    let forget = |lab: &Lab| {
        let db = rusqlite::Connection::open(lab.data().join("state.db")).unwrap();
        db.execute("DELETE FROM meta WHERE key LIKE 'branch_%'", [])
            .unwrap();
    };
    let lab = Lab::new("m-new");
    let (repo, w1) = (lab.repo(), lab.connect("w1"));
    let off = |off: bool| {
        if off {
            lab.git(&repo, &["config", "aigit.follow", "false"]);
        } else {
            lab.git(&repo, &["config", "--unset", "aigit.follow"]);
        }
    };

    // Main has more: the branch is brought forward.
    off(true);
    lab.set_line(&w1, "f.txt", 2, "two");
    assert!(landed(&lab.ok(&w1, &["land"])));
    lab.settle();
    off(false);
    forget(&lab);
    lab.ok(&w1, &["status"]);
    assert_eq!(lab.branch_main(), lab.main());
    assert_eq!(lab.line(&repo, "f.txt", 2), "two");
    let merges = lab.git(&repo, &["rev-list", "--merges", "--count", MAIN]);
    assert_eq!(merges, "0", "nothing had to be joined");

    // The branch has more: main goes there.
    lab.set_line(&repo, "f.txt", 9, "nine");
    lab.git(&repo, &["commit", "-q", "-am", "by hand"]);
    forget(&lab);
    lab.ok(&w1, &["status"]);
    assert_eq!(lab.main(), lab.branch_main());
    assert_eq!(lab.main_line("f.txt", 9), "nine");
    // `status` took the branch commit into main and kicked a background spread
    // into `w1`; let it finish before writing `w1/f.txt` below.
    lab.settle();

    // Each has something: joined.
    off(true);
    lab.git(&repo, &["config", "aigit.mainHook", "false"]);
    lab.set_line(&w1, "f.txt", 4, "four");
    assert!(landed(&lab.ok(&w1, &["land"])));
    lab.settle();
    lab.write(&repo, "own.txt", "own\n");
    lab.git(&repo, &["add", "own.txt"]);
    lab.git(&repo, &["commit", "-q", "-m", "own"]);
    off(false);
    forget(&lab);
    lab.ok(&w1, &["status"]);
    assert_eq!(parents(&lab, &lab.main()).len(), 2);
    assert_eq!(lab.on_main("own.txt"), "own");
    assert_eq!(lab.main_line("f.txt", 4), "four");
    assert_eq!(lab.branch_main(), lab.main());
    assert_eq!(lab.status(&repo), "");
}
