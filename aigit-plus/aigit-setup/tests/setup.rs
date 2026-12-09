//! 集成测试：三种角色、重跑不变、缺一步补齐、遇错即停、`--dry-run`、`--check`、`--remove`/`--purge`。

mod common;

use common::Env;
use serde_json::Value;

fn step_status<'a>(json: &'a Value, id: &str) -> Option<&'a str> {
    json["steps"]
        .as_array()?
        .iter()
        .find(|s| s["id"].as_str() == Some(id))
        .and_then(|s| s["status"].as_str())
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
    for p in ["agent", "crosscheck", "bigfile", "mergedriver", "test"] {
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
    assert_eq!(chk.json["plugins"].as_array().unwrap().len(), 5);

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
fn client_role_requires_remote_and_never_degrades_to_local() {
    let env = Env::new("client");

    // 1. 没配远端：立刻停在 plugin:upstream，绝不悄悄装别的插件或降级成本机落地。
    let fail = env.setup(&["--role", "client"]);
    assert_eq!(fail.code, 1, "should fail without remote: {}", fail.out);
    assert_eq!(fail.json["ok"], false);
    assert_eq!(fail.json["failed_step"], "plugin:upstream");
    assert_eq!(fail.json["error"], "no_remote");
    assert!(
        fail.json["hint"]
            .as_str()
            .unwrap()
            .contains("aigit-upstream.remote")
    );
    assert!(
        !env.repo.data_dir().exists(),
        "must not init center before client remote check"
    );
    assert_eq!(step_status(&fail.json, "plugin:agent"), Some("not_run"));

    // 2. 配好真实可达的服务器远端 `origin`（无需手动写 aigit-upstream.remote），一次通过。
    let bare = env.repo.root.join("srv.git");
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
    env.repo.aigit(&bare, &["init"]);
    env.repo.git(
        &env.repo.repo,
        &["remote", "add", "origin", bare.to_str().unwrap()],
    );

    let ok = env.setup(&["--role", "client"]);
    assert_eq!(ok.code, 0, "{} {}", ok.out, ok.err);
    assert_eq!(ok.json["ok"], true);
    assert_eq!(ok.json["role"], "client");
    assert_eq!(
        env.repo.git(&env.repo.repo, &["config", "aigit.landHere"]),
        "false"
    );
    assert_eq!(
        env.repo
            .git(&env.repo.repo, &["config", "aigit-upstream.remote"]),
        "origin"
    );
    assert_eq!(
        env.repo
            .git(&env.repo.repo, &["config", "aigit-upstream.role"]),
        "client"
    );
    assert_eq!(
        env.repo
            .git(&env.repo.repo, &["config", "aigit-setup.role"]),
        "client"
    );

    // 3. 下次不带 --role 重跑，照 git 配置里的 client 角色且无改动。
    let rerun = env.setup(&[]);
    assert_eq!(rerun.code, 0, "{} {}", rerun.out, rerun.err);
    assert_eq!(rerun.json["role"], "client");
    assert_eq!(rerun.json["changed"], false);
    assert_eq!(env.setup(&["--check"]).code, 0);

    // 4. 直接从 client 切到 server 再切回 client（无需先 uninstall）。
    let to_srv = env.setup(&["--role", "server"]);
    assert_eq!(to_srv.code, 0, "{} {}", to_srv.out, to_srv.err);
    assert_eq!(to_srv.json["role"], "server");
    assert_eq!(
        env.repo
            .git(&env.repo.repo, &["config", "aigit-upstream.role"]),
        "server"
    );
    assert_eq!(env.setup(&["--check"]).code, 0);

    let to_cli = env.setup(&["--role", "client"]);
    assert_eq!(to_cli.code, 0, "{} {}", to_cli.out, to_cli.err);
    assert_eq!(to_cli.json["role"], "client");
    assert_eq!(
        env.repo
            .git(&env.repo.repo, &["config", "aigit-upstream.role"]),
        "client"
    );
    assert_eq!(env.setup(&["--check"]).code, 0);
}

#[test]
fn server_role_works_in_bare_repo_and_rejects_client_remote() {
    let env = Env::new("server");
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

    // 1. 裸服务器仓库一次配好：upstream(--server)、test、mergedriver、web。
    let r1 = env.setup_in(&bare, &["--role", "server"]);
    assert_eq!(r1.code, 0, "{} {}", r1.out, r1.err);
    assert_eq!(r1.json["ok"], true);
    assert_eq!(r1.json["role"], "server");
    for p in ["upstream", "test", "mergedriver", "web"] {
        assert_eq!(step_status(&r1.json, &format!("plugin:{p}")), Some("done"));
    }
    assert_eq!(
        env.repo.git(&bare, &["config", "aigit-upstream.role"]),
        "server"
    );
    assert_ne!(
        env.repo.git_try(&bare, &["config", "aigit.landHere"]).code,
        0
    );

    // 2. 重跑不变，--check 通过。
    let r2 = env.setup_in(&bare, &[]);
    assert_eq!(r2.code, 0, "{} {}", r2.out, r2.err);
    assert_eq!(r2.json["changed"], false);
    let chk = env.setup_in(&bare, &["--check"]);
    assert_eq!(chk.code, 0, "{} {}", chk.out, chk.err);
    assert_eq!(chk.json["center"]["bare"], true);

    // 3. 配了 remote 的仓库拒绝按 server 角色安装。
    env.repo.config("aigit-upstream.remote", "origin");
    let conflict = env.setup(&["--role", "server"]);
    assert_eq!(conflict.code, 1);
    assert_eq!(conflict.json["failed_step"], "plugin:upstream");
    assert_eq!(conflict.json["error"], "role_conflict");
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

    // client --dry-run 把 plugin:upstream 排在首位且绝不改仓库（不做联网探测）。
    let cli_dry = env.setup(&["--role", "client", "--dry-run"]);
    assert_eq!(cli_dry.code, 0, "{} {}", cli_dry.out, cli_dry.err);
    assert_eq!(cli_dry.json["ok"], true);
    assert_eq!(
        cli_dry.json["steps"][0]["id"].as_str(),
        Some("plugin:upstream")
    );
    assert_eq!(
        step_status(&cli_dry.json, "plugin:upstream"),
        Some("planned")
    );
    assert!(!env.repo.data_dir().exists());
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

    // 3. --remove --purge 删除中心。
    let purge = env.setup(&["--remove", "--purge"]);
    assert_eq!(purge.code, 0, "{} {}", purge.out, purge.err);
    assert_eq!(step_status(&purge.json, "purge"), Some("done"));
    assert!(
        !env.repo.data_dir().exists(),
        "purge did not delete .git/aigit"
    );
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
    let plain = env.setup_plain(&env.repo.repo, &["--version"]);
    assert_eq!(plain.code, 0, "{} {}", plain.out, plain.err);
    assert!(plain.out.trim().starts_with("aigit-setup "));

    let json = env.setup(&["--version"]);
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
    use aigit_plugin_kit::testing::extract_config_keys;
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
}
