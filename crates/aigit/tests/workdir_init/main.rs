//! Initializing a center, starting and protecting the main ref, naming work
//! directories, and basic single- and multi-directory flows
//! (docs/core/workdir.md, docs/core/commands.md; docs/core/acceptance/README.md #32, #37, #38).
#[path = "../common/mod.rs"]
mod common;
mod refs_and_format;

use common::{Lab, MAIN, landed};
use serde_json::Value;
use std::fs;
use std::path::Path;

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
    lab.settle_at(&dir, &dir.join(".git/aigit"));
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

// 中心里没有主干引用（旧版本建的中心，或者被人删了）：打开时让主干从 main 分支现在的提交开始。
// 有了以后不会再从分支重新开始。两个都没有：明说。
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

    // Main gets ahead of the branch (which is kept from following here). It
    // is not started a second time: not by a command, not by another init.
    lab.git(&repo, &["config", "aigit.follow", "false"]);
    let w0 = lab.connect("w0");
    lab.set_line(&w0, "f.txt", 9, "nine");
    assert!(landed(&lab.ok(&w0, &["land"])));
    lab.settle();
    let ahead = lab.main();
    assert_eq!(lab.branch_main(), start);
    lab.ok(&repo, &["ls"]);
    assert_eq!(lab.main(), ahead);
    assert_eq!(lab.ok(&repo, &["init"])["ref"], MAIN);
    assert_eq!(lab.main(), ahead, "nor by another init");

    // No main: started where the branch is now.
    lab.git(&repo, &["update-ref", "-d", MAIN]);
    lab.ok(&repo, &["ls"]);
    assert_eq!(lab.main(), start);
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "two");
    assert!(landed(&lab.ok(&w, &["land"])));
    lab.settle();
    assert_eq!(lab.commits_on_main(), 2);
    assert_eq!(lab.branch_main(), start);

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

// 工作目录的名字第一段也不能撞上 `refs/aigit/` 下插件已建的任何第一层名字；非同名（如 `upstreamx`）照常建。
#[test]
fn a_work_directory_name_avoids_existing_refs_under_aigit() {
    let lab = Lab::new("named-plugin-ref");
    let repo = lab.repo();
    let main = lab.main();
    lab.git(&repo, &["update-ref", "refs/aigit/upstream/main", &main]);
    lab.git(&repo, &["update-ref", "refs/aigit/custom/x", &main]);

    for (dir_name, opt_name, expected_ref) in [
        ("upstream", None, "refs/aigit/upstream/main"),
        ("Upstream", None, "refs/aigit/upstream/main"),
        ("other", Some("upstream/main"), "refs/aigit/upstream/main"),
        ("custom", None, "refs/aigit/custom/x"),
    ] {
        let path = lab.root.join(dir_name);
        let at = path.to_str().unwrap();
        let args = match opt_name {
            Some(n) => vec!["connect", at, "--name", n],
            None => vec!["connect", at],
        };
        let r = lab.run(&repo, &args, &[], None);
        assert_eq!(r.code, 1, "{args:?}: {}", r.out);
        assert_eq!(r.json["error"], "name", "{args:?}: {}", r.out);
        let msg = r.json["message"].as_str().unwrap_or("");
        assert!(
            msg.contains(expected_ref),
            "拒绝信息应写明撞上哪个引用 {expected_ref}：{msg}"
        );
        assert!(!path.exists(), "{args:?}");
    }

    let ok_path = lab.root.join("upstreamx");
    let r = lab.ok(&repo, &["connect", ok_path.to_str().unwrap()]);
    assert_eq!(r["branch"], "aigit/upstreamx");
    assert_eq!(lab.branch(&ok_path), "refs/heads/aigit/upstreamx");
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
    let r = lab.quiet(&linked, &["init"]);
    assert_eq!(r["main"], "other");
    assert_eq!(r["ref"], MAIN);
    assert_eq!(tip(&a, MAIN), tip(&a, "other"));
    assert_eq!(lab.git(&a, &["config", "aigit.main"]), "other");

    // On no branch: it has to be said.
    let b = fresh("b");
    lab.git(&b, &["checkout", "-q", "--detach"]);
    refused(&b, &["init"], "no_branch");
    nothing_made(&b);
    assert_eq!(lab.quiet(&b, &["init", "--main", "other"])["main"], "other");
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
    assert_eq!(lab.quiet(&d, &["init"])["main"], "main");
    let main = tip(&d, MAIN);
    assert_eq!(main, tip(&d, "main"));
    refused(&d, &["init", "--main", "other"], "exists");
    assert_eq!(lab.quiet(&d, &["init", "--main", "main"])["main"], "main");
    assert_eq!(lab.quiet(&d, &["init"])["main"], "main");
    assert_eq!(tip(&d, MAIN), main);
    assert_eq!(lab.git(&d, &["config", "aigit.main"]), "main");

    // A branch that git would write the way it writes main.
    let e = fresh("e");
    lab.git(&e, &["branch", "aigit/main"]);
    refused(&e, &["init"], "name");
    nothing_made(&e);
}
