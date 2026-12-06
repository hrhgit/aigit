//! Main is brought into the work directories nobody is at work in
//! (docs/design.md, "工作目录跟着主干").
mod common;

use common::{Lab, strings};
use serde_json::Value;
use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

fn landed(v: &Value) -> bool {
    v["entry"]["state"] == "landed"
}

fn head(lab: &Lab, dir: &Path) -> String {
    lab.git(dir, &["rev-parse", "HEAD"])
}

/// Land what `dir` has, and wait until the runner has been through the
/// work directories as well.
fn land(lab: &Lab, dir: &Path) {
    assert!(landed(&lab.ok(dir, &["land"])));
    lab.settle();
}

/// How many versions are recorded for the change a directory is working on.
fn versions(lab: &Lab, dir: &Path) -> Value {
    lab.quiet(dir, &["status"])["status"]["versions"].clone()
}

/// The directories the runner says it brought main into, by their last part.
fn brought(run: &Value) -> Vec<String> {
    let name = |dir: String| dir.rsplit(['/', '\\']).next().unwrap_or("").to_string();
    strings(&run["brought"]).into_iter().map(name).collect()
}

// 别处落地之后，没有命令在跑的工作目录自己跟上：文件、HEAD、分支一起到主干。
// 那里自己的修改留着，替它记下的版本一个不多。下一条命令说明这件事，sync 说过之后不再说。
#[test]
fn a_landing_reaches_the_work_directories_nobody_is_at_work_in() {
    let lab = Lab::new("s-reach");
    let (w1, w2, w3) = (lab.connect("w1"), lab.connect("w2"), lab.connect("w3"));
    let start = lab.main();
    // w2 has work of its own, recorded once. w3 was connected and never used.
    lab.write(&w2, "mine.txt", "mine\n");
    lab.ok(&w2, &["publish"]);
    lab.set_line(&w1, "f.txt", 2, "two");
    lab.write(&w1, "new.txt", "new\n");
    land(&lab, &w1);
    let main = lab.main();
    for w in [&w2, &w3] {
        assert_eq!(head(&lab, w), main);
        assert_eq!(lab.line(w, "f.txt", 2), "two");
        assert_eq!(lab.read(w, "new.txt"), "new\n");
    }
    assert_eq!(lab.branch(&w2), "refs/heads/aigit/w2");
    assert_eq!(lab.git(&w2, &["rev-parse", "aigit/w2"]), main);
    assert_eq!(lab.status(&w2), "?? mine.txt", "its own work is as it was");
    assert_eq!(lab.status(&w3), "");
    let moved = lab.git(&w2, &["reflog", "show", "-1", "--format=%gs", "HEAD"]);
    assert!(moved.starts_with("aigit"), "git's record says who: {moved}");

    let st = lab.ok(&w2, &["status"]);
    assert_eq!(st["behind"], false, "{st}");
    assert_eq!(st["caught_up_from"], start.as_str(), "{st}");
    assert_eq!(st["status"]["versions"], 1, "nothing was recorded for it");
    assert!(lab.text(&w2, &["status"]).contains("自动并进"));
    // Said by every report until one that reads has said it.
    let synced = lab.ok(&w2, &["sync"]);
    assert_eq!(synced["caught_up_from"], start.as_str(), "{synced}");
    assert_eq!(synced["merged"], false, "{synced}");
    assert_eq!(lab.ok(&w2, &["status"])["caught_up_from"], Value::Null);
    assert_eq!(lab.ok(&w3, &["status"])["caught_up_from"], start.as_str());
}

// 主干改到的文件里，有这个目录自己也改了的（哪怕改的是另一处、sync 能合上）：
// 整个目录不动，别的文件也不更新。留给它自己 sync。
#[test]
fn a_file_changed_here_too_keeps_the_whole_directory_back() {
    let lab = Lab::new("s-own");
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    let start = lab.main();
    lab.set_line(&w2, "f.txt", 9, "nine here");
    lab.set_line(&w1, "f.txt", 2, "two");
    lab.write(&w1, "new.txt", "new\n");
    land(&lab, &w1);
    assert_eq!(head(&lab, &w2), start);
    assert_eq!(lab.line(&w2, "f.txt", 2), "2");
    assert!(!w2.join("new.txt").exists(), "all of main or none of it");
    assert_eq!(lab.status(&w2), " M f.txt");
    let st = lab.ok(&w2, &["status"]);
    assert_eq!(st["behind"], true, "{st}");
    assert_eq!(st["caught_up_from"], Value::Null, "{st}");

    let r = lab.ok(&w2, &["sync"]);
    assert_eq!(r["merged"], true, "{r}");
    assert_eq!(lab.line(&w2, "f.txt", 2), "two");
    assert_eq!(lab.line(&w2, "f.txt", 9), "nine here");
    assert_eq!(lab.read(&w2, "new.txt"), "new\n");
}

// 主干删掉了这个目录改过的文件：合不到一起，不动。
#[test]
fn what_conflicts_with_main_is_left_to_whoever_works_there() {
    let lab = Lab::new("s-conflict");
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    let start = lab.main();
    lab.write(&w2, "g.txt", "changed here\n");
    fs::remove_file(w1.join("g.txt")).unwrap();
    lab.write(&w1, "new.txt", "new\n");
    land(&lab, &w1);
    assert_eq!(head(&lab, &w2), start);
    assert!(!w2.join("new.txt").exists());
    assert_eq!(lab.read(&w2, "g.txt"), "changed here\n");
    assert_eq!(strings(&lab.ok(&w2, &["sync"])["pending"]), ["g.txt"]);
}

// 落地时没有等（--no-wait）：落地之后这个目录也自己跟上。它的文件和主干里的一样，不算挡路。
// 它的改动留给在这里运行的命令去关。处理程序报出它带了哪些目录。
#[test]
fn a_directory_that_landed_without_waiting_follows_too() {
    let lab = Lab::new("s-nowait");
    let repo = lab.repo();
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    lab.set_line(&w1, "f.txt", 2, "two");
    lab.write(&w2, "other.txt", "other\n");
    lab.quiet(&w1, &["land", "--no-wait"]);
    lab.quiet(&w2, &["land", "--no-wait"]);
    let run = lab.ok(&repo, &["queue", "run"]);
    assert_eq!(run["processed"], 2, "{run}");
    assert_eq!(brought(&run), ["w1", "w2"], "{run}");
    let main = lab.main();
    for w in [&w1, &w2] {
        assert_eq!(head(&lab, w), main);
        assert_eq!(lab.status(w), "");
        assert_eq!(lab.line(w, "f.txt", 2), "two");
        assert_eq!(lab.read(w, "other.txt"), "other\n");
    }
    let st = lab.ok(&w1, &["status"]);
    assert_eq!(st["status"]["change"]["state"], "open", "{st}");
    assert_eq!(lab.ok(&w1, &["sync"])["closed"], "landed");
    // Nothing has moved since: the directories are not gone through again.
    let again = lab.ok(&repo, &["queue", "run"]);
    assert_eq!(brought(&again), [""; 0], "{again}");
}

// 没用过 aigit 的普通 worktree 不碰，在里面看状态也不算用过；在里面 sync 过就算。
#[test]
fn a_work_tree_aigit_was_never_put_to_work_in_is_left_alone() {
    let lab = Lab::new("s-plain");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    let (plain, synced) = (lab.root.join("plain"), lab.root.join("synced"));
    for (dir, branch) in [(&plain, "side"), (&synced, "mine")] {
        let dir = dir.to_str().unwrap();
        lab.git(&repo, &["worktree", "add", "-q", "-b", branch, dir, "main"]);
    }
    let start = lab.main();
    lab.ok(&plain, &["status"]);
    assert_eq!(lab.ok(&synced, &["sync"])["merged"], false);
    lab.set_line(&w1, "f.txt", 2, "two");
    land(&lab, &w1);
    assert_eq!(head(&lab, &plain), start);
    assert_eq!(lab.git(&repo, &["rev-parse", "side"]), start);
    assert_eq!(lab.line(&plain, "f.txt", 2), "2");
    assert_eq!(lab.status(&plain), "");
    assert_eq!(head(&lab, &synced), lab.main());
    assert_eq!(lab.line(&synced, "f.txt", 2), "two");
}

// 那里正有命令在跑：等它一会儿，还没跑完这次就不动它。主干下次再动时跟上，中间不反复去试。
#[test]
fn a_directory_is_not_moved_under_a_command_running_in_it() {
    let lab = Lab::new("s-busy");
    let repo = lab.repo();
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    let start = lab.main();
    let gate = lab.root.join("gate");
    fs::create_dir_all(&gate).unwrap();
    let pause = format!("report={}", gate.display());
    std::thread::scope(|s| {
        let looking = s.spawn(|| {
            lab.run(
                &w2,
                &["status"],
                &[("AIGIT_TEST_PAUSE", pause.as_str())],
                None,
            )
        });
        lab.wait_until("the command to be in the directory", || {
            gate.join("reached").exists() || looking.is_finished()
        });
        lab.set_line(&w1, "f.txt", 2, "two");
        lab.quiet(&w1, &["land", "--no-wait"]);
        let waited = Instant::now();
        let run = lab.ok(&repo, &["queue", "run"]);
        assert_eq!(brought(&run), ["w1"], "{run}");
        assert!(
            waited.elapsed() >= Duration::from_secs(2),
            "it was waited for"
        );
        assert_eq!(head(&lab, &w2), start);
        assert_eq!(lab.line(&w2, "f.txt", 2), "2");
        fs::write(gate.join("go"), "").unwrap();
        let r = looking.join().unwrap();
        assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    });
    let again = lab.ok(&repo, &["queue", "run"]);
    assert_eq!(
        brought(&again),
        [""; 0],
        "not tried again for the same main"
    );
    assert_eq!(lab.ok(&w2, &["status"])["behind"], true);
    lab.set_line(&w1, "f.txt", 3, "three");
    land(&lab, &w1);
    assert_eq!(head(&lab, &w2), lab.main());
    assert_eq!(lab.line(&w2, "f.txt", 3), "three");
}

// 那里的命令很快就跑完了：等到它跑完，照样并进去。
#[test]
fn a_command_that_ends_soon_is_waited_for() {
    let lab = Lab::new("s-wait");
    let repo = lab.repo();
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    let gate = lab.root.join("gate");
    fs::create_dir_all(&gate).unwrap();
    let pause = format!("report={}", gate.display());
    std::thread::scope(|s| {
        let looking = s.spawn(|| {
            lab.run(
                &w2,
                &["status"],
                &[("AIGIT_TEST_PAUSE", pause.as_str())],
                None,
            )
        });
        lab.wait_until("the command to be in the directory", || {
            gate.join("reached").exists() || looking.is_finished()
        });
        lab.set_line(&w1, "f.txt", 2, "two");
        lab.quiet(&w1, &["land", "--no-wait"]);
        let running = s.spawn(|| lab.ok(&repo, &["queue", "run"]));
        // The runner has come to the directories when it holds their lock;
        // w2 is the last of them, and found taken shortly after.
        lab.wait_until("the runner to come to the directories", || {
            let lock = fs::File::open(lab.data().join("spread.lock"));
            lock.is_ok_and(|lock| lock.try_lock().is_err()) || running.is_finished()
        });
        std::thread::sleep(Duration::from_millis(600));
        assert!(!running.is_finished(), "it is waiting for w2");
        fs::write(gate.join("go"), "").unwrap();
        assert_eq!(looking.join().unwrap().code, 0);
        let run = running.join().unwrap();
        assert_eq!(brought(&run), ["w1", "w2"], "{run}");
    });
    assert_eq!(head(&lab, &w2), lab.main());
    assert_eq!(lab.line(&w2, "f.txt", 2), "two");
}

// git 的操作做到一半（没做完的 merge），或者冲突标记还没解：不动。做完之后，主干下次再动时跟上。
#[test]
fn a_directory_half_way_through_something_is_left_alone() {
    let lab = Lab::new("s-midway");
    let (w1, w2, w3) = (lab.connect("w1"), lab.connect("w2"), lab.connect("w3"));
    // w2: a merge of git's, begun and not concluded.
    lab.write(&w2, "side.txt", "side\n");
    lab.git(&w2, &["add", "-A"]);
    lab.git(&w2, &["commit", "-q", "-m", "side"]);
    lab.git(&w2, &["branch", "side"]);
    lab.git(&w2, &["reset", "-q", "--hard", "HEAD~1"]);
    lab.git(&w2, &["merge", "-q", "--no-commit", "--no-ff", "side"]);
    // w3: conflict markers of ours, not yet resolved.
    lab.set_line(&w3, "f.txt", 5, "five here");
    lab.set_line(&w1, "f.txt", 5, "five landed");
    land(&lab, &w1);
    assert_eq!(strings(&lab.ok(&w3, &["merge"])["unresolved"]), ["f.txt"]);
    let (at2, at3) = (head(&lab, &w2), head(&lab, &w3));

    lab.write(&w1, "new.txt", "new\n");
    land(&lab, &w1);
    for (w, at) in [(&w2, &at2), (&w3, &at3)] {
        assert_eq!(&head(&lab, w), at);
        assert!(!w.join("new.txt").exists());
    }
    assert!(lab.read(&w3, "f.txt").contains("<<<<<<<"));

    lab.git(&w2, &["merge", "--abort"]);
    lab.set_line(&w3, "f.txt", 5, "five settled");
    lab.ok(&w3, &["sync"]);
    lab.write(&w1, "more.txt", "more\n");
    land(&lab, &w1);
    assert_eq!(head(&lab, &w2), lab.main());
    assert_eq!(lab.read(&w2, "more.txt"), "more\n");
    assert_eq!(lab.read(&w3, "more.txt"), "more\n");
    assert_eq!(lab.line(&w3, "f.txt", 5), "five settled");
}

// 关掉 aigit.follow：工作目录也都不自己动。
#[test]
fn switched_off_no_directory_moves_by_itself() {
    let lab = Lab::new("s-off");
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    let start = lab.main();
    lab.git(&lab.repo(), &["config", "aigit.follow", "false"]);
    lab.set_line(&w1, "f.txt", 2, "two");
    land(&lab, &w1);
    assert_eq!(head(&lab, &w2), start);
    assert_eq!(lab.line(&w2, "f.txt", 2), "2");
    assert_eq!(lab.ok(&w2, &["sync"])["merged"], true);
}

// 这个目录自己的落地请求还在队列里等：不动它，等落地的那条命令（或者下一条）自己并。
#[test]
fn a_directory_whose_landing_is_waiting_is_left_alone() {
    let lab = Lab::new("s-queued");
    let repo = lab.repo();
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    lab.set_line(&w1, "f.txt", 2, "two");
    lab.quiet(&w1, &["land", "--no-wait"]);
    let gate = lab.root.join("gate");
    fs::create_dir_all(&gate).unwrap();
    let pause = format!("spread={}", gate.display());
    let based = std::thread::scope(|s| {
        // The runner stops when it is about to go through the directories.
        let running = s.spawn(|| {
            lab.run(
                &repo,
                &["queue", "run"],
                &[("AIGIT_TEST_PAUSE", pause.as_str())],
                None,
            )
        });
        lab.wait_until("the runner to come to the directories", || {
            gate.join("reached").exists() || running.is_finished()
        });
        // Meanwhile w2 asks for its own landing, and main moves once more.
        lab.write(&w2, "mine.txt", "mine\n");
        lab.quiet(&w2, &["land", "--no-wait"]);
        let based = (head(&lab, &w2), versions(&lab, &w2));
        lab.write(&repo, "outside.txt", "by hand\n");
        lab.git(&repo, &["add", "-A"]);
        lab.git(&repo, &["commit", "-q", "-m", "by hand"]);
        lab.quiet(&repo, &["status"]);
        assert_eq!(lab.main(), lab.branch_main());
        assert_ne!(lab.main(), based.0);
        fs::write(gate.join("go"), "").unwrap();
        let r = running.join().unwrap();
        assert_eq!(r.code, 0, "{} {}", r.out, r.err);
        assert_eq!(brought(&r.json), ["w1"], "{}", r.out);
        based
    });
    let (at, recorded) = based;
    assert_eq!(head(&lab, &w2), at, "left alone while its landing waits");
    assert!(!w2.join("outside.txt").exists());
    assert_eq!(versions(&lab, &w2), recorded);
    // Its landing done, it follows like any other.
    let run = lab.ok(&repo, &["queue", "run"]);
    assert_eq!(brought(&run), ["w1", "w2"], "{run}");
    assert_eq!(head(&lab, &w2), lab.main());
    assert_eq!(lab.read(&w2, "outside.txt"), "by hand\n");
    assert_eq!(versions(&lab, &w2), recorded, "nothing was recorded for it");
}

// 等落地的那条命令刚被告知落地了、还没接着往下做：这个目录算有命令在用，不动它，由那条命令自己并。
#[test]
fn a_directory_whose_command_waits_for_its_landing_is_left_to_it() {
    let lab = Lab::new("s-waiting");
    let repo = lab.repo();
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    let start = lab.main();
    let gate = lab.root.join("gate");
    fs::create_dir_all(&gate).unwrap();
    let pause = format!("landed={}", gate.display());
    lab.write(&w2, "mine.txt", "mine\n");
    std::thread::scope(|s| {
        // Stops when it has been told that its landing is in.
        let landing = s.spawn(|| {
            let envs = [
                ("AIGIT_TEST_PAUSE", pause.as_str()),
                ("AIGIT_NO_RUNNER", "1"),
            ];
            lab.run(&w2, &["land"], &envs, None)
        });
        lab.wait_until("its request to be in the queue", || {
            !lab.quiet(&repo, &["queue", "ls", "--all"])["entries"]
                .as_array()
                .is_none_or(Vec::is_empty)
                || landing.is_finished()
        });
        lab.set_line(&w1, "f.txt", 2, "two");
        lab.quiet(&w1, &["land", "--no-wait"]);
        let run = lab.ok(&repo, &["queue", "run"]);
        assert_eq!(run["processed"], 2, "{run}");
        assert_eq!(brought(&run), ["w1"], "{run}");
        assert!(gate.join("reached").exists(), "it was told, and waits");
        assert_eq!(head(&lab, &w2), start);
        assert_eq!(lab.line(&w2, "f.txt", 2), "2");
        fs::write(gate.join("go"), "").unwrap();
        let r = landing.join().unwrap();
        assert_eq!(r.code, 0, "{} {}", r.out, r.err);
        assert_eq!(r.json["work"]["merged"], true, "{}", r.out);
        assert_eq!(r.json["work"]["caught_up_from"], Value::Null, "{}", r.out);
        assert_eq!(r.json["work"]["closed"], "landed", "{}", r.out);
    });
    assert_eq!(head(&lab, &w2), lab.main());
    assert_eq!(lab.line(&w2, "f.txt", 2), "two");
    assert_eq!(lab.status(&w2), "");
}

// 在 main 上用 git 做的提交进了主干：下一条 aigit 命令发现它，处理程序同样带到各个工作目录。
#[test]
fn a_commit_made_with_git_reaches_the_work_directories() {
    let lab = Lab::new("s-git");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    lab.write(&w1, "mine.txt", "mine\n");
    lab.write(&repo, "outside.txt", "by hand\n");
    lab.git(&repo, &["add", "-A"]);
    lab.git(&repo, &["commit", "-q", "-m", "by hand"]);
    lab.ok(&repo, &["status"]);
    let until = Instant::now() + Duration::from_secs(15);
    while !w1.join("outside.txt").exists() && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(20));
    }
    // Before anything here runs the queue: the command that found the commit
    // started the runner for it.
    assert!(w1.join("outside.txt").exists(), "nobody was started for it");
    lab.settle();
    assert_eq!(lab.read(&w1, "outside.txt"), "by hand\n");
    assert_eq!(head(&lab, &w1), lab.main());
    assert_eq!(lab.main(), lab.branch_main());
    assert_eq!(lab.status(&w1), "?? mine.txt");
}

// 这个目录里有个被 git 忽略的文件，正好在主干新增文件的位置上：不盖它，整个目录不动。
// 在这里运行 sync 会说是哪个文件；挪走之后，主干下次再动时跟上。
#[test]
fn an_ignored_file_in_the_way_keeps_the_directory_back() {
    let lab = Lab::new("s-ignored");
    let repo = lab.repo();
    lab.write(&repo, ".gitignore", "local.txt\n");
    lab.git(&repo, &["add", ".gitignore"]);
    lab.git(&repo, &["commit", "-q", "-m", "ignore"]);
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    let start = lab.main();
    lab.write(&w2, "local.txt", "kept here only\n");
    lab.write(&w1, "local.txt", "landed\n");
    lab.write(&w1, "new.txt", "new\n");
    lab.git(&w1, &["add", "-f", "local.txt"]);
    land(&lab, &w1);
    assert_eq!(lab.on_main("local.txt"), "landed");
    assert_eq!(head(&lab, &w2), start);
    assert_eq!(lab.read(&w2, "local.txt"), "kept here only\n");
    assert!(!w2.join("new.txt").exists(), "all of main or none of it");
    let r = lab.run(&w2, &["sync"], &[], None);
    assert_eq!(r.json["error"], "changed", "{}", r.out);
    assert_eq!(strings(&r.json["data"]["ignored"]), ["local.txt"]);

    fs::rename(w2.join("local.txt"), lab.root.join("aside.txt")).unwrap();
    lab.write(&w1, "more.txt", "more\n");
    land(&lab, &w1);
    assert_eq!(head(&lab, &w2), lab.main());
    assert_eq!(lab.read(&w2, "local.txt"), "landed\n");
    assert_eq!(lab.read(&w2, "more.txt"), "more\n");
}

// 82. 挡在路上的文件名字不是 UTF-8（没法按名字向 git 问它是不是被忽略的）：算挡路，
//     不盖它，整个目录不动。旁边有没有别的文件、别的文件是不是被忽略的，都一样。
#[cfg(unix)]
fn odd_name_in_the_way(name: &str, ignore: &[u8], beside: Option<(&str, bool)>, told: usize) {
    use std::os::unix::ffi::OsStrExt;
    let lab = Lab::new(name);
    let repo = lab.repo();
    fs::write(repo.join(".gitignore"), ignore).unwrap();
    fs::create_dir_all(repo.join("foo")).unwrap();
    // Beside it: a file that everyone has (git tracks it), or one only here.
    if let Some((beside, true)) = beside {
        lab.write(&repo, beside, "beside\n");
    }
    lab.git(&repo, &["add", "-A"]);
    lab.git(&repo, &["commit", "-q", "-m", "ignore"]);
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    let start = lab.main();
    fs::create_dir_all(w2.join("foo")).unwrap();
    let odd = w2.join("foo").join(std::ffi::OsStr::from_bytes(b"\xff"));
    fs::write(&odd, "kept here only\n").unwrap();
    if let Some((beside, false)) = beside {
        lab.write(&w2, beside, "beside\n");
    }
    // Main gets a file where this directory has that directory.
    let _ = fs::remove_dir_all(w1.join("foo"));
    lab.write(&w1, "foo", "a file now\n");
    land(&lab, &w1);
    assert_eq!(lab.on_main("foo"), "a file now");
    assert_eq!(head(&lab, &w2), start);
    assert_eq!(fs::read_to_string(&odd).unwrap(), "kept here only\n");
    let r = lab.run(&w2, &["sync"], &[], None);
    assert_eq!(r.json["error"], "changed", "{}", r.out);
    let said = strings(&r.json["data"]["ignored"]);
    assert_eq!(said.len(), told, "{}", r.out);
    assert!(
        said.iter().any(|path| path.starts_with("foo/\u{fffd}")),
        "{}",
        r.out
    );
    assert_eq!(fs::read_to_string(&odd).unwrap(), "kept here only\n");
}

#[cfg(unix)]
#[test]
fn a_file_in_the_way_whose_name_is_not_text_is_not_written_over() {
    // Git ignores exactly that name; a name made to fit text would be another one.
    odd_name_in_the_way("s-odd", b"foo/\xff\n", None, 1);
    // (An empty directory is not kept by git: `foo` is made in each place.)
}

#[cfg(unix)]
#[test]
fn nor_is_it_beside_a_file_git_ignores() {
    let ignore = b"foo/\xff\n*.log\n";
    odd_name_in_the_way("s-odd-ignored", ignore, Some(("foo/kept.log", false)), 2);
}

#[cfg(unix)]
#[test]
fn nor_is_it_beside_a_file_everyone_has() {
    odd_name_in_the_way(
        "s-odd-tracked",
        b"foo/\xff\n",
        Some(("foo/plain.txt", true)),
        1,
    );
}

// 84. 落地请求被 hook 放在一边等着（“还要等”）的目录：没有命令在里面等结果，
//     和别的没人在用的目录一样跟上主干；它自己的修改留着，等着的请求不受影响。
#[test]
fn a_directory_whose_landing_was_put_aside_is_brought_along() {
    let lab = Lab::new("s-aside");
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    // The hook puts the first request aside and lets the later ones through.
    let asked = lab.root.join("asked");
    lab.hook(&format!(
        "cat > /dev/null\nif [ ! -e '{0}' ]; then : > '{0}'; echo '{{\"decision\":\"pending\",\"reason\":\"later\"}}'; fi",
        asked.display()
    ));
    lab.write(&w2, "g.txt", "aside\n");
    let put_aside = lab.run(&w2, &["land"], &[], None);
    assert_eq!(put_aside.code, 2, "{} {}", put_aside.out, put_aside.err);
    assert_eq!(
        put_aside.json["entry"]["state"], "waiting",
        "{}",
        put_aside.out
    );
    let id = put_aside.json["entry"]["entry"].as_i64().unwrap();

    lab.set_line(&w1, "f.txt", 2, "two");
    land(&lab, &w1);
    assert_eq!(
        head(&lab, &w2),
        lab.main(),
        "brought along while its request waits"
    );
    assert_eq!(lab.line(&w2, "f.txt", 2), "two");
    assert_eq!(lab.read(&w2, "g.txt"), "aside\n");
    assert_eq!(lab.entry(id)["state"], "waiting");

    // Asked again, what lands is what was asked for.
    lab.ok(&lab.repo(), &["queue", "retry", &id.to_string()]);
    lab.wait_until("the request asked again to land", || {
        lab.entry(id)["state"] == "landed"
    });
    lab.settle();
    assert_eq!(lab.on_main("g.txt"), "aside");
    assert_eq!(lab.main_line("f.txt", 2), "two");
    assert_eq!(lab.ok(&w2, &["sync"])["closed"], "landed");
}

// 目录里自己用 git 提交过：并进来时多一个合并提交，自己的提交和没提交的修改都留着。
#[test]
fn a_directory_with_commits_of_its_own_gets_a_merge_commit() {
    let lab = Lab::new("s-commits");
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    lab.write(&w2, "own.txt", "own\n");
    lab.git(&w2, &["add", "-A"]);
    lab.git(&w2, &["commit", "-q", "-m", "own commit"]);
    let own = head(&lab, &w2);
    lab.write(&w2, "g.txt", "uncommitted\n");
    lab.set_line(&w1, "f.txt", 2, "two");
    land(&lab, &w1);
    let main = lab.main();
    assert_eq!(
        lab.git(&w2, &["log", "-1", "--format=%P"]),
        format!("{own} {main}")
    );
    assert_eq!(lab.line(&w2, "f.txt", 2), "two");
    assert_eq!(lab.read(&w2, "own.txt"), "own\n");
    assert_eq!(lab.status(&w2), " M g.txt");
}

// 处理程序记下主干之后就死了，没来得及把主干带进各个目录：下一条命令发现还有没带过去的主干，
// 启动处理程序补上。
#[test]
fn a_landing_whose_runner_died_still_reaches_the_directories() {
    let lab = Lab::new("s-died");
    let repo = lab.repo();
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    lab.quiet(&w2, &["sync"]);
    lab.set_line(&w1, "f.txt", 2, "two");
    lab.quiet(&w1, &["land", "--no-wait"]);
    let r = lab.run(
        &repo,
        &["queue", "run"],
        &[("AIGIT_FAILPOINT", "after_main")],
        None,
    );
    assert_eq!(r.code, 86, "{} {}", r.out, r.err);
    assert_eq!(lab.main_line("f.txt", 2), "two");
    lab.ok(&repo, &["status"]);
    lab.wait_until("the idle directory to follow", || {
        lab.line(&w2, "f.txt", 2) == "two"
    });
}
