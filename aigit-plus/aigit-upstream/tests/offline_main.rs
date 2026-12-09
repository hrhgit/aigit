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

fn rewind_server_to(w: &World, to: &str) {
    w.git(&w.server, &["update-ref", "refs/heads/main", to]);
    w.git(&w.server, &["update-ref", MAIN, to]);
    let r = w.aigit_in(&w.server, &["request"], Some(r#"{"op":"main"}"#));
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
}

fn has_alarm(w: &World, repo: &std::path::Path, kind: &str) -> bool {
    let st = w.aigit(repo, &["upstream", "status", "--json"]).json;
    st["alarms"]
        .as_array()
        .is_some_and(|l| l.iter().any(|x| x["kind"] == kind))
}

#[test]
fn server_gc_after_rewind_allows_clean_push_and_still_blocks_rewound_ancestor() {
    let w = World::new("srv-gc-rewind");
    let a = w.machine("alpha");
    let b = w.machine("beta");
    let start = w.main_of(&w.server);
    w.sync(&a);
    w.sync(&b);

    // 1. alpha 推上 c0，再把 alpha 的 UPSTREAM_MAIN 退回 start（模拟从未见过 c0 落地），
    //    服务器退回到 start，beta 推上 c_pre 触发 sync_rewound 把 c0 记进 server.db:rewound_tips。
    let c0 = commit_on_main(&w, &a, "rewound.txt", "c0\n");
    w.ok(&a.repo, &["status"]);
    w.sync(&a);
    assert_eq!(w.main_of(&w.server), c0);
    w.git(
        &a.repo,
        &["update-ref", aigit_upstream::up::UPSTREAM_MAIN, &start],
    );
    let alpha_id = w.aigit(&a.repo, &["upstream", "status", "--json"]).json["machine"]
        .as_str()
        .unwrap()
        .to_string();

    rewind_server_to(&w, &start);
    let c_pre = commit_on_main(&w, &b, "pre_gc.txt", "pre\n");
    w.ok(&b.repo, &["status"]);
    w.sync(&b);
    assert_eq!(w.main_of(&w.server), c_pre);

    // 删掉指向 c0 的入站引用，让 reflog 过期并跑 git gc --prune=now 彻底清掉 c0 对象。
    let in_ref = format!("refs/aigit/upstream/in/{alpha_id}");
    w.git(&w.server, &["update-ref", "-d", &in_ref]);
    let exp = [
        "reflog",
        "expire",
        "--expire=now",
        "--expire-unreachable=now",
        "--all",
    ];
    w.git(&w.server, &exp);
    w.git(&w.server, &["gc", "--prune=now", "-q"]);
    let rev_spec = format!("{c0}^{{commit}}");
    let has_c0 = w
        .cmd(std::path::Path::new("git"), &w.server)
        .args(["rev-parse", "--verify", "--quiet", &rev_spec])
        .status()
        .unwrap();
    assert!(!has_c0.success(), "c0 应已被 git gc --prune=now 回收");

    // 2. 推一个不带退回提交的普通提交：服务器应正常收下，且不删 rewound_tips 里的 c0 记录。
    let c_ok = commit_on_main(&w, &b, "clean_after_gc.txt", "ok\n");
    w.ok(&b.repo, &["status"]);
    w.sync(&b);
    assert_eq!(w.main_of(&w.server), c_ok, "GC 后普通提交应正常并入");
    let srv_st = aigit_upstream::server_state::ServerState::open(&w.server.join("aigit")).unwrap();
    assert!(
        srv_st.rewound_tips().unwrap().contains(&c0),
        "跳过缺失对象时不得删除 rewound_tips 记录"
    );

    // 3. alpha 推一个带着已退回提交 c0 的提交：push 把 c0 对象带回服务器，main_in 按 rewound 拒收。
    let _c_bad = commit_on_main(&w, &a, "on_rewound.txt", "bad\n");
    w.ok(&a.repo, &["status"]);
    w.sync(&a);
    assert_eq!(
        w.main_of(&w.server),
        c_ok,
        "带着被退回提交的推送必须在对象恢复后继续按 rewound 拒收"
    );
    assert!(
        has_alarm(&w, &a.repo, "rewound"),
        "alpha 应收到 rewound 警报"
    );
}

#[test]
fn server_kernel_db_rebuild_resets_rewound_cursor_and_blocks_new_rewind() {
    let w = World::new("srv-db-rebuild-rewind");
    let a = w.machine("alpha");
    let b = w.machine("beta");
    w.sync(&a);
    w.sync(&b);

    // 先推进几次主干，把 server.db 里的 rewound_seq 抬高。
    for i in 1..=3 {
        w.edit(&b, "f0.txt", i, &format!("seed-{i}"));
        w.ok(&b.wt, &["land", "--no-wait"]);
        w.local_queue_run(&b);
        w.sync(&b);
        w.server_queue_run();
        w.sync(&b);
    }
    let c_base = commit_on_main(&w, &a, "base.txt", "base\n");
    w.ok(&a.repo, &["status"]);
    w.sync(&a);
    w.sync(&b);
    let base_main = w.main_of(&w.server);
    assert!(is_ancestor(&w, &w.server, &c_base, &base_main));
    let old_seq = aigit_upstream::server_state::ServerState::open(&w.server.join("aigit"))
        .unwrap()
        .seq("rewound_seq")
        .unwrap();
    assert!(old_seq >= 4, "rewound_seq 应已抬高：{old_seq}");

    // 删除服务器内核 state.db 并重建（保留 server.db 里的高位 rewound_seq）。
    for name in ["state.db", "state.db-wal", "state.db-shm"] {
        let _ = std::fs::remove_file(w.server.join("aigit").join(name));
    }
    w.ok(&w.server, &["init"]);

    // 在重建后的服务器上前进到 l_new 再退回 base_main，新内核事件尾号仍远小于 old_seq。
    let tmp_wt = w.root.join("srv-tmp-wt");
    let wt_str = tmp_wt.to_str().unwrap();
    w.git(
        &w.server,
        &["worktree", "add", "-q", "--detach", wt_str, &base_main],
    );
    std::fs::write(tmp_wt.join("post_rebuild.txt"), "new\n").unwrap();
    w.git(&tmp_wt, &["add", "post_rebuild.txt"]);
    w.git(&tmp_wt, &["commit", "-q", "-m", "post rebuild"]);
    let l_new = w.git(&tmp_wt, &["rev-parse", "HEAD"]);
    w.git(&w.server, &["worktree", "remove", "--force", wt_str]);
    rewind_server_to(&w, &l_new);
    rewind_server_to(&w, &base_main);
    let tail = w
        .aigit_in(&w.server, &["request"], Some(r#"{"op":"main"}"#))
        .json["last_event"]
        .as_i64()
        .unwrap();
    assert!(tail < old_seq, "tail={tail} 应小于 old_seq={old_seq}");

    // 让 alpha 本机主干带着被退掉的 l_new（UPSTREAM_MAIN 仍停在 base_main），同步送 main_in：必须拦住。
    w.git(&a.repo, &["fetch", "-q", "origin", &l_new]);
    w.git(&a.repo, &["reset", "-q", "--hard", &l_new]);
    w.git(&a.repo, &["update-ref", MAIN, &l_new]);
    w.sync(&a);
    assert_eq!(
        w.main_of(&w.server),
        base_main,
        "内核 state.db 重建后的新退回必须重置游标并照样拦住"
    );
    assert!(
        has_alarm(&w, &a.repo, "rewound"),
        "重建后被拒应记 rewound 警报"
    );
}

#[test]
fn server_main_in_returns_aigit_when_center_main_or_events_fail() {
    let w = World::new("srv-mainin-aigit");
    let a = w.machine("alpha");
    w.sync(&a);
    let c1 = commit_on_main(&w, &a, "m1.txt", "1\n");
    w.ok(&a.repo, &["status"]);
    let alpha_id = w.aigit(&a.repo, &["upstream", "status", "--json"]).json["machine"]
        .as_str()
        .unwrap()
        .to_string();
    let spec = format!("+{c1}:refs/aigit/upstream/in/{alpha_id}");
    w.git(&a.repo, &["push", "-q", "origin", &spec]);

    // 包装服务器 aigit：可分别让 op:"main" 或 op:"events" 失败。
    let fail_op_file = w.root.join("fail-op");
    let wrap = w.root.join("bin/aigit-fail-srv");
    common::write_exec(
        &wrap,
        &format!(
            "#!/bin/sh\n\
             if [ \"$1\" = \"request\" ] && [ \"$2\" = \"--stream\" ]; then\n\
               while IFS= read -r line; do\n\
                 fail_op=$(cat '{flag}' 2>/dev/null || true)\n\
                 if [ -n \"$fail_op\" ] && printf '%s' \"$line\" | grep -q \"\\\"op\\\":\\\"$fail_op\\\"\"; then\n\
                   printf '{{\"ok\":false,\"error\":\"busy\",\"message\":\"injected %s failure\",\"data\":null}}\\n' \"$fail_op\"\n\
                 else\n\
                   printf '%s\\n' \"$line\" | '{real}' request\n\
                 fi\n\
               done\n\
               exit 0\n\
             fi\n\
             exec '{real}' \"$@\"\n",
            flag = fail_op_file.display(),
            real = common::aigit_bin().display(),
        ),
    );

    let mut srv_run = aigit_upstream::run::Runner::new(&w.server);
    srv_run.envs = w.env.clone();
    srv_run.exe = Some(wrap.into_os_string());
    let srv = aigit_upstream::server::Server::open_with(&w.server, srv_run).unwrap();
    let mut sess = aigit_upstream::server::ConnSession::default();
    let hello =
        serde_json::json!({"op": "hello", "machine": alpha_id, "since": null, "site": "h:/a"});
    assert_eq!(srv.handle_in_session(&mut sess, &hello)["ok"], true);
    let main_in = serde_json::json!({"op": "main_in", "commit": c1, "machine": alpha_id});

    // 1. op:"main" 失败时回 aigit 码，不退回去 git rev-parse 自己读主干。
    std::fs::write(&fail_op_file, "main").unwrap();
    let ans_main = srv.handle_in_session(&mut sess, &main_in);
    assert_eq!(
        ans_main["error"], "aigit",
        "op:main 非 ok 时必须回 aigit：{ans_main}"
    );

    // 2. op:"events" 失败时回 aigit 码，不悄悄 break 并入主干。
    std::fs::write(&fail_op_file, "events").unwrap();
    let ans_events = srv.handle_in_session(&mut sess, &main_in);
    assert_eq!(
        ans_events["error"], "aigit",
        "op:events 失败时必须回 aigit：{ans_events}"
    );
}
