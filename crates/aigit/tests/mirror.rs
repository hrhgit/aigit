//! The branch `main` and main are kept level (docs/design.md, "main 分支和主干").
mod common;

use common::{AIGIT, Lab, MAIN, strings};
use serde_json::{Value, json};
use std::fs;
use std::path::Path;

fn landed(v: &Value) -> bool {
    v["entry"]["state"] == "landed"
}

fn parents(lab: &Lab, commit: &str) -> Vec<String> {
    let said = lab.git(&lab.repo(), &["log", "-1", "--format=%P", commit]);
    said.split(' ').map(str::to_string).collect()
}

/// How the two stand, as any command run in `dir` reports it.
fn mirror(lab: &Lab, dir: &Path) -> Value {
    lab.ok(dir, &["status"])["mirror"].clone()
}

fn moves_of_main(lab: &Lab) -> Vec<Value> {
    let moved = |e: &Value| e["kind"] == "main_advanced";
    lab.events().into_iter().filter(moved).collect()
}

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
    assert_eq!(m["state"], "behind", "{m}");
    let why = m["why"].as_str().unwrap_or("");
    assert!(why.contains("f.txt"), "git's own words are passed on: {m}");
    let said = lab.text(&w1, &["status"]);
    assert!(said.contains("分支 main 还没跟上主干"), "{said}");

    // Settled there the way any directory takes main in.
    let st = lab.ok(&repo, &["sync"]);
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

// 只有 git 动了，而且不是往前（amend、reset）：主干就是分支现在的位置。
#[test]
fn rewriting_the_branch_with_git_rewrites_main() {
    let lab = Lab::new("m-rewrite");
    let repo = lab.repo();
    let start = lab.main();
    lab.set_line(&repo, "f.txt", 9, "nine");
    lab.git(&repo, &["commit", "-q", "-am", "by hand"]);
    lab.ok(&repo, &["ls"]);
    assert_eq!(lab.main(), lab.branch_main());

    lab.git(&repo, &["commit", "-q", "--amend", "-m", "said again"]);
    let amended = lab.branch_main();
    lab.ok(&repo, &["ls"]);
    assert_eq!(lab.main(), amended);
    let log = lab.git(&repo, &["log", "--format=%s", MAIN]);
    assert_eq!(log.lines().collect::<Vec<_>>(), ["said again", "init"]);
    let last = moves_of_main(&lab).pop().unwrap();
    assert_eq!(last["data"]["rewritten"], true, "{last}");
    assert_eq!(last["data"].get("external"), Some(&Value::Null), "{last}");

    lab.git(&repo, &["reset", "-q", "--hard", &start]);
    lab.ok(&repo, &["ls"]);
    assert_eq!(lab.main(), start);
    assert_eq!(lab.main_line("f.txt", 9), "9");
    assert_eq!(mirror(&lab, &repo)["state"], "level");
}

// 两边都有新提交、合得上：主干上多一个合并提交（主干在前），落地记录不动，分支跟到这个提交上。
#[test]
fn what_both_have_new_is_joined_on_main() {
    let lab = Lab::new("m-join");
    let repo = lab.repo();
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
    assert_eq!(lab.count("branch_apart", None), 1);
    let apart = lab
        .events()
        .into_iter()
        .find(|e| e["kind"] == "branch_apart")
        .unwrap();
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
    lab.set_line(&w2, "f.txt", 9, "nine");
    assert!(landed(&lab.ok(&w2, &["land"])));
    lab.settle();
    assert_eq!(mirror(&lab, &w1)["state"], "conflict");
    assert_eq!(lab.count("branch_apart", None), 1);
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

// main 分支没有被任何目录检出：只挪引用，从读到的位置挪。有目录在它上面 rebase 到一半：
// 不动，等它做完。
#[test]
fn a_branch_nobody_has_checked_out_is_moved_as_a_ref() {
    let lab = Lab::new("m-ref");
    let repo = lab.repo();
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    lab.git(&repo, &["switch", "-q", "-c", "elsewhere"]);
    let start = lab.main();
    lab.set_line(&w1, "f.txt", 2, "two");
    assert!(landed(&lab.ok(&w1, &["land"])));
    lab.settle();
    assert_eq!(lab.branch_main(), lab.main());
    assert_eq!(
        lab.git(&repo, &["rev-parse", "HEAD"]),
        start,
        "the directory on another branch is left alone"
    );
    assert_eq!(lab.line(&repo, "f.txt", 2), "2");
    assert_eq!(lab.status(&repo), "");
    let moved = lab.git(
        &repo,
        &["reflog", "show", "-1", "--format=%gs", "refs/heads/main"],
    );
    assert!(moved.starts_with("aigit"), "{moved}");

    // A rebase begun on the branch is off it until it is done.
    lab.git(&repo, &["switch", "-q", "main"]);
    let (code, _) = lab.git_code(&repo, &["rebase", "-q", "--exec", "false", "HEAD~1"]);
    assert_ne!(code, 0, "the rebase has stopped half way");
    assert_eq!(
        lab.branch(&repo),
        "",
        "and HEAD is off the branch meanwhile"
    );
    let held = lab.branch_main();
    lab.set_line(&w2, "f.txt", 9, "nine");
    assert!(landed(&lab.ok(&w2, &["land"])));
    lab.settle();
    assert_eq!(lab.branch_main(), held);
    let m = mirror(&lab, &w1);
    assert_eq!(m["state"], "behind", "{m}");
    assert!(m["why"].as_str().unwrap_or("").contains("rebase"), "{m}");
    // Done with, the next runner brings the branch forward.
    lab.git(&repo, &["rebase", "--abort"]);
    lab.ok(&repo, &["queue", "run"]);
    assert_eq!(lab.branch_main(), lab.main());
    assert_eq!(lab.line(&repo, "f.txt", 9), "nine");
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

    // Each has something: joined.
    off(true);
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

// 两边没有共同的历史：不动，说一次。
#[test]
fn histories_with_nothing_in_common_are_left_apart() {
    let lab = Lab::new("m-unrelated");
    let (repo, w1) = (lab.repo(), lab.connect("w1"));
    lab.git(&repo, &["config", "aigit.follow", "false"]);
    lab.set_line(&w1, "f.txt", 2, "two");
    assert!(landed(&lab.ok(&w1, &["land"])));
    lab.settle();
    let main = lab.main();
    // The branch is put on a commit that has no history at all.
    let tree = lab.git(&repo, &["rev-parse", "HEAD^{tree}"]);
    let alone = lab.git(&repo, &["commit-tree", &tree, "-m", "alone"]);
    lab.git(&repo, &["update-ref", "refs/heads/main", &alone]);

    let m = mirror(&lab, &w1);
    assert_eq!(m["state"], "unrelated", "{m}");
    assert_eq!(lab.main(), main);
    assert_eq!(lab.branch_main(), alone);
    lab.ok(&w1, &["status"]);
    assert_eq!(lab.count("branch_apart", None), 1);
    let apart = lab
        .events()
        .into_iter()
        .find(|e| e["kind"] == "branch_apart")
        .unwrap();
    assert_eq!(apart["change"], Value::Null);
    assert_eq!(
        apart["data"],
        json!({"name": "main", "at": alone, "main": main, "kind": "unrelated", "paths": []})
    );
}

// 那个目录里正有 aigit 命令在运行：不在它脚下挪，下一个命令再带。
#[test]
fn the_directory_is_not_moved_under_a_command_running_in_it() {
    let lab = Lab::new("m-busy");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    let start = lab.main();
    let gate = lab.root.join("gate");
    fs::create_dir_all(&gate).unwrap();
    let pause = format!("report={}", gate.display());
    std::thread::scope(|s| {
        let looking = s.spawn(|| {
            lab.run(
                &repo,
                &["status"],
                &[("AIGIT_TEST_PAUSE", pause.as_str())],
                None,
            )
        });
        lab.wait_until("the command to be in the directory", || {
            gate.join("reached").exists() || looking.is_finished()
        });
        lab.set_line(&w1, "f.txt", 2, "two");
        assert!(landed(&lab.ok(&w1, &["land"])));
        lab.settle();
        assert_eq!(lab.branch_main(), start);
        assert_eq!(lab.line(&repo, "f.txt", 2), "2");
        fs::write(gate.join("go"), "").unwrap();
        let r = looking.join().unwrap();
        assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    });
    lab.ok(&w1, &["status"]);
    assert_eq!(lab.branch_main(), lab.main());
    assert_eq!(lab.line(&repo, "f.txt", 2), "two");
    assert_eq!(lab.status(&repo), "");
}

// 有人直接把主干引用挪回去了：分支不跟着往回走（它只被往前带），说明原因。
#[test]
fn a_main_put_back_by_hand_does_not_take_the_branch_back() {
    let lab = Lab::new("m-back");
    let (repo, w1) = (lab.repo(), lab.connect("w1"));
    let start = lab.main();
    // On another branch here, so that only the ref would have to be moved.
    lab.git(&repo, &["switch", "-q", "-c", "elsewhere"]);
    lab.set_line(&w1, "f.txt", 2, "two");
    assert!(landed(&lab.ok(&w1, &["land"])));
    lab.settle();
    let landing = lab.main();
    assert_eq!(lab.branch_main(), landing);

    lab.git(&repo, &["update-ref", MAIN, &start]);
    lab.ok(&repo, &["queue", "run"]);
    assert_eq!(lab.main(), start);
    assert_eq!(
        lab.branch_main(),
        landing,
        "the branch only ever goes forward"
    );
    let m = mirror(&lab, &w1);
    assert_eq!(m["state"], "apart", "{m}");
    let why = m["why"].as_str().unwrap_or("");
    assert!(why.contains("git reset --keep aigit/main"), "{m}");
}

// 分支正要被往前带的那一刻，git 那边又动了它（有人推送进来，或者在那个目录里提交了）：
// 不盖掉。下一个命令把两边合起来。
#[test]
fn what_git_did_at_that_moment_is_not_overwritten() {
    for checked_out in [true, false] {
        let lab = Lab::new(if checked_out {
            "m-race-dir"
        } else {
            "m-race-ref"
        });
        let (repo, w1) = (lab.repo(), lab.connect("w1"));
        if !checked_out {
            lab.git(&repo, &["switch", "-q", "-c", "elsewhere"]);
        }
        let start = lab.main();
        lab.set_line(&w1, "f.txt", 2, "two");
        lab.quiet(&w1, &["land", "--no-wait"]);
        let gate = lab.root.join("gate");
        fs::create_dir_all(&gate).unwrap();
        let pause = format!("follow={}", gate.display());
        let own = std::thread::scope(|s| {
            let running = s.spawn(|| {
                lab.run(
                    &repo,
                    &["queue", "run"],
                    &[("AIGIT_TEST_PAUSE", pause.as_str())],
                    None,
                )
            });
            lab.wait_until("the runner to be about to move the branch", || {
                gate.join("reached").exists() || running.is_finished()
            });
            // Git moves the branch first.
            let own = if checked_out {
                lab.write(&repo, "own.txt", "own\n");
                lab.git(&repo, &["add", "own.txt"]);
                lab.git(&repo, &["commit", "-q", "-m", "own"]);
                lab.branch_main()
            } else {
                let tree = lab.git(&repo, &["rev-parse", &format!("{start}^{{tree}}")]);
                let made = ["commit-tree", &tree, "-p", &start, "-m", "pushed"];
                let pushed = lab.git(&repo, &made);
                lab.git(&repo, &["update-ref", "refs/heads/main", &pushed, &start]);
                pushed
            };
            fs::write(gate.join("go"), "").unwrap();
            let r = running.join().unwrap();
            assert_eq!(r.code, 0, "{} {}", r.out, r.err);
            own
        });
        assert_eq!(
            lab.branch_main(),
            own,
            "{checked_out}: what git did is still there"
        );
        let landing = lab.main();
        assert_ne!(landing, start);

        lab.ok(&w1, &["status"]);
        assert_eq!(parents(&lab, &lab.main()), [landing, own], "{checked_out}");
        assert_eq!(lab.branch_main(), lab.main(), "{checked_out}");
    }
}

// 那个目录里并入主干做到一半（冲突标记还没解）：就算 git 肯让它前进，也不在这时候挪它的 HEAD。
#[test]
fn a_directory_half_way_through_taking_main_in_is_left_alone() {
    let lab = Lab::new("m-midway");
    let repo = lab.repo();
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    let start = lab.main();
    lab.set_line(&repo, "f.txt", 5, "local five");
    lab.set_line(&w1, "f.txt", 5, "landed five");
    assert!(landed(&lab.ok(&w1, &["land"])));
    lab.settle();
    let st = lab.ok(&repo, &["merge"]);
    assert_eq!(strings(&st["unresolved"]), ["f.txt"]);

    // What landed is taken back by another landing. Going forward would not
    // touch a single file now, so git would let the branch go.
    lab.ok(&w2, &["sync"]);
    lab.set_line(&w2, "f.txt", 5, "5");
    assert!(landed(&lab.ok(&w2, &["land"])));
    lab.settle();
    let tree = |of: &str| lab.git(&repo, &["rev-parse", &format!("{of}^{{tree}}")]);
    assert_eq!(tree(MAIN), tree(&start));
    assert_eq!(
        lab.branch_main(),
        start,
        "not moved under a merge that is half done"
    );
    let m = mirror(&lab, &w1);
    assert!(m["why"].as_str().unwrap_or("").contains("做到一半"), "{m}");
}

// 队列里还有请求在等：命令不去带分支，留给处理程序在这一批做完时带一次。
#[test]
fn a_command_leaves_it_to_the_runner_while_requests_wait() {
    let lab = Lab::new("m-leave");
    let (repo, w1, w2) = (lab.repo(), lab.connect("w1"), lab.connect("w2"));
    let start = lab.main();
    lab.git(&repo, &["config", "aigit.follow", "false"]);
    lab.set_line(&w1, "f.txt", 2, "two");
    assert!(landed(&lab.ok(&w1, &["land"])));
    lab.settle();
    lab.set_line(&w2, "f.txt", 9, "nine");
    lab.quiet(&w2, &["land", "--no-wait"]);
    lab.git(&repo, &["config", "--unset", "aigit.follow"]);

    lab.quiet(&w1, &["status"]);
    assert_eq!(lab.branch_main(), start, "left to the runner");
    lab.ok(&repo, &["queue", "run"]);
    assert_eq!(lab.branch_main(), lab.main());
    assert_eq!(lab.line(&repo, "f.txt", 9), "nine");
}

// 两个命令几乎同时看：一次只有一个去看分支、记“上次对齐的位置”，另一个这次不看，留给下一条命令。
// 先看的那个不会把位置记回它当时看到的旧位置。记回去的后果：之后用 git 把分支退回那个旧位置，
// 会被当成“git 没动过”，分支又被带回去。
#[test]
fn a_command_that_looked_earlier_does_not_put_back_what_it_saw() {
    let lab = Lab::new("m-seen");
    let repo = lab.repo();
    let seen = || {
        let db = rusqlite::Connection::open(lab.data().join("state.db")).unwrap();
        let ask = "SELECT value FROM meta WHERE key='branch_seen:main'";
        db.query_row(ask, [], |r| r.get::<_, String>(0)).unwrap()
    };
    assert_eq!(seen(), lab.main(), "noted when the center was made");
    // Level at a place that is not noted yet (both put there by hand), so
    // that noting it is the last thing the first command does.
    lab.git(&repo, &["commit", "-q", "--allow-empty", "-m", "one"]);
    let one = lab.branch_main();
    lab.git(&repo, &["update-ref", "refs/aigit/main", &one]);
    let gate = lab.root.join("gate");
    fs::create_dir_all(&gate).unwrap();
    let pause = format!("seen={}", gate.display());
    std::thread::scope(|s| {
        let first = s.spawn(|| {
            lab.run(
                &repo,
                &["ls"],
                &[("AIGIT_TEST_PAUSE", pause.as_str())],
                None,
            )
        });
        lab.wait_until("the first command to be about to note the branch", || {
            gate.join("reached").exists() || first.is_finished()
        });
        assert_ne!(seen(), one, "stopped before noting it");
        lab.git(&repo, &["commit", "-q", "--allow-empty", "-m", "two"]);
        lab.quiet(&repo, &["ls"]);
        assert_ne!(seen(), lab.branch_main(), "left to the one looking");
        fs::write(gate.join("go"), "").unwrap();
        let r = first.join().unwrap();
        assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    });
    assert_eq!(seen(), one, "what the first saw");
    lab.ok(&repo, &["ls"]);
    assert_eq!(seen(), lab.branch_main(), "the newer note stands");
    assert_eq!(lab.main(), lab.branch_main());
    // So a rewind to the older place is seen as one.
    lab.git(&repo, &["reset", "-q", "--hard", &one]);
    lab.ok(&repo, &["ls"]);
    assert_eq!(lab.main(), one, "the rewind is taken");
    assert_eq!(lab.branch_main(), one);
}

// 带动分支用的是 git 自己的合并，但不让它顺带启动 git 的自动维护（gc --auto）：在放不到后台的
// 系统上（Windows），合并要等它跑完，处理程序拿着队列的锁跟着等。
#[test]
fn bringing_the_branch_forward_starts_no_upkeep_of_gits() {
    let lab = Lab::new("m-upkeep");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    let trace = lab.root.join("trace");
    fs::create_dir_all(&trace).unwrap();
    lab.set_line(&w1, "f.txt", 2, "two");
    lab.quiet(&w1, &["land", "--no-wait"]);
    let traced = [("GIT_TRACE2_EVENT", trace.to_str().unwrap())];
    let r = lab.run(&repo, &["queue", "run"], &traced, None);
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    assert_eq!(lab.branch_main(), lab.main());
    assert_eq!(lab.line(&repo, "f.txt", 2), "two");
    let mut started = String::new();
    for file in fs::read_dir(&trace).unwrap() {
        started += &fs::read_to_string(file.unwrap().path()).unwrap();
    }
    assert!(started.contains("\"--ff-only\""), "the merge: {started}");
    assert!(!started.contains("\"maintenance\""), "{started}");
}

// 带动分支用的是 git 自己的快进，git 会叫那个目录里的 hook（post-merge）。hook 里再运行 aigit：
// 外面那条命令拿着那个目录和分支的锁在等 git，里面这条再去等，两边都走不了。所以里面这条直接拒绝。
#[test]
fn aigit_run_by_a_hook_of_a_git_we_started_refuses_instead_of_waiting() {
    let lab = Lab::new("m-nested");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    let said = lab.root.join("said.txt");
    // The hook does not wait for it. Were it not refused, it would go ahead
    // once the command outside is done: the test would fail, not hang.
    let script = format!(
        "#!/bin/sh\n'{AIGIT}' --json status > '{}' 2>&1 &\n",
        said.display()
    );
    let hook = repo.join(".git/hooks/post-merge");
    fs::create_dir_all(hook.parent().unwrap()).unwrap();
    fs::write(&hook, script).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
    }
    lab.set_line(&w1, "f.txt", 2, "two");
    lab.quiet(&w1, &["land", "--no-wait"]);
    let r = lab.run(&repo, &["queue", "run"], &[], None);
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    assert_eq!(
        lab.branch_main(),
        lab.main(),
        "the branch was brought forward"
    );
    lab.wait_until("the command in the hook to answer", || {
        !lab.read(&lab.root, "said.txt").trim().is_empty()
    });
    let said = lab.read(&lab.root, "said.txt");
    assert!(said.contains("\"error\":\"nested\""), "{said}");
    assert!(said.contains("AIGIT_NESTED"), "says how: {said}");
    // The same command outside any hook is not affected.
    assert_eq!(mirror(&lab, &repo)["state"], "level");
}

// 一条命令刚读了“上次对齐的位置”，处理程序落了地、要把分支带到新主干：它等这条命令看完再带。
// 这条命令看到的是还没带的分支，不会把它当成“有人用 git 把分支退回去了”，主干不跟着退。
#[test]
fn a_branch_brought_forward_meanwhile_is_not_taken_for_one_put_back() {
    let lab = Lab::new("m-look");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    let start = lab.main();
    lab.set_line(&w1, "f.txt", 2, "two");
    lab.quiet(&w1, &["land", "--no-wait"]);
    let gate = lab.root.join("gate");
    fs::create_dir_all(&gate).unwrap();
    let pause = format!("look={}", gate.display());
    std::thread::scope(|s| {
        let looking = s.spawn(|| {
            lab.run(
                &repo,
                &["ls"],
                &[
                    ("AIGIT_TEST_PAUSE", pause.as_str()),
                    ("AIGIT_NO_RUNNER", "1"),
                ],
                None,
            )
        });
        lab.wait_until("the command to have begun to look", || {
            gate.join("reached").exists() || looking.is_finished()
        });
        let running = s.spawn(|| lab.run(&repo, &["queue", "run"], &[], None));
        lab.wait_until("the landing", || {
            lab.main() != start || running.is_finished()
        });
        fs::write(gate.join("go"), "").unwrap();
        let r = looking.join().unwrap();
        assert_eq!(r.code, 0, "{} {}", r.out, r.err);
        let r = running.join().unwrap();
        assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    });
    assert_eq!(lab.main_line("f.txt", 2), "two", "the landing is on main");
    assert_eq!(lab.commits_on_main(), 2);
    assert_eq!(lab.branch_main(), lab.main());
    let moves = moves_of_main(&lab);
    assert!(
        moves.iter().all(|e| e["data"]["rewritten"] == false),
        "{moves:?}"
    );
}

// 检出 main 的目录里有个被 git 忽略的文件，落地的内容在同一个位置有了文件：git 平时会直接盖掉被忽略的
// 文件，带动分支时不让它盖。分支留在原地，说明原因；把文件挪走之后跟上。
#[test]
fn an_ignored_file_in_the_way_is_not_written_over() {
    let lab = Lab::new("m-ignored");
    let repo = lab.repo();
    lab.write(&repo, ".gitignore", "local.txt\n");
    lab.git(&repo, &["add", ".gitignore"]);
    lab.git(&repo, &["commit", "-q", "-m", "ignore"]);
    let w1 = lab.connect("w1");
    let start = lab.main();
    lab.write(&repo, "local.txt", "kept here only\n");
    lab.write(&w1, "local.txt", "landed\n");
    lab.git(&w1, &["add", "-f", "local.txt"]);
    assert!(landed(&lab.ok(&w1, &["land"])));
    lab.settle();
    assert_eq!(lab.on_main("local.txt"), "landed");
    assert_eq!(lab.read(&repo, "local.txt"), "kept here only\n");
    assert_eq!(lab.branch_main(), start);
    let m = mirror(&lab, &w1);
    assert_eq!(m["state"], "behind", "{m}");
    assert!(m["why"].as_str().unwrap_or("").contains("local.txt"), "{m}");

    fs::rename(repo.join("local.txt"), lab.root.join("aside.txt")).unwrap();
    lab.settle();
    assert_eq!(lab.branch_main(), lab.main());
    assert_eq!(lab.read(&repo, "local.txt"), "landed\n");
}

// 把 aigit.main 改成另一个分支：给原来那个分支记下的位置不算数。新分支落后主干就被带上来，主干不往回退。
#[test]
fn naming_another_branch_does_not_take_main_back() {
    let lab = Lab::new("m-rename");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    lab.git(&repo, &["branch", "feature"]);
    lab.set_line(&w1, "f.txt", 2, "two");
    assert!(landed(&lab.ok(&w1, &["land"])));
    lab.settle();
    let main = lab.main();
    lab.git(&repo, &["config", "aigit.main", "feature"]);
    lab.ok(&w1, &["status"]);
    lab.settle();
    assert_eq!(lab.main(), main, "main stays where it is");
    assert_eq!(lab.count("landed", None), 1);
    assert_eq!(
        lab.git(&repo, &["rev-parse", "feature"]),
        main,
        "the branch named now is brought to main"
    );
    let m = mirror(&lab, &w1);
    assert_eq!(m["branch"], "feature", "{m}");
    assert_eq!(m["state"], "level", "{m}");
}

// 83. 把 aigit.main 改成另一个分支：给原来那个分支记下的“被挡住了”不算在新分支头上，
//     哪怕两个分支在同一个提交上。新分支没人检出，下一条命令就把它带上来。
#[test]
fn what_held_one_branch_back_does_not_hold_another() {
    let lab = Lab::new("m-other");
    let repo = lab.repo();
    lab.write(&repo, ".gitignore", "local.txt\n");
    lab.git(&repo, &["add", ".gitignore"]);
    lab.git(&repo, &["commit", "-q", "-m", "ignore"]);
    let w1 = lab.connect("w1");
    let start = lab.main();
    lab.write(&repo, "local.txt", "kept here only\n");
    lab.write(&w1, "local.txt", "landed\n");
    lab.git(&w1, &["add", "-f", "local.txt"]);
    assert!(landed(&lab.ok(&w1, &["land"])));
    lab.settle();
    assert_eq!(lab.branch_main(), start, "held back by the file in the way");

    lab.git(&repo, &["branch", "other", &start]);
    lab.git(&repo, &["config", "aigit.main", "other"]);
    // The command itself: nothing has been through the queue since.
    lab.ok(&w1, &["status"]);
    assert_eq!(
        lab.git(&repo, &["rev-parse", "refs/heads/other"]),
        lab.main(),
        "nothing holds this one"
    );
    assert_eq!(lab.read(&repo, "local.txt"), "kept here only\n");
    lab.settle();
}

// 83 续. 同样，给原来那个分支说过的“合不上”，对新分支要再说一次（事件里写的是新分支的名字）。
#[test]
fn what_was_told_of_one_branch_is_told_of_another() {
    let lab = Lab::new("m-other-apart");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    lab.set_line(&repo, "f.txt", 5, "local five");
    lab.set_line(&w1, "f.txt", 5, "landed five");
    assert!(landed(&lab.ok(&w1, &["land"])));
    lab.settle();
    lab.git(&repo, &["commit", "-q", "-am", "by hand"]);
    let own = lab.branch_main();
    assert_eq!(mirror(&lab, &w1)["state"], "conflict");
    assert_eq!(lab.count("branch_apart", None), 1);

    lab.git(&repo, &["branch", "other", &own]);
    lab.git(&repo, &["config", "aigit.main", "other"]);
    let m = mirror(&lab, &w1);
    assert_eq!(m["branch"], "other", "{m}");
    assert_eq!(m["state"], "conflict", "{m}");
    assert_eq!(
        lab.count("branch_apart", None),
        2,
        "told of the branch named now"
    );
    let last = lab
        .events()
        .into_iter()
        .rfind(|e| e["kind"] == "branch_apart");
    assert_eq!(last.unwrap()["data"]["name"], "other");
    lab.settle();
}

// 检出 main 的目录被直接删掉了（没有 git worktree prune）：git 还列着它，但它已经不在了。
// 分支当作没人检出，照样带上来。
#[test]
fn a_work_tree_that_is_gone_does_not_hold_the_branch_back() {
    let lab = Lab::new("m-gone");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    lab.git(&repo, &["checkout", "-q", "--detach"]);
    let gone = lab.root.join("gone");
    let path = gone.to_str().unwrap();
    lab.git(&repo, &["worktree", "add", "-q", path, "main"]);
    fs::remove_dir_all(&gone).unwrap();
    lab.set_line(&w1, "f.txt", 2, "two");
    assert!(landed(&lab.ok(&w1, &["land"])));
    lab.settle();
    assert_eq!(lab.branch_main(), lab.main());
    assert_eq!(mirror(&lab, &w1)["state"], "level");
}

// 配置的分支是个指向别处的符号引用：不当成“没有这个分支”悄悄过去。每条命令在标准错误里说，
// status 里也说；命令自己的事照常做完，两个名字都不动。
#[test]
fn a_branch_that_points_elsewhere_is_said_to_be_one() {
    let lab = Lab::new("m-symbolic");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    lab.git(&repo, &["checkout", "-q", "-b", "other"]);
    lab.git(
        &repo,
        &["symbolic-ref", "refs/heads/main", "refs/heads/other"],
    );
    let other = lab.git(&repo, &["rev-parse", "other"]);
    let r = lab.run(&w1, &["status"], &[], None);
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    assert!(r.err.contains("符号引用"), "{}", r.err);
    assert_eq!(r.json["mirror"]["state"], "bad_ref", "{}", r.out);
    assert!(lab.text(&w1, &["status"]).contains("没有和主干对齐"));
    lab.set_line(&w1, "f.txt", 2, "two");
    assert!(landed(&lab.ok(&w1, &["land"])));
    lab.settle();
    assert_eq!(lab.main_line("f.txt", 2), "two");
    assert_eq!(lab.git(&repo, &["rev-parse", "other"]), other);
}

// 检出 main 分支的目录里，git 并入之后跑的钩子很慢：别的落地照样进主干，不等它。
// 钩子跑完，分支被带到最新的主干，而不是停在钩子开始时的那个。
#[test]
fn a_slow_hook_on_the_branch_does_not_hold_up_landings() {
    let lab = Lab::new("m-slow-hook");
    let repo = lab.repo();
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    let (inside, go) = (lab.root.join("hook-in"), lab.root.join("hook-go"));
    // Bounded: were landings held up, the test fails instead of hanging.
    let script = format!(
        "#!/bin/sh\ntouch '{}'\ni=0\nwhile [ ! -e '{}' ] && [ $i -lt 3000 ]; do sleep 0.01; i=$((i+1)); done\n",
        inside.display(),
        go.display()
    );
    let hook = repo.join(".git/hooks/post-merge");
    fs::create_dir_all(hook.parent().unwrap()).unwrap();
    fs::write(&hook, script).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
    }
    lab.set_line(&w1, "f.txt", 2, "two");
    assert!(landed(&lab.ok(&w1, &["land"])));
    let first = lab.main();
    lab.wait_until("the hook to start", || inside.exists());

    let started = std::time::Instant::now();
    lab.set_line(&w2, "f.txt", 8, "eight");
    let r = lab.ok(&w2, &["land"]);
    assert!(landed(&r), "{r}");
    assert!(started.elapsed().as_secs() < 15, "{:?}", started.elapsed());
    assert!(!go.exists());
    assert_eq!(lab.branch_main(), first, "the hook is still running");

    fs::write(&go, "").unwrap();
    let last = lab.main();
    assert_ne!(last, first);
    lab.wait_until("the branch to reach the last landing", || {
        lab.branch_main() == last
    });
}

// 处理程序落地后正在把分支带到主干、还没记下带到了哪里：这时候下一条命令不跟着对齐。
// 否则用户刚用 git 把主干退回去，会被当成“分支上有人提交了新东西”又拉回来。
#[test]
fn a_command_leaves_the_branch_alone_while_the_runner_brings_it_along() {
    let lab = Lab::new("m-turn");
    let repo = lab.repo();
    let first = lab.main();
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "two");
    lab.quiet(&w, &["land", "--no-wait"]);
    let gate = lab.root.join("gate");
    fs::create_dir_all(&gate).unwrap();
    let pause = format!("seen={}", gate.display());
    std::thread::scope(|s| {
        let running = s.spawn(|| {
            lab.run(
                &repo,
                &["queue", "run"],
                &[("AIGIT_TEST_PAUSE", pause.as_str())],
                None,
            )
        });
        lab.wait_until("the runner to be about to note the branch", || {
            gate.join("reached").exists() || running.is_finished()
        });
        let landed = lab.main();
        assert_ne!(landed, first);
        lab.git(&repo, &["update-ref", MAIN, &first, &landed]);
        let r = lab.run(&repo, &["ls"], &[("AIGIT_NO_RUNNER", "1")], None);
        assert_eq!(r.code, 0, "{} {}", r.out, r.err);
        assert_eq!(lab.main(), first, "main is where it was put back to");
        while !running.is_finished() {
            let _ = fs::write(gate.join("go"), "");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let r = running.join().unwrap();
        assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    });
    assert_eq!(lab.main(), first);
}
