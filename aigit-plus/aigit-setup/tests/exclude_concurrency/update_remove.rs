//! 更新/移除双向并发组合与同 `# aigit-setup` 块并发重算的真实进程屏障回归。

use crate::common::{Env, MERGING_CLAUDE};
use crate::harness::{
    DEMO_BLOCK, USER_HEADER, demo_setup_payload, exclude_text, has_python310, host_setup_payload,
    release_barrier, setup_dual_host_env, spawn_with_stdin,
};
use aigit_plugin_kit::testing::{WAIT_LIMIT, wait_child_output, wait_until};
use std::fs;
use std::time::Duration;

#[test]
#[cfg_attr(not(unix), ignore = "需要 Unix 与 Python 3.10+ 运行更新/移除并发回归")]
fn concurrent_update_and_remove_preserve_surviving_block_and_user_lines() {
    if !has_python310() {
        return;
    }
    let (env, demo) = setup_dual_host_env("excl-race-update-remove");
    let claude_adapter = env.repo.bin_dir.join("aigit-agent-claude");

    // 先单独装好 demo，使 info/exclude 已有用户行 + demo 块。
    let init_demo = demo_setup_payload("install", &[env.repo.repo.as_path()], &demo);
    let init_out = wait_child_output(
        "demo initial install",
        spawn_with_stdin(
            &env,
            &demo,
            &env.repo.repo,
            &["setup"],
            &[],
            Some(&init_demo),
        ),
        WAIT_LIMIT,
    );
    assert_eq!(init_out.status.code(), Some(0));
    assert!(exclude_text(&env).contains(DEMO_BLOCK));

    // 方向 1：claude 新增 # aigit-setup（停在 in_lock），同时 demo 移除 # aigit-agent-demo（停在 after_plan）。
    let b_add = env.repo.root.join("b-dir1-add");
    let b_rm = env.repo.root.join("b-dir1-rm");
    let claude_install = host_setup_payload(
        "claude",
        "install",
        &[env.repo.repo.as_path()],
        &claude_adapter,
    );
    let demo_remove = demo_setup_payload("remove", &[env.repo.repo.as_path()], &demo);

    let p_add = spawn_with_stdin(
        &env,
        &claude_adapter,
        &env.repo.repo,
        &["setup"],
        &[(
            "AIGIT_SETUP_EXCLUDE_TEST_PAUSE",
            format!("in_lock:{}", b_add.display()),
        )],
        Some(&claude_install),
    );
    let p_rm = spawn_with_stdin(
        &env,
        &demo,
        &env.repo.repo,
        &["setup"],
        &[(
            "AIGIT_DEMO_EXCLUDE_TEST_PAUSE",
            format!("after_plan:{}", b_rm.display()),
        )],
        Some(&demo_remove),
    );

    wait_until("claude install in_lock", Duration::from_secs(5), || {
        b_add.join("reached").exists()
    });
    wait_until("demo remove after_plan", Duration::from_secs(5), || {
        b_rm.join("reached").exists()
    });
    release_barrier(&b_rm);
    release_barrier(&b_add);

    let out_add = wait_child_output("claude install", p_add, WAIT_LIMIT);
    let out_rm = wait_child_output("demo remove", p_rm, WAIT_LIMIT);
    assert_eq!(
        out_add.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out_add.stdout)
    );
    assert_eq!(
        out_rm.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out_rm.stdout)
    );

    let mid = exclude_text(&env);
    assert!(
        mid.starts_with(USER_HEADER),
        "user lines lost after dir1:\n{mid}"
    );
    assert!(
        mid.contains("# aigit-setup start\n/.claude/settings.json\n# aigit-setup end\n"),
        "claude block was wiped by concurrent demo remove:\n{mid}"
    );
    assert!(
        !mid.contains("# aigit-agent-demo start"),
        "demo block not removed:\n{mid}"
    );

    // 方向 2：claude 移除 # aigit-setup（停在 in_lock），同时 demo 新增 # aigit-agent-demo（停在 after_plan）。
    let b_rm2 = env.repo.root.join("b-dir2-rm");
    let b_add2 = env.repo.root.join("b-dir2-add");
    let claude_remove = host_setup_payload(
        "claude",
        "remove",
        &[env.repo.repo.as_path()],
        &claude_adapter,
    );
    let demo_install = demo_setup_payload("install", &[env.repo.repo.as_path()], &demo);

    let p_rm2 = spawn_with_stdin(
        &env,
        &claude_adapter,
        &env.repo.repo,
        &["setup"],
        &[(
            "AIGIT_SETUP_EXCLUDE_TEST_PAUSE",
            format!("in_lock:{}", b_rm2.display()),
        )],
        Some(&claude_remove),
    );
    let p_add2 = spawn_with_stdin(
        &env,
        &demo,
        &env.repo.repo,
        &["setup"],
        &[(
            "AIGIT_DEMO_EXCLUDE_TEST_PAUSE",
            format!("after_plan:{}", b_add2.display()),
        )],
        Some(&demo_install),
    );

    wait_until("claude remove in_lock", Duration::from_secs(5), || {
        b_rm2.join("reached").exists()
    });
    wait_until("demo install after_plan", Duration::from_secs(5), || {
        b_add2.join("reached").exists()
    });
    release_barrier(&b_add2);
    release_barrier(&b_rm2);

    let out_rm2 = wait_child_output("claude remove", p_rm2, WAIT_LIMIT);
    let out_add2 = wait_child_output("demo install", p_add2, WAIT_LIMIT);
    assert_eq!(
        out_rm2.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out_rm2.stdout)
    );
    assert_eq!(
        out_add2.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out_add2.stdout)
    );

    let end = exclude_text(&env);
    assert!(
        end.starts_with(USER_HEADER),
        "user lines lost after dir2:\n{end}"
    );
    assert!(
        !end.contains("# aigit-setup start"),
        "setup block not removed:\n{end}"
    );
    assert!(
        end.contains(DEMO_BLOCK),
        "demo block was wiped by concurrent claude remove:\n{end}"
    );
}

#[test]
#[cfg_attr(not(unix), ignore = "需要 Unix 环境运行同块并发重算回归")]
fn concurrent_setup_and_claude_preserve_both_setup_block_roots() {
    let env = Env::new("excl-race-same-block");
    env.copy_host_package("agy");
    env.copy_host_package("claude");
    env.write_bin("agy", "#!/bin/sh\necho '[]'\n");
    // 只给独立的 aigit-agent-claude 进程暴露假 claude CLI，确保 aigit-setup 进程只规划 agy 路径。
    let claude_bin_dir = env.repo.root.join("claude-only-bin");
    fs::create_dir_all(&claude_bin_dir).unwrap();
    let fake_claude = claude_bin_dir.join("claude");
    fs::write(&fake_claude, MERGING_CLAUDE).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&fake_claude, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let claude_path_env = std::env::join_paths(
        std::iter::once(claude_bin_dir).chain(std::env::split_paths(&env.path_env)),
    )
    .unwrap()
    .to_string_lossy()
    .into_owned();

    env.repo.init_aigit();
    let claude_adapter = env.repo.bin_dir.join("aigit-agent-claude");
    fs::write(env.repo.repo.join(".git/info/exclude"), USER_HEADER).unwrap();

    let b_setup = env.repo.root.join("b-same-setup");
    let b_claude = env.repo.root.join("b-same-claude");
    let claude_install = host_setup_payload(
        "claude",
        "install",
        &[env.repo.repo.as_path()],
        &claude_adapter,
    );

    // 进程 A（aigit-setup，只管 agy）：写 /.agents/plugins/aigit-agent/，停在 in_lock。
    // 进程 B（aigit-agent-claude）：在锁外读到空块、规划 /.claude/settings.json，停在 after_plan。
    let p_setup = spawn_with_stdin(
        &env,
        &env.repo.bin_dir.join("aigit-setup"),
        &env.repo.repo,
        &["--project", "--only", "agent", "--json"],
        &[(
            "AIGIT_SETUP_EXCLUDE_TEST_PAUSE",
            format!("in_lock:{}", b_setup.display()),
        )],
        None,
    );
    let p_claude = spawn_with_stdin(
        &env,
        &claude_adapter,
        &env.repo.repo,
        &["setup"],
        &[
            ("PATH", claude_path_env),
            (
                "AIGIT_SETUP_EXCLUDE_TEST_PAUSE",
                format!("after_plan:{}", b_claude.display()),
            ),
        ],
        Some(&claude_install),
    );

    wait_until("setup in_lock barrier", Duration::from_secs(10), || {
        b_setup.join("reached").exists()
    });
    wait_until("claude after_plan barrier", Duration::from_secs(10), || {
        b_claude.join("reached").exists()
    });
    release_barrier(&b_claude);
    release_barrier(&b_setup);

    let out_setup = wait_child_output("aigit-setup", p_setup, WAIT_LIMIT);
    let out_claude = wait_child_output("aigit-agent-claude", p_claude, WAIT_LIMIT);
    assert_eq!(
        out_setup.status.code(),
        Some(0),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&out_setup.stdout),
        String::from_utf8_lossy(&out_setup.stderr)
    );
    assert_eq!(
        out_claude.status.code(),
        Some(0),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&out_claude.stdout),
        String::from_utf8_lossy(&out_claude.stderr)
    );

    let text = exclude_text(&env);
    assert!(text.starts_with(USER_HEADER), "user lines lost:\n{text}");
    assert!(
        text.contains("/.agents/plugins/aigit-agent/"),
        "agy line lost:\n{text}"
    );
    assert!(
        text.contains("/.claude/settings.json"),
        "claude line lost:\n{text}"
    );
}
