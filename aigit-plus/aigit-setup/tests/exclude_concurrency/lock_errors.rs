//! 锁忙超时、符号链接锁拒绝与只读预演不建锁的边界回归。

use crate::harness::{
    USER_HEADER, demo_setup_payload, exclude_lock_path, exclude_text, has_python310,
    parse_json_output, setup_dual_host_env, spawn_with_stdin,
};
use aigit_plugin_kit::fsutil;
use aigit_plugin_kit::testing::{WAIT_LIMIT, wait_child_output};
use std::fs;

#[test]
#[cfg_attr(
    not(unix),
    ignore = "需要 Unix 与 Python 3.10+ 运行锁失败与只读边界回归"
)]
fn lock_failure_and_symlink_are_never_ignored_while_readonly_stays_unlocked() {
    if !has_python310() {
        return;
    }
    let (env, demo) = setup_dual_host_env("excl-race-errors");
    let lock = exclude_lock_path(&env);
    assert!(!lock.exists());

    // 1. 只读预演/检查不创建锁文件。
    let dry = env.setup(&["--only", "agent", "--dry-run"]);
    assert_eq!(dry.code, 0, "{} {}", dry.out, dry.err);
    assert!(!lock.exists(), "aigit-setup --dry-run must not create lock");

    let demo_plan = demo_setup_payload("plan", &[env.repo.repo.as_path()], &demo);
    let plan_out = wait_child_output(
        "demo plan",
        spawn_with_stdin(
            &env,
            &demo,
            &env.repo.repo,
            &["setup"],
            &[],
            Some(&demo_plan),
        ),
        WAIT_LIMIT,
    );
    assert_eq!(plan_out.status.code(), Some(0));
    assert!(!lock.exists(), "demo plan must not create lock");

    // 2. 持锁期间只读检查仍可完成，而两个写者都必须超时报错且不改写 info/exclude。
    {
        let _held = fsutil::lock_exclusive_checked(&lock).unwrap();
        let chk = env.setup(&["--only", "agent", "--dry-run"]);
        assert_eq!(chk.code, 0, "{} {}", chk.out, chk.err);
        let plan_while_locked = wait_child_output(
            "demo plan while locked",
            spawn_with_stdin(
                &env,
                &demo,
                &env.repo.repo,
                &["setup"],
                &[],
                Some(&demo_plan),
            ),
            WAIT_LIMIT,
        );
        assert_eq!(plan_while_locked.status.code(), Some(0));

        let demo_install = demo_setup_payload("install", &[env.repo.repo.as_path()], &demo);
        let demo_fail = wait_child_output(
            "demo install timeout",
            spawn_with_stdin(
                &env,
                &demo,
                &env.repo.repo,
                &["setup"],
                &[],
                Some(&demo_install),
            ),
            WAIT_LIMIT,
        );
        assert_ne!(demo_fail.status.code(), Some(0));
        let demo_json = parse_json_output(&demo_fail);
        assert_eq!(demo_json["ok"], false, "{demo_json}");
        assert!(
            demo_json["message"]
                .as_str()
                .unwrap_or("")
                .contains("锁超时"),
            "{demo_json}"
        );

        let setup_fail = env.setup(&["--only", "agent"]);
        assert_ne!(setup_fail.code, 0, "{} {}", setup_fail.out, setup_fail.err);
        assert!(
            setup_fail.out.contains("锁超时") || setup_fail.err.contains("锁超时"),
            "stdout={} stderr={}",
            setup_fail.out,
            setup_fail.err
        );
        assert_eq!(exclude_text(&env), USER_HEADER);
    }

    // 3. 符号链接锁路径必须立即拒绝，不得跟随覆盖。
    fs::remove_file(&lock).unwrap();
    let decoy = env.repo.root.join("decoy-lock");
    fs::write(&decoy, b"decoy").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&decoy, &lock).unwrap();

    let demo_install = demo_setup_payload("install", &[env.repo.repo.as_path()], &demo);
    let demo_sym = wait_child_output(
        "demo symlink lock",
        spawn_with_stdin(
            &env,
            &demo,
            &env.repo.repo,
            &["setup"],
            &[],
            Some(&demo_install),
        ),
        WAIT_LIMIT,
    );
    assert_ne!(demo_sym.status.code(), Some(0));
    let demo_sym_json = parse_json_output(&demo_sym);
    assert!(
        demo_sym_json["message"]
            .as_str()
            .unwrap_or("")
            .contains("符号链接"),
        "{demo_sym_json}"
    );

    let setup_sym = env.setup(&["--only", "agent"]);
    assert_ne!(setup_sym.code, 0);
    assert!(
        setup_sym.out.contains("符号链接") || setup_sym.err.contains("符号链接"),
        "stdout={} stderr={}",
        setup_sym.out,
        setup_sym.err
    );
    assert_eq!(exclude_text(&env), USER_HEADER);
    assert_eq!(fs::read(&decoy).unwrap(), b"decoy");
}
