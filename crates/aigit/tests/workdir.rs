//! The work-directory side and the command line, as a person or an agent uses them.
mod common;

use common::{Lab, MAIN, strings};
use serde_json::Value;
use std::fs;
use std::path::Path;

fn landed(v: &Value) -> bool {
    v["entry"]["state"] == "landed"
}

// 两个目录各改各的，先后落地。
#[test]
fn two_directories_land_one_after_the_other() {
    let lab = Lab::new("basic");
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    assert_eq!(lab.branch(&w1), "refs/heads/aigit/w1");
    lab.set_line(&w1, "f.txt", 2, "two");
    lab.set_line(&w2, "f.txt", 9, "nine");
    lab.write(&w2, "sub/new.txt", "new\n");

    let first = lab.ok(&w1, &["sync"]);
    assert!(first["published"].is_string());
    assert_eq!(
        first["status"]["change"]["title"], "w1",
        "the title defaults to the branch name"
    );
    assert_eq!(
        first["status"]["change"]["name"], "tester",
        "the name is filled in from git"
    );
    assert_eq!(
        lab.ok(&w1, &["sync"])["published"],
        Value::Null,
        "nothing new, nothing recorded"
    );

    let r = lab.ok(&w1, &["land", "-m", "改第二行"]);
    assert!(landed(&r));
    assert_eq!(r["work"]["closed"], "landed");
    assert!(r["work"]["status"]["change"]["state"] == "closed");
    let change = r["entry"]["change"].as_str().unwrap();
    let version = r["entry"]["version"].as_str().unwrap();

    // One commit on main per landing, saying what it was.
    let body = lab.git(&lab.repo(), &["log", "-1", "--format=%an%n%B", MAIN]);
    assert!(body.starts_with("tester\n改第二行\n"), "{body}");
    assert!(body.contains(&format!("Aigit-Change: {change}")));
    assert!(body.contains(&format!("Aigit-Version: {version}")));
    assert_eq!(
        lab.git(&lab.repo(), &["rev-list", "--count", "--no-merges", MAIN]),
        "2"
    );

    // The directory that landed is now simply at main, with nothing pending.
    assert_eq!(lab.git(&w1, &["rev-parse", "HEAD"]), lab.main());
    assert_eq!(lab.status(&w1), "");
    assert_eq!(lab.ok(&w1, &["status"])["status"], Value::Null);
    assert_eq!(lab.run(&w1, &["land"], &[], None).json["error"], "nothing");

    // The other one takes main in when it syncs, and keeps its own edits uncommitted.
    let r = lab.ok(
        &w2,
        &[
            "land",
            "--title",
            "第九行和新文件",
            "--label",
            "agent=claude",
        ],
    );
    assert!(landed(&r));
    assert_eq!(lab.line(&w2, "f.txt", 2), "two");
    let log = lab.git(&lab.repo(), &["log", "--format=%s", MAIN]);
    assert_eq!(
        log.lines().collect::<Vec<_>>(),
        ["第九行和新文件", "改第二行", "init"]
    );
    let body = lab.git(&lab.repo(), &["log", "-1", "--format=%B", MAIN]);
    assert!(body.contains("Aigit-Label: agent=claude"), "{body}");
    assert_eq!(lab.on_main("sub/new.txt"), "new");

    let all = lab.ok(&lab.repo(), &["ls", "--all"]);
    assert_eq!(all["changes"].as_array().unwrap().len(), 2);
    assert!(
        lab.ok(&lab.repo(), &["ls"])["changes"]
            .as_array()
            .unwrap()
            .is_empty()
    );
}

// 只有一个目录、就在 main 分支上干活，也一样用：落地之后这个目录的 main 分支就在主干上。
#[test]
fn one_directory_on_main_is_enough() {
    let lab = Lab::new("single");
    let repo = lab.repo();
    for (i, text) in ["first", "second"].iter().enumerate() {
        lab.set_line(&repo, "f.txt", 2, text);
        lab.write(&repo, &format!("n{i}.txt"), "n\n");
        let st = lab.ok(&repo, &["sync"]);
        assert_eq!(
            st["status"]["change"]["title"], "repo",
            "on main the title defaults to the directory name"
        );
        let r = lab.ok(&repo, &["land"]);
        assert!(landed(&r), "{r}");
        assert_eq!(lab.main_line("f.txt", 2), *text);
        assert_eq!(lab.branch(&repo), "refs/heads/main");
        assert_eq!(lab.branch_main(), lab.main(), "the branch is where main is");
        assert_eq!(lab.status(&repo), "");
        assert_eq!(r["work"]["closed"], "landed");
        assert_eq!(r["work"]["behind"], false);
        assert_eq!(r["work"]["parked"], false, "still said, for who reads it");
    }
    assert_eq!(lab.commits_on_main(), 3);
    assert_eq!(
        lab.git(&repo, &["log", "--format=%H", "main"]),
        lab.git(&repo, &["log", "--format=%H", "aigit/main"]),
        "plain `git log main` shows what landed"
    );
}

// 一个空目录：init，写文件，落地。
#[test]
fn starting_from_an_empty_directory() {
    let lab = Lab::empty("plain");
    let dir = lab.root.join("plain");
    fs::create_dir_all(&dir).unwrap();
    let r = lab.ok(&dir, &["init"]);
    assert_eq!(r["main"], "main", "the branch main starts from");
    assert_eq!(r["ref"], MAIN, "where main is kept");
    assert!(
        Path::new(r["dir"].as_str().unwrap())
            .join("state.db")
            .is_file()
    );
    assert_eq!(lab.run(&dir, &["land"], &[], None).json["error"], "nothing");

    lab.write(&dir, "hello.txt", "hello\n");
    let r = lab.ok(&dir, &["land", "-m", "第一个文件"]);
    assert!(landed(&r), "{r}");
    assert_eq!(lab.git(&dir, &["show", "aigit/main:hello.txt"]), "hello");
    assert_eq!(lab.branch(&dir), "refs/heads/main");
    assert_eq!(
        lab.git(&dir, &["rev-parse", "HEAD"]),
        lab.git(&dir, &["rev-parse", MAIN])
    );
    assert_eq!(lab.status(&dir), "");

    // Not initialised, and not a repository: said plainly.
    let other = lab.root.join("other");
    fs::create_dir_all(&other).unwrap();
    assert_eq!(lab.run(&other, &["status"], &[], None).code, 1);
    lab.git(&other, &["init", "-q"]);
    assert_eq!(
        lab.run(&other, &["status"], &[], None).json["error"],
        "not_initialized"
    );
}

// 检出了 main 分支的那个目录是一个普通的工作目录：别处落地不碰它（分支、HEAD、文件、
// git status 都不变），在那里 sync 才跟上，本地没提交的修改留着。
#[test]
fn the_directory_on_the_branch_main_follows_when_it_syncs() {
    let lab = Lab::new("follow");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    let start = lab.main();
    let moves = || lab.git(&repo, &["reflog", "show", "--format=%H %gs", "HEAD"]);
    let before = moves();

    // A landing moves main, and nothing here.
    lab.write(&repo, "g.txt", "local\n");
    lab.set_line(&w1, "f.txt", 2, "two");
    lab.write(&w1, "new.txt", "new\n");
    assert!(landed(&lab.ok(&w1, &["land"])));
    lab.settle();
    assert_ne!(lab.main(), start);
    assert_eq!(lab.branch(&repo), "refs/heads/main");
    assert_eq!(lab.branch_main(), start);
    assert_eq!(lab.git(&repo, &["rev-parse", "HEAD"]), start);
    assert_eq!(
        moves(),
        before,
        "HEAD was not moved, not even away and back"
    );
    assert_eq!(lab.line(&repo, "f.txt", 2), "2");
    assert!(!repo.join("new.txt").exists());
    assert_eq!(
        lab.status(&repo),
        " M g.txt",
        "git sees the local edit only"
    );
    assert_eq!(lab.ok(&repo, &["status"])["behind"], true);

    // Asked to, it takes main in underneath the local edit.
    let st = lab.ok(&repo, &["sync"]);
    assert_eq!(st["merged"], true, "{st}");
    assert_eq!(st["behind"], false, "{st}");
    assert_eq!(lab.branch(&repo), "refs/heads/main");
    assert_eq!(lab.branch_main(), lab.main());
    assert_eq!(lab.line(&repo, "f.txt", 2), "two");
    assert_eq!(lab.read(&repo, "new.txt"), "new\n");
    assert_eq!(lab.read(&repo, "g.txt"), "local\n");
    assert_eq!(lab.status(&repo), " M g.txt");

    // A local edit that collides: the directory is left exactly as it was,
    // on its branch, and says so.
    let old = lab.main();
    lab.set_line(&repo, "f.txt", 5, "local five");
    lab.set_line(&w1, "f.txt", 5, "landed five");
    assert!(landed(&lab.ok(&w1, &["land"])));
    assert_ne!(lab.main(), old);
    let st = lab.ok(&repo, &["sync"]);
    assert_eq!(strings(&st["pending"]), ["f.txt"]);
    assert_eq!(st["behind"], true, "{st}");
    assert_eq!(lab.branch(&repo), "refs/heads/main");
    assert_eq!(lab.branch_main(), old);
    assert_eq!(lab.line(&repo, "f.txt", 5), "local five");
    assert_eq!(lab.status(&repo), " M f.txt\n M g.txt");

    // Resolved there, the branch is at main again.
    let st = lab.ok(&repo, &["merge"]);
    assert_eq!(strings(&st["unresolved"]), ["f.txt"]);
    let text = lab.read(&repo, "f.txt");
    assert!(
        text.contains("local five") && text.contains("landed five") && text.contains("<<<<<<< ")
    );
    let mut fixed = common::LINES.replace("2\n", "two\n");
    fixed = fixed.replace("5\n", "both five\n");
    lab.write(&repo, "f.txt", &fixed);
    let st = lab.ok(&repo, &["sync"]);
    assert_eq!(st["behind"], false);
    assert_eq!(lab.branch(&repo), "refs/heads/main");
    assert_eq!(lab.branch_main(), lab.main());
    assert_eq!(lab.status(&repo), " M f.txt\n M g.txt");

    assert!(landed(&lab.ok(&repo, &["land"])));
    assert_eq!(lab.main_line("f.txt", 5), "both five");
    assert_eq!(lab.on_main("g.txt"), "local");
    assert_eq!(lab.branch(&repo), "refs/heads/main");
    assert_eq!(lab.branch_main(), lab.main());
    assert_eq!(lab.status(&repo), "");
    // And the other directory picks all of it up.
    lab.ok(&w1, &["sync"]);
    assert_eq!(lab.line(&w1, "f.txt", 5), "both five");
    assert_eq!(lab.read(&w1, "g.txt"), "local\n");
}

// 在 main 分支上用 git 提交、reset：动的只是这个目录自己的分支，主干不动，别的目录看不到。
// 提交过的内容和别的改动一样，走 land 进主干。
#[test]
fn git_on_the_branch_main_does_not_move_main() {
    let lab = Lab::new("own-branch");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    let start = lab.main();
    lab.set_line(&w1, "f.txt", 2, "two");
    assert!(landed(&lab.ok(&w1, &["land"])));
    let main = lab.main();
    lab.ok(&repo, &["sync"]);
    assert_eq!(lab.branch_main(), main);
    let seen_to_move = lab.count("main_advanced", None);

    // The branch thrown back with git: main stays, and a sync brings the
    // branch to it again.
    lab.git(&repo, &["reset", "-q", "--hard", &start]);
    assert_eq!(lab.ok(&w1, &["sync"])["behind"], false);
    assert_eq!(lab.main(), main);
    assert_eq!(lab.main_line("f.txt", 2), "two");
    lab.ok(&repo, &["sync"]);
    assert_eq!(lab.branch_main(), main);
    assert_eq!(lab.line(&repo, "f.txt", 2), "two");

    // A commit made there with git is this directory's own.
    lab.set_line(&repo, "f.txt", 9, "nine");
    lab.git(&repo, &["commit", "-q", "-am", "by hand"]);
    let own = lab.branch_main();
    let st = lab.ok(&w1, &["sync"]);
    assert_eq!(st["merged"], false, "{st}");
    assert_eq!(lab.main(), main);
    assert_eq!(lab.line(&w1, "f.txt", 9), "9");
    assert_eq!(lab.count("main_advanced", None), seen_to_move);

    // It gets into main by landing, as one commit of main's own.
    let r = lab.ok(&repo, &["land", "-m", "第九行"]);
    assert!(landed(&r), "{r}");
    assert_eq!(lab.main_line("f.txt", 9), "nine");
    let log = lab.git(&repo, &["log", "--format=%s", MAIN]);
    assert_eq!(log.lines().collect::<Vec<_>>(), ["第九行", "w1", "init"]);
    // The branch keeps its own commit, joined with main.
    assert_eq!(
        lab.git(&repo, &["log", "-1", "--format=%P"]),
        format!("{own} {}", lab.main())
    );
    assert_eq!(lab.branch(&repo), "refs/heads/main");
    assert_eq!(lab.status(&repo), "");
    assert_eq!(
        lab.git(&repo, &["rev-parse", "HEAD^{tree}"]),
        lab.git(&repo, &["rev-parse", "aigit/main^{tree}"])
    );
    lab.ok(&w1, &["sync"]);
    assert_eq!(lab.line(&w1, "f.txt", 9), "nine");
}

// 中心里没有主干引用（旧版本建的中心，或者被人删了）：打开时让主干从 main 分支现在的提交开始。
// 有了以后不再看那个分支。两个都没有：明说。
#[test]
fn main_is_started_from_the_branch_once() {
    let lab = Lab::new("seed");
    let repo = lab.repo();
    let start = lab.main();
    assert_eq!(start, lab.branch_main(), "init started main at the branch");
    assert!(
        !lab.data()
            .parent()
            .unwrap()
            .join("logs/refs/aigit/main")
            .exists(),
        "git keeps no history of it"
    );

    // The branch moves on; main is not started a second time.
    lab.git(&repo, &["commit", "-q", "--allow-empty", "-m", "later"]);
    let later = lab.branch_main();
    assert_ne!(later, start);
    lab.ok(&repo, &["ls"]);
    assert_eq!(lab.main(), start);
    assert_eq!(lab.ok(&repo, &["init"])["ref"], MAIN);
    assert_eq!(lab.main(), start, "nor by another init");

    // No main: started where the branch is now.
    lab.git(&repo, &["update-ref", "-d", MAIN]);
    lab.ok(&repo, &["ls"]);
    assert_eq!(lab.main(), later);
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "two");
    assert!(landed(&lab.ok(&w, &["land"])));
    assert_eq!(lab.commits_on_main(), 3);
    assert_eq!(lab.branch_main(), later);

    // Neither main nor the branch.
    let landed_at = lab.main();
    lab.git(&repo, &["update-ref", "-d", MAIN]);
    lab.git(&repo, &["update-ref", "-d", "refs/heads/main"]);
    let r = lab.run(&repo, &["ls"], &[], None);
    assert_eq!(r.code, 1, "{} {}", r.out, r.err);
    assert_eq!(r.json["error"], "no_main", "{} {}", r.out, r.err);
    assert!(r.json["data"]["detail"].is_null(), "{}", r.out);

    // The branch is there, but git cannot make the ref: said in git's words.
    lab.git(&repo, &["update-ref", "refs/heads/main", &landed_at]);
    let lock = lab.data().parent().unwrap().join("refs/aigit/main.lock");
    fs::create_dir_all(lock.parent().unwrap()).unwrap();
    fs::write(&lock, "").unwrap();
    let r = lab.run(&repo, &["ls"], &[], None);
    assert_eq!(r.code, 1, "{} {}", r.out, r.err);
    assert_eq!(r.json["error"], "no_main", "{} {}", r.out, r.err);
    let why = r.json["data"]["detail"].as_str().unwrap_or("");
    assert!(why.contains("main.lock"), "{}", r.out);
    fs::remove_file(&lock).unwrap();
    lab.ok(&repo, &["ls"]);
    assert_eq!(lab.main(), landed_at);
}

// 两个程序同时发现没有主干引用：一个先建了，另一个不能再把它挪回分支那里。
#[test]
fn main_started_by_another_meanwhile_is_left_where_it_is() {
    // The second time round, the branch is gone as well by then: main is
    // there all the same, and that is what counts.
    for branch_goes in [false, true] {
        let lab = Lab::new(if branch_goes {
            "seed-gone"
        } else {
            "seed-race"
        });
        let repo = lab.repo();
        let start = lab.main();
        lab.git(&repo, &["commit", "-q", "--allow-empty", "-m", "later"]);
        assert_ne!(lab.branch_main(), start);
        lab.git(&repo, &["update-ref", "-d", MAIN]);

        let gate = lab.root.join("gate");
        fs::create_dir_all(&gate).unwrap();
        let pause = format!("start_main={}", gate.display());
        let r = std::thread::scope(|s| {
            let looking = s.spawn(|| {
                lab.run(
                    &repo,
                    &["ls"],
                    &[("AIGIT_TEST_PAUSE", pause.as_str())],
                    None,
                )
            });
            lab.wait_until("the command to find main missing", || {
                gate.join("reached").exists() || looking.is_finished()
            });
            // Someone else starts main first, somewhere else than the branch.
            lab.git(&repo, &["update-ref", MAIN, &start]);
            if branch_goes {
                lab.git(&repo, &["update-ref", "-d", "refs/heads/main"]);
            }
            fs::write(gate.join("go"), "").unwrap();
            looking.join().unwrap()
        });
        assert_eq!(r.code, 0, "{branch_goes}: {} {}", r.out, r.err);
        assert!(gate.join("reached").exists(), "it did find main missing");
        assert_eq!(lab.main(), start, "{branch_goes}");
    }
}

// 工作目录不起名叫 main：它的分支 aigit/main 和主干在 git 里的简写是同一个。
#[test]
fn a_work_directory_is_not_named_main() {
    let lab = Lab::new("named-main");
    let repo = lab.repo();
    for name in ["main", "Main"] {
        let path = lab.root.join(name);
        let r = lab.run(&repo, &["connect", path.to_str().unwrap()], &[], None);
        assert_eq!(r.code, 1, "{name}: {}", r.out);
        assert_eq!(r.json["error"], "name", "{name}: {}", r.out);
        assert!(!path.exists(), "{name}");
    }
    // Nor anything else that would sit among aigit's own refs.
    for name in ["v", "V/x", "cand/1", "abandoned/old", "MAIN/x"] {
        let path = lab.root.join("other");
        let at = path.to_str().unwrap();
        let r = lab.run(&repo, &["connect", at, "--name", name], &[], None);
        assert_eq!(r.code, 1, "{name}: {}", r.out);
        assert_eq!(r.json["error"], "name", "{name}: {}", r.out);
        assert!(!path.exists(), "{name}");
    }
    assert_eq!(lab.git(&repo, &["for-each-ref", "refs/heads/aigit"]), "");

    // Under another name the same place is fine, and `aigit/main` still says main.
    let path = lab.root.join("main");
    let r = lab.ok(
        &repo,
        &["connect", path.to_str().unwrap(), "--name", "second"],
    );
    assert_eq!(r["branch"], "aigit/second");
    assert_eq!(lab.branch(&path), "refs/heads/aigit/second");
    assert_eq!(
        lab.git(&path, &["rev-parse", "--symbolic-full-name", "aigit/main"]),
        MAIN
    );
}

// 目录里自己用 git 提交过：提交留着，没提交的还是没提交。
#[test]
fn own_commits_are_kept() {
    let lab = Lab::new("commits");
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    lab.set_line(&w1, "f.txt", 2, "committed");
    lab.git(&w1, &["commit", "-q", "-am", "own commit"]);
    let own = lab.git(&w1, &["rev-parse", "HEAD"]);
    lab.write(&w1, "g.txt", "uncommitted\n");
    lab.set_line(&w2, "f.txt", 9, "theirs");
    assert!(landed(&lab.ok(&w2, &["land"])));
    let main = lab.main();

    let r = lab.ok(&w1, &["sync"]);
    assert_eq!(r["merged"], true);
    assert_eq!(r["behind"], false);
    assert_eq!(
        lab.git(&w1, &["log", "-1", "--format=%P"]),
        format!("{own} {main}"),
        "joined by a merge commit"
    );
    assert_eq!(lab.branch(&w1), "refs/heads/aigit/w1");
    assert_eq!(
        lab.git(&w1, &["show", "HEAD:f.txt"]).lines().nth(1),
        Some("committed")
    );
    assert_eq!(
        lab.git(&w1, &["show", "HEAD:f.txt"]).lines().nth(8),
        Some("theirs")
    );
    assert_eq!(lab.git(&w1, &["show", "HEAD:g.txt"]), "g");
    assert_eq!(
        lab.status(&w1),
        " M g.txt",
        "what was uncommitted is still uncommitted"
    );

    // The version holds everything, committed or not, and lands as one commit.
    assert!(landed(&lab.ok(&w1, &["land"])));
    assert_eq!(lab.main_line("f.txt", 2), "committed");
    assert_eq!(lab.on_main("g.txt"), "uncommitted");
    assert_eq!(
        lab.git(&lab.repo(), &["rev-list", "--count", "--merges", MAIN]),
        "0"
    );
    assert_eq!(lab.commits_on_main(), 3);
    assert_eq!(
        lab.status(&w1),
        "",
        "after landing the directory equals main"
    );
    assert_eq!(
        lab.git(&w1, &["rev-parse", "HEAD^{tree}"]),
        lab.git(&w1, &["rev-parse", "aigit/main^{tree}"])
    );
    assert_eq!(
        lab.git(&w1, &["merge-base", "--is-ancestor", &own, "HEAD"]),
        ""
    );
    assert_eq!(lab.ok(&w1, &["status"])["behind"], false);
}

// 放弃：文件回到主干的内容，原来的内容留了备份。
#[test]
fn abandoning_keeps_a_backup() {
    let lab = Lab::new("abandon");
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "committed");
    lab.git(&w, &["commit", "-q", "-am", "own commit"]);
    let own = lab.git(&w, &["rev-parse", "HEAD"]);
    lab.set_line(&w, "f.txt", 9, "loose");
    lab.write(&w, "new.txt", "new\n");
    lab.ok(&w, &["sync"]);
    let change = lab.change(&w);

    let r = lab.ok(&w, &["abandon"]);
    assert_eq!(r["abandoned"], change.as_str());
    assert_eq!(lab.read(&w, "f.txt"), common::LINES);
    assert!(!w.join("new.txt").exists());
    assert_eq!(lab.status(&w), "");
    assert_eq!(lab.git(&w, &["rev-parse", "HEAD"]), lab.main());
    assert_eq!(lab.branch(&w), "refs/heads/aigit/w1");

    let backup = r["backup"].as_str().unwrap();
    assert_eq!(lab.git(&w, &["show", &format!("{backup}:new.txt")]), "new");
    assert_eq!(
        lab.git(&w, &["show", &format!("{backup}:f.txt")])
            .lines()
            .nth(8),
        Some("loose")
    );
    assert_eq!(lab.git(&w, &["rev-parse", &format!("{backup}^")]), own);
    assert_eq!(
        lab.git(
            &w,
            &["rev-parse", &format!("refs/aigit/abandoned/{backup}")]
        ),
        backup
    );

    let shown = lab.ok(&lab.repo(), &["show", &change]);
    assert_eq!(shown["change"]["state"], "closed");
    assert_eq!(shown["change"]["close_reason"], "abandoned");
    assert_eq!(lab.ok(&w, &["status"])["status"], Value::Null);
    // The directory is usable again straight away.
    lab.write(&w, "g.txt", "again\n");
    assert!(landed(&lab.ok(&w, &["land"])));
    assert_eq!(lab.on_main("g.txt"), "again");
}

// 另起一个改动；按改动号关闭；被别处关掉后这里的内容算新改动。
#[test]
fn new_and_close() {
    let lab = Lab::new("close");
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "two");
    lab.ok(&w, &["sync"]);
    let c1 = lab.change(&w);

    let r = lab.ok(&w, &["new", "第二个改动"]);
    assert_eq!(r["closed"], c1.as_str());
    assert_eq!(
        lab.ok(&lab.repo(), &["show", &c1])["change"]["close_reason"],
        "replaced"
    );
    lab.set_line(&w, "f.txt", 9, "nine");
    let st = lab.ok(&w, &["sync"]);
    let c2 = lab.change(&w);
    assert_ne!(c2, c1);
    assert_eq!(st["status"]["change"]["title"], "第二个改动");
    assert_eq!(st["status"]["versions"], 1);

    // Closed from somewhere else, by a prefix of its id.
    let r = lab.ok(&lab.repo(), &["close", &c2[..8]]);
    assert_eq!(r["change"]["id"], c2.as_str());
    assert_eq!(r["change"]["state"], "closed");
    assert_eq!(lab.line(&w, "f.txt", 9), "nine", "closing touches no file");
    let refused =
        lab.request(serde_json::json!({"op": "enqueue", "change": c2, "version": st["published"]}));
    assert_eq!(refused.json["error"], "closed");

    let st = lab.ok(&w, &["sync"]);
    let c3 = lab.change(&w);
    assert!(c3 != c2 && c3 != c1);
    assert_eq!(st["status"]["change"]["state"], "open");
    assert!(landed(&lab.ok(&w, &["land"])));
    assert_eq!(lab.main_line("f.txt", 2), "two");
    assert_eq!(lab.main_line("f.txt", 9), "nine");

    assert_eq!(lab.run(&w, &["close"], &[], None).json["error"], "nothing");
    assert_eq!(
        lab.run(&w, &["close", "ffffffff"], &[], None).json["error"],
        "not_found"
    );
}

// 排了队还没开始处理的请求可以取消；取消后不落地。
#[test]
fn a_queued_request_can_be_canceled() {
    let lab = Lab::new("cancel");
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "two");
    let entry = lab.quiet(&w, &["land", "--no-wait"])["entry"].clone();
    let id = entry["entry"].as_i64().unwrap().to_string();
    assert_eq!(entry["state"], "queued");
    assert_eq!(
        lab.ok(&w, &["status"])["status"]["queue"]["entry"],
        entry["entry"]
    );

    let r = lab.quiet(&lab.repo(), &["queue", "cancel", &id]);
    assert_eq!(r["state"], "canceled");
    assert_eq!(lab.ok(&lab.repo(), &["queue", "run"])["processed"], 0);
    assert_eq!(lab.commits_on_main(), 1);
    assert!(
        lab.ok(&lab.repo(), &["queue", "ls"])["entries"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    // The change is still there and can be asked for again.
    assert!(landed(&lab.ok(&w, &["land"])));
    assert_eq!(lab.entries().len(), 2);
}

// 忽略的文件不进版本；删除和改名照常。
#[test]
fn snapshots_follow_gitignore_and_see_deletions() {
    let lab = Lab::new("snapshot");
    let w = lab.connect("w1");
    lab.write(&w, ".gitignore", "*.log\nbuild/\n");
    lab.write(&w, "debug.log", "noise\n");
    lab.write(&w, "build/out.bin", "noise\n");
    lab.write(&w, "src/a.txt", "a\n");
    fs::remove_file(w.join("g.txt")).unwrap();
    lab.git(&w, &["add", "src/a.txt"]); // staged or not makes no difference
    assert!(landed(&lab.ok(&w, &["land"])));

    let files = lab.git(&lab.repo(), &["ls-tree", "-r", "--name-only", MAIN]);
    assert_eq!(
        files.lines().collect::<Vec<_>>(),
        [".gitignore", "f.txt", "src/a.txt"]
    );
    assert_eq!(
        lab.read(&w, "debug.log"),
        "noise\n",
        "ignored files are left alone"
    );
    assert_eq!(lab.read(&w, "build/out.bin"), "noise\n");
    assert_eq!(lab.status(&w), "");
    // Another directory gets the deletion with the rest when it syncs.
    lab.ok(&lab.repo(), &["sync"]);
    assert!(!lab.repo().join("g.txt").exists());
    assert_eq!(lab.read(&lab.repo(), "src/a.txt"), "a\n");
}

// 不认识的命令名去找 aigit-<名字> 这个程序：功能可以长在内核外面。
#[test]
fn unknown_commands_run_outside_programs() {
    let mut lab = Lab::new("external");
    let bin = lab.root.join("bin");
    fs::create_dir_all(&bin).unwrap();
    let script = "#!/bin/sh\necho \"hello $1 from $(basename \"$AIGIT_EXE\") in $(basename \"$PWD\")\"\nexit 7\n";
    fs::write(bin.join("aigit-hello"), script).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(bin.join("aigit-hello"), fs::Permissions::from_mode(0o755)).unwrap();
    }
    let path = std::env::join_paths(
        std::iter::once(bin).chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap();
    lab.env
        .push(("PATH".into(), path.to_string_lossy().into_owned()));

    let r = lab.run(&lab.repo(), &["hello", "world"], &[], None);
    assert_eq!(r.out.trim(), "hello world from aigit in repo");
    assert_eq!(r.code, 7, "the outside program's exit code is ours");

    let r = lab.run(&lab.repo(), &["no-such-thing"], &[], None);
    assert_eq!(r.code, 1);
    assert_eq!(r.json["error"], "usage");
}

// 和系统有关的代码只在 platform.rs 一处，换系统只改那里。
#[test]
fn platform_code_lives_in_one_file() {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .to_path_buf();
    let mut checked = 0;
    for krate in fs::read_dir(&crates).unwrap().flatten() {
        let Ok(files) = fs::read_dir(krate.path().join("src")) else {
            continue;
        };
        for file in files.flatten() {
            let path = file.path();
            if path.file_name().unwrap() == "platform.rs"
                || path.extension().is_none_or(|e| e != "rs")
            {
                continue;
            }
            let text = fs::read_to_string(&path).unwrap();
            for word in [
                "std::os::",
                "libc::",
                "cfg(unix",
                "cfg(windows",
                "cfg(target_os",
                "nix::",
                "/bin/sh",
            ] {
                assert!(!text.contains(word), "{} mentions {word}", path.display());
            }
            checked += 1;
        }
    }
    assert!(checked >= 9, "looked at {checked} files");
}

// 同一秒内改了内容、大小没变的文件也要进版本。git 比较文件时间只到秒，
// 这种改动要靠索引文件自己的时间才认得出来。
#[test]
fn same_second_same_size_edits_are_seen() {
    let lab = Lab::new("racy");
    // Start early in a second, so that checkout and edit fall into the same one.
    let into = || {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .subsec_millis()
    };
    while into() > 250 {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "a");
    std::thread::sleep(std::time::Duration::from_millis(1100));
    let first = lab.ok(&w, &["sync"]);
    let v1 = first["published"]
        .as_str()
        .expect("the edit was seen")
        .to_string();
    assert_eq!(
        lab.git(&w, &["show", &format!("{v1}:f.txt")])
            .lines()
            .nth(1),
        Some("a")
    );

    // The same again, this time right after a snapshot was taken.
    while into() > 250 {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    lab.set_line(&w, "f.txt", 2, "b");
    lab.ok(&w, &["sync"]);
    lab.set_line(&w, "f.txt", 2, "c");
    std::thread::sleep(std::time::Duration::from_millis(1100));
    let third = lab.ok(&w, &["sync"]);
    let v3 = third["published"]
        .as_str()
        .expect("the edit was seen")
        .to_string();
    assert_eq!(
        lab.git(&w, &["show", &format!("{v3}:f.txt")])
            .lines()
            .nth(1),
        Some("c")
    );
    assert!(landed(&lab.ok(&w, &["land"])));
    assert_eq!(lab.main_line("f.txt", 2), "c");
    assert_eq!(lab.status(&w), "");
}

// 16. 并入主干在半路被打断：再运行一次就接上，不多出提交，暂存状态和 HEAD 对得上。
#[test]
fn an_interrupted_merge_is_finished_by_the_next_run() {
    for point in ["merge_files", "merge_index", "merge_head"] {
        let lab = Lab::new(point);
        let (w1, w2, w3) = (lab.connect("w1"), lab.connect("w2"), lab.connect("w3"));
        // w1 has a commit of its own; w3 has only uncommitted work.
        lab.set_line(&w1, "f.txt", 2, "committed");
        lab.git(&w1, &["commit", "-q", "-am", "own commit"]);
        let own = lab.git(&w1, &["rev-parse", "HEAD"]);
        lab.write(&w1, "g.txt", "uncommitted\n");
        lab.write(&w3, "g.txt", "uncommitted\n");
        lab.set_line(&w2, "f.txt", 9, "theirs");
        assert!(landed(&lab.ok(&w2, &["land"])));
        let main = lab.main();

        for w in [&w1, &w3] {
            let died = lab.run(w, &["sync"], &[("AIGIT_FAILPOINT", point)], None);
            assert_eq!(died.code, 86, "{point}: {} {}", died.out, died.err);
            let r = lab.ok(w, &["sync"]);
            assert_eq!(r["behind"], false, "{point}: {r}");
            assert_eq!(lab.line(w, "f.txt", 9), "theirs");
            assert_eq!(lab.status(w), " M g.txt", "{point}");
        }
        assert_eq!(
            lab.git(&w1, &["log", "-1", "--format=%P"]),
            format!("{own} {main}"),
            "{point}: joined by one merge commit"
        );
        assert_eq!(
            lab.git(&w1, &["rev-list", "--count", "--merges", "HEAD"]),
            "1",
            "{point}"
        );
        assert_eq!(lab.git(&w3, &["rev-parse", "HEAD"]), main, "{point}");
    }
}

// 落地成功了，但这个目录随后没能跟上主干：两件事都照实说，不把落地报成失败。
#[test]
fn a_landing_is_reported_even_if_the_directory_cannot_catch_up() {
    let lab = Lab::new("catchup");
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    lab.set_line(&w2, "f.txt", 9, "theirs");
    lab.quiet(&w2, &["land", "--no-wait"]);
    lab.set_line(&w1, "f.txt", 2, "mine");
    // Both land in one go. w1 then has to take in w2's part, and its file is saved at that moment.
    let r = lab.run(
        &w1,
        &["land"],
        &[("AIGIT_TEST_EDIT", "f.txt=scribble\n")],
        None,
    );
    lab.settle();
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    assert_eq!(r.json["entry"]["state"], "landed", "{}", r.out);
    assert!(r.json["work"].is_null(), "{}", r.out);
    assert_eq!(r.json["work_error"]["error"], "changed", "{}", r.out);
    assert_eq!(lab.main_line("f.txt", 2), "mine");
    assert_eq!(lab.main_line("f.txt", 9), "theirs");
    assert_eq!(lab.read(&w1, "f.txt"), "scribble\n");
}

// 17. 目录里 git 自己的 merge、rebase 做到一半时，aigit 不记版本，不动 HEAD 和索引。
#[test]
fn nothing_moves_under_an_unfinished_git_operation() {
    let lab = Lab::new("busy");
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    lab.set_line(&w1, "f.txt", 2, "mine");
    lab.git(&w1, &["commit", "-q", "-am", "mine"]);
    lab.set_line(&w2, "f.txt", 2, "theirs");
    assert!(landed(&lab.ok(&w2, &["land"])));

    // The author merges main by hand and git stops at the conflict.
    let (code, _) = lab.git_code(&w1, &["merge", "-q", "aigit/main"]);
    assert_ne!(code, 0);
    let head = lab.git(&w1, &["rev-parse", "HEAD"]);
    let merging = lab.git(&w1, &["rev-parse", "MERGE_HEAD"]);
    let status = lab.status(&w1);
    assert_eq!(status, "UU f.txt");
    let versions = lab.count("version", None);
    for cmd in [
        &["sync"][..],
        &["publish"],
        &["merge"],
        &["land"],
        &["abandon"],
    ] {
        let r = lab.run(&w1, cmd, &[], None);
        assert_eq!(r.code, 1, "{cmd:?}: {}", r.out);
        assert_eq!(r.json["error"], "git_busy", "{cmd:?}: {}", r.out);
    }
    assert_eq!(lab.git(&w1, &["rev-parse", "HEAD"]), head);
    assert_eq!(lab.git(&w1, &["rev-parse", "MERGE_HEAD"]), merging);
    assert_eq!(lab.status(&w1), status);
    assert_eq!(lab.count("version", None), versions);
    lab.ok(&w1, &["status"]);

    // Once the merge is finished by hand, everything goes on as usual.
    lab.write(&w1, "f.txt", &common::LINES.replace("2\n", "both\n"));
    lab.git(&w1, &["commit", "-q", "-am", "merged by hand"]);
    assert!(landed(&lab.ok(&w1, &["land"])));
    assert_eq!(lab.main_line("f.txt", 2), "both");
    assert_eq!(lab.status(&w1), "");
}

// 放弃之后，目录在主干现在的位置，不是它当初分出来的位置。
#[test]
fn abandoning_ends_at_main_as_it_is_now() {
    let lab = Lab::new("abandon-behind");
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    lab.write(&w1, "new.txt", "new\n");
    assert!(landed(&lab.ok(&w1, &["land"])));
    lab.write(&w2, "mine.txt", "mine\n");
    lab.set_line(&w2, "f.txt", 3, "three");

    let r = lab.ok(&w2, &["abandon"]);
    assert_eq!(r["main"], lab.main());
    assert_eq!(lab.read(&w2, "new.txt"), "new\n");
    assert!(!w2.join("mine.txt").exists());
    assert_eq!(lab.line(&w2, "f.txt", 3), "3");
    assert_eq!(lab.git(&w2, &["rev-parse", "HEAD"]), lab.main());
    assert_eq!(lab.status(&w2), "");
    let st = lab.ok(&w2, &["status"]);
    assert_eq!(st["behind"], false, "{st}");
    assert_eq!(st["status"], Value::Null);

    // What was dropped can be taken back.
    let backup = r["backup"].as_str().unwrap();
    assert_eq!(
        lab.git(&w2, &["show", &format!("{backup}:mine.txt")]),
        "mine"
    );
}

// 子模块（或者目录里套着的另一个仓库）的指向，aigit 不带：明说，不悄悄记下。
#[test]
fn a_change_to_a_submodule_pointer_is_refused() {
    let lab = Lab::new("gitlink");
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "two");
    let inner = w.join("vendor");
    fs::create_dir_all(&inner).unwrap();
    lab.git(&inner, &["init", "-q", "-b", "main"]);
    lab.write(&inner, "lib.txt", "lib\n");
    lab.git(&inner, &["add", "-A"]);
    lab.git(&inner, &["commit", "-q", "-m", "inner"]);

    let r = lab.run(&w, &["sync"], &[], None);
    assert_eq!(r.code, 1);
    assert_eq!(r.json["error"], "submodule", "{} {}", r.out, r.err);
    assert_eq!(strings(&r.json["data"]["paths"]), ["vendor"]);
    assert!(
        lab.ok(&lab.repo(), &["ls"])["changes"]
            .as_array()
            .unwrap()
            .is_empty(),
        "nothing was recorded"
    );

    // As plain files it is a change like any other.
    fs::remove_dir_all(inner.join(".git")).unwrap();
    let r = lab.ok(&w, &["land"]);
    assert!(landed(&r), "{r}");
    assert_eq!(lab.on_main("vendor/lib.txt"), "lib");
    assert_eq!(lab.main_line("f.txt", 2), "two");
}

// 标签、标题和落地说明按写的记，不改写。
#[test]
fn labels_titles_and_messages_are_kept_as_written() {
    let lab = Lab::new("labels");
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "two");
    let r = lab.ok(
        &w,
        &[
            "sync",
            "--title",
            "Aigit-next 的第一步",
            "--label",
            "Aigit-key=Aigit-value",
            "--label",
            "url=a=b",
        ],
    );
    assert_eq!(r["status"]["change"]["title"], "Aigit-next 的第一步");
    let labels = &r["status"]["version"]["labels"];
    assert_eq!(labels["Aigit-key"], "Aigit-value", "{r}");
    assert_eq!(labels["url"], "a=b");

    let bad = lab.run(&w, &["sync", "--label", "a=one\ntwo"], &[], None);
    assert_eq!(bad.json["error"], "usage", "{}", bad.out);
    let bad = lab.run(&w, &["sync", "--label", "=x"], &[], None);
    assert_eq!(bad.json["error"], "usage", "{}", bad.out);

    // A line in the message that looks like the kernel's own is text, and stays.
    let r = lab.ok(&w, &["land", "-m", "说明\n\nAigit-Version: 不是真的\n"]);
    assert!(landed(&r), "{r}");
    let body = lab.git(&lab.repo(), &["log", "-1", "--format=%B", MAIN]);
    assert!(body.contains("Aigit-Version: 不是真的"), "{body}");
    assert!(
        body.contains("Aigit-Label: Aigit-key=Aigit-value"),
        "{body}"
    );
    let change = r["entry"]["change"].as_str().unwrap();
    let shown = lab.ok(&lab.repo(), &["show", change]);
    assert_eq!(shown["landed"].as_array().unwrap().len(), 1, "{shown}");
    assert_eq!(shown["landed"][0]["version"], r["entry"]["version"]);
}

// 路径里带换行的仓库：明说不支持，不做一半。
#[cfg(unix)]
#[test]
fn a_path_with_a_line_break_is_refused() {
    let lab = Lab::empty("odd-path");
    let dir = lab.root.join("odd\nname");
    fs::create_dir_all(&dir).unwrap();
    lab.git(&dir, &["init", "-q", "-b", "main"]);
    let r = lab.run(&dir, &["init"], &[], None);
    assert_eq!(r.json["error"], "path", "{} {}", r.out, r.err);
    assert!(!dir.join(".git").join("aigit").exists());
}

// 同步进行中主干一直在前进：把当时那个主干并进来一次就结束，不去追最新的。
#[test]
fn a_main_that_keeps_moving_is_taken_in_once() {
    let lab = Lab::new("moving");
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    lab.set_line(&w1, "f.txt", 2, "mine");
    lab.set_line(&w2, "f.txt", 9, "nine 0");
    assert!(landed(&lab.ok(&w2, &["land"])));

    let gate = lab.root.join("gate");
    fs::create_dir_all(&gate).unwrap();
    let pause = format!("merge={}", gate.display());
    let mut stops = 0;
    let r = std::thread::scope(|s| {
        let syncing = s.spawn(|| {
            lab.run(
                &w1,
                &["sync"],
                &[("AIGIT_TEST_PAUSE", pause.as_str())],
                None,
            )
        });
        // Every time it is about to take main in, main moves once more.
        while !syncing.is_finished() && stops < 12 {
            if fs::remove_file(gate.join("reached")).is_ok() {
                stops += 1;
                lab.set_line(&w2, "f.txt", 9, &format!("nine {stops}"));
                assert!(landed(&lab.ok(&w2, &["land"])));
                fs::write(gate.join("go"), "").unwrap();
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        syncing.join().unwrap()
    });
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    assert_eq!(stops, 1, "main is taken in once");
    assert_eq!(r.json["merged"], true);
    assert_eq!(r.json["behind"], false, "{}", r.out);
    assert_eq!(lab.line(&w1, "f.txt", 2), "mine");
    assert_eq!(
        lab.line(&w1, "f.txt", 9),
        "nine 1",
        "the main of that moment"
    );
    assert_eq!(lab.git(&w1, &["merge-base", "HEAD", MAIN]), lab.main());

    // And it lands like any other.
    let r = lab.ok(&w1, &["land"]);
    assert!(landed(&r));
    assert_eq!(lab.main_line("f.txt", 2), "mine");
    assert_eq!(lab.main_line("f.txt", 9), "nine 1");
}

// 一条命令只在开头读一次文件。命令进行中目录里又改了别的文件：改动留着，下一条命令记下它。
#[test]
fn an_edit_made_during_a_command_waits_for_the_next() {
    let lab = Lab::new("midway");
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    lab.set_line(&w1, "f.txt", 2, "mine");
    lab.set_line(&w2, "f.txt", 9, "theirs");
    assert!(landed(&lab.ok(&w2, &["land"])));

    let gate = lab.root.join("gate");
    fs::create_dir_all(&gate).unwrap();
    let pause = format!("merge={}", gate.display());
    let r = std::thread::scope(|s| {
        let syncing = s.spawn(|| {
            lab.run(
                &w1,
                &["sync"],
                &[("AIGIT_TEST_PAUSE", pause.as_str())],
                None,
            )
        });
        lab.wait_until("the sync to come to the merge", || {
            gate.join("reached").exists() || syncing.is_finished()
        });
        lab.write(&w1, "g.txt", "late\n");
        fs::write(gate.join("go"), "").unwrap();
        syncing.join().unwrap()
    });
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    assert!(gate.join("reached").exists(), "it did stop at the merge");
    assert_eq!(lab.line(&w1, "f.txt", 2), "mine");
    assert_eq!(lab.line(&w1, "f.txt", 9), "theirs", "main came in");
    assert_eq!(
        lab.read(&w1, "g.txt"),
        "late\n",
        "the late edit is untouched"
    );
    let first = r.json["published"].as_str().unwrap().to_string();
    assert_eq!(
        lab.git(&w1, &["show", &format!("{first}:g.txt")]),
        "g",
        "what was recorded is what the command read at its start"
    );

    let next = lab.ok(&w1, &["sync"]);
    let second = next["published"].as_str().unwrap().to_string();
    assert_ne!(first, second);
    assert_eq!(lab.git(&w1, &["show", &format!("{second}:g.txt")]), "late");
    assert_eq!(
        lab.git(&w1, &["show", &format!("{second}:f.txt")]),
        lab.read(&w1, "f.txt").trim_end()
    );
    assert!(landed(&lab.ok(&w1, &["land"])));
    assert_eq!(lab.on_main("g.txt"), "late");
}

// 几个目录同时、一轮接一轮地落地：每一次都落成，主干是一条直线，谁的内容都不少。
#[test]
fn several_directories_land_again_and_again_at_once() {
    const DIRS: usize = 6;
    const ROUNDS: usize = 4;
    let lab = Lab::new("rounds");
    let dirs: Vec<_> = (0..DIRS).map(|i| lab.connect(&format!("w{i}"))).collect();
    std::thread::scope(|s| {
        for (i, w) in dirs.iter().enumerate() {
            let lab = &lab;
            s.spawn(move || {
                let file = format!("p{i}.txt");
                for round in 0..ROUNDS {
                    let text = lab.read(w, &file) + &format!("{i} round {round}\n");
                    lab.write(w, &file, &text);
                    let r = lab.run(w, &["land"], &[], None);
                    assert_eq!(r.code, 0, "{i}/{round}: {} {}", r.out, r.err);
                    assert_eq!(r.json["entry"]["state"], "landed", "{i}/{round}: {}", r.out);
                    assert!(r.json["work_error"].is_null(), "{i}/{round}: {}", r.out);
                }
            });
        }
    });
    lab.settle();
    assert_eq!(lab.commits_on_main(), 1 + DIRS * ROUNDS);
    assert_eq!(
        lab.git(&lab.repo(), &["rev-list", "--merges", "--count", MAIN]),
        "0"
    );
    let whole = |i: usize| -> String { (0..ROUNDS).map(|r| format!("{i} round {r}\n")).collect() };
    for i in 0..DIRS {
        assert_eq!(lab.on_main(&format!("p{i}.txt")), whole(i).trim_end());
    }
    let entries = lab.entries();
    assert_eq!(entries.len(), DIRS * ROUNDS);
    assert!(
        entries.iter().all(|e| e["state"] == "landed"),
        "{entries:?}"
    );
    assert_eq!(lab.count("landed", None), DIRS * ROUNDS);
    // The directory on the branch main was left alone through all of it,
    // and has everything once it syncs.
    let repo = lab.repo();
    assert_eq!(lab.branch(&repo), "refs/heads/main");
    assert_eq!(lab.status(&repo), "");
    assert!(!repo.join("p0.txt").exists());
    lab.ok(&repo, &["sync"]);
    assert_eq!(lab.branch_main(), lab.main());
    assert_eq!(lab.status(&repo), "");
    for i in 0..DIRS {
        assert_eq!(lab.read(&repo, &format!("p{i}.txt")), whole(i));
    }
    // Every directory catches up with all the others.
    for w in &dirs {
        let st = lab.ok(w, &["sync"]);
        assert_eq!(st["behind"], false, "{st}");
        assert_eq!(lab.status(w), "");
        for i in 0..DIRS {
            assert_eq!(lab.read(w, &format!("p{i}.txt")), whole(i));
        }
    }
}

// 库用不了时，每个问题各起一个 git，结果一样。
#[test]
fn everything_works_with_one_git_per_question() {
    let mut lab = Lab::new("nolib");
    lab.env.push(("AIGIT_NO_LIB".into(), "1".into()));
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    lab.set_line(&w1, "f.txt", 2, "two");
    lab.set_line(&w2, "f.txt", 9, "nine");
    lab.write(&w2, "sub/new.txt", "new\n");
    assert!(landed(&lab.ok(&w1, &["land", "-m", "改第二行"])));
    assert!(landed(&lab.ok(&w2, &["land"])));
    lab.settle();
    assert_eq!(lab.commits_on_main(), 3);
    assert_eq!(lab.main_line("f.txt", 2), "two");
    assert_eq!(lab.main_line("f.txt", 9), "nine");
    assert_eq!(lab.on_main("sub/new.txt"), "new");
    let st = lab.ok(&w1, &["sync"]);
    assert_eq!(st["behind"], false);
    assert_eq!(lab.line(&w1, "f.txt", 9), "nine");
    lab.ok(&lab.repo(), &["sync"]);
    assert_eq!(lab.branch(&lab.repo()), "refs/heads/main");
    assert_eq!(lab.branch_main(), lab.main());
    assert_eq!(lab.status(&lab.repo()), "");

    // A conflict is found and resolved the same way.
    lab.set_line(&w1, "f.txt", 5, "five by w1");
    lab.set_line(&w2, "f.txt", 5, "five by w2");
    assert!(landed(&lab.ok(&w1, &["land"])));
    let r = lab.run(&w2, &["land"], &[], None);
    assert_ne!(r.code, 0);
    assert_eq!(r.json["error"], "conflict", "{} {}", r.out, r.err);
    let st = lab.ok(&w2, &["merge"]);
    assert_eq!(strings(&st["unresolved"]), ["f.txt"]);
    lab.write(
        &w2,
        "f.txt",
        &lab.read(&w1, "f.txt").replace("five by w1", "five by both"),
    );
    assert!(landed(&lab.ok(&w2, &["land"])));
    assert_eq!(lab.main_line("f.txt", 5), "five by both");
}

// 命令进行中有人在这个目录里换了分支：动的是换过去的那个分支，原来那个分支不动，
// git 的暂存状态和 HEAD 对得上。
#[test]
fn a_branch_switched_to_during_a_command_is_the_one_that_moves() {
    let lab = Lab::new("switched");
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    let start = lab.main();
    let was = lab.branch(&w1);
    assert!(!was.is_empty());
    lab.git(&w1, &["branch", "other"]);
    lab.write(&w1, "mine.txt", "mine\n");
    lab.set_line(&w2, "f.txt", 9, "nine");
    assert!(landed(&lab.ok(&w2, &["land"])));

    let gate = lab.root.join("gate");
    fs::create_dir_all(&gate).unwrap();
    let pause = format!("merge={}", gate.display());
    let r = std::thread::scope(|s| {
        let syncing = s.spawn(|| {
            lab.run(
                &w1,
                &["sync"],
                &[("AIGIT_TEST_PAUSE", pause.as_str())],
                None,
            )
        });
        lab.wait_until("the sync to come to the merge", || {
            gate.join("reached").exists() || syncing.is_finished()
        });
        lab.git(&w1, &["switch", "-q", "other"]);
        fs::write(gate.join("go"), "").unwrap();
        syncing.join().unwrap()
    });
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    assert!(gate.join("reached").exists(), "it did stop at the merge");
    assert_eq!(lab.branch(&w1), "refs/heads/other");
    assert_eq!(r.json["branch"], "refs/heads/other", "{}", r.out);
    assert_eq!(lab.git(&w1, &["rev-parse", "HEAD"]), lab.main());
    assert_eq!(
        lab.git(&w1, &["rev-parse", &was]),
        start,
        "the branch that was left stays where it was"
    );
    assert_eq!(lab.status(&w1), "?? mine.txt");
    assert_eq!(lab.line(&w1, "f.txt", 9), "nine");
}

// 仓库里设了 git replace：aigit 不看替换，记下的、取出来的都是对象本来的内容。
#[test]
fn replaced_objects_are_not_looked_at() {
    let lab = Lab::new("replace");
    let repo = lab.repo();
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    lab.write(&w1, "new.txt", "real\n");
    assert!(landed(&lab.ok(&w1, &["land"])));
    let real = lab.git(&repo, &["rev-parse", "aigit/main:new.txt"]);
    lab.write(&lab.root, "fake", "fake\n");
    let fake = lab.git(
        &repo,
        &["hash-object", "-w", lab.root.join("fake").to_str().unwrap()],
    );
    lab.git(&repo, &["replace", &real, &fake]);
    assert_eq!(lab.git(&repo, &["cat-file", "-p", &real]), "fake");

    let r = lab.ok(&w2, &["sync"]);
    assert_eq!(r["merged"], true, "{r}");
    assert_eq!(lab.read(&w2, "new.txt"), "real\n");
}

// 文件名不是 UTF-8：明说不支持，什么都不记；把那个文件拿走就照常。
#[cfg(unix)]
#[test]
fn a_file_name_that_is_not_text_is_refused() {
    use std::os::unix::ffi::OsStrExt;
    let lab = Lab::new("odd-name");
    let w = lab.connect("w1");
    let odd = w.join(std::ffi::OsStr::from_bytes(b"caf\xe9.txt"));
    fs::write(&odd, "x\n").unwrap();
    let r = lab.run(&w, &["sync"], &[], None);
    assert_eq!(r.json["error"], "path", "{} {}", r.out, r.err);
    let all = lab.ok(&lab.repo(), &["ls", "--all"]);
    assert!(all["changes"].as_array().unwrap().is_empty(), "{all}");

    fs::remove_file(&odd).unwrap();
    lab.set_line(&w, "f.txt", 2, "two");
    assert!(landed(&lab.ok(&w, &["land"])));
    assert_eq!(lab.main_line("f.txt", 2), "two");
}

// 把主干并进来之后、报告之前，主干又动了：照实说还落后，不去追。
#[test]
fn a_main_that_moved_after_the_merge_is_reported_as_ahead() {
    let lab = Lab::new("moved-after");
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    lab.set_line(&w1, "f.txt", 2, "mine");
    lab.set_line(&w2, "f.txt", 9, "nine 0");
    assert!(landed(&lab.ok(&w2, &["land"])));

    let gate = lab.root.join("gate");
    fs::create_dir_all(&gate).unwrap();
    let pause = format!("report={}", gate.display());
    let r = std::thread::scope(|s| {
        let syncing = s.spawn(|| {
            lab.run(
                &w1,
                &["sync"],
                &[("AIGIT_TEST_PAUSE", pause.as_str())],
                None,
            )
        });
        lab.wait_until("the sync to come to its report", || {
            gate.join("reached").exists() || syncing.is_finished()
        });
        lab.set_line(&w2, "f.txt", 9, "nine 1");
        assert!(landed(&lab.ok(&w2, &["land"])));
        fs::write(gate.join("go"), "").unwrap();
        syncing.join().unwrap()
    });
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    assert_eq!(r.json["merged"], true, "{}", r.out);
    assert_eq!(r.json["behind"], true, "{}", r.out);
    assert_eq!(r.json["main"], lab.main());
    assert_eq!(
        lab.line(&w1, "f.txt", 9),
        "nine 0",
        "the main of that moment"
    );
    let next = lab.ok(&w1, &["sync"]);
    assert_eq!(next["behind"], false, "{next}");
    assert_eq!(lab.line(&w1, "f.txt", 9), "nine 1");
}

// init：主干从运行它的那个目录所在的分支开始。说不清从哪个分支开始，就明说，不猜，也不留下半个中心。
#[test]
fn init_says_which_branch_main_starts_from() {
    let lab = Lab::empty("init-branch");
    // Two commits on `main`, and a branch `other` left at the first.
    let fresh = |name: &str| {
        let repo = lab.root.join(name);
        fs::create_dir_all(&repo).unwrap();
        lab.git(&repo, &["init", "-q", "-b", "main"]);
        lab.git(&repo, &["commit", "-q", "--allow-empty", "-m", "one"]);
        lab.git(&repo, &["branch", "other"]);
        lab.git(&repo, &["commit", "-q", "--allow-empty", "-m", "two"]);
        repo
    };
    let tip = |repo: &Path, name: &str| lab.git(repo, &["rev-parse", name]);
    let refused = |dir: &Path, args: &[&str], code: &str| {
        let r = lab.run(dir, args, &[], None);
        assert_eq!(r.code, 1, "{args:?}: {} {}", r.out, r.err);
        assert_eq!(r.json["error"], code, "{args:?}: {}", r.out);
    };
    let nothing_made = |repo: &Path| {
        let (code, _) = lab.git_code(repo, &["rev-parse", "--verify", "-q", MAIN]);
        assert_ne!(code, 0, "no main");
        assert!(!repo.join(".git/aigit").exists(), "no data directory");
    };

    // Run in a linked work tree: the branch that one is on.
    let a = fresh("a");
    let linked = lab.root.join("a-other");
    lab.git(
        &a,
        &["worktree", "add", "-q", linked.to_str().unwrap(), "other"],
    );
    let r = lab.ok(&linked, &["init"]);
    assert_eq!(r["main"], "other");
    assert_eq!(r["ref"], MAIN);
    assert_eq!(tip(&a, MAIN), tip(&a, "other"));
    assert_eq!(lab.git(&a, &["config", "aigit.main"]), "other");

    // On no branch: it has to be said.
    let b = fresh("b");
    lab.git(&b, &["checkout", "-q", "--detach"]);
    refused(&b, &["init"], "no_branch");
    nothing_made(&b);
    assert_eq!(lab.ok(&b, &["init", "--main", "other"])["main"], "other");
    assert_eq!(tip(&b, MAIN), tip(&b, "other"));

    // A branch that is not there is not made up.
    let c = fresh("c");
    refused(&c, &["init", "--main", "nope"], "no_branch");
    nothing_made(&c);
    assert_eq!(lab.git(&c, &["for-each-ref", "refs/heads/nope"]), "");
    let empty = lab.root.join("empty");
    fs::create_dir_all(&empty).unwrap();
    lab.git(&empty, &["init", "-q", "-b", "main"]);
    refused(&empty, &["init", "--main", "other"], "no_branch");
    nothing_made(&empty);

    // A center that exists is not given another start.
    let d = fresh("d");
    assert_eq!(lab.ok(&d, &["init"])["main"], "main");
    let main = tip(&d, MAIN);
    assert_eq!(main, tip(&d, "main"));
    refused(&d, &["init", "--main", "other"], "exists");
    assert_eq!(lab.ok(&d, &["init", "--main", "main"])["main"], "main");
    assert_eq!(lab.ok(&d, &["init"])["main"], "main");
    assert_eq!(tip(&d, MAIN), main);
    assert_eq!(lab.git(&d, &["config", "aigit.main"]), "main");

    // A branch that git would write the way it writes main.
    let e = fresh("e");
    lab.git(&e, &["branch", "aigit/main"]);
    refused(&e, &["init"], "name");
    nothing_made(&e);
}

// 主干就是叫这个名字的那个引用：git 会顺着猜到的同名标签不算，分支名只当名字用，
// 放在它位置上的符号引用拒绝，它指着的分支不会被处理程序挪动。
#[test]
fn main_is_the_ref_of_exactly_that_name() {
    let lab = Lab::new("exact");
    let repo = lab.repo();
    let start = lab.main();
    lab.git(&repo, &["commit", "-q", "--allow-empty", "-m", "later"]);
    let later = lab.branch_main();
    let no_main = || {
        lab.git_code(&repo, &["rev-parse", "--verify", "-q", MAIN])
            .0
            != 0
    };

    // A tag that git finds under the name of main is not main: with main
    // gone, it starts from the branch, not from where the tag is.
    lab.git(&repo, &["update-ref", "-d", MAIN]);
    lab.git(&repo, &["tag", MAIN, &start]);
    let guess = format!("{MAIN}^{{commit}}");
    assert_eq!(lab.git(&repo, &["rev-parse", &guess]), start, "git's guess");
    lab.ok(&repo, &["ls"]);
    assert_eq!(
        lab.git(&repo, &["for-each-ref", "--format=%(objectname)", MAIN]),
        later
    );
    lab.git(&repo, &["tag", "-d", MAIN]);

    // The branch it starts from is a name, not something to work out.
    lab.git(&repo, &["update-ref", "-d", MAIN]);
    lab.git(&repo, &["config", "aigit.main", "main~1"]);
    let r = lab.run(&repo, &["ls"], &[], None);
    assert_eq!(r.json["error"], "no_main", "{} {}", r.out, r.err);
    assert!(no_main());
    lab.git(&repo, &["config", "aigit.main", "main"]);
    lab.ok(&repo, &["ls"]);
    assert_eq!(lab.main(), later);

    // A symbolic ref put in its place. Nothing is read through it, and the
    // runner does not move the branch it points at.
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "two");
    let entry = lab.quiet(&w, &["land", "--no-wait"])["entry"].clone();
    lab.git(&repo, &["update-ref", "-d", MAIN]);
    lab.git(&repo, &["symbolic-ref", MAIN, "refs/heads/main"]);
    let r = lab.run(&repo, &["ls"], &[], None);
    assert_eq!(r.code, 1, "{} {}", r.out, r.err);
    assert_eq!(r.json["error"], "bad_ref", "{} {}", r.out, r.err);
    assert_eq!(lab.ok(&repo, &["queue", "run"])["processed"], 1);
    assert_eq!(lab.branch_main(), later, "the branch was not moved");
    assert_eq!(lab.status(&repo), "");
    assert_eq!(lab.line(&repo, "f.txt", 2), "2");
    lab.git(&repo, &["symbolic-ref", "--delete", MAIN]);
    lab.git(&repo, &["update-ref", MAIN, &later]);
    let e = lab.entry(entry["entry"].as_i64().unwrap());
    assert_eq!(e["state"], "rejected", "{e}");
    assert_eq!(e["detail"]["code"], "bad_ref", "{e}");
    assert_eq!(lab.main(), later);
}

// 有人把目录的 HEAD 挂到了主干那个引用上（它不是分支）：明说，不在上面干活，主干不动。
#[test]
fn a_head_put_on_main_itself_is_refused() {
    let lab = Lab::new("odd-head");
    let repo = lab.repo();
    let main = lab.main();
    lab.git(&repo, &["symbolic-ref", "HEAD", MAIN]);
    lab.write(&repo, "g.txt", "edited\n");
    for cmd in [&["status"][..], &["sync"], &["land"], &["abandon"]] {
        let r = lab.run(&repo, cmd, &[], None);
        assert_eq!(r.code, 1, "{cmd:?}: {} {}", r.out, r.err);
        assert_eq!(r.json["error"], "odd_head", "{cmd:?}: {}", r.out);
    }
    assert_eq!(lab.main(), main, "main did not move");
    assert_eq!(lab.read(&repo, "g.txt"), "edited\n");

    // Back on a branch, it works as before.
    lab.git(&repo, &["symbolic-ref", "HEAD", "refs/heads/main"]);
    assert!(landed(&lab.ok(&repo, &["land"])));
    assert_eq!(lab.on_main("g.txt"), "edited");
    assert_eq!(lab.branch_main(), lab.main());
}
