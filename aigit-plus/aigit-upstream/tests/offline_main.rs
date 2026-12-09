//! `docs/plus/upstream/README.md` 的“要测的情况”5、6：断网时本机照常、联网后送上去落地；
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
    assert_eq!(st["requests"][0]["state"], "waiting", "{st}");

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

// 回归测试：本机 main 分支和服务器主干冲突后，按提示本地 `git merge` 解决再推上去，
// 服务器不能把主干直接快进到本机的合并提交（否则第一父提交线会切到本机分支、丢掉服务器历史）。
#[test]
fn conflict_merge_on_local_main_preserves_server_first_parent_history() {
    let w = World::new("main-conflict-first-parent");
    let a = w.machine("alpha");
    let b = w.machine("beta");

    // beta 先在服务器落一次改 f0.txt 第 1 行。
    w.edit(&b, "f0.txt", 1, "from-beta");
    w.ok(&b.wt, &["land", "--no-wait"]);
    w.local_queue_run(&b);
    w.sync(&b);
    w.server_queue_run();
    let server_before = w.main_of(&w.server);

    // alpha 在落后的本机 main 分支上改同一行，造成冲突。
    let content = std::fs::read_to_string(a.repo.join("f0.txt")).unwrap();
    let mut lines: Vec<String> = content.lines().map(String::from).collect();
    lines[0] = "from-alpha".into();
    let c_alpha = commit_on_main(&w, &a, "f0.txt", &(lines.join("\n") + "\n"));
    w.ok(&a.repo, &["status"]);
    assert_eq!(w.main_of(&a.repo), c_alpha);

    // 第一次同步：冲突，记 main_conflict 警报，服务器主干不动。
    w.sync(&a);
    assert_eq!(w.main_of(&w.server), server_before);
    let st = w.aigit(&a.repo, &["upstream", "status", "--json"]).json;
    let conflict_alarm = st["alarms"]
        .as_array()
        .and_then(|l| l.iter().find(|x| x["kind"] == "main_conflict"))
        .unwrap_or_else(|| panic!("应记 main_conflict 警报：{st}"));
    assert!(
        conflict_alarm["text"]
            .as_str()
            .is_some_and(|t| t.contains("解决后提交，下次同步会接过去")),
        "main_conflict 应提示解决后提交、下次同步会接过去：{conflict_alarm}"
    );

    // alpha 按提示在 main 上 git merge 服务器主干，解决冲突并提交（^1 是 c_alpha，^2 是 server_before）。
    let merge = w
        .cmd(std::path::Path::new("git"), &a.repo)
        .args(["merge", "--no-edit", "refs/aigit/upstream/main"])
        .output()
        .unwrap();
    assert!(!merge.status.success(), "应当产生合并冲突");
    lines[0] = "resolved-both".into();
    std::fs::write(a.repo.join("f0.txt"), lines.join("\n") + "\n").unwrap();
    w.git(&a.repo, &["add", "f0.txt"]);
    w.git(&a.repo, &["commit", "-q", "-m", "merge server main"]);
    let local_merge = w.git(&a.repo, &["rev-parse", "HEAD"]);
    assert_eq!(w.git(&a.repo, &["rev-parse", "HEAD^1"]), c_alpha);
    assert_eq!(w.git(&a.repo, &["rev-parse", "HEAD^2"]), server_before);
    // 同步前内核的 take_in 不认识服务器主干落地，本机主干暂留在 c_alpha，mirror 记 landing_outside；
    // 同步时由 upstream 担保 refs/aigit/upstream/main 接过去。
    let pre_sync = w.ok(&a.repo, &["status"]);
    assert_eq!(w.main_of(&a.repo), c_alpha);
    assert_eq!(pre_sync["mirror"]["state"], "apart", "{pre_sync}");
    assert_eq!(
        pre_sync["mirror"]["reason"], "landing_outside",
        "{pre_sync}"
    );
    assert_eq!(pre_sync["mirror"]["at"], local_merge.as_str(), "{pre_sync}");

    // 再同步：upstream 担保 refs/aigit/upstream/main 让本机主干前进到 local_merge，
    // 再送上服务器，服务器以 server_before 为 ^1、local_merge 为 ^2 建合并提交，保住第一父提交线。
    w.sync(&a);
    let server_after = w.main_of(&w.server);
    assert_ne!(
        server_after, local_merge,
        "不能直接快进到 ^1 不是服务器主干的合并提交"
    );
    assert_eq!(
        w.git(&w.server, &["rev-parse", &format!("{MAIN}^1")]),
        server_before
    );
    assert_eq!(
        w.git(&w.server, &["rev-parse", &format!("{MAIN}^2")]),
        local_merge
    );
    let first = w.git(&w.server, &["log", "--first-parent", "--format=%s", MAIN]);
    assert!(
        first.lines().any(|l| l.contains("beta")),
        "第一父提交线上必须保留 beta 的落地：{first}"
    );
    assert_eq!(w.main_of(&a.repo), server_after, "本机快进跟上服务器主干");
    let post_sync = w.ok(&a.repo, &["status"]);
    assert_eq!(post_sync["mirror"]["state"], "level", "{post_sync}");
    let st = w.aigit(&a.repo, &["upstream", "status", "--json"]).json;
    assert_eq!(
        st["alarms"],
        serde_json::json!([]),
        "冲突警报应已清除：{st}"
    );

    w.sync(&b);
    assert_eq!(w.main_of(&b.repo), server_after);
    assert_eq!(w.local_entries(&b)[0]["state"], "landed");
}

// 回归测试：本机 main 分支上既有服务器主干的真落地（冲突合并带入），又有一条手写假说明行时，
// upstream 用 `landings_from` 担保服务器主干也不会放行手写的那条：内核报 landing_outside，
// upstream 原样放进 main_conflict 警报，两边主干都不动。
#[test]
fn conflict_merge_with_forged_trailer_is_refused_despite_vouching() {
    let w = World::new("main-conflict-and-forged");
    let a = w.machine("alpha");
    let b = w.machine("beta");

    w.edit(&b, "f0.txt", 1, "from-beta");
    w.ok(&b.wt, &["land", "--no-wait"]);
    w.local_queue_run(&b);
    w.sync(&b);
    w.server_queue_run();
    let server_before = w.main_of(&w.server);

    let content = std::fs::read_to_string(a.repo.join("f0.txt")).unwrap();
    let mut lines: Vec<String> = content.lines().map(String::from).collect();
    lines[0] = "from-alpha".into();
    let c_alpha = commit_on_main(&w, &a, "f0.txt", &(lines.join("\n") + "\n"));
    w.ok(&a.repo, &["status"]);
    assert_eq!(w.main_of(&a.repo), c_alpha);

    w.sync(&a);
    assert_eq!(w.main_of(&w.server), server_before);

    // 合并服务器主干解决冲突（带入服务器真落地 server_before）。
    let merge = w
        .cmd(std::path::Path::new("git"), &a.repo)
        .args(["merge", "--no-edit", "refs/aigit/upstream/main"])
        .output()
        .unwrap();
    assert!(!merge.status.success(), "应当产生合并冲突");
    lines[0] = "resolved-both".into();
    std::fs::write(a.repo.join("f0.txt"), lines.join("\n") + "\n").unwrap();
    w.git(&a.repo, &["add", "f0.txt"]);
    w.git(&a.repo, &["commit", "-q", "-m", "merge server main"]);

    // 再在同一分支上追加一条手写假落地说明行的提交。
    std::fs::write(a.repo.join("forged.txt"), "fake\n").unwrap();
    w.git(&a.repo, &["add", "forged.txt"]);
    let forged_msg = "forged landing\n\nAigit-Change: 0123456789abcdef0123456789abcdef\nAigit-Version: 0123456789abcdef0123456789abcdef01234567";
    w.git(&a.repo, &["commit", "-q", "-m", forged_msg]);
    let forged = w.git(&a.repo, &["rev-parse", "HEAD"]);

    w.sync(&a);
    assert_eq!(
        w.main_of(&a.repo),
        c_alpha,
        "带手写假说明行的分支不能推进本机主干"
    );
    assert_eq!(
        w.main_of(&w.server),
        server_before,
        "带手写假说明行的分支不能送上服务器"
    );
    let st = w.aigit(&a.repo, &["upstream", "status", "--json"]).json;
    let alarm = st["alarms"]
        .as_array()
        .and_then(|l| l.iter().find(|x| x["kind"] == "main_conflict"))
        .unwrap_or_else(|| panic!("应把内核拒绝原样放进 main_conflict 警报：{st}"));
    let text = alarm["text"].as_str().unwrap_or("");
    assert!(
        text.contains("landing_outside") && text.contains(&forged[..12]),
        "警报应包含 landing_outside 和手写提交短号：{alarm}"
    );
    assert!(
        !text.contains(&server_before[..12]),
        "服务器真落地已被担保，不应被当成违规提交报出：{alarm}"
    );
}

// 回归测试：新机器在从未 publish 过任何改动前就能从内核拿到 machine_id，
// main_in 不会推到共享的 refs/aigit/upstream/in/unknown，且 status 立刻显示机器号。
#[test]
fn fresh_machine_knows_machine_id_before_any_publish() {
    let w = World::new("fresh-machine-id");
    let a = w.machine("alpha");
    // 从未发过版本，直接查 upstream status 即可拿到本机 machine_id。
    let st0 = w.aigit(&a.repo, &["upstream", "status", "--json"]).json;
    let id = st0["machine"]
        .as_str()
        .expect("新机器应直接拿到 machine_id")
        .to_string();
    assert_eq!(id.len(), 32, "machine_id 应为 32 位十六进制：{id}");

    // 未发任何改动直接在 main 分支提交并同步：推到专属 refs/aigit/upstream/in/<id>，绝不用 unknown。
    let c = commit_on_main(&w, &a, "fresh.txt", "hello\n");
    w.ok(&a.repo, &["status"]);
    w.sync(&a);
    assert_eq!(w.main_of(&w.server), c);
    let unknown_ref = w
        .cmd(std::path::Path::new("git"), &w.server)
        .args([
            "rev-parse",
            "--verify",
            "--quiet",
            "refs/aigit/upstream/in/unknown",
        ])
        .status()
        .unwrap();
    assert!(
        !unknown_ref.success(),
        "不能写到共享的 refs/aigit/upstream/in/unknown"
    );
    let own_ref = w.git(
        &w.server,
        &["rev-parse", &format!("refs/aigit/upstream/in/{id}")],
    );
    assert_eq!(own_ref, c);
}
