//! 集成测试：local 角色、多机角色/upstream 拒绝、重跑不变、缺一步补齐、遇错即停、`--dry-run`、`--check`、`--remove`/`--purge`。

use crate::common::Env;
use serde_json::Value;

fn step_status<'a>(json: &'a Value, id: &str) -> Option<&'a str> {
    json["steps"]
        .as_array()?
        .iter()
        .find(|s| s["id"].as_str() == Some(id))
        .and_then(|s| s["status"].as_str())
}

/// 后台底座和停放默认也装。装不了登录服务的环境说明原因，别的照装，检查也算通过。
#[test]
#[cfg(target_os = "linux")]
fn the_background_service_and_park_come_with_setup_where_they_can() {
    let mut env = Env::new("background");
    let bare = env.setup(&[]);
    assert_eq!(bare.code, 0, "{} {}", bare.out, bare.err);
    for id in ["plugin:daemon", "plugin:park"] {
        let step = crate::common::step(&bare.json, id);
        let note = step["note"].as_str().unwrap_or_default();
        assert!(note.contains("AIGIT_NO_SERVICE"), "{step}");
    }
    assert_eq!(env.setup(&["--check"]).code, 0);
    assert_eq!(env.setup(&[]).json["changed"], false);

    // 这台机器后来装得了，重跑就补上。
    env.write_bin("systemctl", "#!/bin/sh\nexit 0\n");
    env.repo.set_env("AIGIT_NO_SERVICE", "0");
    let state = env.repo.root.join("state");
    env.repo.set_env("XDG_STATE_HOME", state.to_str().unwrap());
    let full = env.setup(&[]);
    assert_eq!(full.code, 0, "{} {}", full.out, full.err);
    for id in ["plugin:daemon", "plugin:park"] {
        assert_eq!(step_status(&full.json, id), Some("done"), "{}", full.out);
    }
    let unit = env
        .repo
        .root
        .join(".config/systemd/user/aigit-daemon.service");
    assert!(unit.is_file());
    assert_eq!(env.setup(&["--check"]).code, 0);
    assert_eq!(env.setup(&[]).json["changed"], false);

    let gone = env.setup(&["--remove"]);
    assert_eq!(gone.code, 0, "{} {}", gone.out, gone.err);
    assert!(!unit.exists());
}

#[test]
fn local_role_setup_rerun_repair_and_check() {
    let env = Env::new("local");

    // 1. 首次运行：建中心 + 装 local 五个插件 + 写配置。
    let r1 = env.setup(&[]);
    assert_eq!(r1.code, 0, "setup failed: {} {}", r1.out, r1.err);
    assert_eq!(r1.json["ok"], true);
    assert_eq!(r1.json["role"], "local");
    assert_eq!(r1.json["changed"], true);
    assert_eq!(step_status(&r1.json, "init"), Some("done"));
    for p in [
        "agent",
        "delivery",
        "crosscheck",
        "bigfile",
        "card",
        "mergedriver",
        "test",
    ] {
        assert_eq!(step_status(&r1.json, &format!("plugin:{p}")), Some("done"));
    }

    // 2. 重跑不变：全部跳过，changed == false。
    let r2 = env.setup(&[]);
    assert_eq!(r2.code, 0, "{} {}", r2.out, r2.err);
    assert_eq!(r2.json["ok"], true);
    assert_eq!(r2.json["changed"], false);
    for step in r2.json["steps"].as_array().unwrap() {
        assert_eq!(step["status"], "skip", "rerun step not skipped: {step}");
    }

    // 3. --check 通过，不支持 --version --json 的程序按未知报告但不报错。
    let chk = env.setup(&["--check"]);
    assert_eq!(chk.code, 0, "{} {}", chk.out, chk.err);
    assert_eq!(chk.json["ok"], true);
    assert_eq!(chk.json["center"]["ok"], true);
    assert_eq!(chk.json["versions"]["consistent"], true);
    assert_eq!(chk.json["plugins"].as_array().unwrap().len(), 22);
    assert!(
        chk.json["plugins"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["name"] == "keep" && row["registered"] == true)
    );

    assert!(
        chk.json["plugins"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["name"] == "sample" && row["registered"] == true)
    );

    // 4. 卸掉 bigfile，--check 必须认出少装的插件。
    env.repo.aigit(&env.repo.repo, &["bigfile", "uninstall"]);
    let chk_missing = env.setup(&["--check"]);
    assert_eq!(
        chk_missing.code, 1,
        "check should fail: {}",
        chk_missing.out
    );
    assert_eq!(chk_missing.json["ok"], false);
    let bf = chk_missing.json["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "bigfile")
        .unwrap();
    assert_eq!(bf["ok"], false);
    assert_eq!(bf["registered"], false);

    // 5. 重跑 setup 只补齐 bigfile，其余跳过。
    let r3 = env.setup(&[]);
    assert_eq!(r3.code, 0, "{} {}", r3.out, r3.err);
    assert_eq!(r3.json["changed"], true);
    assert_eq!(step_status(&r3.json, "plugin:bigfile"), Some("done"));
    assert_eq!(step_status(&r3.json, "plugin:agent"), Some("skip"));
    assert_eq!(step_status(&r3.json, "plugin:test"), Some("skip"));
    assert_eq!(env.setup(&["--check"]).code, 0);
}

#[test]
fn multi_machine_roles_and_upstream_plugin_are_explicitly_rejected() {
    let env = Env::new("disabled-multi");
    let expected = "--remote";

    // 0. --help 不再宣称“多机同步现已停用”，且列出 --remote 与 --machine-name。
    let help = env.setup_plain(&env.repo.repo, &["--help"]);
    assert_eq!(help.code, 0, "{} {}", help.out, help.err);
    assert!(
        !help.out.contains("多机同步现已停用") && !help.out.contains("多机同步现在停用"),
        "--help still mentions multi-machine disabled:\n{}",
        help.out
    );
    assert!(help.out.contains("--remote"), "{}", help.out);
    assert!(help.out.contains("--machine-name"), "{}", help.out);

    // 1. --role client / --role server（含 --dry-run、--check、纯文本输出）均明确拒绝、指向 --remote 且不改仓库。
    for args in [
        &["--role", "client"][..],
        &["--role", "server"][..],
        &["--role", "client", "--dry-run"][..],
        &["--role", "server", "--check"][..],
        &["--only", "upstream"][..],
        &["--skip", "upstream"][..],
    ] {
        let out = env.setup(args);
        assert_ne!(out.code, 0, "{args:?} must fail: {}", out.out);
        assert_eq!(out.json["ok"], false, "{args:?}: {}", out.out);
        assert_eq!(out.json["error"], "disabled", "{args:?}: {}", out.out);
        assert!(
            out.json["message"]
                .as_str()
                .is_some_and(|m| m.contains(expected)),
            "{args:?} unexpected message: {}",
            out.out
        );
        assert!(
            !env.repo.data_dir().exists(),
            "{args:?} must not initialize center or degrade to local"
        );
        assert_ne!(
            env.repo
                .git_try(&env.repo.repo, &["config", "aigit-setup.role"])
                .code,
            0,
            "{args:?} must not write aigit-setup.role"
        );
    }

    // 2. 纯文本输出同样包含明确拒绝提示。
    let plain = env.setup_plain(&env.repo.repo, &["--role", "client"]);
    assert_ne!(plain.code, 0);
    assert!(
        plain.err.contains(expected),
        "plain stderr missing refusal: {}",
        plain.err
    );

    // 3. 裸仓库上 --role server 同样拒绝，不建中心。
    let bare = env.repo.root.join("server.git");
    env.repo.git(
        &env.repo.root,
        &[
            "clone",
            "--bare",
            "-q",
            env.repo.repo.to_str().unwrap(),
            bare.to_str().unwrap(),
        ],
    );
    let srv = env.setup_in(&bare, &["--role", "server"]);
    assert_ne!(srv.code, 0);
    assert_eq!(srv.json["error"], "disabled");
    assert!(
        srv.json["message"]
            .as_str()
            .is_some_and(|m| m.contains(expected))
    );
    assert!(!bare.join("aigit").exists());
}

#[test]
fn fail_fast_stops_keeps_completed_steps_and_resumes_on_rerun() {
    let env = Env::new("failfast");
    env.remove_bin("aigit-bigfile");

    let fail = env.setup(&[]);
    assert_eq!(fail.code, 1, "expected failure: {}", fail.out);
    assert_eq!(fail.json["ok"], false);
    assert_eq!(fail.json["failed_step"], "plugin:bigfile");
    assert_eq!(fail.json["error"], "plugin_not_found");
    // 前面的步骤已完成且不回滚，后面的步骤没执行。
    assert_eq!(step_status(&fail.json, "init"), Some("done"));
    assert_eq!(step_status(&fail.json, "plugin:agent"), Some("done"));
    assert_eq!(step_status(&fail.json, "plugin:crosscheck"), Some("done"));
    assert_eq!(step_status(&fail.json, "plugin:bigfile"), Some("failed"));
    assert_eq!(
        step_status(&fail.json, "plugin:mergedriver"),
        Some("not_run")
    );
    assert_eq!(step_status(&fail.json, "plugin:test"), Some("not_run"));

    // 补上 aigit-bigfile 后重跑，接着做完剩余步骤。
    env.link_plugin("aigit-bigfile");
    let resume = env.setup(&[]);
    assert_eq!(resume.code, 0, "{} {}", resume.out, resume.err);
    assert_eq!(resume.json["ok"], true);
    assert_eq!(step_status(&resume.json, "init"), Some("skip"));
    assert_eq!(step_status(&resume.json, "plugin:agent"), Some("skip"));
    assert_eq!(step_status(&resume.json, "plugin:crosscheck"), Some("skip"));
    assert_eq!(step_status(&resume.json, "plugin:bigfile"), Some("done"));
    assert_eq!(
        step_status(&resume.json, "plugin:mergedriver"),
        Some("done")
    );
    assert_eq!(step_status(&resume.json, "plugin:test"), Some("done"));
    assert_eq!(env.setup(&["--check"]).code, 0);
}

#[test]
fn dry_run_does_not_mutate_repository() {
    let env = Env::new("dryrun");

    let dry = env.setup(&["--dry-run"]);
    assert_eq!(dry.code, 0, "{} {}", dry.out, dry.err);
    assert_eq!(dry.json["ok"], true);
    assert_eq!(dry.json["mode"], "dry_run");
    assert_eq!(step_status(&dry.json, "init"), Some("planned"));
    assert_eq!(step_status(&dry.json, "plugin:agent"), Some("planned"));
    assert!(!env.repo.data_dir().exists(), "dry-run created .git/aigit");
    assert_ne!(
        env.repo
            .git_try(&env.repo.repo, &["config", "aigit-setup.role"])
            .code,
        0,
        "dry-run wrote git config"
    );
}

#[test]
fn only_skip_persist_in_config_and_reconcile_removed_plugins() {
    let env = Env::new("onlyskip");

    // 1. --skip 记入配置，下次重跑照它。
    let r1 = env.setup(&["--skip", "bigfile,test"]);
    assert_eq!(r1.code, 0, "{} {}", r1.out, r1.err);
    assert_eq!(
        env.repo
            .git(&env.repo.repo, &["config", "aigit-setup.skip"]),
        "bigfile,test"
    );
    let rerun = env.setup(&[]);
    assert_eq!(rerun.code, 0);
    assert_eq!(rerun.json["changed"], false);
    assert_eq!(env.setup(&["--check"]).code, 0);

    // 2. 改为 --only agent,test：自动卸掉不再需要的 crosscheck 和 mergedriver，补装 test。
    let r2 = env.setup(&["--only", "agent,test"]);
    assert_eq!(r2.code, 0, "{} {}", r2.out, r2.err);
    assert_eq!(step_status(&r2.json, "uninstall:crosscheck"), Some("done"));
    assert_eq!(step_status(&r2.json, "uninstall:mergedriver"), Some("done"));
    assert_eq!(step_status(&r2.json, "plugin:test"), Some("done"));
    assert_eq!(step_status(&r2.json, "plugin:agent"), Some("skip"));
    assert_eq!(env.setup(&["--check"]).code, 0);
}

#[test]
fn remove_keeps_center_and_purge_deletes_center() {
    let env = Env::new("remove");
    let hooks = env.repo.repo.join(".git/hooks");
    let original = "#!/bin/sh\nexit 0\n";
    let other_hook = "#!/bin/sh\n# aigit-moved-hook\nexit 0\n";
    std::fs::write(hooks.join("post-commit"), original).unwrap();
    std::fs::write(hooks.join("post-commit.aigit-orig"), "unrelated").unwrap();
    std::fs::write(hooks.join("reference-transaction"), other_hook).unwrap();
    assert_eq!(env.setup(&[]).code, 0);

    // 1. --remove 卸掉全部插件和配置，但保留中心。
    let rm = env.setup(&["--remove"]);
    assert_eq!(rm.code, 0, "{} {}", rm.out, rm.err);
    assert_eq!(rm.json["ok"], true);
    assert_eq!(rm.json["changed"], true);
    assert_eq!(step_status(&rm.json, "purge"), Some("skip"));
    assert!(
        env.repo.data_dir().is_dir(),
        "remove without --purge deleted center"
    );
    assert_ne!(
        env.repo
            .git_try(&env.repo.repo, &["config", "aigit-setup.role"])
            .code,
        0
    );
    assert!(
        env.repo
            .git_try(&env.repo.repo, &["config", "--get-all", "aigit.onEvent"])
            .out
            .trim()
            .is_empty()
    );

    // 2. 再跑一次 --remove 幂等无改动。
    let rm2 = env.setup(&["--remove"]);
    assert_eq!(rm2.code, 0);
    assert_eq!(rm2.json["changed"], false);

    // 3. --remove --purge 删除中心（先等先前 init 拉起的后台 runner 结束）。
    env.repo.settle();
    let purge = env.setup(&["--remove", "--purge"]);
    assert_eq!(purge.code, 0, "{} {}", purge.out, purge.err);
    assert_eq!(step_status(&purge.json, "purge"), Some("done"));
    assert!(
        !env.repo.data_dir().exists(),
        "purge did not delete .git/aigit"
    );
    for (name, expected) in [
        ("post-commit", original),
        ("post-commit.aigit-orig", "unrelated"),
        ("reference-transaction", other_hook),
    ] {
        assert_eq!(std::fs::read_to_string(hooks.join(name)).unwrap(), expected);
    }
    let chk = env.setup(&["--check"]);
    assert_eq!(chk.code, 1);
    assert_eq!(chk.json["center"]["initialized"], false);
    assert!(
        !env.repo.data_dir().exists(),
        "readonly --check without center must not create .git/aigit"
    );
}

#[test]
fn version_flag_supports_plain_and_json() {
    let env = Env::empty("version");
    let plain = env
        .repo
        .aigit_plain(&env.repo.repo, &["setup", "--version"], &[], None);
    assert_eq!(plain.code, 0, "{} {}", plain.out, plain.err);
    assert!(plain.out.trim().starts_with("aigit-setup "));

    let json = env.setup_default(&["--version"]);
    assert_eq!(json.code, 0, "{} {}", json.out, json.err);
    assert_eq!(json.json["name"], "aigit-setup");
    assert_eq!(json.json["version"], env!("CARGO_PKG_VERSION"));
    assert!(json.json["commit"].is_string());
    assert!(json.json["dirty"].is_boolean());
}

#[test]
fn status_without_data_dir_is_readonly() {
    let env = Env::new("status-ro");
    assert!(!env.repo.data_dir().exists());

    let r = env.setup(&["status"]);
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    assert_eq!(r.json["ok"], true, "{}", r.out);
    assert_eq!(r.json["installed"], false, "{}", r.out);
    assert!(
        !env.repo.data_dir().exists(),
        "readonly setup status must not create .git/aigit/"
    );

    // `--check` 在未建中心时直接查各插件 status，同样不得在 .git/aigit/ 下建任何东西。
    let chk = env.setup(&["--check"]);
    assert_eq!(chk.code, 1, "{} {}", chk.out, chk.err);
    assert_eq!(chk.json["center"]["initialized"], false);
    assert!(
        !env.repo.data_dir().exists(),
        "readonly setup --check must not create .git/aigit/"
    );
}

#[test]
fn help_matches_setup_register_config() {
    use aigit_test_kit::extract_config_keys;
    use std::collections::BTreeSet;

    let env = Env::new("help-reg");
    let top_help = env.setup_plain(&env.repo.repo, &["--help"]);
    assert_eq!(top_help.code, 0, "{} {}", top_help.out, top_help.err);
    let status_line = top_help
        .out
        .lines()
        .find(|l| l.trim_start().starts_with("status "))
        .unwrap_or_else(|| panic!("missing status line in --help:\n{}", top_help.out));
    let sub_help = env.setup_plain(&env.repo.repo, &["status", "--help"]);
    assert_eq!(sub_help.code, 0, "{} {}", sub_help.out, sub_help.err);

    // 跑一次只装 agent 的 setup，看 git 配置里哪些键登记了 `setup`。
    let r = env.setup(&["--only", "agent"]);
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    let list = env
        .repo
        .git(&env.repo.repo, &["config", "--local", "--list"]);
    let registered: BTreeSet<String> = list
        .lines()
        .filter_map(|l| l.split_once('='))
        .filter(|(_, v)| v.trim() == aigit_setup::NAME)
        .map(|(k, _)| k.trim().to_ascii_lowercase())
        .collect();
    assert!(!registered.is_empty(), "setup did not register itself");
    let events = || {
        env.repo.git(
            &env.repo.repo,
            &["config", "--get-all", "aigit.setup.events"],
        )
    };
    let expected = "dir_connected\nlanded\nreverted\nmain_advanced";
    assert_eq!(events(), expected);
    // 旧登记监听所有事件。原地重装时也要更新过滤，第二次重装跳过。
    env.repo.git(
        &env.repo.repo,
        &["config", "--unset-all", "aigit.setup.events"],
    );
    let upgraded = env.setup(&[]);
    assert_eq!(step_status(&upgraded.json, "setup:on-event"), Some("done"));
    assert_eq!(events(), expected);
    let repeated = env.setup(&[]);
    assert_eq!(step_status(&repeated.json, "setup:on-event"), Some("skip"));

    assert_eq!(
        extract_config_keys(status_line, &["aigit."]),
        registered,
        "--help status 行与实际登记键不一致：{status_line}"
    );
    assert_eq!(
        extract_config_keys(&sub_help.out, &["aigit."]),
        registered,
        "status --help 与实际登记键不一致：\n{}",
        sub_help.out
    );

    let rem = env.setup(&["--remove"]);
    assert_eq!(rem.code, 0, "{} {}", rem.out, rem.err);
    let after = env
        .repo
        .git(&env.repo.repo, &["config", "--local", "--list"]);
    let leftover: Vec<&str> = after
        .lines()
        .filter(|l| {
            l.split_once('=')
                .is_some_and(|(_, v)| v.trim() == aigit_setup::NAME)
        })
        .collect();
    assert!(leftover.is_empty(), "remove left setup keys: {leftover:?}");
    assert_eq!(
        env.repo
            .git_try(
                &env.repo.repo,
                &["config", "--get-all", "aigit.setup.events"]
            )
            .code,
        1
    );
}

#[test]
fn skip_only_header_no_skip_no_only_and_check_missing_hint() {
    let env = Env::new("skip-restore");

    // 0. --help 写清 --no-skip / --no-only 与增删示例。
    let help = env.setup_plain(&env.repo.repo, &["--help"]);
    assert_eq!(help.code, 0, "{} {}", help.out, help.err);
    assert!(help.out.contains("--no-skip"), "{}", help.out);
    assert!(help.out.contains("--no-only"), "{}", help.out);

    // 1. 首次装完，开头一行不含 --skip / --only。
    let r1 = env.setup_plain(&env.repo.repo, &[]);
    assert_eq!(r1.code, 0, "{} {}", r1.out, r1.err);
    let first_line = r1.out.lines().next().unwrap_or("");
    assert!(
        !first_line.contains("--skip") && !first_line.contains("--only"),
        "{first_line}"
    );

    // 2. 单独卸载 bigfile（不改 aigit-setup.*），--check 失败并同时给出补齐与 --skip bigfile 两条路。
    env.repo.aigit(&env.repo.repo, &["bigfile", "uninstall"]);
    assert_ne!(
        env.repo
            .git_try(&env.repo.repo, &["config", "aigit-setup.skip"])
            .code,
        0,
        "bigfile uninstall 不得改写 aigit-setup.skip"
    );
    let chk_plain = env.setup_plain(&env.repo.repo, &["--check"]);
    assert_eq!(chk_plain.code, 1, "{}", chk_plain.out);
    assert!(
        chk_plain.out.contains("运行 aigit setup 补齐")
            && chk_plain.out.contains("aigit setup --skip bigfile"),
        "--check 缺少两条路提示：\n{}",
        chk_plain.out
    );

    // 3. 用 --skip bigfile 跳过后，重跑 setup 与 --check 开头一行都照实写出 --skip bigfile。
    assert_eq!(env.setup(&["--skip", "bigfile"]).code, 0);
    let rerun_plain = env.setup_plain(&env.repo.repo, &[]);
    assert_eq!(
        rerun_plain.code, 0,
        "{} {}",
        rerun_plain.out, rerun_plain.err
    );
    assert!(
        rerun_plain
            .out
            .lines()
            .next()
            .unwrap_or("")
            .contains("--skip bigfile"),
        "setup 开头一行应显示 --skip bigfile：\n{}",
        rerun_plain.out
    );
    let chk_skip = env.setup_plain(&env.repo.repo, &["--check"]);
    assert_eq!(chk_skip.code, 0, "{}", chk_skip.out);
    assert!(
        chk_skip
            .out
            .lines()
            .next()
            .unwrap_or("")
            .contains("--skip bigfile"),
        "--check 开头一行应显示 --skip bigfile：\n{}",
        chk_skip.out
    );

    // 4. --no-skip 清除记住的 skip 并把 bigfile 装回来。
    let restored = env.setup(&["--no-skip"]);
    assert_eq!(restored.code, 0, "{} {}", restored.out, restored.err);
    assert_eq!(step_status(&restored.json, "plugin:bigfile"), Some("done"));
    assert!(restored.json.get("skip").is_none(), "{}", restored.out);
    assert_ne!(
        env.repo
            .git_try(&env.repo.repo, &["config", "aigit-setup.skip"])
            .code,
        0
    );

    // 5. --only 写入后开头一行显示 --only，--no-only 恢复默认清单。
    let only_run = env.setup_plain(&env.repo.repo, &["--only", "agent,test"]);
    assert_eq!(only_run.code, 0, "{} {}", only_run.out, only_run.err);
    assert!(
        only_run
            .out
            .lines()
            .next()
            .unwrap_or("")
            .contains("--only agent,test"),
        "{}",
        only_run.out
    );
    let cleared_only = env.setup(&["--no-only"]);
    assert_eq!(
        cleared_only.code, 0,
        "{} {}",
        cleared_only.out, cleared_only.err
    );
    assert!(
        cleared_only.json.get("only").is_none(),
        "{}",
        cleared_only.out
    );
    assert_eq!(env.setup(&["--check"]).code, 0);
}

#[test]
fn plugin_remove_mergedriver_is_caught_by_check_and_cleaned_by_skip() {
    let env = Env::new("mergedriver-partial");
    assert_eq!(env.setup(&[]).code, 0);

    // `aigit plugin remove mergedriver` 只撤内核插件点，留下 merge.* 配置。
    env.repo
        .aigit(&env.repo.repo, &["plugin", "remove", "mergedriver"]);

    let chk_json = env.setup(&["--check"]);
    assert_eq!(chk_json.code, 1, "{}", chk_json.out);
    assert_eq!(chk_json.json["ok"], false);
    let md = chk_json.json["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "mergedriver")
        .unwrap();
    assert_eq!(md["ok"], false, "{md}");
    assert_eq!(md["registered"], false, "{md}");
    assert_eq!(md["missing_points"], serde_json::json!(["aigit.status"]));

    let chk_txt = env.setup_plain(&env.repo.repo, &["--check"]);
    assert_eq!(chk_txt.code, 1);
    assert!(
        chk_txt.out.contains("aigit.status")
            && chk_txt.out.contains("aigit setup --skip mergedriver"),
        "{}",
        chk_txt.out
    );

    // 按提示运行 `--skip mergedriver` 时必须彻底清掉残留的 merge.default / driver 配置。
    let skip_md = env.setup(&["--skip", "mergedriver"]);
    assert_eq!(skip_md.code, 0, "{} {}", skip_md.out, skip_md.err);
    assert_eq!(
        step_status(&skip_md.json, "uninstall:mergedriver"),
        Some("done")
    );
    assert_ne!(
        env.repo
            .git_try(&env.repo.repo, &["config", "--get", "merge.default"])
            .code,
        0,
        "残留 merge.default 应已清干净"
    );
    assert_eq!(env.setup(&["--check"]).code, 0);
}

#[test]
fn init_in_non_git_and_empty_repo_discloses_git_init_and_empty_commit() {
    let env = Env::new("init-disclose");

    // 1. 非 git 目录：dry-run 与实际 setup 都明说自动新建 git 仓库和初始空提交。
    let nogit = env.repo.root.join("nogit");
    std::fs::create_dir_all(&nogit).unwrap();
    let dry_nogit = env.setup_plain(&nogit, &["--dry-run"]);
    assert_eq!(dry_nogit.code, 0, "{} {}", dry_nogit.out, dry_nogit.err);
    assert!(
        dry_nogit.out.contains("新建 git 仓库") && dry_nogit.out.contains("初始空提交"),
        "{}",
        dry_nogit.out
    );
    let run_nogit = env.setup_plain(&nogit, &[]);
    assert_eq!(run_nogit.code, 0, "{} {}", run_nogit.out, run_nogit.err);
    assert!(
        run_nogit.out.contains("已自动新建 git 仓库")
            && run_nogit.out.contains("分支 ")
            && run_nogit.out.contains("初始空提交"),
        "{}",
        run_nogit.out
    );

    // 2. 空 git 仓库（有 git 但尚无提交）：明说自动创建初始空提交和分支名。
    let empty = env.repo.root.join("empty-git");
    std::fs::create_dir_all(&empty).unwrap();
    env.repo.git(&empty, &["init", "-q", "-b", "main"]);
    let dry_empty = env.setup_plain(&empty, &["--dry-run"]);
    assert_eq!(dry_empty.code, 0, "{} {}", dry_empty.out, dry_empty.err);
    assert!(
        dry_empty.out.contains("分支 main") && dry_empty.out.contains("初始空提交"),
        "{}",
        dry_empty.out
    );
    let run_empty = env.setup_plain(&empty, &[]);
    assert_eq!(run_empty.code, 0, "{} {}", run_empty.out, run_empty.err);
    assert!(
        run_empty.out.contains("分支 main") && run_empty.out.contains("初始空提交"),
        "{}",
        run_empty.out
    );
}
