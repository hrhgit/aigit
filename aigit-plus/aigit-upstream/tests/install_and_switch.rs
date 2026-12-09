//! 安装清单、自动选远端、连通性 `hello` 预检、直接换角色与接上时分叉检测（connect 第 3、11 条）。

mod common;

use aigit_plugin_kit::testing::extract_config_keys;
use common::World;
use serde_json::Value;
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

fn make_plain_repo(w: &World, name: &str) -> PathBuf {
    let dir = w.root.join(name);
    fs::create_dir_all(&dir).unwrap();
    w.git(&dir, &["init", "-q", "-b", "main"]);
    fs::write(dir.join("a.txt"), "hello\n").unwrap();
    w.git(&dir, &["add", "a.txt"]);
    w.git(&dir, &["commit", "-q", "-m", "init"]);
    w.ok(&dir, &["init"]);
    dir
}

fn clone_uninstalled(w: &World, name: &str) -> PathBuf {
    let dir = w.root.join(name);
    let url = w.server.to_string_lossy().into_owned();
    w.git(&w.root, &["clone", "-q", &url, name]);
    w.ok(&dir, &["init"]);
    dir
}

fn git_opt(w: &World, dir: &Path, args: &[&str]) -> (bool, String) {
    let out = w.cmd(Path::new("git"), dir).args(args).output().unwrap();
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).trim().to_string(),
    )
}

fn local_config_keys(w: &World, dir: &Path) -> BTreeSet<String> {
    w.git(dir, &["config", "--local", "--list"])
        .lines()
        .filter_map(|l| l.split_once('='))
        .map(|(k, _)| k.trim().to_ascii_lowercase())
        .collect()
}

fn assert_clean_uninstalled(w: &World, dir: &Path) {
    assert!(!git_opt(w, dir, &["config", "--local", "--get", "aigit.landHere"]).0);
    assert!(
        !git_opt(
            w,
            dir,
            &["config", "--local", "--get", "aigit-upstream.role"]
        )
        .0
    );
    for key in ["aigit.preLand", "aigit.onEvent", "aigit.status"] {
        let (ok, val) = git_opt(w, dir, &["config", "--local", "--get-all", key]);
        assert!(
            !ok || !val.lines().any(|l| l.trim() == "upstream"),
            "{key} 不应被写入：{val}"
        );
    }
}

#[test]
fn auto_remote_selection_origin_unique_zero_and_ambiguous_multi() {
    let w = World::new("inst-auto-remote");
    let srv_url = w.server.to_string_lossy().into_owned();

    // 1. 0 个远端：停下报 no_remote，不关本机落地也不写角色。
    let zero = make_plain_repo(&w, "zero");
    let r0 = w.aigit(&zero, &["upstream", "install", "--json"]);
    assert_ne!(r0.code, 0, "0 个远端应拒绝：{}", r0.out);
    assert_eq!(r0.json["error"], "no_remote", "{}", r0.out);
    assert_clean_uninstalled(&w, &zero);

    // 2. 多个远端且无 origin：停下报 no_remote，列出全部远端名，不改配置。
    let multi = make_plain_repo(&w, "multi");
    w.git(&multi, &["remote", "add", "corp", &srv_url]);
    w.git(&multi, &["remote", "add", "backup", &srv_url]);
    let rm = w.aigit(&multi, &["upstream", "install", "--json"]);
    assert_ne!(rm.code, 0, "无 origin 多远端应拒绝：{}", rm.out);
    assert_eq!(rm.json["error"], "no_remote", "{}", rm.out);
    let msg = rm.json["message"].as_str().unwrap_or("");
    assert!(
        msg.contains("corp") && msg.contains("backup"),
        "应列出已有远端：{msg}"
    );
    assert_clean_uninstalled(&w, &multi);

    // 3. 没有 origin 但只有唯一远端 corp：自动选用并在输出里说明、写入配置；重跑幂等；uninstall 连自动写的 remote 一起清。
    let solo = make_plain_repo(&w, "solo");
    w.git(&solo, &["remote", "add", "corp", &srv_url]);
    let rs_human = w.aigit(&solo, &["upstream", "install"]);
    assert_eq!(rs_human.code, 0, "{} {}", rs_human.out, rs_human.err);
    assert!(
        rs_human.out.contains("corp"),
        "文字输出应说出自动选的远端名：{}",
        rs_human.out
    );
    assert_eq!(
        w.git(
            &solo,
            &["config", "--local", "--get", "aigit-upstream.remote"]
        ),
        "corp"
    );
    let rs_again = w.aigit(&solo, &["upstream", "install", "--json"]);
    assert_eq!(rs_again.code, 0, "{} {}", rs_again.out, rs_again.err);
    assert_eq!(rs_again.json["changed"], false, "{}", rs_again.out);
    assert_eq!(rs_again.json["remote"], "corp", "{}", rs_again.out);
    assert_eq!(rs_again.json["remote_auto"], true, "{}", rs_again.out);

    let un_solo = w.aigit(&solo, &["upstream", "uninstall", "--json"]);
    assert_eq!(un_solo.code, 0, "{} {}", un_solo.out, un_solo.err);
    assert!(
        !git_opt(
            &w,
            &solo,
            &["config", "--local", "--get", "aigit-upstream.remote"]
        )
        .0,
        "install 自动写的 aigit-upstream.remote 应随 uninstall 一并清除"
    );
    assert_clean_uninstalled(&w, &solo);

    // 4. 多个远端且包含 origin：自动选用 origin。
    let has_origin = clone_uninstalled(&w, "has-origin");
    w.git(&has_origin, &["remote", "add", "backup", &srv_url]);
    let ro = w.aigit(&has_origin, &["upstream", "install", "--json"]);
    assert_eq!(ro.code, 0, "{} {}", ro.out, ro.err);
    assert_eq!(ro.json["remote"], "origin", "{}", ro.out);
    assert_eq!(ro.json["remote_auto"], true, "{}", ro.out);
    assert_eq!(
        w.git(
            &has_origin,
            &["config", "--local", "--get", "aigit-upstream.remote"]
        ),
        "origin"
    );

    // 5. 用户手工配的 aigit-upstream.remote：uninstall 保留不删。
    let manual = make_plain_repo(&w, "manual");
    w.git(&manual, &["remote", "add", "corp", &srv_url]);
    w.git(
        &manual,
        &["config", "--local", "aigit-upstream.remote", "corp"],
    );
    let rm_ok = w.aigit(&manual, &["upstream", "install", "--json"]);
    assert_eq!(rm_ok.code, 0, "{} {}", rm_ok.out, rm_ok.err);
    assert_eq!(rm_ok.json["remote"], "corp", "{}", rm_ok.out);
    assert_eq!(rm_ok.json["remote_auto"], false, "{}", rm_ok.out);
    let un_manual = w.aigit(&manual, &["upstream", "uninstall", "--json"]);
    assert_eq!(un_manual.code, 0, "{} {}", un_manual.out, un_manual.err);
    assert_eq!(
        w.git(
            &manual,
            &["config", "--local", "--get", "aigit-upstream.remote"]
        ),
        "corp",
        "用户手工配的 aigit-upstream.remote 不应被 uninstall 删掉"
    );
}

#[test]
fn install_verifies_remote_url_and_live_hello_before_mutating_config() {
    let w = World::new("inst-probe-hello");

    // 1. 配了 aigit-upstream.remote = ghost 但缺 remote.ghost.url -> 失败且不改配置。
    let no_url = make_plain_repo(&w, "no-url");
    w.git(
        &no_url,
        &["config", "--local", "aigit-upstream.remote", "ghost"],
    );
    let r1 = w.aigit(&no_url, &["upstream", "install", "--json"]);
    assert_ne!(r1.code, 0, "缺少 remote.ghost.url 应拒绝：{}", r1.out);
    assert_eq!(r1.json["error"], "no_remote", "{}", r1.out);
    assert_clean_uninstalled(&w, &no_url);

    // 2. remote.origin.url 指向不存在的路径 -> hello 连不上，失败且不改配置。
    let dead = make_plain_repo(&w, "dead-url");
    w.git(
        &dead,
        &["remote", "add", "origin", "/no/such/aigit-upstream-srv.git"],
    );
    let r2 = w.aigit(&dead, &["upstream", "install", "--json"]);
    assert_ne!(r2.code, 0, "连不上的服务器应拒绝：{}", r2.out);
    assert_clean_uninstalled(&w, &dead);
    assert!(
        !git_opt(
            &w,
            &dead,
            &["config", "--local", "--get", "aigit-upstream.remote"]
        )
        .0,
        "连不上时不得写入自动选出的 aigit-upstream.remote"
    );

    // 3. 远端是未 `aigit init` 的裸仓库 -> hello 失败且不改配置。
    let bare_no_init = w.root.join("no-init.git");
    fs::create_dir_all(&bare_no_init).unwrap();
    w.git(&bare_no_init, &["init", "--bare", "-q", "-b", "main"]);
    let uninit = make_plain_repo(&w, "uninit-srv");
    w.git(
        &uninit,
        &["remote", "add", "origin", bare_no_init.to_str().unwrap()],
    );
    let r3 = w.aigit(&uninit, &["upstream", "install", "--json"]);
    assert_ne!(r3.code, 0, "未 aigit init 的远端应拒绝：{}", r3.out);
    assert_clean_uninstalled(&w, &uninit);

    // 4. 服务器仓库误设 aigit.landHere false -> hello 报 lands_here_disabled，不改客户端配置。
    let bad_srv = w.root.join("bad-srv.git");
    w.git(
        &w.root,
        &[
            "clone",
            "--bare",
            "-q",
            w.server.to_str().unwrap(),
            bad_srv.to_str().unwrap(),
        ],
    );
    w.ok(&bad_srv, &["init"]);
    w.git(
        &bad_srv,
        &["config", "--local", "aigit-upstream.role", "server"],
    );
    w.git(&bad_srv, &["config", "--local", "aigit.landHere", "false"]);
    let bad_cli = make_plain_repo(&w, "bad-srv-cli");
    w.git(
        &bad_cli,
        &["remote", "add", "origin", bad_srv.to_str().unwrap()],
    );
    let r4 = w.aigit(&bad_cli, &["upstream", "install", "--json"]);
    assert_ne!(r4.code, 0, "服务器 landHere=false 应拒绝：{}", r4.out);
    assert_eq!(r4.json["error"], "lands_here_disabled", "{}", r4.out);
    assert_clean_uninstalled(&w, &bad_cli);
}

#[test]
fn direct_role_switch_client_server_roundtrip_and_halfway_resume() {
    let w = World::new("inst-role-switch");
    let repo = clone_uninstalled(&w, "switchable");

    // 1. 先自动选 origin 装成客户端。
    let c1 = w.aigit(&repo, &["upstream", "install", "--json"]);
    assert_eq!(c1.code, 0, "{} {}", c1.out, c1.err);
    assert_eq!(c1.json["role"], "client");
    assert_eq!(c1.json["remote_auto"], true);

    // 2. 不先 uninstall，直接 `install --server` 切成服务器。
    let s1 = w.aigit(&repo, &["upstream", "install", "--server", "--json"]);
    assert_eq!(
        s1.code, 0,
        "直接 client->server 应成功：{} {}",
        s1.out, s1.err
    );
    assert_eq!(s1.json["role"], "server");
    assert_eq!(s1.json["installed"], true);
    assert_eq!(s1.json["changed"], true);
    assert_eq!(
        w.git(
            &repo,
            &["config", "--local", "--get", "aigit-upstream.role"]
        ),
        "server"
    );
    assert!(!git_opt(&w, &repo, &["config", "--local", "--get", "aigit.landHere"]).0);
    assert!(
        !git_opt(
            &w,
            &repo,
            &["config", "--local", "--get", "aigit-upstream.remote"]
        )
        .0
    );
    for key in ["aigit.preLand", "aigit.onEvent"] {
        let (ok, val) = git_opt(&w, &repo, &["config", "--local", "--get-all", key]);
        assert!(!ok || !val.lines().any(|l| l.trim() == "upstream"));
    }
    assert_eq!(
        w.aigit_in(&repo, &["request"], Some(r#"{"op":"main"}"#))
            .json["lands"],
        true
    );

    // 重跑 install --server 幂等。
    let s2 = w.aigit(&repo, &["upstream", "install", "--server", "--json"]);
    assert_eq!(s2.code, 0, "{} {}", s2.out, s2.err);
    assert_eq!(s2.json["changed"], false);

    // 3. 不先 uninstall，直接 `install` 从 server 切回 client（git remote origin 仍在且连得上）。
    let c2 = w.aigit(&repo, &["upstream", "install", "--json"]);
    assert_eq!(
        c2.code, 0,
        "直接 server->client 应成功：{} {}",
        c2.out, c2.err
    );
    assert_eq!(c2.json["role"], "client");
    assert_eq!(c2.json["installed"], true);
    assert_eq!(
        w.git(&repo, &["config", "--local", "--get", "aigit.landHere"]),
        "false"
    );

    // 4. 模拟切到一半中断（只撤了 preLand 与 remote，还留着 role=client、landHere=false、onEvent）后重跑补齐。
    w.ok(&repo, &["plugin", "remove", "upstream", "--pre-land"]);
    w.git(
        &repo,
        &["config", "--local", "--unset-all", "aigit-upstream.remote"],
    );
    let s3 = w.aigit(&repo, &["upstream", "install", "--server", "--json"]);
    assert_eq!(
        s3.code, 0,
        "半途重跑 install --server 应补齐：{} {}",
        s3.out, s3.err
    );
    assert_eq!(s3.json["role"], "server");
    assert_eq!(s3.json["installed"], true);
    assert!(!git_opt(&w, &repo, &["config", "--local", "--get", "aigit.landHere"]).0);
    let st = w.aigit(&repo, &["upstream", "status", "--json"]).json;
    assert_eq!(st["role"], "server");
    assert_eq!(st["installed"], true);
    assert_eq!(st["alarms"], serde_json::json!([]));
}

#[test]
fn install_uninstall_and_help_share_single_manifest() {
    let w = World::new("inst-manifest");
    let repo = clone_uninstalled(&w, "manifest-cli");

    let inst_help = w.aigit(&repo, &["upstream", "install", "--help"]);
    assert_eq!(inst_help.code, 0, "{}", inst_help.err);
    let uninst_help = w.aigit(&repo, &["upstream", "uninstall", "--help"]);
    assert_eq!(uninst_help.code, 0, "{}", uninst_help.err);

    let before = local_config_keys(&w, &repo);
    let inst = w.aigit(&repo, &["upstream", "install", "--json"]);
    assert_eq!(inst.code, 0, "{} {}", inst.out, inst.err);
    let after_install = local_config_keys(&w, &repo);
    let added: BTreeSet<String> = after_install.difference(&before).cloned().collect();
    assert!(!added.is_empty(), "install 应写入配置与钩子键");

    let help_inst_keys = extract_config_keys(&inst_help.out, &["aigit.", "aigit-upstream."]);
    let help_uninst_keys = extract_config_keys(&uninst_help.out, &["aigit.", "aigit-upstream."]);
    for key in &added {
        // `aigit.upstream.program` 与 `aigit.upstream.events` 由 `aigit plugin add` 随登记点附带管理。
        if key == "aigit.upstream.program" || key == "aigit.upstream.events" {
            continue;
        }
        assert!(
            help_inst_keys.contains(key),
            "install --help 未声明实际写入的配置键 {key}；help={help_inst_keys:?}\n{}",
            inst_help.out
        );
        assert!(
            help_uninst_keys.contains(key),
            "uninstall --help 未声明实际清理的配置键 {key}；help={help_uninst_keys:?}\n{}",
            uninst_help.out
        );
    }

    let un = w.aigit(&repo, &["upstream", "uninstall", "--json"]);
    assert_eq!(un.code, 0, "{} {}", un.out, un.err);
    let after_un = local_config_keys(&w, &repo);
    let leftover: Vec<_> = after_un.difference(&before).cloned().collect();
    assert!(
        leftover.is_empty(),
        "uninstall 必须清掉 install 写入的全部键：{leftover:?}"
    );
}

#[test]
fn client_install_detects_already_diverged_local_main_and_guides_reset() {
    let w = World::new("inst-diverged");
    // 先把客户端克隆并初始化（此时尚未装 upstream，处于单机模式）。
    let diverged = clone_uninstalled(&w, "diverged");

    // 另一台机器把服务器主干往前推一版。
    let other = w.machine("beta");
    w.edit(&other, "f0.txt", 1, "server-side");
    w.ok(&other.wt, &["land", "--no-wait"]);
    w.local_queue_run(&other);
    w.sync(&other);
    w.server_queue_run();

    // 旧机器在单机模式下也在本机落了一版（和服务器主干分叉）。
    let wt = w.root.join("diverged-w1");
    w.ok(&diverged, &["connect", wt.to_str().unwrap()]);
    fs::write(wt.join("local.txt"), "local-only\n").unwrap();
    w.ok(&wt, &["publish"]);
    w.ok(&wt, &["land", "--no-wait"]);
    w.ok(&diverged, &["queue", "run"]);
    assert_ne!(w.main_of(&diverged), w.main_of(&w.server));

    // 现在接上服务器：`install` 必须认出已分叉、记 `main_conflict`（不再写 `apart`）并说明用 `aigit upstream reset` 接回去。
    let inst = w.aigit(&diverged, &["upstream", "install", "--json"]);
    assert_eq!(inst.code, 0, "{} {}", inst.out, inst.err);
    assert_eq!(inst.json["diverged"], true, "{}", inst.out);
    let warnings = inst.json["warnings"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert!(
        warnings
            .iter()
            .filter_map(Value::as_str)
            .any(|s| s.contains("aigit upstream reset")),
        "install 警告应说明用 aigit upstream reset 接回去：{}",
        inst.out
    );

    let st = w.aigit(&diverged, &["upstream", "status", "--json"]).json;
    assert!(
        st["alarms"]
            .as_array()
            .is_some_and(|l| l.iter().any(|a| a["kind"] == "main_conflict")),
        "接上已分叉旧机器后 status 应有 main_conflict 警报：{st}"
    );
    assert!(
        st["alarms"]
            .as_array()
            .is_some_and(|l| l.iter().all(|a| a["kind"] != "apart")),
        "客户端不再写 apart 警报：{st}"
    );

    // 照提示运行 `aigit upstream reset` 后对齐到服务器主干且警报清除。
    let rst = w.aigit(&diverged, &["upstream", "reset", "--json"]);
    assert_eq!(rst.code, 0, "{} {}", rst.out, rst.err);
    assert_eq!(w.main_of(&diverged), w.main_of(&w.server));
    let st_after = w.aigit(&diverged, &["upstream", "status", "--json"]).json;
    assert!(
        !st_after["alarms"]
            .as_array()
            .is_some_and(|l| l.iter().any(|a| a["kind"] == "main_conflict")),
        "reset 后 main_conflict 应清除：{st_after}"
    );
}
