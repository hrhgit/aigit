//! A change is ended by the side that published it: once its work directory
//! is gone. A bare repository can be the center.

use crate::common;
use crate::common::Lab;
use serde_json::json;
use std::fs;

fn state(lab: &Lab, change: &str) -> (String, String) {
    let r = lab.request(json!({"op": "changes", "ids": [change]}));
    let c = &r.json["changes"][0];
    let text = |v: &serde_json::Value| v.as_str().unwrap_or("").to_string();
    (text(&c["state"]), text(&c["close_reason"]))
}

fn conflicts(lab: &Lab, change: &str) -> usize {
    let r = lab.request(json!({"op": "changes", "ids": [change], "with": ["conflicts"]}));
    r.json["changes"][0]["conflicts"]
        .as_array()
        .map_or(0, Vec::len)
}

fn entry_state(lab: &Lab, id: i64) -> String {
    let r = lab.request(json!({"op": "queue", "entry": id}));
    assert_eq!(r.code, 0, "{}", r.out);
    r.json["entries"][0]["state"]
        .as_str()
        .unwrap_or("")
        .to_string()
}

#[test]
fn a_change_whose_directory_was_removed_is_ended() {
    let lab = Lab::new("gone");
    let w1 = lab.connect("w1");
    let w2 = lab.connect("w2");
    lab.set_line(&w1, "f.txt", 2, "one");
    lab.set_line(&w2, "f.txt", 2, "two");
    lab.ok(&w1, &["publish"]);
    lab.ok(&w2, &["publish"]);
    let (c1, c2) = (lab.change(&w1), lab.change(&w2));
    assert_eq!(conflicts(&lab, &c1), 1);

    lab.git(
        &lab.repo(),
        &["worktree", "remove", "--force", w2.to_str().unwrap()],
    );
    lab.quiet(&lab.repo(), &["ls"]);
    assert_eq!(state(&lab, &c2), ("closed".to_string(), "gone".to_string()));
    assert_eq!(lab.count("closed", Some(&c2)), 1);
    assert_eq!(
        conflicts(&lab, &c1),
        0,
        "nobody is told of a change that is gone"
    );
    assert_eq!(state(&lab, &c1).0, "open");
    lab.ok(&w1, &["status"]);
    assert_eq!(lab.count("closed", Some(&c2)), 1, "ended once");
}

#[test]
fn new_in_a_plain_checkout_creates_a_stable_identity_before_saving_state() {
    let lab = Lab::new("new-identity");
    let repo = lab.repo();
    let id = repo.join(".git/aigit-dir-id");
    assert!(!id.exists());
    lab.quiet(&repo, &["new", "first"]);
    let before = fs::read_to_string(&id).unwrap();
    assert!(!before.trim().is_empty());
    assert!(repo.join(".git/aigit-work.json").exists());
    lab.quiet(&repo, &["new", "second"]);
    assert_eq!(fs::read_to_string(id).unwrap(), before);
}

#[test]
fn missing_identity_with_worktree_records_is_not_evidence_of_deletion() {
    let lab = Lab::new("gone-missing-id");
    let wt = lab.connect("w");
    lab.set_line(&wt, "f.txt", 2, "one");
    lab.ok(&wt, &["publish"]);
    let change = lab.change(&wt);
    let gd = std::path::PathBuf::from(lab.git(&wt, &["rev-parse", "--absolute-git-dir"]));
    let id = gd.join("aigit-dir-id");
    let saved = fs::read(&id).unwrap();
    fs::remove_file(&id).unwrap();
    let r = lab.run(&lab.repo(), &["ls"], &[("AIGIT_NO_RUNNER", "1")], None);
    assert_eq!(r.code, 0, "{}", r.out);
    assert!(r.err.contains("aigit-dir-id"), "{}", r.err);
    assert_eq!(state(&lab, &change).0, "open");
    assert!(!id.exists());
    fs::write(id, saved).unwrap();
    assert_eq!(lab.change(&wt), change);
}

#[test]
fn a_directory_deleted_without_git_is_gone_unless_locked() {
    // Unlocked `rm -rf`: unified `worktree::locate` returns `Gone` immediately.
    let lab = Lab::new("gone-rm");
    let w1 = lab.connect("w1");
    lab.set_line(&w1, "f.txt", 2, "one");
    lab.ok(&w1, &["publish"]);
    let c1 = lab.change(&w1);

    fs::remove_dir_all(&w1).unwrap();
    lab.quiet(&lab.repo(), &["ls"]);
    assert_eq!(state(&lab, &c1), ("closed".to_string(), "gone".to_string()));

    // Locked worktree (`git worktree lock`) whose directory disappeared: `Unreachable`,
    // never closed as gone until unlocked/pruned.
    let w2 = lab.connect("w2");
    lab.set_line(&w2, "f.txt", 8, "two");
    lab.ok(&w2, &["publish"]);
    let c2 = lab.change(&w2);
    lab.git(&lab.repo(), &["worktree", "lock", w2.to_str().unwrap()]);
    fs::remove_dir_all(&w2).unwrap();
    lab.quiet(&lab.repo(), &["ls"]);
    assert_eq!(
        state(&lab, &c2).0,
        "open",
        "locked missing worktree is unreachable"
    );
    lab.git(&lab.repo(), &["worktree", "unlock", w2.to_str().unwrap()]);
    lab.quiet(&lab.repo(), &["ls"]);
    assert_eq!(state(&lab, &c2), ("closed".to_string(), "gone".to_string()));
}

#[test]
fn a_change_whose_landing_is_under_way_is_left_to_land() {
    let lab = Lab::new("gone-land");
    lab.hook("cat > /dev/null; exit 0");
    let w1 = lab.connect("w1");
    lab.set_line(&w1, "f.txt", 2, "one");
    let r = lab.run(
        &w1,
        &["land", "--no-wait"],
        &[("AIGIT_NO_RUNNER", "1")],
        None,
    );
    assert_eq!(r.code, 0, "{}", r.err);
    let c1 = r.json["entry"]["change"].as_str().unwrap().to_string();

    lab.git(
        &lab.repo(),
        &["worktree", "remove", "--force", w1.to_str().unwrap()],
    );
    assert_eq!(state(&lab, &c1).0, "open");
    let r = lab.run(
        &lab.repo(),
        &["queue", "run"],
        &[("AIGIT_NO_RUNNER", "1")],
        None,
    );
    assert_eq!(r.code, 0, "{}", r.err);
    assert_eq!(lab.main_line("f.txt", 2), "one");
    assert_eq!(lab.count("landed", Some(&c1)), 1);
    // Landed, and with nobody left to work on it, ended.
    assert_eq!(state(&lab, &c1).0, "closed");
}

#[test]
fn a_new_directory_under_the_old_name_does_not_keep_the_change() {
    let lab = Lab::new("gone-again");
    let w2 = lab.connect("w2");
    lab.set_line(&w2, "f.txt", 2, "two");
    lab.ok(&w2, &["publish"]);
    let c2 = lab.change(&w2);

    // Only git in between: the new one has the old one's name, and no aigit.
    let repo = lab.repo();
    lab.git(
        &repo,
        &["worktree", "remove", "--force", w2.to_str().unwrap()],
    );
    lab.git(
        &repo,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "again",
            w2.to_str().unwrap(),
            "main",
        ],
    );
    // A new, plain git worktree has neither an identity nor local aigit records.
    let gitdir = lab.git(&w2, &["rev-parse", "--absolute-git-dir"]);
    assert!(!std::path::Path::new(&gitdir).join("aigit-dir-id").exists());
    assert!(
        !std::path::Path::new(&gitdir)
            .join("aigit-work.json")
            .exists()
    );
    lab.quiet(&repo, &["ls"]);
    assert_eq!(state(&lab, &c2), ("closed".to_string(), "gone".to_string()));
}

// 同名的新目录已经有了自己的 id（比如上一次关改动没做成，它先发布了）：它是另一个目录，原来的改动关掉。
#[test]
fn a_new_directory_under_the_old_name_with_an_id_of_its_own_does_not_keep_the_change() {
    let lab = Lab::new("gone-other-id");
    let w2 = lab.connect("w2");
    lab.set_line(&w2, "f.txt", 2, "two");
    lab.quiet(&w2, &["publish"]);
    let c2 = lab.change(&w2);

    let repo = lab.repo();
    lab.git(
        &repo,
        &["worktree", "remove", "--force", w2.to_str().unwrap()],
    );
    lab.git(
        &repo,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "again",
            w2.to_str().unwrap(),
            "main",
        ],
    );
    let gitdir = lab.git(&w2, &["rev-parse", "--absolute-git-dir"]);
    fs::write(
        std::path::Path::new(&gitdir).join("aigit-dir-id"),
        "another\n",
    )
    .unwrap();
    lab.quiet(&repo, &["ls"]);
    assert_eq!(state(&lab, &c2), ("closed".to_string(), "gone".to_string()));
}

#[test]
fn a_change_from_another_machine_is_not_ended_here() {
    let lab = Lab::new("gone-other");
    let w1 = lab.connect("w1");
    lab.set_line(&w1, "f.txt", 2, "one");
    lab.ok(&w1, &["publish"]);
    let c1 = lab.change(&w1);
    // What another machine sent: a version commit and a request, no directory here.
    let other = "0123456789abcdef0123456789abcdef";
    let tree = lab.git(&w1, &["write-tree"]);
    let main = lab.main();
    let commit = lab.git(
        &w1,
        &[
            "commit-tree",
            &tree,
            "-p",
            &main,
            "-m",
            &format!("elsewhere\n\nAigit-Change: {other}"),
        ],
    );
    let r = lab.request(json!({"op": "publish", "change": other, "commit": commit}));
    assert_eq!(r.code, 0, "{}", r.out);

    lab.git(
        &lab.repo(),
        &["worktree", "remove", "--force", w1.to_str().unwrap()],
    );
    lab.quiet(&lab.repo(), &["ls"]);
    assert_eq!(state(&lab, &c1).1, "gone");
    assert_eq!(state(&lab, other).0, "open");
}

#[test]
fn a_bare_repository_can_be_the_center() {
    let lab = Lab::empty("bare-center");
    let root = lab.root.clone();
    let src = root.join("src");
    fs::create_dir_all(&src).unwrap();
    lab.git(&src, &["init", "-q", "-b", "main"]);
    lab.write(&src, "f.txt", common::LINES);
    lab.git(&src, &["add", "-A"]);
    lab.git(&src, &["commit", "-q", "-m", "init"]);
    let center = root.join("center.git");
    lab.git(
        &root,
        &[
            "clone",
            "-q",
            "--bare",
            src.to_str().unwrap(),
            center.to_str().unwrap(),
        ],
    );
    lab.quiet(&center, &["init"]);
    lab.quiet(&center, &["queue", "run"]);

    // Another machine: a clone with a center of its own, whose version is sent over.
    let b = root.join("b");
    lab.git(
        &root,
        &["clone", "-q", center.to_str().unwrap(), b.to_str().unwrap()],
    );
    lab.quiet(&b, &["init"]);
    lab.quiet(&b, &["queue", "run"]);
    lab.set_line(&b, "f.txt", 2, "from b");
    let p = lab.run(&b, &["publish"], &[("AIGIT_NO_RUNNER", "1")], None);
    let change = p.json["status"]["change"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let version = p.json["published"].as_str().unwrap().to_string();
    lab.git(
        &b,
        &[
            "push",
            "-q",
            center.to_str().unwrap(),
            &format!("{version}:refs/aigit/v/{change}/{version}"),
        ],
    );

    let ask = |mut req: serde_json::Value| {
        if let Some(m) = req.as_object_mut() {
            m.entry("protocol").or_insert_with(|| json!(2));
        }
        lab.run(
            &center,
            &["request"],
            &[("AIGIT_NO_RUNNER", "1")],
            Some(&req.to_string()),
        )
    };
    let r = ask(json!({"op": "publish", "change": change, "commit": version}));
    assert_eq!(r.code, 0, "{}", r.out);
    let r =
        ask(json!({"op": "enqueue", "change": change, "version": version, "message": "from b"}));
    assert_eq!(r.code, 0, "{}", r.out);
    assert_eq!(r.json["state"], "landed", "{}", r.out);
    let r = lab.run(
        &center,
        &["queue", "run"],
        &[("AIGIT_NO_RUNNER", "1")],
        None,
    );
    assert_eq!(r.code, 0, "{}", r.out);
    assert_eq!(r.json["running"], false, "{}", r.out);
    let main = lab.git(&center, &["rev-parse", "refs/aigit/main"]);
    assert_eq!(
        lab.git(&center, &["rev-parse", "main"]),
        main,
        "the branch follows"
    );
    assert_eq!(
        lab.git(&center, &["show", &format!("{main}:f.txt")])
            .lines()
            .nth(1),
        Some("from b")
    );

    // Back on b: main moved there by git; b aligns cleanly, knows the landing, and closes the change.
    lab.git(&b, &["fetch", "-q", "origin", "main"]);
    lab.git(&b, &["update-ref", "refs/aigit/main", "origin/main"]);
    let s = lab.run(&b, &["status"], &[("AIGIT_NO_RUNNER", "1")], None);
    assert_eq!(
        s.json["last_landed"]["change"],
        change.as_str(),
        "{}",
        s.out
    );
    assert_eq!(s.json["last_landed"]["main"], main.as_str(), "{}", s.out);
    assert_eq!(s.json["mirror"]["state"], "level", "{}", s.out);
    let shown = lab.run(&b, &["show", &change], &[("AIGIT_NO_RUNNER", "1")], None);
    assert_eq!(
        shown.json["landed"][0]["version"],
        version.as_str(),
        "{}",
        shown.out
    );
    assert_eq!(
        shown.json["change"]["close_reason"], "landed",
        "{}",
        shown.out
    );
}

// 工作目录自己记事的文件不见了，或者回到了第一次发布之前的样子：目录还在，改动不关，接着做。
#[test]
fn a_directory_that_lost_its_record_keeps_its_change() {
    for how in ["missing", "older"] {
        let lab = Lab::new(&format!("gone-{how}"));
        let w = lab.connect("w1");
        let gitdir = lab.git(&w, &["rev-parse", "--absolute-git-dir"]);
        let file = std::path::Path::new(&gitdir).join("aigit-work.json");
        let older = fs::read_to_string(&file).unwrap_or_else(|_| "{}".to_string());
        lab.set_line(&w, "f.txt", 2, "two");
        lab.ok(&w, &["publish"]);
        let c = lab.change(&w);
        match how {
            "missing" => fs::remove_file(&file).unwrap(),
            _ => fs::write(&file, &older).unwrap(),
        }
        let r = lab.ok(&w, &["status"]);
        assert_eq!(r["status"]["change"]["id"], c.as_str(), "{how}: {r}");
        assert_eq!(state(&lab, &c).0, "open", "{how}");
        lab.set_line(&w, "f.txt", 3, "three");
        lab.ok(&w, &["publish"]);
        assert_eq!(lab.change(&w), c, "{how}");
        let r = lab.ok(&w, &["status"]);
        assert_eq!(r["status"]["versions"], 2, "{how}: {r}");
    }
}

// 仓库整个搬了地方、用 git worktree repair 接好之后：原来的工作目录还是原来的，改动不关。
#[test]
fn a_repository_moved_elsewhere_keeps_the_changes_of_its_directories() {
    let lab = Lab::new("gone-moved");
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "two");
    lab.ok(&w, &["publish"]);
    let c = lab.change(&w);
    let moved = lab.root.join("moved");
    fs::rename(lab.repo(), &moved).unwrap();
    lab.git(&moved, &["worktree", "repair", w.to_str().unwrap()]);
    let r = lab.run(&w, &["status"], &[("AIGIT_NO_RUNNER", "1")], None);
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    assert_eq!(r.json["status"]["change"]["id"], c.as_str(), "{}", r.out);
    let ask = json!({"protocol": 2, "op": "changes", "ids": [c]}).to_string();
    let r = lab.run(&w, &["request"], &[("AIGIT_NO_RUNNER", "1")], Some(&ask));
    assert_eq!(r.json["changes"][0]["state"], "open", "{}", r.out);
}

// 同一个改动先排了一次落地，之后又排了一条撤回并取消了：目录被删时，先排的那次落地还在等，
// 不跟着取消，改动也不关。
#[test]
fn a_landing_asked_for_earlier_is_left_to_land_when_the_directory_goes() {
    let lab = Lab::new("gone-earlier");
    let repo = lab.repo();
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "two");
    lab.quiet(&w, &["land", "--no-wait"]);
    lab.set_line(&w, "f.txt", 8, "eight");
    lab.quiet(&w, &["publish"]);
    lab.quiet(&repo, &["queue", "run"]);
    let c = lab.quiet(&w, &["status"])["status"]["change"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(state(&lab, &c).0, "open");
    let first_landing = lab.main();
    lab.hook("cat > /dev/null; exit 0");
    let queued = lab.quiet(&w, &["land", "--no-wait"]);
    let entry = queued["entry"]["entry"].as_i64().unwrap();
    let r = lab.request(json!({"op": "enqueue", "revert": first_landing}));
    let revert = r.json["entry"].as_i64().unwrap();
    assert!(revert > entry, "{}", r.out);
    let r = lab.request(json!({"op": "cancel", "entry": revert}));
    assert_eq!(r.code, 0, "{}", r.out);
    lab.git(
        &repo,
        &["worktree", "remove", "--force", w.to_str().unwrap()],
    );
    lab.quiet(&repo, &["ls"]);
    assert_eq!(entry_state(&lab, entry), "queued");
    assert_eq!(state(&lab, &c).0, "open");
}
