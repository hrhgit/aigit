//! 并行宿主安装与跨工作树反向写入的真实进程屏障回归。

use crate::common::Env;
use crate::harness::{
    DEMO_BLOCK, USER_HEADER, agent_host_setup_payload, demo_setup_payload, exclude_lock_path,
    exclude_text, has_python310, parse_json_output, prepare_demo_copy, release_barrier,
    setup_dual_host_env, spawn_with_stdin,
};
use aigit_plugin_kit::fsutil;
use aigit_plugin_kit::testing::{WAIT_LIMIT, wait_child_output, wait_until};
use std::fs;
use std::time::Duration;

#[test]
#[cfg_attr(not(unix), ignore = "需要 Unix 与 Python 3.10+ 运行真实双宿主竞争回归")]
fn parallel_hosts_via_agent_setup_preserve_both_blocks_and_user_lines() {
    if !has_python310() {
        return;
    }
    let (env, _demo) = setup_dual_host_env("excl-race-parallel");
    let barrier_claude = env.repo.root.join("b-claude");
    let barrier_demo = env.repo.root.join("b-demo");
    let agent_bin = env.repo.bin_dir.join("aigit-agent");
    let payload =
        agent_host_setup_payload("install", &[env.repo.repo.as_path()], &["claude", "demo"]);

    let child = spawn_with_stdin(
        &env,
        &agent_bin,
        &env.repo.repo,
        &["host", "setup"],
        &[
            (
                "AIGIT_SETUP_EXCLUDE_TEST_PAUSE",
                format!("in_lock:{}", barrier_claude.display()),
            ),
            (
                "AIGIT_DEMO_EXCLUDE_TEST_PAUSE",
                format!("after_plan:{}", barrier_demo.display()),
            ),
        ],
        Some(&payload),
    );

    // 两个并行宿主分别持各自的 host 锁：claude 已拿公共 exclude 锁待写，demo 已完成锁外规划并停在加锁前。
    wait_until("claude in_lock barrier", Duration::from_secs(4), || {
        barrier_claude.join("reached").exists()
    });
    wait_until("demo after_plan barrier", Duration::from_secs(4), || {
        barrier_demo.join("reached").exists()
    });

    let lock = exclude_lock_path(&env);
    assert!(
        fsutil::probe_lock_busy(&lock).unwrap(),
        "claude must hold shared info/exclude lock while paused at in_lock"
    );

    // 先放行 demo 让它撞上公共 exclude 锁，再放行 claude 完成落盘并放锁。
    release_barrier(&barrier_demo);
    release_barrier(&barrier_claude);

    let out = wait_child_output("aigit-agent host setup", child, WAIT_LIMIT);
    let json = parse_json_output(&out);
    assert_eq!(
        out.status.code(),
        Some(0),
        "json={json} stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(json["ok"], true, "{json}");

    let text = exclude_text(&env);
    assert!(text.starts_with(USER_HEADER), "user lines lost:\n{text}");
    assert!(
        text.contains("# aigit-setup start\n/.claude/settings.json\n# aigit-setup end\n"),
        "claude/setup block lost:\n{text}"
    );
    assert!(text.contains(DEMO_BLOCK), "demo block lost:\n{text}");
    assert!(!fsutil::probe_lock_busy(&lock).unwrap());

    // 两家只读 check 均报告已安装且完整。
    let chk_payload =
        agent_host_setup_payload("check", &[env.repo.repo.as_path()], &["claude", "demo"]);
    let chk_child = spawn_with_stdin(
        &env,
        &agent_bin,
        &env.repo.repo,
        &["host", "setup"],
        &[],
        Some(&chk_payload),
    );
    let chk_out = wait_child_output("host setup check", chk_child, WAIT_LIMIT);
    let chk_json = parse_json_output(&chk_out);
    assert_eq!(chk_out.status.code(), Some(0), "{chk_json}");
    assert_eq!(chk_json["ok"], true, "{chk_json}");
    assert_eq!(
        chk_json["hosts"][0]["items"][0]["installed"], true,
        "{chk_json}"
    );
    assert_eq!(
        chk_json["hosts"][1]["items"][0]["installed"], true,
        "{chk_json}"
    );
}

#[test]
#[cfg_attr(not(unix), ignore = "需要 Unix 与 Python 3.10+ 运行跨工作树竞争回归")]
fn concurrent_demo_install_and_setup_apply_reverse_order_across_worktrees() {
    if !has_python310() {
        return;
    }
    let env = Env::new("excl-race-worktrees");
    env.copy_host_package("agy");
    env.write_bin("agy", "#!/bin/sh\necho '[]'\n");
    env.repo.init_aigit();
    let wt2 = env.repo.root.join("wt2");
    let conn = env.repo.aigit_raw(
        &env.repo.repo,
        &["connect", wt2.to_str().unwrap()],
        &[],
        None,
    );
    assert_eq!(conn.code, 0, "{} {}", conn.out, conn.err);
    let demo = prepare_demo_copy(&env);
    fs::write(env.repo.repo.join(".git/info/exclude"), USER_HEADER).unwrap();

    let barrier_demo = env.repo.root.join("b-demo-wt");
    let barrier_setup = env.repo.root.join("b-setup-wt");
    let demo_payload = demo_setup_payload("install", &[env.repo.repo.as_path()], &demo);

    // 进程 A（主工作树）：demo 写 # aigit-agent-demo 块，停在锁内。
    let p_demo = spawn_with_stdin(
        &env,
        &demo,
        &env.repo.repo,
        &["setup"],
        &[(
            "AIGIT_DEMO_EXCLUDE_TEST_PAUSE",
            format!("in_lock:{}", barrier_demo.display()),
        )],
        Some(&demo_payload),
    );
    // 进程 B（linked worktree wt2）：aigit-setup 写 # aigit-setup 块（agy），停在锁外规划后。
    let p_setup = spawn_with_stdin(
        &env,
        &env.repo.bin_dir.join("aigit-setup"),
        &wt2,
        &["--project", "--only", "agent", "--json"],
        &[(
            "AIGIT_SETUP_EXCLUDE_TEST_PAUSE",
            format!("after_plan:{}", barrier_setup.display()),
        )],
        None,
    );

    wait_until("demo in_lock barrier", Duration::from_secs(5), || {
        barrier_demo.join("reached").exists()
    });
    wait_until("setup after_plan barrier", Duration::from_secs(10), || {
        barrier_setup.join("reached").exists()
    });

    let lock = exclude_lock_path(&env);
    assert!(
        fsutil::probe_lock_busy(&lock).unwrap(),
        "demo must hold shared common-dir info/exclude lock"
    );

    // 放行 wt2 中的 aigit-setup，再放行主工作树中的 demo；两边共享同一 common-dir 锁。
    release_barrier(&barrier_setup);
    release_barrier(&barrier_demo);

    let out_demo = wait_child_output("demo setup", p_demo, WAIT_LIMIT);
    let out_setup = wait_child_output("aigit-setup", p_setup, WAIT_LIMIT);
    assert_eq!(
        out_demo.status.code(),
        Some(0),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&out_demo.stdout),
        String::from_utf8_lossy(&out_demo.stderr)
    );
    assert_eq!(
        out_setup.status.code(),
        Some(0),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&out_setup.stdout),
        String::from_utf8_lossy(&out_setup.stderr)
    );

    let text = exclude_text(&env);
    assert!(text.starts_with(USER_HEADER), "user lines lost:\n{text}");
    assert!(
        text.contains("# aigit-setup start\n/.agents/plugins/aigit-agent/\n# aigit-setup end\n"),
        "aigit-setup block lost:\n{text}"
    );
    assert!(text.contains(DEMO_BLOCK), "demo block lost:\n{text}");
    assert!(!fsutil::probe_lock_busy(&lock).unwrap());
}
