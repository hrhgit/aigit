//! Initializing a center, starting and protecting the main ref, naming work
//! directories, and basic single- and multi-directory flows
//! (docs/core/workdir.md, docs/core/commands.md; docs/core/acceptance.md #32, #37, #38).
mod common;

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
    lab.quiet(&repo, &["ls"]);
    assert_eq!(
        lab.git(&repo, &["for-each-ref", "--format=%(objectname)", MAIN]),
        later
    );
    lab.git(&repo, &["tag", "-d", MAIN]);

    // The branch it starts from is a name, not something to work out.
    lab.git(&repo, &["update-ref", "-d", MAIN]);
    lab.git(&repo, &["config", "aigit.main", "main~1"]);
    let r = lab.run(&repo, &["ls"], &[("AIGIT_NO_RUNNER", "1")], None);
    assert_eq!(r.json["error"], "no_main", "{} {}", r.out, r.err);
    assert!(no_main());
    lab.git(&repo, &["config", "aigit.main", "main"]);
    lab.quiet(&repo, &["ls"]);
    assert_eq!(lab.main(), later);

    // A symbolic ref put in its place. Nothing is read through it, and the
    // runner does not move the branch it points at. Keep background runners
    // off (`AIGIT_NO_RUNNER=1`) while staging the symbolic ref (Rule 1).
    lab.hook("cat > /dev/null; exit 0");
    let w = lab.root.join("w1");
    lab.quiet(&repo, &["connect", w.to_str().unwrap()]);
    lab.set_line(&w, "f.txt", 2, "two");
    let entry = lab.quiet(&w, &["land", "--no-wait"])["entry"].clone();
    lab.git(&repo, &["update-ref", "-d", MAIN]);
    lab.git(&repo, &["symbolic-ref", MAIN, "refs/heads/main"]);
    let r = lab.run(&repo, &["ls"], &[("AIGIT_NO_RUNNER", "1")], None);
    assert_eq!(r.code, 1, "{} {}", r.out, r.err);
    assert_eq!(r.json["error"], "bad_ref", "{} {}", r.out, r.err);
    let qr = lab.run(&repo, &["queue", "run"], &[("AIGIT_NO_RUNNER", "1")], None);
    assert_ne!(qr.code, 0, "{} {}", qr.out, qr.err);
    assert_eq!(qr.json["error"], "bad_ref", "{} {}", qr.out, qr.err);
    assert_eq!(lab.branch_main(), later, "the branch was not moved");
    assert_eq!(lab.status(&repo), "");
    assert_eq!(lab.line(&repo, "f.txt", 2), "2");
    lab.git(&repo, &["symbolic-ref", "--delete", MAIN]);
    lab.git(&repo, &["update-ref", MAIN, &later]);
    let e = lab.entry(entry["entry"].as_i64().unwrap());
    assert_eq!(e["state"], "queued", "{e}");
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

// `aigit connect` 建好工作目录后发一次 `dir_connected`（change 为 null，带 dir、branch、machine）；
// 失败的 connect 不发事件；事件也会交给登记在 `aigit.onEvent` 里的插件。
#[test]
fn connect_emits_dir_connected_event_with_fields() {
    let lab = Lab::new("dir-connected");
    let repo = lab.repo();
    let machine = lab.request(serde_json::json!({"op": "main"})).json["machine"]
        .as_str()
        .expect("center machine id")
        .to_string();

    // 1. 默认名字的新目录。
    let w1 = lab.root.join("alpha");
    let r1 = lab.ok(&repo, &["connect", w1.to_str().unwrap()]);
    let p1 = r1["path"].as_str().unwrap().to_string();
    assert!(Path::new(&p1).is_absolute(), "dir must be absolute: {p1}");

    // 2. 用 `--name` 另起名字的新目录。
    let w2 = lab.root.join("beta-dir");
    let r2 = lab.ok(
        &repo,
        &["connect", w2.to_str().unwrap(), "--name", "custom"],
    );
    let p2 = r2["path"].as_str().unwrap().to_string();

    // 3. 失败的 connect（保留名或非工作树已有路径）不发 dir_connected；
    //    已接上的目录重跑 connect 幂等返回 0 且不再重复发 dir_connected。
    let bad = lab.run(
        &repo,
        &["connect", lab.root.join("main").to_str().unwrap()],
        &[],
        None,
    );
    assert_eq!(bad.code, 1);
    let plain_dir = lab.root.join("plain-not-worktree");
    fs::create_dir_all(&plain_dir).unwrap();
    let bad_existing = lab.run(&repo, &["connect", plain_dir.to_str().unwrap()], &[], None);
    assert_eq!(bad_existing.code, 1, "{}", bad_existing.out);
    assert_eq!(bad_existing.json["error"], "not_a_workdir");
    let exists = lab.run(&repo, &["connect", w1.to_str().unwrap()], &[], None);
    assert_eq!(exists.code, 0, "{}", exists.out);
    assert_eq!(exists.json["already_connected"], true);

    let evs = lab.ok(&repo, &["events", "--kind", "dir_connected"])["events"]
        .as_array()
        .cloned()
        .unwrap();
    assert_eq!(evs.len(), 2, "expected 2 dir_connected events: {evs:?}");

    assert_eq!(evs[0]["kind"], "dir_connected");
    assert!(evs[0]["change"].is_null(), "{}", evs[0]);
    assert_eq!(evs[0]["data"]["dir"], p1);
    assert_eq!(evs[0]["data"]["branch"], "aigit/alpha");
    assert_eq!(evs[0]["data"]["machine"], machine);

    assert_eq!(evs[1]["kind"], "dir_connected");
    assert!(evs[1]["change"].is_null(), "{}", evs[1]);
    assert_eq!(evs[1]["data"]["dir"], p2);
    assert_eq!(evs[1]["data"]["branch"], "aigit/custom");
    assert_eq!(evs[1]["data"]["machine"], machine);

    let ev_text = lab.text(&repo, &["events", "--kind", "dir_connected"]);
    assert!(ev_text.contains("接入工作目录"), "{ev_text}");
    assert!(ev_text.contains("aigit/custom"), "{ev_text}");
}

#[test]
fn cli_status_and_init_refuse_format_1_without_touching_db() {
    let lab = Lab::empty("cli-format-1");
    let repo = lab.repo();
    std::fs::create_dir_all(&repo).unwrap();
    lab.git(&repo, &["init", "-q", "-b", "main"]);
    lab.write(&repo, "f.txt", "a\n");
    lab.git(&repo, &["add", "."]);
    lab.git(&repo, &["commit", "-q", "-m", "init"]);
    let data = repo.join(".git/aigit");
    std::fs::create_dir_all(&data).unwrap();
    let db_path = data.join("state.db");
    let conn = rusqlite::Connection::open(&db_path).unwrap();
    conn.execute_batch(
        "CREATE TABLE meta(key TEXT PRIMARY KEY, value TEXT NOT NULL);
         INSERT INTO meta(key, value) VALUES('format', '1');",
    )
    .unwrap();
    drop(conn);
    let before = std::fs::read(&db_path).unwrap();
    for args in [&["status", "--no-plugins"][..], &["init"][..]] {
        let r = lab.run(&repo, args, &[], None);
        assert_eq!(r.code, 1, "{args:?}: {}", r.out);
        assert_eq!(r.json["error"], "format", "{args:?}: {}", r.out);
        assert!(r.json["message"].as_str().unwrap().contains("旧格式（1）"));
        assert_eq!(std::fs::read(&db_path).unwrap(), before);
    }
}
