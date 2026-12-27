//! 集成测试：跨目录（非软链）升级前后检查、只读预演、登记刷新、新工作目录接入、
//! 删旧程序/整目录后的恢复、本安装目录识别与稳定软链对照。

use crate::common::step;
use crate::common::upgrade::{UpgradeEnv, bin_name, replace_v1_with_old_stubs, same_canon};
use std::fs;
use std::path::Path;

fn setup_v1_with_wt1(env: &UpgradeEnv) -> std::path::PathBuf {
    let init = env.run_aigit(
        &env.v1_bin,
        &env.repo.repo,
        &["setup", "--only", "agent", "--json"],
    );
    assert_eq!(init.code, 0, "{} {}", init.out, init.err);
    let wt1 = env.repo.root.join("wt1");
    let c1 = env.run_aigit(
        &env.v1_bin,
        &env.repo.repo,
        &["connect", wt1.to_str().unwrap(), "--json"],
    );
    assert_eq!(c1.code, 0, "{} {}", c1.out, c1.err);
    env.settle_setup_events(&env.v1_bin);
    wt1
}

fn assert_registered_to(env: &UpgradeEnv, bin_dir: &Path) {
    assert!(same_canon(
        env.config_local("aigit.agent.registered")
            .as_deref()
            .unwrap(),
        &bin_dir.join(bin_name("aigit-agent")),
    ));
    assert!(same_canon(
        env.config_local("aigit.setup.registered")
            .as_deref()
            .unwrap(),
        &bin_dir.join(bin_name("aigit-setup")),
    ));
}

#[test]
fn cross_dir_upgrade_refreshes_programs_checks_truthfully_and_connects_new_dir() {
    let env = UpgradeEnv::new("path1-live");
    let wt1 = setup_v1_with_wt1(&env);
    assert_registered_to(&env, &env.v1_bin);

    // 模拟旧版仍在盘上但提交号不同，切到 install-v2/bin 并登记额外宿主 demo。
    let v1_log = env.repo.root.join("v1-called.log");
    replace_v1_with_old_stubs(&env, &v1_log);
    let demo_path = env.register_demo();
    let v2_setup = env.v2_bin.join(bin_name("aigit-setup"));

    // 1. 升级前检查：必须暴露旧登记与版本提交不一致，绝不误报 ok:true。
    let chk_before = env.run_setup_bin_project(
        &v2_setup,
        &env.v2_bin,
        &["--only", "agent", "--check", "--json"],
    );
    assert_eq!(chk_before.code, 1, "{}", chk_before.out);
    assert_eq!(chk_before.json["ok"], false);
    assert_eq!(chk_before.json["dir_hook_registered"], false);
    assert_eq!(
        chk_before.json["versions"]["consistent"], false,
        "{}",
        chk_before.out
    );
    let agent_chk = chk_before.json["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "agent")
        .unwrap();
    assert_eq!(agent_chk["ok"], false, "{agent_chk}");

    // 2. 预演：计划刷新 plugin:agent 与 setup:on-event，严格只读。
    let dry = env.run_setup_bin_project(
        &v2_setup,
        &env.v2_bin,
        &["--only", "agent", "--dry-run", "--json"],
    );
    assert_eq!(dry.code, 0, "{} {}", dry.out, dry.err);
    assert_eq!(step(&dry.json, "plugin:agent")["status"], "planned");
    assert_eq!(step(&dry.json, "setup:on-event")["status"], "planned");
    assert_eq!(step(&dry.json, "extra-hosts")["status"], "planned");
    assert_registered_to(&env, &env.v1_bin);
    assert!(!wt1.join(".demo-hook.json").exists());

    // 3. 正式升级：刷新登记到 install-v2/bin、装好 demo、保留显式 demo.path，且旧版零调用。
    let up = env.run_setup_bin_project(&v2_setup, &env.v2_bin, &["--only", "agent", "--json"]);
    assert_eq!(up.code, 0, "{} {}", up.out, up.err);
    assert_eq!(up.json["changed"], true);
    assert_eq!(step(&up.json, "plugin:agent")["status"], "done");
    assert_eq!(step(&up.json, "setup:on-event")["status"], "done");
    assert_eq!(step(&up.json, "extra-hosts")["status"], "done");
    assert_registered_to(&env, &env.v2_bin);
    assert_eq!(
        env.config_local("aigit-agent.host.demo.path").as_deref(),
        Some(demo_path.to_str().unwrap())
    );
    assert!(wt1.join(".demo-hook.json").is_file());
    assert!(!v1_log.exists(), "{:?}", fs::read_to_string(&v1_log));

    // 4. 升级后检查与幂等重跑（此时 `aigit setup` 自身已分派到 v2）。
    let chk_after = env.run_aigit(
        &env.v2_bin,
        &env.repo.repo,
        &["setup", "--project", "--only", "agent", "--check", "--json"],
    );
    assert_eq!(chk_after.code, 0, "{} {}", chk_after.out, chk_after.err);
    assert_eq!(chk_after.json["ok"], true);
    assert_eq!(chk_after.json["dir_hook_registered"], true);
    assert_eq!(chk_after.json["versions"]["consistent"], true);
    assert!(chk_after.json["problems"].as_array().unwrap().is_empty());

    let rerun = env.run_aigit(
        &env.v2_bin,
        &env.repo.repo,
        &["setup", "--project", "--only", "agent", "--json"],
    );
    assert_eq!(rerun.code, 0, "{} {}", rerun.out, rerun.err);
    assert_eq!(rerun.json["changed"], false, "{}", rerun.out);
    assert_eq!(step(&rerun.json, "plugin:agent")["status"], "skip");
    assert_eq!(step(&rerun.json, "setup:on-event")["status"], "skip");

    // 5. 新接入 wt2：dir_connected 分派到新版 aigit-setup，旧版零调用。
    let wt2 = env.repo.root.join("wt2");
    let c2 = env.run_aigit(
        &env.v2_bin,
        &env.repo.repo,
        &["connect", wt2.to_str().unwrap(), "--json"],
    );
    assert_eq!(c2.code, 0, "{} {}", c2.out, c2.err);
    env.settle_setup_events(&env.v2_bin);
    assert!(wt2.join(".demo-hook.json").is_file());
    let agent_st = env.run_aigit(&env.v2_bin, &env.repo.repo, &["agent", "status", "--json"]);
    assert_eq!(agent_st.code, 0, "{} {}", agent_st.out, agent_st.err);
    assert!(!v1_log.exists(), "{:?}", fs::read_to_string(&v1_log));
}

#[test]
fn recovery_after_deleting_old_setup_binary() {
    let env = UpgradeEnv::new("path1-del-setup");
    let _wt1 = setup_v1_with_wt1(&env);
    env.register_demo();
    fs::remove_file(env.v1_bin.join(bin_name("aigit-setup"))).unwrap();
    let v2_setup = env.v2_bin.join(bin_name("aigit-setup"));

    // 1. 与 aigit status 口径一致：双方均报 setup 程序失效。
    let st_bad = env.run_aigit(&env.v2_bin, &env.repo.repo, &["status", "--json"]);
    let setup_st = st_bad.json["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "setup")
        .unwrap();
    assert_eq!(setup_st["ok"], false, "{setup_st}");

    let chk_bad = env.run_setup_bin_project(
        &v2_setup,
        &env.v2_bin,
        &["--only", "agent", "--check", "--json"],
    );
    assert_eq!(chk_bad.code, 1, "{}", chk_bad.out);
    assert_eq!(chk_bad.json["dir_hook_registered"], false);
    assert!(
        chk_bad.json["problems"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p
                .as_str()
                .is_some_and(|s| s.contains("aigit.setup.registered")))
    );

    // 2. 预演计划修复且不改配置；实跑恢复并让 wt3 自动接入 demo。
    let dry = env.run_setup_bin_project(
        &v2_setup,
        &env.v2_bin,
        &["--only", "agent", "--dry-run", "--json"],
    );
    assert_eq!(dry.code, 0, "{} {}", dry.out, dry.err);
    assert_eq!(step(&dry.json, "setup:on-event")["status"], "planned");
    assert_eq!(step(&dry.json, "plugin:agent")["status"], "planned");
    assert!(
        env.config_local("aigit.setup.registered")
            .as_deref()
            .is_some_and(|p| p.contains("install-v1"))
    );

    let fix = env.run_setup_bin_project(&v2_setup, &env.v2_bin, &["--only", "agent", "--json"]);
    assert_eq!(fix.code, 0, "{} {}", fix.out, fix.err);
    assert_registered_to(&env, &env.v2_bin);

    let wt3 = env.repo.root.join("wt3");
    assert_eq!(
        env.run_aigit(
            &env.v2_bin,
            &env.repo.repo,
            &["connect", wt3.to_str().unwrap(), "--json"],
        )
        .code,
        0
    );
    env.settle_setup_events(&env.v2_bin);
    assert!(wt3.join(".demo-hook.json").is_file());
    assert_eq!(
        env.run_aigit(
            &env.v2_bin,
            &env.repo.repo,
            &["setup", "--project", "--only", "agent", "--check", "--json"],
        )
        .code,
        0
    );
}

#[test]
fn recovery_and_remove_after_deleting_entire_old_install_dir() {
    let env = UpgradeEnv::new("path1-del-all");
    assert_eq!(
        env.run_aigit(
            &env.v1_bin,
            &env.repo.repo,
            &["setup", "--only", "agent", "--json"],
        )
        .code,
        0
    );
    fs::remove_dir_all(&env.v1_bin).unwrap();
    let v2_setup = env.v2_bin.join(bin_name("aigit-setup"));
    assert_eq!(
        env.run_setup_bin(
            &v2_setup,
            &env.v2_bin,
            &["--only", "agent", "--check", "--json"],
        )
        .code,
        1
    );
    assert_eq!(
        env.run_setup_bin(&v2_setup, &env.v2_bin, &["--only", "agent", "--json"])
            .code,
        0
    );
    assert_registered_to(&env, &env.v2_bin);
    assert_eq!(
        env.run_aigit(
            &env.v2_bin,
            &env.repo.repo,
            &["setup", "--only", "agent", "--remove", "--json"],
        )
        .code,
        0
    );
}

#[test]
fn own_install_dir_with_stale_path_and_symlink_upgrade_controls() {
    // A. PATH 仍指向 install-v1/bin 时直接调用 install-v2/bin/aigit-setup：
    //    准确识别本安装目录程序并把登记刷新到 install-v2/bin。
    let env = UpgradeEnv::new("own-dir-stale-path");
    assert_eq!(
        env.run_aigit(
            &env.v1_bin,
            &env.repo.repo,
            &["setup", "--only", "agent", "--json"],
        )
        .code,
        0
    );
    let v2_setup = env.v2_bin.join(bin_name("aigit-setup"));

    let dry = env.run_setup_bin(
        &v2_setup,
        &env.v1_bin,
        &["--only", "agent", "--dry-run", "--json"],
    );
    assert_eq!(dry.code, 0, "{} {}", dry.out, dry.err);
    assert_eq!(step(&dry.json, "plugin:agent")["status"], "planned");
    assert_eq!(step(&dry.json, "setup:on-event")["status"], "planned");

    let run = env.run_setup_bin(&v2_setup, &env.v1_bin, &["--only", "agent", "--json"]);
    assert_eq!(run.code, 0, "{} {}", run.out, run.err);
    assert_registered_to(&env, &env.v2_bin);
    let rerun = env.run_setup_bin(&v2_setup, &env.v1_bin, &["--only", "agent", "--json"]);
    assert_eq!(rerun.code, 0, "{} {}", rerun.out, rerun.err);
    assert_eq!(rerun.json["changed"], false);

    // B. 软链稳定目录对照（current -> install-v1 切到 current -> install-v2）：
    //    已接入的稳定软链路径保持不变，--check 通过且重跑跳过。
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let sym = UpgradeEnv::new("symlink-stable");
        let current = sym.repo.root.join("current");
        symlink(sym.v1_bin.parent().unwrap(), &current).unwrap();
        let cur_bin = current.join("bin");

        assert_eq!(
            sym.run_aigit(
                &cur_bin,
                &sym.repo.repo,
                &["setup", "--only", "agent", "--json"],
            )
            .code,
            0
        );
        let expect_agent = cur_bin.join(bin_name("aigit-agent")).display().to_string();
        let expect_setup = cur_bin.join(bin_name("aigit-setup")).display().to_string();
        assert_eq!(
            sym.config_local("aigit.agent.registered").as_deref(),
            Some(expect_agent.as_str())
        );
        assert_eq!(
            sym.config_local("aigit.setup.registered").as_deref(),
            Some(expect_setup.as_str())
        );

        fs::remove_file(&current).unwrap();
        symlink(sym.v2_bin.parent().unwrap(), &current).unwrap();

        let chk = sym.run_aigit(
            &cur_bin,
            &sym.repo.repo,
            &["setup", "--only", "agent", "--check", "--json"],
        );
        assert_eq!(chk.code, 0, "{} {}", chk.out, chk.err);
        let r2 = sym.run_aigit(
            &cur_bin,
            &sym.repo.repo,
            &["setup", "--only", "agent", "--json"],
        );
        assert_eq!(r2.code, 0, "{} {}", r2.out, r2.err);
        assert_eq!(r2.json["changed"], false);
        assert_eq!(
            sym.config_local("aigit.agent.registered").as_deref(),
            Some(expect_agent.as_str())
        );
        assert_eq!(
            sym.config_local("aigit.setup.registered").as_deref(),
            Some(expect_setup.as_str())
        );
    }
}

#[test]
fn failed_refresh_keeps_old_binding_visible_during_install_and_can_retry() {
    let env = UpgradeEnv::new("failed-refresh");
    setup_v1_with_wt1(&env);
    let new_agent = env.v2_bin.join(bin_name("aigit-agent"));
    let observed = env.repo.root.join("during-install");
    aigit_plugin_kit::testing::write_exec(
        &new_agent,
        &format!(
            r#"#!/bin/sh
if [ "$1" = install ]; then
    "$AIGIT_EXE" plugin add agent --status --json >/dev/null || exit 2
    git config --local --get aigit.agent.registered > "{}"
    exit 1
fi
exec "{}" "$@"
"#,
            observed.display(),
            env.agent_bin.display()
        ),
    );
    let new_setup = env.v2_bin.join(bin_name("aigit-setup"));
    let args = ["--only", "agent", "--json"];
    let failed = env.run_setup_bin(&new_setup, &env.v1_bin, &args);
    assert_eq!(failed.code, 1, "{}", failed.out);
    assert_registered_to(&env, &env.v1_bin);
    assert_eq!(
        fs::read_to_string(observed).unwrap().trim(),
        env.config_local("aigit.agent.registered").unwrap()
    );
    aigit_plugin_kit::testing::copy_bin(&env.agent_bin, &new_agent);
    let retry = env.run_setup_bin(&new_setup, &env.v1_bin, &args);
    assert_eq!(retry.code, 0, "{}", retry.out);
    assert_registered_to(&env, &env.v2_bin);
}
