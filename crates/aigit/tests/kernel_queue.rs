//! Kernel landing queue: version pinning, concurrent linear landings, error
//! isolation, late cancellation, batched landings, candidate replacement, git
//! ref refusal, and closed stdout on `--no-wait`
//! (docs/core/acceptance.md #2, #3, #8, #15, #18, #24, #36, #39, #128;
//! docs/core/merge.md).
mod common;

use common::{Lab, MAIN, queued};
use serde_json::Value;
use std::process::Stdio;
use std::time::Duration;

// 2. 发布和落地同时发生，落地的是请求时指定的那一版。
// 8. 一个改动落了一部分后在同一处继续改，不会自己和自己冲突。
#[test]
fn landing_pins_the_version_and_work_goes_on() {
    let lab = Lab::new("pin");
    let (w, change, entry) = queued(&lab, "w1", 2, "first");
    let pinned = entry["version"].as_str().unwrap().to_string();

    // Keep editing the same line while the request waits in the queue.
    lab.set_line(&w, "f.txt", 2, "second");
    let later = lab.quiet(&w, &["publish"])["published"]
        .as_str()
        .unwrap()
        .to_string();
    assert_ne!(later, pinned);

    lab.ok(&lab.repo(), &["queue", "run"]);
    assert_eq!(
        lab.main_line("f.txt", 2),
        "first",
        "the version named in the request landed"
    );
    let landed = lab.ok(&lab.repo(), &["show", &change])["landed"].clone();
    assert_eq!(landed[0]["version"], pinned);

    // The newer version is based on the old main and touches the same line as
    // what just landed. It must not conflict with its own earlier part.
    let st = lab.ok(&w, &["status"]);
    assert_eq!(st["status"]["change"]["state"], "open");
    assert!(
        st["status"]["conflicts"].as_array().unwrap().is_empty(),
        "{st}"
    );
    assert_eq!(lab.count("conflict_found", Some(&change)), 0);

    let r = lab.ok(&w, &["land"]);
    assert_eq!(r["entry"]["state"], "landed");
    assert_eq!(lab.main_line("f.txt", 2), "second");
    assert_eq!(lab.line(&w, "f.txt", 2), "second");
    assert_eq!(lab.commits_on_main(), 3);
    assert_eq!(lab.count("conflict_found", Some(&change)), 0);
}

// 3. 多个进程同时发布、同时请求落地，主干是一条直线，每个请求恰好处理一次。
#[test]
fn concurrent_landings_form_a_line() {
    let lab = Lab::new("concurrent");
    let dirs: Vec<_> = (0..6).map(|i| lab.connect(&format!("w{i}"))).collect();
    for (i, w) in dirs.iter().enumerate() {
        lab.write(w, &format!("p{i}.txt"), &format!("from {i}\n"));
    }
    std::thread::scope(|s| {
        for w in &dirs {
            let lab = &lab;
            s.spawn(move || {
                let r = lab.run(w, &["land"], &[], None);
                assert_eq!(r.code, 0, "{} {}", r.out, r.err);
                assert_eq!(r.json["entry"]["state"], "landed");
            });
        }
    });
    lab.settle();
    assert_eq!(lab.commits_on_main(), 7);
    assert_eq!(
        lab.git(&lab.repo(), &["rev-list", "--merges", "--count", MAIN]),
        "0"
    );
    for i in 0..6 {
        assert_eq!(lab.on_main(&format!("p{i}.txt")), format!("from {i}"));
    }
    let entries = lab.entries();
    assert_eq!(entries.len(), 6);
    assert!(entries.iter().all(|e| e["state"] == "landed"));
    assert_eq!(lab.count("landed", None), 6);
    let changes = lab.ok(&lab.repo(), &["ls", "--all"])["changes"].clone();
    assert!(
        changes
            .as_array()
            .unwrap()
            .iter()
            .all(|c| c["landed"] == 1 && c["state"] == "closed"),
        "{changes}"
    );
    // The directory on the branch main has all of it.
    assert_eq!(lab.branch(&lab.repo()), "refs/heads/main");
    assert_eq!(lab.branch_main(), lab.main());
    assert_eq!(lab.status(&lab.repo()), "");
    assert_eq!(lab.read(&lab.repo(), "p5.txt"), "from 5\n");
}

// 15. 处理某个请求时出了错：这个请求带着原因退回，队列接着处理后面的，
//     别的改动照常发布和落地。
#[test]
fn a_request_that_cannot_be_processed_is_returned() {
    let lab = Lab::new("error");
    let (_w1, change, first) = queued(&lab, "w1", 2, "two");
    let (w2, _, second) = queued(&lab, "w2", 4, "four");
    // The first version's objects disappear from the repository.
    let version = first["version"].as_str().unwrap();
    lab.git(
        &lab.repo(),
        &[
            "update-ref",
            "-d",
            &format!("refs/aigit/v/{change}/{version}"),
        ],
    );
    lab.git(&lab.repo(), &["prune", "--expire=now"]);

    let r = lab.ok(&lab.repo(), &["queue", "run"]);
    assert_eq!(r["processed"], 2, "{r}");
    let e = lab.entry(first["entry"].as_i64().unwrap());
    assert_eq!(e["state"], "rejected", "{e}");
    assert_eq!(e["reason"], "error");
    assert!(!e["detail"]["message"].as_str().unwrap().is_empty());
    assert_eq!(lab.count("rejected", Some(&change)), 1);
    assert_eq!(
        lab.entry(second["entry"].as_i64().unwrap())["state"],
        "landed"
    );
    assert_eq!(lab.main_line("f.txt", 4), "four");
    assert_eq!(
        lab.main_line("f.txt", 2),
        "2",
        "the broken one did not land"
    );

    // The broken change is still open; others go on publishing and landing.
    lab.set_line(&w2, "f.txt", 5, "five");
    let r = lab.ok(&w2, &["land"]);
    assert_eq!(r["entry"]["state"], "landed", "{r}");
    assert_eq!(lab.main_line("f.txt", 5), "five");
}

// 18. 落地一旦开始就取消不了：这时来取消的人得到的回答是“已经在落地”，
//     不是“已取消”而主干里却有了。
#[test]
fn a_landing_that_has_begun_cannot_be_canceled() {
    for point in ["before_land", "after_land"] {
        let lab = Lab::new(&format!("late-cancel-{point}"));
        let (_w, change, entry) = queued(&lab, "w1", 2, "two");
        let id = entry["entry"].as_i64().unwrap().to_string();
        let died = lab.run(
            &lab.repo(),
            &["queue", "run"],
            &[("AIGIT_FAILPOINT", point)],
            None,
        );
        assert_eq!(died.code, 86, "{point}");

        // The runner is gone, with the request in the middle of landing.
        let r = lab.run(
            &lab.repo(),
            &["queue", "cancel", &id],
            &[("AIGIT_NO_RUNNER", "1")],
            None,
        );
        assert_eq!(r.code, 1, "{point}: {}", r.out);
        assert_eq!(r.json["ok"], false, "{point}: {}", r.out);
        assert_eq!(r.json["error"], "cannot_cancel", "{point}: {}", r.out);
        assert_eq!(r.json["data"]["state"], "landing", "{point}: {}", r.out);
        // The request's fields stay at the top, as before (only added to).
        assert_eq!(r.json["state"], "landing", "{point}: {}", r.out);
        assert_eq!(
            r.json["entry"], r.json["data"]["entry"],
            "{point}: {}",
            r.out
        );
        lab.ok(&lab.repo(), &["queue", "run"]);
        assert_eq!(lab.entries()[0]["state"], "landed", "{point}");
        assert_eq!(lab.main_line("f.txt", 2), "two");
        assert_eq!(lab.commits_on_main(), 2, "{point}: landed exactly once");
        assert_eq!(lab.count("landed", Some(&change)), 1);
        assert_eq!(lab.count("canceled", Some(&change)), 0);
    }

    // Before that, a cancel is a cancel, and nothing lands.
    let lab = Lab::new("early-cancel");
    let (_w, change, entry) = queued(&lab, "w1", 2, "two");
    let id = entry["entry"].as_i64().unwrap().to_string();
    let died = lab.run(
        &lab.repo(),
        &["queue", "run"],
        &[("AIGIT_FAILPOINT", "after_candidate")],
        None,
    );
    assert_eq!(died.code, 86);
    assert_eq!(
        lab.quiet(&lab.repo(), &["queue", "ls"])["entries"][0]["state"],
        "asking"
    );
    assert_eq!(
        lab.ok(&lab.repo(), &["queue", "cancel", &id])["state"],
        "canceled"
    );
    lab.ok(&lab.repo(), &["queue", "run"]);
    assert_eq!(lab.entries()[0]["state"], "canceled");
    assert_eq!(lab.commits_on_main(), 1);
    assert_eq!(lab.count("canceled", Some(&change)), 1);
}

// 处理程序只移动主干。队列里排着好几个请求，一口气处理完。“分支跟着主干”关掉的时候，
// 检出了 main 分支的目录一点没动（分支、HEAD、HEAD 走过的记录、文件、没提交的修改），
// 别的分支和标签也都没动。
#[test]
fn a_burst_moves_main_and_nothing_else() {
    let lab = Lab::new("burst");
    let repo = lab.repo();
    lab.git(&repo, &["config", "aigit.follow", "false"]);
    let start = lab.main();
    lab.write(&repo, "g.txt", "local\n");
    lab.git(&repo, &["tag", "v1"]);
    let dirs: Vec<_> = (0..5).map(|i| lab.connect(&format!("w{i}"))).collect();
    for (i, w) in dirs.iter().enumerate() {
        lab.write(w, &format!("p{i}.txt"), &format!("from {i}\n"));
        lab.quiet(w, &["land", "--no-wait"]);
    }
    assert_eq!(lab.commits_on_main(), 1);
    let seen = || {
        (
            lab.git(&repo, &["for-each-ref", "refs/heads", "refs/tags"]),
            lab.git(&repo, &["reflog", "show", "--format=%H %gs", "HEAD"]),
            lab.git(&repo, &["status", "--short", "--branch"]),
        )
    };
    let before = seen();
    let r = lab.ok(&repo, &["queue", "run"]);
    assert_eq!(r["processed"], 5, "{r}");
    assert_eq!(lab.commits_on_main(), 6);
    assert!(lab.entries().iter().all(|e| e["state"] == "landed"));
    assert_eq!(seen(), before);
    assert_eq!(lab.branch_main(), start);
    assert_eq!(lab.read(&repo, "g.txt"), "local\n");
    for i in 0..5 {
        assert!(!repo.join(format!("p{i}.txt")).exists());
    }
}

// 开着的时候（默认）：一批落地做完，main 分支被往前带一次，不是每落一个带一次。
// 那个目录里没提交的修改留着，别的分支和标签不动（各个工作目录自己的分支跟上主干，见 tests/spread.rs）。
#[test]
fn a_burst_brings_the_branch_forward_once() {
    let lab = Lab::new("burst-follow");
    let repo = lab.repo();
    lab.write(&repo, "g.txt", "local\n");
    lab.git(&repo, &["tag", "v1"]);
    lab.git(&repo, &["branch", "side"]);
    let dirs: Vec<_> = (0..5).map(|i| lab.connect(&format!("w{i}"))).collect();
    for (i, w) in dirs.iter().enumerate() {
        lab.write(w, &format!("p{i}.txt"), &format!("from {i}\n"));
        lab.quiet(w, &["land", "--no-wait"]);
    }
    let others = || lab.git(&repo, &["for-each-ref", "refs/heads/side", "refs/tags"]);
    let moves = || lab.git(&repo, &["reflog", "show", "--format=%gs", "HEAD"]);
    let (before, moved) = (others(), moves().lines().count());
    let r = lab.ok(&repo, &["queue", "run"]);
    assert_eq!(r["processed"], 5, "{r}");
    assert_eq!(lab.commits_on_main(), 6);
    assert_eq!(lab.branch_main(), lab.main());
    assert_eq!(
        moves().lines().count(),
        moved + 1,
        "one move for five landings: {}",
        moves()
    );
    assert_eq!(others(), before);
    assert_eq!(lab.read(&repo, "g.txt"), "local\n");
    assert_eq!(lab.status(&repo), " M g.txt");
    for i in 0..5 {
        let file = format!("p{i}.txt");
        assert_eq!(lab.read(&repo, &file), format!("from {i}\n"));
    }
}

// 候选提交做好了、还没认领，作者又请求落更新的一版：落的是新的那一版，
// 排队记录、主干上的提交和主干的内容说的是同一版。
#[test]
fn a_candidate_made_from_a_replaced_version_is_not_landed() {
    let lab = Lab::new("claim");
    let repo = lab.repo();
    let (w, change, entry) = queued(&lab, "w1", 2, "old");
    let gate = lab.root.join("gate");
    std::fs::create_dir_all(&gate).unwrap();
    let pause = format!("claim={}", gate.display());
    let mut stops = 0;
    let mut newer = Value::Null;
    let r = std::thread::scope(|s| {
        let running = s.spawn(|| {
            lab.run(
                &repo,
                &["queue", "run"],
                &[("AIGIT_TEST_PAUSE", pause.as_str())],
                None,
            )
        });
        while !running.is_finished() && stops < 5 {
            if std::fs::remove_file(gate.join("reached")).is_ok() {
                stops += 1;
                if stops == 1 {
                    lab.set_line(&w, "f.txt", 2, "new");
                    newer = lab.quiet(&w, &["land", "--no-wait"])["entry"].clone();
                }
                std::fs::write(gate.join("go"), "").unwrap();
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        running.join().unwrap()
    });
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    assert_eq!(
        newer["entry"], entry["entry"],
        "the same request, now for the newer version"
    );
    assert_ne!(newer["version"], entry["version"]);
    assert_eq!(
        stops, 2,
        "the first candidate was dropped, a second one made"
    );
    assert_eq!(lab.main_line("f.txt", 2), "new");
    assert_eq!(lab.commits_on_main(), 2);
    let done = lab.entry(entry["entry"].as_i64().unwrap());
    assert_eq!(done["state"], "landed", "{done}");
    assert_eq!(done["version"], newer["version"]);
    let said = lab.git(&repo, &["log", "-1", "--format=%B", MAIN]);
    assert!(said.contains(newer["version"].as_str().unwrap()), "{said}");
    let shown = lab.ok(&repo, &["show", &change]);
    assert_eq!(shown["landed"].as_array().unwrap().len(), 1, "{shown}");
    assert_eq!(shown["landed"][0]["version"], newer["version"]);
}

// git 不肯动主干那个引用（这里是有人占着它的锁）：请求带着 git 的原话退回，队列不卡住，
// 不留候选。
#[test]
fn a_request_git_refuses_is_returned_in_gits_words() {
    let lab = Lab::new("git-says-no");
    let repo = lab.repo();
    let (_w1, _, first) = queued(&lab, "w1", 2, "two");
    let before = lab.main();
    let lock = lab.data().parent().unwrap().join("refs/aigit/main.lock");
    std::fs::create_dir_all(lock.parent().unwrap()).unwrap();
    std::fs::write(&lock, "").unwrap();
    assert_eq!(lab.ok(&repo, &["queue", "run"])["processed"], 1);
    std::fs::remove_file(&lock).unwrap();
    let e = lab.entry(first["entry"].as_i64().unwrap());
    assert_eq!(e["state"], "rejected", "{e}");
    assert_eq!(e["reason"], "error", "{e}");
    let why = e["detail"]["message"].as_str().unwrap_or("");
    assert!(why.contains("main.lock"), "{e}");
    assert_eq!(lab.main(), before);
    assert_eq!(lab.main_line("f.txt", 2), "2");
    assert_eq!(lab.git(&repo, &["for-each-ref", "refs/aigit/cand"]), "");

    // Main is gone and cannot be started: what git said comes along.
    let (_w2, _, second) = queued(&lab, "w2", 4, "four");
    lab.git(&repo, &["update-ref", "-d", MAIN]);
    std::fs::write(&lock, "").unwrap();
    assert_eq!(lab.ok(&repo, &["queue", "run"])["processed"], 1);
    std::fs::remove_file(&lock).unwrap();
    let e = lab.entry(second["entry"].as_i64().unwrap());
    assert_eq!(e["state"], "rejected", "{e}");
    assert_eq!(e["detail"]["code"], "no_main", "{e}");
    let why = e["detail"]["data"]["detail"].as_str().unwrap_or("");
    assert!(why.contains("main.lock"), "{e}");

    // With the lock gone, the next one lands.
    let (_w3, _, third) = queued(&lab, "w3", 6, "six");
    assert_eq!(lab.ok(&repo, &["queue", "run"])["processed"], 1);
    let e = lab.entry(third["entry"].as_i64().unwrap());
    assert_eq!(e["state"], "landed", "{e}");
    assert_eq!(lab.main_line("f.txt", 6), "six");
}

// land --no-wait 已经排上了，回答没人读（输出管道已经关了）：照样启动处理程序把它落下去。
#[test]
fn landing_without_waiting_goes_on_when_nobody_reads_the_answer() {
    let lab = Lab::new("closed-stdout");
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "two");
    let mut child = std::process::Command::new(common::AIGIT)
        .current_dir(&w)
        .env("PATH", common::test_path([lab.root.join("bin")]))
        .env("HOME", &lab.root)
        .env("GIT_CONFIG_GLOBAL", lab.root.join("gitconfig"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args(["--json", "land", "--no-wait"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    drop(child.stdout.take());
    let out = child.wait_with_output().unwrap();
    let said = String::from_utf8_lossy(&out.stderr);
    assert_ne!(out.status.code(), Some(101), "{said}");
    lab.wait_until("the landing", || lab.main_line("f.txt", 2) == "two");
}

// 同一个改动的几个落地请求，新的一版落了之后，旧的一版不再落：第 1 号在问 hook 时
// 又请求落第二版（排成第 2 号），第 1 号被答还要等，再请求第三版时原位换进第 1 号。
// 第 1 号落了第三版，第 2 号的第二版比它旧，被顶替（canceled，原因 replaced），
// 不会拿旧的一版去并已经有新版的主干。
#[test]
fn an_older_version_is_not_landed_after_a_newer_one() {
    let lab = Lab::new("older-after-newer");
    let repo = lab.repo();
    let (w, change, first) = queued(&lab, "w1", 2, "one");
    let v1 = first["version"].as_str().unwrap().to_string();
    // Read without starting a runner: this test drives the queue itself.
    let entry = |id: i64| {
        lab.request(serde_json::json!({"op": "entry", "entry": id}))
            .json
    };
    let id = first["entry"].as_i64().unwrap();
    let gate = lab.root.join("gate-v1");
    std::fs::create_dir_all(&gate).unwrap();
    lab.hook(&format!(
        r#"input=$(cat)
case "$input" in
  *{v1}*) while [ ! -f "{gate}/go" ]; do sleep 0.05; done
          echo '{{"decision":"pending","reason":"等"}}'; exit 0 ;;
esac
exit 0"#,
        gate = gate.display()
    ));
    let second = std::thread::scope(|s| {
        let running = s.spawn(|| {
            lab.run(
                &repo,
                &["queue", "run"],
                &[("AIGIT_NO_RUNNER", "1"), ("AIGIT_TEST_ONE_STEP", "1")],
                None,
            )
        });
        lab.wait_until("the first version to be asked about", || {
            entry(id)["state"] == "asking" || running.is_finished()
        });
        lab.set_line(&w, "f.txt", 2, "two");
        let second = lab.quiet(&w, &["land", "--no-wait"])["entry"].clone();
        std::fs::write(gate.join("go"), "").unwrap();
        let r = running.join().unwrap();
        assert_eq!(r.code, 0, "{} {}", r.out, r.err);
        second
    });
    assert_ne!(
        second["entry"], first["entry"],
        "behind the one being asked"
    );
    assert_eq!(entry(id)["state"], "waiting");

    lab.set_line(&w, "f.txt", 2, "three");
    let third = lab.quiet(&w, &["land", "--no-wait"])["entry"].clone();
    assert_eq!(
        third["entry"], first["entry"],
        "put in place of the waiting one"
    );
    lab.ok(&repo, &["queue", "run"]);

    assert_eq!(lab.main_line("f.txt", 2), "three");
    let done = entry(id);
    assert_eq!(done["state"], "landed", "{done}");
    let older = entry(second["entry"].as_i64().unwrap());
    assert_eq!(older["state"], "canceled", "{older}");
    assert_eq!(older["reason"], "replaced", "{older}");
    assert_eq!(lab.count("landed", Some(&change)), 1);
    assert_eq!(lab.count("rejected", Some(&change)), 0);
}
