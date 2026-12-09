//! `aigit.landHere false` 与本机不落地（`docs/plus/upstream/gaps.md` 第 7 条）：
//! - `install` 设 `aigit.landHere false`，`uninstall` 拿掉；
//! - 设上后即使 `aigit.preLand` 被拿掉或排在别人前面，本机中心也绝不推进主干；
//! - 已经装过的旧机器（`preLand` 有 `upstream`、没设 `aigit.landHere`）下次同步时补设（断网也补）；
//! - 装到一半、卸到一半被杀后重跑照常收尾，中途绝不会偷跑本机落地。

mod common;
use common::World;
use serde_json::json;

#[test]
fn install_sets_land_here_false_and_uninstall_clears_it() {
    let w = World::new("land-here-install");
    let a = w.machine("alpha");

    // `World::machine` 跑过 `aigit upstream install`：应已设上 `aigit.landHere false`。
    let main_info = w
        .aigit_in(&a.repo, &["request"], Some(r#"{"op":"main"}"#))
        .json;
    assert_eq!(
        main_info["lands"], false,
        "install 后应不推进主干：{main_info}"
    );
    assert_eq!(
        w.git(&a.repo, &["config", "--local", "--get", "aigit.landHere"]),
        "false"
    );

    // 再次 install 是幂等的（changed == false）。
    let again = w.aigit(&a.repo, &["upstream", "install", "--json"]);
    assert_eq!(again.code, 0, "{} {}", again.out, again.err);
    assert_eq!(again.json["changed"], false, "{}", again.out);

    // uninstall 拿掉 `aigit.landHere`，本机恢复为可自己推进主干。
    let un = w.aigit(&a.repo, &["upstream", "uninstall", "--json"]);
    assert_eq!(un.code, 0, "{} {}", un.out, un.err);
    assert_eq!(un.json["installed"], false, "{}", un.out);
    assert_eq!(un.json["changed"], true, "{}", un.out);
    let main_after = w
        .aigit_in(&a.repo, &["request"], Some(r#"{"op":"main"}"#))
        .json;
    assert_eq!(
        main_after["lands"], true,
        "uninstall 后应恢复默认 lands=true：{main_after}"
    );
}

#[test]
fn land_here_false_blocks_local_landing_even_without_pre_land_and_handles_interrupted_install() {
    let w = World::new("land-here-hard-guard");
    let a = w.machine("alpha");
    let start = w.main_of(&a.repo);

    // 模拟 `install` 做到一半被杀（已设 `aigit.landHere false`，还没登记 `preLand`），
    // 或有人手工删掉了 `aigit.preLand`：本机请求绝不能推进本机主干！
    w.ok(&a.repo, &["plugin", "remove", "upstream", "--pre-land"]);
    let v = w.edit(&a, "f0.txt", 1, "must-not-land-locally")["published"]
        .as_str()
        .unwrap()
        .to_string();
    w.ok(&a.wt, &["land", "--no-wait"]);
    w.local_queue_run(&a);
    assert_eq!(
        w.main_of(&a.repo),
        start,
        "即使 preLand 里没有 upstream，aigit.landHere false 也必须拦住本机推进主干"
    );
    assert_eq!(w.local_entries(&a)[0]["state"], "waiting");

    // 同步时应报 `not_installed`（因为 preLand 缺 upstream，请求不会被送上服务器）。
    w.sync(&a);
    let st = w.aigit(&a.repo, &["upstream", "status", "--json"]).json;
    assert!(
        st["alarms"]
            .as_array()
            .is_some_and(|l| l.iter().any(|x| x["kind"] == "not_installed")),
        "缺少 preLand 登记时应报 not_installed：{st}"
    );

    // 下次重跑 `install` 补齐登记，重问并同步后请求正常在服务器落地、本机跟上认出落地。
    let re = w.aigit(&a.repo, &["upstream", "install", "--json"]);
    assert_eq!(re.code, 0, "{} {}", re.out, re.err);
    let entry = w.local_entries(&a)[0]["entry"].to_string();
    w.ok(&a.repo, &["queue", "retry", &entry]);
    w.local_queue_run(&a);
    w.sync(&a);
    w.server_queue_run();
    w.sync(&a);
    assert_eq!(w.server_landings(), vec![v]);
    assert_eq!(w.local_entries(&a)[0]["state"], "landed");
    let st = w.aigit(&a.repo, &["upstream", "status", "--json"]).json;
    assert_eq!(st["alarms"], json!([]), "补装同步后应清警：{st}");

    // 模拟 `uninstall` 做到一半被杀（已撤掉插件登记，还没来得及拿掉 `aigit.landHere`）：
    // 中途本机仍不偷跑落地，重跑 `uninstall` 后干净恢复。
    w.ok(
        &a.repo,
        &[
            "plugin",
            "remove",
            "upstream",
            "--pre-land",
            "--on-event",
            "--status",
        ],
    );
    assert_eq!(
        w.aigit_in(&a.repo, &["request"], Some(r#"{"op":"main"}"#))
            .json["lands"],
        false
    );
    let un2 = w.aigit(&a.repo, &["upstream", "uninstall", "--json"]);
    assert_eq!(un2.code, 0, "{} {}", un2.out, un2.err);
    assert_eq!(
        un2.json["changed"], true,
        "重跑 uninstall 应补清 aigit.landHere"
    );
    assert_eq!(
        w.aigit_in(&a.repo, &["request"], Some(r#"{"op":"main"}"#))
            .json["lands"],
        true
    );
}

#[test]
fn old_installed_machine_auto_sets_land_here_on_sync_and_explicit_true_alarms() {
    let w = World::new("land-here-compat");
    let a = w.machine("alpha");

    // 模拟旧版已装好的机器：`aigit.preLand` 有 `upstream`，但还没有写 `aigit.landHere`。
    w.git(
        &a.repo,
        &["config", "--local", "--unset-all", "aigit.landHere"],
    );
    assert_eq!(
        w.aigit_in(&a.repo, &["request"], Some(r#"{"op":"main"}"#))
            .json["lands"],
        true
    );

    // 即使断网，下次同步开始时也应补设 `aigit.landHere false` 且不报 `not_installed`。
    let good_url = w.git(&a.repo, &["config", "remote.origin.url"]);
    w.git(
        &a.repo,
        &["config", "remote.origin.url", "/no/such/server/path.git"],
    );
    let off = w.aigit(&a.repo, &["upstream", "--json"]);
    assert_ne!(off.code, 0, "断网应失败");
    assert_eq!(
        w.aigit_in(&a.repo, &["request"], Some(r#"{"op":"main"}"#))
            .json["lands"],
        false,
        "旧机同步时应自动补设 aigit.landHere false"
    );
    let st = w.aigit(&a.repo, &["upstream", "status", "--json"]).json;
    assert!(
        !st["alarms"]
            .as_array()
            .unwrap()
            .iter()
            .any(|x| x["kind"] == "not_installed"),
        "补设成功后不应报 not_installed：{st}"
    );
    w.git(&a.repo, &["config", "remote.origin.url", &good_url]);

    // 有其他插件排在 upstream 后面时，只要 `aigit.landHere` 是 false 且 upstream 在 preLand 里，
    // 不再假报“本机中心可能自己落地”。
    w.git(&a.repo, &["config", "--add", "aigit.preLand", "other"]);
    w.sync(&a);
    let st = w.aigit(&a.repo, &["upstream", "status", "--json"]).json;
    assert_eq!(
        st["alarms"],
        json!([]),
        "aigit.landHere false 下不应再因排序报 not_installed：{st}"
    );

    // 若被人显式改成 `aigit.landHere true`：不悄悄覆盖，必须报 `not_installed`。
    w.git(&a.repo, &["config", "--local", "aigit.landHere", "true"]);
    w.sync(&a);
    let st = w.aigit(&a.repo, &["upstream", "status", "--json"]).json;
    assert!(
        st["alarms"]
            .as_array()
            .is_some_and(|l| l.iter().any(|x| x["kind"] == "not_installed")),
        "显式设成 aigit.landHere true 时必须报 not_installed：{st}"
    );
    // `aigit upstream install` 改回 false 并把 upstream 挪回最后。
    assert_eq!(w.aigit(&a.repo, &["upstream", "install"]).code, 0);
    assert_eq!(
        w.aigit_in(&a.repo, &["request"], Some(r#"{"op":"main"}"#))
            .json["lands"],
        false
    );
    w.sync(&a);
    let st = w.aigit(&a.repo, &["upstream", "status", "--json"]).json;
    assert_eq!(st["alarms"], json!([]), "{st}");
}

#[test]
fn upstream_land_exits_zero_with_auto_pending_and_queue_wait_waits_for_settlement() {
    let w = World::new("land-auto-pending");
    let a = w.machine("alpha");
    w.edit(&a, "f0.txt", 1, "auto-land");

    // 接入 aigit-upstream 的机器上直接跑 `aigit land`（允许本地队列 runner）：
    // upstream 返回 `auto: true` + `ask_cancel: true`，`aigit land` 退出码 0，不提示 retry。
    let mut cmd = std::process::Command::new(common::aigit_bin());
    cmd.current_dir(&a.wt).args(["land"]);
    for (k, v) in &w.env {
        if k != "AIGIT_NO_RUNNER" {
            cmd.env(k, v);
        }
    }
    cmd.env_remove("AIGIT_NO_RUNNER");
    let out = cmd.output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout={stdout} stderr={stderr}"
    );
    assert!(
        stdout.contains("已交给 aigit-upstream，会自动收尾"),
        "stdout={stdout}"
    );
    assert!(!stdout.contains("queue retry"), "stdout={stdout}");

    let entry = &w.local_entries(&a)[0];
    assert_eq!(entry["state"], "waiting", "{entry}");
    assert_eq!(entry["detail"]["auto"], true, "{entry}");
    assert_eq!(entry["detail"]["ask_cancel"], true, "{entry}");
    let id = entry["entry"].as_i64().unwrap().to_string();

    // `aigit queue wait`（不加 `--settled`）对 `auto: true` 会接着等，到时限返回 3。
    let timed = w.aigit(&a.repo, &["queue", "wait", &id, "--timeout", "1", "--json"]);
    assert_eq!(timed.code, 3, "{} {}", timed.out, timed.err);
    assert_eq!(timed.json["timed_out"], true, "{}", timed.out);

    // 同步到服务器、服务器落地、同步回本机后，`queue wait` 立即返回 0（landed）。
    w.sync(&a);
    w.server_queue_run();
    w.sync(&a);
    let done = w.aigit(&a.repo, &["queue", "wait", &id, "--timeout", "5", "--json"]);
    assert_eq!(done.code, 0, "{} {}", done.out, done.err);
    assert_eq!(done.json["entry"]["state"], "landed", "{}", done.out);
}

#[test]
fn client_config_sets_landings_from_and_mirror_accepts_server_merge() {
    let w = World::new("landings-from-client");
    let a = w.machine("alpha");
    let b = w.machine("beta");
    let git_bin = aigit_plugin_kit::platform::git_program();

    // 1. 客户端 install 写了 aigit.landingsFrom；服务器未设。
    assert_eq!(
        w.git(
            &a.repo,
            &["config", "--local", "--get", "aigit.landingsFrom"]
        ),
        "refs/aigit/upstream/main"
    );
    assert_ne!(
        w.cmd(git_bin, &w.server)
            .args(["config", "--local", "--get", "aigit.landingsFrom"])
            .output()
            .unwrap()
            .status
            .code(),
        Some(0),
        "服务器不应设 aigit.landingsFrom"
    );

    // 2. 老客户端（已有 aigit.landHere=false，缺 aigit.landingsFrom）同步时自动补设。
    w.git(
        &a.repo,
        &["config", "--local", "--unset-all", "aigit.landingsFrom"],
    );
    w.sync(&a);
    assert_eq!(
        w.git(
            &a.repo,
            &["config", "--local", "--get", "aigit.landingsFrom"]
        ),
        "refs/aigit/upstream/main"
    );

    // 3. 另一台机器落地到服务器，本机在 main 上做冲突提交并合并服务器主干，
    //    直接跑 `aigit status`（未跑 `aigit upstream`）就能收进主干，不报 landing_outside。
    w.edit(&b, "f0.txt", 1, "from-beta");
    w.ok(&b.wt, &["land", "--no-wait"]);
    w.local_queue_run(&b);
    w.sync(&b);
    w.server_queue_run();

    std::fs::write(a.repo.join("f0.txt"), "from-alpha\n2\n3\n4\n5\n").unwrap();
    w.git(&a.repo, &["commit", "-q", "-am", "alpha main edit"]);
    w.sync(&a);
    let local_before = w.main_of(&a.repo);

    let merged = w
        .cmd(git_bin, &a.repo)
        .args(["merge", "--no-edit", "refs/aigit/upstream/main"])
        .output()
        .unwrap();
    assert!(!merged.status.success(), "应产生文本冲突");
    std::fs::write(a.repo.join("f0.txt"), "resolved\n2\n3\n4\n5\n").unwrap();
    w.git(&a.repo, &["add", "f0.txt"]);
    w.git(&a.repo, &["commit", "-q", "-m", "merge server main"]);
    let merge_tip = w.git(&a.repo, &["rev-parse", "HEAD"]);

    let st = w.ok(&a.repo, &["status", "--no-plugins"]);
    assert_eq!(st["mirror"]["state"], "level", "{st}");
    assert!(st["mirror"]["reason"].is_null(), "{st}");
    assert_eq!(w.main_of(&a.repo), merge_tip);
    assert_ne!(merge_tip, local_before);

    // 4. 再加一个伪造说明行的本机提交：照样 landing_outside。
    std::fs::write(a.repo.join("forged.txt"), "bad\n").unwrap();
    w.git(&a.repo, &["add", "forged.txt"]);
    let forged = "forged\n\nAigit-Change: deadbeef\nAigit-Version: 0123456789abcdef\n";
    w.git(&a.repo, &["commit", "-q", "-m", forged]);
    let st_bad = w.ok(&a.repo, &["status", "--no-plugins"]);
    assert_eq!(st_bad["mirror"]["state"], "apart", "{st_bad}");
    assert_eq!(st_bad["mirror"]["reason"], "landing_outside", "{st_bad}");
    assert_eq!(w.main_of(&a.repo), merge_tip);

    // 5. uninstall 清除 aigit.landingsFrom。
    w.aigit(&a.repo, &["upstream", "uninstall", "--json"]);
    assert_ne!(
        w.cmd(git_bin, &a.repo)
            .args(["config", "--local", "--get", "aigit.landingsFrom"])
            .output()
            .unwrap()
            .status
            .code(),
        Some(0),
        "uninstall 应清除 aigit.landingsFrom"
    );
}

#[test]
fn wrong_landings_from_alarms_not_installed_and_errors_on_resolved_merge() {
    let w = World::new("landings-from-guard");
    let a = w.machine("alpha");
    let b = w.machine("beta");
    let git_bin = aigit_plugin_kit::platform::git_program();

    w.edit(&b, "f0.txt", 1, "from-beta");
    w.ok(&b.wt, &["land", "--no-wait"]);
    w.local_queue_run(&b);
    w.sync(&b);
    w.server_queue_run();

    std::fs::write(a.repo.join("f0.txt"), "from-alpha\n2\n3\n4\n5\n").unwrap();
    w.git(&a.repo, &["commit", "-q", "-am", "alpha main edit"]);
    w.sync(&a);

    // 手工把 aigit.landingsFrom 改成错误引用：不悄悄当成未担保，应报 not_installed 警报，
    // 且遇到解冲突合并提交时直接报 config 错而非把服务器真落地错报成 landing_outside。
    w.git(
        &a.repo,
        &[
            "config",
            "--local",
            "aigit.landingsFrom",
            "refs/heads/wrong",
        ],
    );
    let merged = w
        .cmd(git_bin, &a.repo)
        .args(["merge", "--no-edit", "refs/aigit/upstream/main"])
        .output()
        .unwrap();
    assert!(!merged.status.success(), "应产生文本冲突");
    std::fs::write(a.repo.join("f0.txt"), "resolved\n2\n3\n4\n5\n").unwrap();
    w.git(&a.repo, &["add", "f0.txt"]);
    w.git(&a.repo, &["commit", "-q", "-m", "merge server main"]);

    let res = w.aigit(&a.repo, &["upstream", "--json"]);
    assert_ne!(res.code, 0, "错误 landingsFrom 下应显式报错：{}", res.out);
    assert_eq!(res.json["error"], "config", "{}", res.out);
    let st = w.aigit(&a.repo, &["upstream", "status", "--json"]).json;
    assert!(
        st["alarms"]
            .as_array()
            .is_some_and(|l| l.iter().any(|x| x["kind"] == "not_installed"
                && x["text"]
                    .as_str()
                    .is_some_and(|t| t.contains("aigit.landingsFrom")))),
        "应记 not_installed 警报并指出 aigit.landingsFrom：{st}"
    );
}
