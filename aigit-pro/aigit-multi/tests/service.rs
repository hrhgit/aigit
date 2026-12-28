//! 接入选项和安装重跑。用隔离的用户服务目录及管理器，不登记到运行测试的用户。
#![cfg(target_os = "linux")]
use crate::common::{Cluster, MULTI, ManagedChild, WAIT_LIMIT, wait_until};
use std::fs;

#[test]
fn one_command_previews_installs_repeats_and_removes_the_login_service() {
    let c = Cluster::new("user-service", &["a", "b"]);
    let a = &c.machines[0];
    let cfg = a.inner.root.join("xdg");
    let env = [("XDG_CONFIG_HOME", cfg.to_str().unwrap())];
    a.inner.write_exec(
        a.inner.bin_dir.join("systemctl"),
        "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"$XDG_CONFIG_HOME/operations\"\n",
    );
    a.inner.git(
        a.repo(),
        &[
            "remote",
            "add",
            "lan",
            c.machines[1].repo().to_str().unwrap(),
        ],
    );
    let mut args = vec![
        "install",
        "origin",
        "--json",
        "--service",
        "--notify",
        "--also",
        "lan",
        "--also",
        "lan",
        "--dry-run",
    ];
    let dry = a.multi_env(&args, &env);
    assert_eq!(dry.code, 0, "{dry:?}");
    assert_eq!(dry.json["service"], true);
    assert_eq!(dry.json["notify"], true);
    assert_eq!(dry.json["also"], serde_json::json!(["lan"]));
    assert!(!cfg.exists());
    args.pop();
    let installed = a.multi_env(&args, &env);
    assert_eq!(installed.code, 0, "{installed:?}");
    assert_eq!(installed.json["also"], dry.json["also"]);
    let path = fs::read_dir(cfg.join("systemd/user"))
        .unwrap()
        .find(|entry| entry.as_ref().unwrap().path().extension().unwrap() == "service")
        .unwrap()
        .unwrap()
        .path();
    let generated = fs::read_to_string(&path).unwrap();
    assert!(generated.contains("run --login"));
    let timer = fs::read_to_string(path.with_extension("timer")).unwrap();
    assert!(timer.contains("OnUnitInactiveSec=60s"));
    assert!(generated.contains(a.repo().to_str().unwrap()));
    assert_eq!(a.status_json()["service"], true);
    // 模拟定时任务在原后台进程被杀后再次启动，不发本机事件。
    let old = a.daemon_pid().unwrap();
    assert!(aigit_plugin_kit::platform::kill_pid(old));
    wait_until("旧同步程序放锁", WAIT_LIMIT, || {
        !a.status_json()["running"].as_bool().unwrap()
    });
    let mut cmd = a.inner.command(MULTI, a.repo());
    let login = ManagedChild::spawn(
        cmd.args(["run", "--login"])
            .env("AIGIT_EXE", &a.inner.aigit),
    );
    wait_until("登录任务接手", WAIT_LIMIT, || {
        a.daemon_pid() == login.id()
    });
    assert_ne!(login.id(), Some(old));
    let again = a.multi_env(&args, &env);
    assert_eq!(again.code, 0, "{again:?}");
    assert_eq!(again.json["changed"], false);
    a.stop_sync();
    assert!(
        login
            .wait_output("暂停后释放登录任务", WAIT_LIMIT)
            .status
            .success()
    );
    assert_eq!(a.multi(&["run", "--login"]).code, 0);
    assert_eq!(a.status_json()["running"], false);
    a.start_sync();
    fs::write(&path, "user file").unwrap();
    let off = a.multi_env(&["uninstall", "--json"], &env);
    assert_eq!(off.json["error"], "service");
    assert_eq!(fs::read_to_string(&path).unwrap(), "user file");
    fs::write(&path, generated).unwrap();
    let off = a.multi_env(&["uninstall", "--json"], &env);
    assert_eq!(off.code, 0, "{off:?}");
    assert!(!path.exists());
    assert!(!path.with_extension("timer").exists());
    let calls = fs::read_to_string(cfg.join("operations")).unwrap();
    assert!(calls.contains("--user enable --now aigit-multi-"));
    assert!(calls.contains("--user disable --now aigit-multi-"));
    c.stop_and_assert_clean();
}
