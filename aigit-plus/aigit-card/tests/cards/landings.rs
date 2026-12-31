use super::Lab;
use aigit_plugin_kit::now;
use aigit_test_kit::wait_for;
use serde_json::json;

#[test]
fn pending_result_rechecks_new_edits_before_reporting_clean_or_closing() {
    let lab = Lab::new();
    let id = lab.card("codex/a", &["new", "--goal", "先交接口"])["card"]["id"].clone();
    lab.repo.write(&lab.a, "file", "recorded");
    let call = |args: &[&str]| {
        let out = lab
            .repo
            .aigit_raw(&lab.a, args, &[("AIGIT_AGENT", "codex/a")], None);
        assert_eq!(out.code, 0, "{out:?}");
        out.json
    };
    call(&["publish"]);
    let wrote = lab.card("codex/a", &["done", "--result", "已写好"]);
    assert_eq!(wrote["card"]["manual_record_clean"], true, "{wrote}");
    lab.repo.write(&lab.a, "file", "another edit");
    let list = call(&["card", "ls"]);
    assert_eq!(list["cards"][0]["manual_record_clean"], false, "{list}");
    lab.repo.write(&lab.a, "file", "recorded");
    assert_eq!(lab.show(&id)["manual_record_clean"], true);
    call(&["land", "-m", "recorded"]);
    lab.repo.write(&lab.a, "file", "after landing");
    let shown = lab.show(&id);
    assert_eq!(shown["state"], "active", "{shown}");
    assert_eq!(shown["manual_record_clean"], false);
    lab.repo.write(&lab.a, "file", "recorded");
    assert_eq!(lab.show(&id)["reason"], "done");
}

#[test]
fn done_waits_for_work_that_has_not_been_recorded() {
    let lab = Lab::new();
    let prev = lab.card("codex/a", &["new", "--goal", "先交付接口"]);
    let id = prev["card"]["id"].as_str().unwrap();
    lab.repo.write(&lab.a, "src/a.rs", "a");
    let done = lab.card("codex/a", &["done", "--result", "接口写完"]);
    assert_eq!(done["card"]["state"], "active", "{done}");
    let next = lab.card("codex/b", &["new", "--goal", "用接口", "--after", id]);
    assert_eq!(next["card"]["state"], "waiting", "{next}");
    lab.change(false);
    assert_eq!(lab.show(&next["card"]["id"])["state"], "waiting");
    lab.change(true);
    assert_eq!(lab.repo.on_main("src/a.rs"), "a");
    assert_eq!(lab.show(&prev["card"]["id"])["reason"], "done");
    assert_eq!(lab.show(&next["card"]["id"])["state"], "active");
}

#[test]
fn a_peers_newer_version_does_not_hide_the_cards_unlanded_work() {
    let lab = Lab::new();
    let prev = lab.card("codex/a", &["new", "--goal", "交付接口"]);
    let id = prev["card"]["id"].as_str().unwrap();
    lab.change(false);
    lab.repo.write(&lab.a, "peer.txt", "wip");
    let peer = lab
        .repo
        .aigit_raw(&lab.a, &["publish"], &[("AIGIT_AGENT", "codex/peer")], None);
    assert_eq!(peer.code, 0, "{peer:?}");
    let result = lab.card("codex/a", &["done", "--result", "接口写完"]);
    assert_eq!(result["card"]["state"], "active", "{result}");
    let next = lab.card("codex/b", &["new", "--goal", "用接口", "--after", id]);
    assert_eq!(next["card"]["state"], "waiting", "{next}");
    let landed = lab.repo.aigit_raw(
        &lab.a,
        &["land", "-m", "shared"],
        &[("AIGIT_AGENT", "codex/peer")],
        None,
    );
    assert_eq!(landed.code, 0, "{landed:?}");
    assert_eq!(lab.repo.on_main("src/a.rs"), "a");
    assert_eq!(lab.show(&next["card"]["id"])["state"], "active");
}

#[test]
fn manual_card_waits_after_a_peer_drops_its_work_until_it_lands_again() {
    let lab = Lab::new();
    let in_same_dir = |agent: &str, args: &[&str]| {
        let out = lab
            .repo
            .aigit_raw(&lab.a, args, &[("AIGIT_AGENT", agent)], None);
        assert_eq!(out.code, 0, "{out:?}");
        out.json
    };
    let mine = lab.card("codex/a", &["new", "--goal", "交付我的文件"])["card"]["id"].clone();
    let peer =
        in_same_dir("codex/peer", &["card", "new", "--goal", "交付独立文件"])["card"]["id"].clone();
    let next = lab.card(
        "codex/b",
        &[
            "new",
            "--goal",
            "使用我的文件",
            "--after",
            mine.as_str().unwrap(),
        ],
    )["card"]["id"]
        .clone();

    lab.repo.write(&lab.a, "mine.txt", "my change");
    in_same_dir("codex/a", &["publish"]);
    let wrote = lab.card("codex/a", &["done", "--result", "我的文件写好了"]);
    assert_eq!(wrote["card"]["state"], "active", "{wrote}");

    std::fs::remove_file(lab.a.join("mine.txt")).unwrap();
    lab.repo.write(&lab.a, "peer.txt", "peer change");
    in_same_dir("codex/peer", &["land", "-m", "交付独立文件"]);
    assert_eq!(
        lab.repo
            .git(&lab.a, &["ls-tree", "--name-only", "refs/aigit/main"]),
        "peer.txt"
    );
    in_same_dir(
        "codex/peer",
        &["card", "done", "--result", "独立文件已经交付"],
    );
    assert_eq!(lab.show(&peer)["reason"], "done");
    let waiting = lab.show(&mine);
    assert_eq!(waiting["state"], "active", "{waiting}");
    assert_eq!(waiting["result"], "我的文件写好了");
    assert!(waiting["delivery"].is_null());
    assert_eq!(lab.show(&next)["state"], "waiting");

    // 本卡后来落地的无关文件也不能证明丢掉的内容已交付。
    lab.repo.write(&lab.a, "extra.txt", "another change");
    in_same_dir("codex/a", &["land", "-m", "另一个改动"]);
    assert_eq!(lab.show(&mine)["state"], "active");
    assert_eq!(lab.show(&next)["state"], "waiting");

    lab.repo.write(&lab.a, "mine.txt", "my change");
    in_same_dir("codex/a", &["publish"]);
    assert_eq!(lab.show(&mine)["state"], "active");
    assert_eq!(lab.show(&next)["state"], "waiting");
    in_same_dir("codex/a", &["land", "-m", "补交我的文件"]);
    assert_eq!(lab.repo.on_main("mine.txt"), "my change");
    let delivered = lab.show(&mine);
    assert_eq!(delivered["reason"], "done", "{delivered}");
    assert_eq!(delivered["result"], "我的文件写好了");
    assert!(
        delivered["delivery"]
            .as_array()
            .unwrap()
            .iter()
            .any(|landing| { landing["commit"] == lab.repo.main_commit() }),
        "{delivered}"
    );
    assert_eq!(lab.show(&next)["state"], "active");
}

#[test]
fn partial_revert_blocks_until_the_same_version_lands_again() {
    let lab = Lab::new();
    let prev = lab.card("codex/a", &["new", "--goal", "交付两项"]);
    let id = prev["card"]["id"].as_str().unwrap();
    let land = |file, content| {
        lab.repo.write(&lab.a, file, content);
        let out = lab.repo.aigit_raw(
            &lab.a,
            &["land", "-m", file],
            &[("AIGIT_AGENT", "codex/a")],
            None,
        );
        assert_eq!(out.code, 0, "{out:?}");
        lab.repo.main_commit()
    };
    let first = land("one", "1");
    let second = land("two", "2");
    lab.card("codex/a", &["done", "--result", "两项都已交付"]);
    lab.repo.aigit(&lab.a, &["revert", &first]);
    assert_eq!(
        lab.show(&prev["card"]["id"])["live_landings"],
        json!([second])
    );
    assert_eq!(lab.repo.on_main("two"), "2");
    assert_eq!(
        lab.repo.git(&lab.a, &["ls-tree", "refs/aigit/main", "one"]),
        ""
    );
    let next = lab.card("codex/b", &["new", "--goal", "用两项交付", "--after", id]);
    assert_eq!(next["card"]["reason"], "blocked", "{next}");
    assert!(
        next["card"]["result"].as_str().unwrap().contains("撤回"),
        "{next}"
    );

    let message = lab.repo.git(&lab.a, &["show", "-s", "--format=%B", &first]);
    let req = |input: serde_json::Value| {
        let out = lab.repo.aigit_raw(
            &lab.a,
            &["request"],
            &[],
            Some(input.to_string().as_bytes()),
        );
        assert_eq!(out.code, 0, "{out:?}");
        out.json
    };
    let main = lab.repo.main_commit();
    let tree = lab
        .repo
        .git(&lab.a, &["rev-parse", &format!("{second}^{{tree}}")]);
    let again = lab
        .repo
        .git(&lab.a, &["commit-tree", &tree, "-p", &main, "-m", &message]);
    assert_eq!(
        req(json!({"protocol":2,"op":"advance","commit":again,"shared":true}))["advanced"],
        true
    );
    assert_eq!(lab.repo.on_main("one"), "1");
    assert_eq!(lab.repo.on_main("two"), "2");
    let next = lab.card(
        "codex/b",
        &["continue", next["card"]["id"].as_str().unwrap()],
    );
    assert_eq!(next["card"]["state"], "active", "{next}");
}

#[test]
fn unattributed_landing_goes_only_to_sole_open_card() {
    let lab = Lab::new();
    lab.agent();
    // 同一目录先有一张已结束的无会话旧卡。
    let old = lab
        .repo
        .aigit(&lab.a, &["card", "new", "--goal", "旧无会话卡"]);
    assert!(old["card"]["agent"].is_null());
    let old_done = lab
        .repo
        .aigit(&lab.a, &["card", "done", "--result", "旧卡完成"]);
    let old_end = old_done["card"]["end"].as_i64().unwrap();
    wait_for("跨过旧卡结束秒", || now() > old_end);

    // 同目录开启具名会话卡后，通过普通命令落地（who.agent 为空），应归当前开着的具名卡。
    let current = lab.card("codex/a", &["new", "--goal", "当前具名卡"]);
    lab.repo.write(&lab.a, "plain.txt", "v1");
    let land = lab.repo.aigit(&lab.a, &["land", "-m", "plain"]);
    assert_eq!(land["ok"], true, "{land}");
    let m1 = lab.repo.main_commit();
    assert_eq!(lab.show(&old["card"]["id"])["landed"], json!([]));
    assert_eq!(lab.show(&current["card"]["id"])["landed"], json!([m1]));
    assert_eq!(
        lab.show(&current["card"]["id"])["actual"],
        json!(["plain.txt"])
    );
    let current_done = lab.card("codex/a", &["done", "--result", "当前完成"]);
    let cur_end = current_done["card"]["end"].as_i64().unwrap();
    assert_eq!(lab.show(&current["card"]["id"])["landed"], json!([m1]));
    assert_eq!(lab.show(&old["card"]["id"])["landed"], json!([]));

    // 没有开着的卡时，无会话落地不能算到任何已结束旧卡。
    wait_for("跨过当前卡结束秒", || now() > cur_end);
    lab.repo.write(&lab.a, "orphan.txt", "v2");
    lab.repo.aigit(&lab.a, &["land", "-m", "orphan"]);
    assert_eq!(lab.show(&old["card"]["id"])["landed"], json!([]));
    assert_eq!(lab.show(&current["card"]["id"])["landed"], json!([m1]));
    let orphan_second = now();
    wait_for("孤立版本已早于下张卡", || now() > orphan_second);

    // 同目录同时有两张开着的卡时，无会话落地分不清，不归任何卡。
    let c1 = lab.card("codex/a", &["new", "--goal", "并发甲"]);
    let c2 = lab.repo.aigit_raw(
        &lab.a,
        &["card", "new", "--goal", "并发乙"],
        &[("AIGIT_AGENT", "codex/b")],
        None,
    );
    assert_eq!(c2.code, 0, "{c2:?}");
    lab.repo.write(&lab.a, "ambiguous.txt", "v3");
    lab.repo.aigit(&lab.a, &["land", "-m", "ambiguous"]);
    assert_eq!(lab.show(&c1["card"]["id"])["landed"], json!([]));
    assert_eq!(lab.show(&c2.json["card"]["id"])["landed"], json!([]));
    lab.card("codex/a", &["done", "--result", "甲完"]);
    let d2 = lab.repo.aigit_raw(
        &lab.a,
        &["card", "done", "--result", "乙完"],
        &[("AIGIT_AGENT", "codex/b")],
        None,
    );
    let end2 = d2.json["card"]["end"].as_i64().unwrap();
    wait_for("跨过并发卡结束秒", || now() > end2);

    // 写完结果后同一轮才落地的无会话版本仍归原卡；该轮结束后的无会话版本不归旧卡。
    lab.hook_for("UserPromptSubmit", "turn-s");
    let same = lab.repo.aigit_raw(
        &lab.a,
        &["card", "new", "--goal", "同轮落地"],
        &[("AIGIT_AGENT", "codex/turn-s")],
        None,
    );
    let same_done = lab.repo.aigit_raw(
        &lab.a,
        &["card", "done", "--result", "先写结果"],
        &[("AIGIT_AGENT", "codex/turn-s")],
        None,
    );
    let same_end = same_done.json["card"]["end"].as_i64().unwrap();
    wait_for("写完结果后的下一秒", || now() > same_end);
    lab.repo.write(&lab.a, "same-turn.txt", "v4");
    lab.repo.aigit(&lab.a, &["land", "-m", "same-turn"]);
    let m4 = lab.repo.main_commit();
    assert_eq!(lab.show(&same.json["card"]["id"])["landed"], json!([m4]));
    lab.hook_for("Stop", "turn-s");
    let stopped = now();
    wait_for("该轮结束后的下一秒", || now() > stopped);
    lab.repo.write(&lab.a, "after-turn.txt", "v5");
    lab.repo.aigit(&lab.a, &["land", "-m", "after-turn"]);
    assert_eq!(lab.show(&same.json["card"]["id"])["landed"], json!([m4]));
}

#[test]
fn manual_card_finishes_by_own_versions_even_with_peer_work_or_removed_dir() {
    let lab = Lab::new();
    // 场景一：同一目录两个会话，本会话改动已落地，另一会话只 publish 未落地，不影响本卡收场。
    let a = lab.card("codex/a", &["new", "--goal", "我的卡"]);
    let aid = a["card"]["id"].as_str().unwrap();
    let after_a = lab.card("codex/b", &["new", "--goal", "等甲", "--after", aid]);
    lab.repo.write(&lab.a, "mine.txt", "ok");
    let land = lab.repo.aigit_raw(
        &lab.a,
        &["land", "-m", "mine"],
        &[("AIGIT_AGENT", "codex/a")],
        None,
    );
    assert_eq!(land.code, 0, "{land:?}");
    lab.repo.write(&lab.a, "peer.txt", "wip");
    let pub_b = lab
        .repo
        .aigit_raw(&lab.a, &["publish"], &[("AIGIT_AGENT", "codex/peer")], None);
    assert_eq!(pub_b.code, 0, "{pub_b:?}");
    let done = lab.card("codex/a", &["done", "--result", "改好了"]);
    assert_eq!(done["card"]["state"], "closed", "{done}");
    assert_eq!(done["card"]["reason"], "done");
    assert_eq!(lab.show(&after_a["card"]["id"])["state"], "active");

    // 场景二：改动落地后删除工作目录，仍能正常结束且不报 git 错误。
    let wt = lab.repo.connect("gone");
    let c = lab.repo.aigit_raw(
        &wt,
        &["card", "new", "--goal", "目录会删"],
        &[("AIGIT_AGENT", "codex/gone")],
        None,
    );
    let cid = c.json["card"]["id"].as_str().unwrap();
    let after_c = lab.card("codex/b", &["new", "--goal", "等目录卡", "--after", cid]);
    lab.repo.write(&wt, "gone.txt", "v1");
    let p = lab
        .repo
        .aigit_raw(&wt, &["publish"], &[("AIGIT_AGENT", "codex/gone")], None);
    assert_eq!(p.code, 0, "{p:?}");
    let wrote = lab.repo.aigit_raw(
        &wt,
        &["card", "done", "--result", "写完结果"],
        &[("AIGIT_AGENT", "codex/gone")],
        None,
    );
    assert_eq!(wrote.json["card"]["state"], "active", "{wrote:?}");
    let landed = lab.repo.aigit_raw(
        &wt,
        &["land", "-m", "gone"],
        &[("AIGIT_AGENT", "codex/gone")],
        None,
    );
    assert_eq!(landed.code, 0, "{landed:?}");
    let main_commit = lab.repo.main_commit();
    lab.repo.git(
        &lab.repo.repo,
        &["worktree", "remove", "--force", wt.to_str().unwrap()],
    );
    for _ in 0..2 {
        let shown = lab.repo.aigit(&lab.b, &["card", "show", cid]);
        assert_eq!(shown["errors"], json!([]), "{shown}");
        assert_eq!(shown["card"]["state"], "closed", "{shown}");
        assert_eq!(shown["card"]["reason"], "done");
        assert_eq!(shown["card"]["landed"], json!([main_commit]));
    }
    assert_eq!(lab.show(&after_c["card"]["id"])["state"], "active");
}

#[test]
fn prerequisite_must_be_live_on_trunk_and_reports_revert_or_park() {
    let lab = Lab::new();
    let card_a = |agent: &str, args: &[&str]| {
        let mut command = vec!["card"];
        command.extend(args);
        let out = lab
            .repo
            .aigit_raw(&lab.a, &command, &[("AIGIT_AGENT", agent)], None);
        assert_eq!(out.code, 0, "{out:?}");
        out.json
    };
    // 没有改动的卡做完直接放行。
    let empty = card_a("codex/empty", &["new", "--goal", "无改动前置"]);
    let empty_id = empty["card"]["id"].as_str().unwrap();
    card_a("codex/empty", &["done", "--result", "无需改代码"]);
    assert_eq!(lab.show(&empty["card"]["id"])["delivery"], json!([]));
    let after_empty = lab.card(
        "codex/b",
        &["new", "--goal", "无改动后续", "--after", empty_id],
    );
    assert_eq!(after_empty["card"]["state"], "active", "{after_empty}");
    lab.card("codex/b", &["done", "--result", "完成"]);

    // 前置卡落地后被撤回：后续卡暂停为 blocked 并写明原因。
    let p1 = card_a("codex/p1", &["new", "--goal", "会被撤回"]);
    let p1_id = p1["card"]["id"].as_str().unwrap();
    lab.repo.write(&lab.a, "rev.txt", "bad");
    let l1 = lab.repo.aigit_raw(
        &lab.a,
        &["land", "-m", "rev"],
        &[("AIGIT_AGENT", "codex/p1")],
        None,
    );
    assert_eq!(l1.code, 0, "{l1:?}");
    let m1 = lab.repo.main_commit();
    card_a("codex/p1", &["done", "--result", "已落地"]);
    let rev = lab.repo.aigit(&lab.a, &["revert", &m1]);
    assert_eq!(rev["ok"], true, "{rev}");
    let d1 = lab.card("codex/b", &["new", "--goal", "等撤回卡", "--after", p1_id]);
    assert_eq!(d1["card"]["state"], "paused", "{d1}");
    assert_eq!(d1["card"]["reason"], "blocked");
    let why1 = d1["card"]["result"].as_str().unwrap();
    assert!(why1.contains(p1_id) && why1.contains("撤回"), "{d1}");

    // 仍有另一笔生效时，停放也会挡住后续卡。放回后可继续。
    let p2 = card_a("codex/p2", &["new", "--goal", "会被停放"]);
    let p2_id = p2["card"]["id"].as_str().unwrap();
    lab.repo.write(&lab.a, "still-live.txt", "ok");
    let live = lab.repo.aigit_raw(
        &lab.a,
        &["land", "-m", "still live"],
        &[("AIGIT_AGENT", "codex/p2")],
        None,
    );
    assert_eq!(live.code, 0, "{live:?}");
    let still_live = lab.repo.main_commit();
    lab.repo.write(&lab.a, "parked.txt", "v1");
    let l2 = lab.repo.aigit_raw(
        &lab.a,
        &["land", "-m", "parked"],
        &[("AIGIT_AGENT", "codex/p2")],
        None,
    );
    assert_eq!(l2.code, 0, "{l2:?}");
    let m2 = lab.repo.main_commit();
    card_a("codex/p2", &["done", "--result", "已落地"]);

    let parent_tree = lab
        .repo
        .git(&lab.repo.repo, &["rev-parse", &format!("{m2}^^{{tree}}")]);
    let park_msg = format!("停下失败落地\n\nAigit-Park: 111111111111\nAigit-Parked: {m2}\n");
    let park_commit = lab.repo.git(
        &lab.repo.repo,
        &["commit-tree", &parent_tree, "-p", &m2, "-m", &park_msg],
    );
    let adv_park = lab.repo.aigit_raw(
        &lab.repo.repo,
        &["request"],
        &[],
        Some(
            json!({"protocol":2,"op":"advance","commit":park_commit})
                .to_string()
                .as_bytes(),
        ),
    );
    assert_eq!(adv_park.code, 0, "{adv_park:?}");
    let shown = lab.show(&p2["card"]["id"]);
    assert_eq!(shown["landed"].as_array().unwrap().len(), 2);
    assert_eq!(shown["live_landings"], json!([still_live]));
    assert_eq!(lab.repo.on_main("still-live.txt"), "ok");

    let d2 = lab.card("codex/b", &["new", "--goal", "等停放卡", "--after", p2_id]);
    assert_eq!(d2["card"]["state"], "paused", "{d2}");
    assert_eq!(d2["card"]["reason"], "blocked");
    let why2 = d2["card"]["result"].as_str().unwrap();
    assert!(why2.contains(p2_id) && why2.contains("停放"), "{d2}");

    // 放回后 live_landings 恢复，continue 后可正常开工。
    let restored_tree = lab
        .repo
        .git(&lab.repo.repo, &["rev-parse", &format!("{m2}^{{tree}}")]);
    let unpark_msg = "放回已修好的落地\n\nAigit-Unpark: 111111111111\n";
    let unpark_commit = lab.repo.git(
        &lab.repo.repo,
        &[
            "commit-tree",
            &restored_tree,
            "-p",
            &park_commit,
            "-m",
            unpark_msg,
        ],
    );
    let adv_unpark = lab.repo.aigit_raw(
        &lab.repo.repo,
        &["request"],
        &[],
        Some(
            json!({"protocol":2,"op":"advance","commit":unpark_commit})
                .to_string()
                .as_bytes(),
        ),
    );
    assert_eq!(adv_unpark.code, 0, "{adv_unpark:?}");
    assert_eq!(
        lab.show(&p2["card"]["id"])["live_landings"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    let resumed = lab.card("codex/b", &["continue", d2["card"]["id"].as_str().unwrap()]);
    assert_eq!(resumed["card"]["state"], "active", "{resumed}");
}
