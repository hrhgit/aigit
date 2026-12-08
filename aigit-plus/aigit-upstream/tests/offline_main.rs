//! `docs/plus/upstream.md` 的“要测的情况”5、6：断网时本机照常、联网后送上去落地；
//! 本机 `main` 分支上用 git 做的提交送到服务器并进主干，本机主干从不往回走。

mod common;
use common::{MAIN, Mach, World};

// 5. 断网时本机照常记版本、发现本机内的冲突，落地停着；联网后送上去落地。
#[test]
fn offline_works_locally_and_lands_after_reconnect() {
    let w = World::new("offline");
    let a = w.machine("alpha");
    let url = w.server.to_string_lossy().into_owned();
    let gone = w.root.join("nowhere.git").to_string_lossy().into_owned();
    w.git(&a.repo, &["remote", "set-url", "origin", &gone]);
    w.git(&a.repo, &["config", "aigit-upstream.alarmAfter", "0"]);

    let wt2 = w.root.join("alpha-w2");
    w.ok(&a.repo, &["connect", wt2.to_str().unwrap()]);
    let a2 = Mach {
        name: "alpha2".into(),
        repo: a.repo.clone(),
        wt: wt2,
    };
    w.edit(&a, "f0.txt", 2, "one");
    w.edit(&a2, "f0.txt", 2, "two");
    let s = w.ok(&a.wt, &["status"]);
    assert_eq!(
        s["status"]["conflicts"].as_array().map(Vec::len),
        Some(1),
        "本机内照样发现冲突：{s}"
    );

    w.edit(&a, "f1.txt", 2, "one");
    w.ok(&a.wt, &["land", "--no-wait"]);
    w.local_queue_run(&a);
    let r = w.aigit(&a.repo, &["upstream", "--json"]);
    assert_ne!(r.code, 0, "连不上要报错：{}", r.out);
    assert_eq!(r.json["error"], "offline", "{}", r.out);
    assert_eq!(w.local_entries(&a)[0]["state"], "waiting", "断网时不落地");
    let st = w.aigit(&a.repo, &["upstream", "status", "--json"]).json;
    assert_eq!(st["alarms"][0]["kind"], "offline", "{st}");
    assert_eq!(st["requests"][0]["state"], "new", "{st}");

    w.git(&a.repo, &["remote", "set-url", "origin", &url]);
    w.sync(&a);
    w.server_queue_run();
    w.sync(&a);
    assert_eq!(w.local_entries(&a)[0]["state"], "landed");
    assert_eq!(w.main_of(&a.repo), w.main_of(&w.server));
    let st = w.aigit(&a.repo, &["upstream", "status", "--json"]).json;
    assert_eq!(st["alarms"], serde_json::json!([]), "{st}");
}

/// 在机器的仓库（检出 main）里用 git 提交一个文件。
fn commit_on_main(w: &World, m: &Mach, file: &str, text: &str) -> String {
    std::fs::write(m.repo.join(file), text).unwrap();
    w.git(&m.repo, &["add", file]);
    w.git(
        &m.repo,
        &[
            "commit",
            "-q",
            "-m",
            &format!("{} 在 main 上提交 {file}", m.name),
        ],
    );
    w.git(&m.repo, &["rev-parse", "HEAD"])
}

fn is_ancestor(w: &World, dir: &std::path::Path, a: &str, b: &str) -> bool {
    let out = w
        .cmd(std::path::Path::new("git"), dir)
        .args(["merge-base", "--is-ancestor", a, b])
        .status()
        .unwrap();
    out.success()
}

// 6. 本机 main 分支上用 git 做的提交：送到服务器并进主干，拉回来后两边主干一致，
// 本机主干从不往回走。服务器主干这期间也动了时，并成一个合并提交。
#[test]
fn commits_on_main_go_up_and_main_only_moves_forward() {
    let w = World::new("main-commit");
    let a = w.machine("alpha");
    let b = w.machine("beta");
    let c1 = commit_on_main(&w, &a, "new1.txt", "1\n");
    w.ok(&a.repo, &["status"]);
    assert_eq!(w.main_of(&a.repo), c1, "本机主干先收下");
    w.sync(&a);
    assert_eq!(w.main_of(&w.server), c1, "服务器主干直接前进");
    w.sync(&b);
    assert_eq!(w.main_of(&b.repo), c1);

    // 服务器上 beta 落了一次，alpha 同时又在 main 上提交。
    w.edit(&b, "f1.txt", 1, "b");
    w.ok(&b.wt, &["land", "--no-wait"]);
    w.local_queue_run(&b);
    w.sync(&b);
    w.server_queue_run();
    let c2 = commit_on_main(&w, &a, "new2.txt", "2\n");
    w.ok(&a.repo, &["status"]);
    let before = w.main_of(&a.repo);
    assert_eq!(before, c2);
    w.sync(&a);
    let server = w.main_of(&w.server);
    assert!(is_ancestor(&w, &w.server, &c2, &server), "并进了服务器主干");
    let after = w.main_of(&a.repo);
    assert_eq!(after, server, "本机跟上服务器");
    assert!(
        is_ancestor(&w, &a.repo, &before, &after),
        "本机主干没往回走"
    );
    w.sync(&b);
    assert_eq!(w.main_of(&b.repo), server);
    assert_eq!(
        w.local_entries(&b)[0]["state"],
        "landed",
        "beta 的落地还认得"
    );
    // 第一父提交线上还是 beta 的落地。
    let first = w.git(&w.server, &["log", "--first-parent", "--format=%s", MAIN]);
    assert!(first.lines().any(|l| l.contains("beta")), "{first}");
}
