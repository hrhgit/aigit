//! 集成测试：用户自定义的第三方命令、显式 `aigit.pluginPath`、独立目录/全局 git 配置覆盖
//! 以及损坏/版本不匹配自定义覆盖的正反例（纯本地临时仓库与隔离家目录）。

use crate::common::step;
use crate::common::upgrade::{UpgradeEnv, bin_name};
use aigit_plugin_kit::testing::write_exec;
use std::fs;
use std::path::Path;

fn write_wrapper(dst: &Path, real: &Path) {
    write_exec(
        dst,
        &format!("#!/bin/sh\nexec \"{}\" \"$@\"\n", real.display()),
    );
}

#[test]
fn custom_wrappers_third_party_plugins_and_explicit_paths_are_not_migrated() {
    let env = UpgradeEnv::new("custom-positive");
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

    // 1. 第三方插件登记 + 额外宿主显式 path + 非标准文件名包装命令（agent 与 setup 各自验证）。
    let third = env.repo.root.join("thirdparty").join("aigit-custombot");
    write_exec(&third, "#!/bin/sh\nexit 0\n");
    env.repo.git(
        &env.repo.repo,
        &["config", "--local", "--add", "aigit.onEvent", "custombot"],
    );
    env.set_local("aigit.custombot.program", third.to_str().unwrap());
    let demo_path = env.register_demo();

    let custom_agent = env.repo.root.join("wrappers").join("my-agent-wrapper");
    write_wrapper(&custom_agent, &env.agent_bin);
    env.set_local("aigit.agent.program", custom_agent.to_str().unwrap());

    // 升级时 setup 迁移到 v2，自定义 agent、第三方插件与 demo path 原样保留。
    let dry = env.run_setup_bin_project(
        &v2_setup,
        &env.v2_bin,
        &["--only", "agent", "--dry-run", "--json"],
    );
    assert_eq!(dry.code, 0, "{} {}", dry.out, dry.err);
    assert_eq!(step(&dry.json, "plugin:agent")["status"], "skip");
    assert_eq!(step(&dry.json, "setup:on-event")["status"], "planned");

    let run = env.run_setup_bin_project(&v2_setup, &env.v2_bin, &["--only", "agent", "--json"]);
    assert_eq!(run.code, 0, "{} {}", run.out, run.err);
    assert_eq!(step(&run.json, "plugin:agent")["status"], "skip");
    assert_eq!(step(&run.json, "setup:on-event")["status"], "done");
    assert_eq!(
        env.config_local("aigit.agent.program").as_deref(),
        Some(custom_agent.to_str().unwrap())
    );
    assert_eq!(
        env.config_local("aigit.custombot.program").as_deref(),
        Some(third.to_str().unwrap())
    );
    assert_eq!(
        env.config_local("aigit-agent.host.demo.path").as_deref(),
        Some(demo_path.to_str().unwrap())
    );
    assert_eq!(
        env.run_aigit(
            &env.v2_bin,
            &env.repo.repo,
            &["setup", "--project", "--only", "agent", "--check", "--json"],
        )
        .code,
        0
    );

    // 2. 自定义 setup 包装同样不被覆盖，--check 通过。
    let custom_setup = env.repo.root.join("wrappers").join("my-setup-wrapper");
    write_wrapper(&custom_setup, &env.setup_bin);
    env.set_local("aigit.setup.program", custom_setup.to_str().unwrap());
    let r_setup = env.run_setup_bin_project(&v2_setup, &env.v2_bin, &["--only", "agent", "--json"]);
    assert_eq!(r_setup.code, 0, "{} {}", r_setup.out, r_setup.err);
    assert_eq!(step(&r_setup.json, "setup:on-event")["status"], "skip");
    assert_eq!(
        env.config_local("aigit.setup.program").as_deref(),
        Some(custom_setup.to_str().unwrap())
    );
    assert_eq!(
        env.run_setup_bin_project(
            &v2_setup,
            &env.v2_bin,
            &["--only", "agent", "--check", "--json"],
        )
        .code,
        0
    );
}

#[test]
fn standalone_dir_plugin_path_and_global_config_overrides_are_preserved() {
    let env = UpgradeEnv::new("custom-paths");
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

    // 1. 独立目录同名覆盖（无同级 aigit/hosts，不与 setup 同目录）不迁移。
    let standalone = env
        .repo
        .root
        .join("standalone")
        .join(bin_name("aigit-agent"));
    write_wrapper(&standalone, &env.agent_bin);
    env.set_local("aigit.agent.program", standalone.to_str().unwrap());
    let r_stand = env.run_setup_bin(&v2_setup, &env.v2_bin, &["--only", "agent", "--json"]);
    assert_eq!(r_stand.code, 0, "{} {}", r_stand.out, r_stand.err);
    assert_eq!(step(&r_stand.json, "plugin:agent")["status"], "skip");
    assert_eq!(
        env.config_local("aigit.agent.program").as_deref(),
        Some(standalone.to_str().unwrap())
    );

    // 2. 显式 aigit.pluginPath 优先于本安装目录，不迁移到 install-v2/bin。
    let pdir = env.repo.root.join("explicit-plugins");
    let pinned = pdir.join(bin_name("aigit-agent"));
    write_wrapper(&pinned, &env.agent_bin);
    env.repo.git(
        &env.repo.repo,
        &[
            "config",
            "--local",
            "--add",
            "aigit.pluginPath",
            pdir.to_str().unwrap(),
        ],
    );
    env.set_local("aigit.agent.program", pinned.to_str().unwrap());
    let r_pp = env.run_setup_bin(&v2_setup, &env.v2_bin, &["--only", "agent", "--json"]);
    assert_eq!(r_pp.code, 0, "{} {}", r_pp.out, r_pp.err);
    assert_eq!(step(&r_pp.json, "plugin:agent")["status"], "skip");
    assert_eq!(
        env.config_local("aigit.agent.program").as_deref(),
        Some(pinned.to_str().unwrap())
    );

    // 3. 隔离的全局 git 配置（GIT_CONFIG_GLOBAL）显式覆盖：首次与重跑都不写本地遮蔽。
    let env_g = UpgradeEnv::new("custom-global");
    let global_agent = env_g
        .repo
        .root
        .join("global-bin")
        .join(bin_name("aigit-agent"));
    write_wrapper(&global_agent, &env_g.agent_bin);
    env_g.repo.append_gitconfig(&format!(
        "[aigit \"agent\"]\n\tprogram = {}\n",
        global_agent.display()
    ));
    let v2_setup_g = env_g.v2_bin.join(bin_name("aigit-setup"));
    let rg = env_g.run_setup_bin(&v2_setup_g, &env_g.v2_bin, &["--only", "agent", "--json"]);
    assert_eq!(rg.code, 0, "{} {}", rg.out, rg.err);
    assert_eq!(
        env_g.config_local("aigit.agent.program"),
        None,
        "must not write local aigit.agent.program shadowing global override"
    );
    assert_eq!(
        env_g
            .run_setup_bin(
                &v2_setup_g,
                &env_g.v2_bin,
                &["--only", "agent", "--check", "--json"],
            )
            .code,
        0
    );
}

#[test]
fn broken_or_mismatched_custom_overrides_fail_loudly_without_overwriting() {
    let env = UpgradeEnv::new("custom-negative");
    assert_eq!(
        env.run_aigit(
            &env.v2_bin,
            &env.repo.repo,
            &["setup", "--only", "agent", "--json"],
        )
        .code,
        0
    );
    let v2_setup = env.v2_bin.join(bin_name("aigit-setup"));

    // 1. 反例：自定义包装返回不兼容版本 -> setup 不迁移，--check 实探该包装并报版本不一致。
    let bad_ver = env.repo.root.join("wrappers").join("my-old-agent");
    write_exec(
        &bad_ver,
        &format!(
            "#!/bin/sh\nif [ \"${{1:-}}\" = \"--version\" ]; then printf '{{\"name\":\"aigit-agent\",\"version\":\"0.1.0\"}}\\n'; exit 0; fi\nexec \"{}\" \"$@\"\n",
            env.agent_bin.display()
        ),
    );
    env.set_local("aigit.agent.program", bad_ver.to_str().unwrap());
    let chk_ver = env.run_setup_bin(
        &v2_setup,
        &env.v2_bin,
        &["--only", "agent", "--check", "--json"],
    );
    assert_eq!(chk_ver.code, 1, "{}", chk_ver.out);
    assert_eq!(chk_ver.json["versions"]["consistent"], false);
    assert_eq!(
        env.run_setup_bin(&v2_setup, &env.v2_bin, &["--only", "agent", "--json"])
            .code,
        0
    );
    assert_eq!(
        env.config_local("aigit.agent.program").as_deref(),
        Some(bad_ver.to_str().unwrap())
    );

    // 2. 反例：自定义 agent 包装被删 -> --check 报错、--dry-run 阻塞、setup 失败且不覆写配置。
    fs::remove_file(&bad_ver).unwrap();
    assert_eq!(
        env.run_setup_bin(
            &v2_setup,
            &env.v2_bin,
            &["--only", "agent", "--check", "--json"],
        )
        .code,
        1
    );
    let dry_gone = env.run_setup_bin(
        &v2_setup,
        &env.v2_bin,
        &["--only", "agent", "--dry-run", "--json"],
    );
    assert_eq!(dry_gone.code, 1, "{}", dry_gone.out);
    assert_eq!(step(&dry_gone.json, "plugin:agent")["status"], "blocked");
    assert_eq!(
        env.run_setup_bin(&v2_setup, &env.v2_bin, &["--only", "agent", "--json"])
            .code,
        1
    );
    assert_eq!(
        env.config_local("aigit.agent.program").as_deref(),
        Some(bad_ver.to_str().unwrap())
    );

    // 3. 反例：自定义 setup 包装被删 -> 同样阻塞并保留原配置。
    let v2_agent = env.v2_bin.join(bin_name("aigit-agent"));
    env.set_local("aigit.agent.program", v2_agent.to_str().unwrap());
    let gone_setup = env.repo.root.join("wrappers").join("deleted-setup-wrapper");
    env.set_local("aigit.setup.program", gone_setup.to_str().unwrap());
    let dry_s = env.run_setup_bin(
        &v2_setup,
        &env.v2_bin,
        &["--only", "agent", "--dry-run", "--json"],
    );
    assert_eq!(dry_s.code, 1, "{}", dry_s.out);
    assert_eq!(step(&dry_s.json, "setup:on-event")["status"], "blocked");
    assert_eq!(
        env.run_setup_bin(&v2_setup, &env.v2_bin, &["--only", "agent", "--json"])
            .code,
        1
    );
    assert_eq!(
        env.config_local("aigit.setup.program").as_deref(),
        Some(gone_setup.to_str().unwrap())
    );
}

#[test]
fn install_does_not_temporarily_shadow_a_global_program() {
    let env = UpgradeEnv::new("observe-global");
    let observed = env.repo.root.join("after-add");
    let wrapper = env.repo.root.join("wrappers").join("agent");
    write_exec(
        &wrapper,
        &format!(
            r#"#!/bin/sh
"{}" "$@" || exit $?
if [ "$1" = install ]; then
    git config --local --get aigit.agent.program > "{}" || :
fi
"#,
            env.agent_bin.display(),
            observed.display()
        ),
    );
    env.repo.append_gitconfig(&format!(
        "[aigit \"agent\"]\n\tprogram = {}\n",
        wrapper.display()
    ));
    let run = env.run_aigit(
        &env.v2_bin,
        &env.repo.repo,
        &["setup", "--only", "agent", "--json"],
    );
    assert_eq!(run.code, 0, "{} {}", run.out, run.err);
    assert_eq!(env.config_local("aigit.agent.program"), None);
    assert_eq!(fs::read_to_string(observed).unwrap(), "");
}

#[test]
fn deleted_standalone_standard_name_is_not_owned_by_setup() {
    let env = UpgradeEnv::new("broken-standalone");
    let pin = env.repo.root.join("my-tools").join(bin_name("aigit-agent"));
    env.set_local("aigit.agent.program", pin.to_str().unwrap());
    let setup = env.v2_bin.join(bin_name("aigit-setup"));
    for args in [
        vec!["--only", "agent", "--dry-run", "--json"],
        vec!["--only", "agent", "--json"],
    ] {
        let run = env.run_setup_bin(&setup, &env.v2_bin, &args);
        assert_eq!(run.code, 1, "{}", run.out);
        let expected = if args.contains(&"--dry-run") {
            "blocked"
        } else {
            "failed"
        };
        assert_eq!(step(&run.json, "plugin:agent")["status"], expected);
        assert_eq!(env.config_local("aigit-setup.role"), None);
        assert_eq!(
            env.config_local("aigit.agent.program").as_deref(),
            pin.to_str()
        );
    }
}
