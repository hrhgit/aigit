//! 控制线程唤醒、`/tmp` 安全校验与 `cow connect` 回滚/追赶回归测试（覆盖 S17–S20）。
//! 没有 FUSE 时跳过。

#![cfg(target_os = "linux")]

mod common;

use aigit_readfs::Mount;
use common::{
    MountCleanup, Scratch, aigit, fuse_or_skip, git, git_env as env, init_cow_repo, mounted,
    mounts_under, parse_json as json, readfs, spawn_cow_mount,
};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

/// S17：控制套接字文件被删或层目录被移走后，`SIGTERM` 必须在短时间内干净退出并卸载（不死锁在 `Control::drop`）。
#[test]
fn s17_sigterm_unmounts_after_control_socket_deleted_or_layer_moved() {
    if !fuse_or_skip("s17_sigterm_unmounts_after_control_socket_deleted_or_layer_moved") {
        return;
    }
    let lab = Scratch::new("s17-drop-deadlock");
    lab.write("lower/a.txt", "a\n");
    let lower = lab.path("lower");

    // 情形 A：删掉控制套接字文件后发 SIGTERM。
    let layer_a = lab.path("layer-a");
    let mp_a = lab.path("mp-a");
    let (mut guard_a, _) = spawn_cow_mount(&lower, &layer_a, &mp_a);
    let mp_a_canon = guard_a.mp.clone();
    let ctl_a = layer_a.join("run/ctl");
    assert!(ctl_a.exists(), "预期控制套接字位于 {}", ctl_a.display());
    std::fs::remove_file(&ctl_a).unwrap();

    let child_a = guard_a.child.as_mut().unwrap();
    let _ = Command::new("kill")
        .args(["-TERM", &child_a.id().to_string()])
        .status();
    let deadline = Instant::now() + Duration::from_secs(3);
    let exited_a = loop {
        if let Some(st) = child_a.try_wait().unwrap() {
            break Some(st);
        }
        if Instant::now() >= deadline {
            break None;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let still_mounted_a = mounted(&mp_a_canon);
    drop(guard_a);
    assert!(
        exited_a.is_some(),
        "S17：删掉控制套接字后 SIGTERM 超过 3 秒仍卡死在 Control::drop"
    );
    assert!(
        !still_mounted_a,
        "S17：删掉控制套接字后 SIGTERM 必须完成卸载"
    );

    // 情形 B：整棵层目录被 mv 走后发 SIGTERM。
    let layer_b = lab.path("layer-b");
    let layer_b_moved = lab.path("layer-b-moved");
    let mp_b = lab.path("mp-b");
    let (mut guard_b, _) = spawn_cow_mount(&lower, &layer_b, &mp_b);
    let mp_b_canon = guard_b.mp.clone();
    std::fs::rename(&layer_b, &layer_b_moved).unwrap();

    let child_b = guard_b.child.as_mut().unwrap();
    let _ = Command::new("kill")
        .args(["-TERM", &child_b.id().to_string()])
        .status();
    let deadline = Instant::now() + Duration::from_secs(3);
    let exited_b = loop {
        if let Some(st) = child_b.try_wait().unwrap() {
            break Some(st);
        }
        if Instant::now() >= deadline {
            break None;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let still_mounted_b = mounted(&mp_b_canon);
    drop(guard_b);
    assert!(
        exited_b.is_some(),
        "S17：层目录被 mv 走后 SIGTERM 超过 3 秒仍卡死"
    );
    assert!(
        !still_mounted_b,
        "S17：层目录被 mv 走后 SIGTERM 必须完成卸载"
    );
}

/// S18：共享 `/tmp` 下 `create_private_dir` 与控制套接字连接必须校验符号链接与过宽权限（0777/0755），不对就拒绝。
#[test]
fn s18_private_dir_rejects_symlink_and_group_or_world_permissions() {
    if !fuse_or_skip("s18_private_dir_rejects_symlink_and_group_or_world_permissions") {
        return;
    }
    let lab = Scratch::new("s18-priv-dir");
    lab.write("src/a.txt", "a\n");
    let src = lab.path("src");
    // SAFETY: geteuid 不会失败。
    let uid = unsafe { libc::geteuid() };

    // 1. 预置符号链接指向别处目录：必须拒绝，绝不能跟随进入攻击者目录。
    let tmp_sym = lab.path("tmp-sym");
    let attacker = lab.path("attacker-target");
    std::fs::create_dir_all(&tmp_sym).unwrap();
    std::fs::create_dir_all(&attacker).unwrap();
    std::os::unix::fs::symlink(&attacker, tmp_sym.join(format!("aigit-readfs-{uid}"))).unwrap();

    let out_sym = readfs()
        .env("TMPDIR", &tmp_sym)
        .args(["run", "--dir"])
        .arg(&src)
        .args(["--", "true"])
        .output()
        .unwrap();
    assert!(
        !out_sym.status.success(),
        "S18：私有目录是符号链接时必须拒绝：stdout={}",
        String::from_utf8_lossy(&out_sym.stdout)
    );
    assert!(
        std::fs::read_dir(&attacker).unwrap().next().is_none(),
        "S18：不能在符号链接目标目录里建任何文件或挂载槽位"
    );

    // 2. 预置 0777 与 0755 目录：存在组/其他用户权限时必须拒绝。
    for (tag, mode) in [("tmp-777", 0o777u32), ("tmp-755", 0o755u32)] {
        let tmp_bad = lab.path(tag);
        let priv_dir = tmp_bad.join(format!("aigit-readfs-{uid}"));
        std::fs::create_dir_all(&priv_dir).unwrap();
        std::fs::set_permissions(&priv_dir, std::fs::Permissions::from_mode(mode)).unwrap();

        let out_bad = readfs()
            .env("TMPDIR", &tmp_bad)
            .args(["run", "--dir"])
            .arg(&src)
            .args(["--", "true"])
            .output()
            .unwrap();
        assert!(
            !out_bad.status.success(),
            "S18：权限 {mode:o} 的私有目录必须拒绝：stdout={}",
            String::from_utf8_lossy(&out_bad.stdout)
        );
    }

    // 3. 控制套接字父目录被改成 0755 时，客户端必须拒绝连接控制套接字。
    lab.write("l1/f.txt", "f\n");
    lab.write("l2/f.txt", "f2\n");
    let layer = lab.path("sock-layer");
    let mp = lab.path("sock-mp");
    let (guard, _) = spawn_cow_mount(&lab.path("l1"), &layer, &mp);
    let run_dir = layer.join("run");
    std::fs::set_permissions(&run_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    let bad_swap = readfs()
        .args(["cow", "swap", "--layer"])
        .arg(&layer)
        .arg("--lower")
        .arg(lab.path("l2"))
        .args(["--path", "f.txt"])
        .output()
        .unwrap();
    // 恢复 0700 让守护干净卸载。
    std::fs::set_permissions(&run_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    drop(guard);
    assert!(
        !bad_swap.status.success(),
        "S18：控制套接字父目录权限过宽（0755）时必须拒绝连接：{}",
        String::from_utf8_lossy(&bad_swap.stdout)
    );
}

/// S19：`cow connect --layer` 不能破坏已有活层；中途失败回滚必须清干净新建的自定义 `--layer`。
#[test]
fn s19_cow_connect_protects_live_layer_and_cleans_custom_layer_on_rollback() {
    if !fuse_or_skip("s19_cow_connect_protects_live_layer_and_cleans_custom_layer_on_rollback") {
        return;
    }
    let lab = Scratch::new("s19-connect-layer");
    let repo = init_cow_repo(&lab);

    // 情形 A：对正在挂着的独立层跑 `cow connect --layer <活层>`：绝不能截断 mount.log 或写入 tree/.git。
    lab.write("standalone-lower/f.txt", "f\n");
    let live_layer = lab.path("live-layer");
    let live_mp = lab.path("live-mp");
    let live_mount = Mount::cow_at(lab.path("standalone-lower"), &live_layer, &live_mp).unwrap();
    let sentinel_log = live_layer.join("mount.log");
    std::fs::write(&sentinel_log, "KEEP-SENTINEL-LOG\n").unwrap();

    let mut bad_connect = readfs();
    bad_connect
        .current_dir(&repo)
        .args(["cow", "connect"])
        .arg(lab.path("wt-conflict"))
        .arg("--layer")
        .arg(&live_layer);
    let out_a = env(&lab, &mut bad_connect).output().unwrap();
    let log_after = std::fs::read_to_string(&sentinel_log).unwrap_or_default();
    let dot_git_polluted = live_layer.join("tree/.git").exists();
    live_mount.unmount().unwrap();

    assert!(
        !out_a.status.success(),
        "S19：不能把活层直接接进 cow connect"
    );
    assert_eq!(
        log_after, "KEEP-SENTINEL-LOG\n",
        "S19：活层的 mount.log 绝不能被截断破坏"
    );
    assert!(
        !dot_git_polluted,
        "S19：活层的 tree/.git 绝不能被绕过层锁写入"
    );

    // 情形 B：自定义 `--layer` 在 `aigit sync` 阶段失败回滚，必须清干净自定义层（不留脏元数据）。
    let real_aigit = aigit_plugin_kit::testing::aigit_bin(env!("CARGO_BIN_EXE_aigit-readfs"));
    let fake_aigit = lab.path("fake-aigit-fail-sync.sh");
    std::fs::write(
        &fake_aigit,
        format!(
            "#!/bin/sh\nfor a in \"$@\"; do\n  if [ \"$a\" = \"sync\" ]; then\n    echo '{{\"ok\":false,\"error\":\"injected\",\"message\":\"injected sync fail\"}}'\n    exit 1\n  fi\ndone\nexec '{}' \"$@\"\n",
            real_aigit.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&fake_aigit, std::fs::Permissions::from_mode(0o755)).unwrap();

    let custom_layer = lab.path("custom-rollback-layer");
    let wt_fail = lab.path("wt-fail");
    let mut fail_cmd = readfs();
    fail_cmd
        .current_dir(&repo)
        .args(["cow", "connect"])
        .arg(&wt_fail)
        .arg("--layer")
        .arg(&custom_layer);
    env(&lab, &mut fail_cmd);
    fail_cmd.env("AIGIT_EXE", &fake_aigit);
    let out_b = fail_cmd.output().unwrap();
    assert!(!out_b.status.success(), "注入 sync 失败应导致 connect 失败");
    assert!(!mounted(&wt_fail), "回滚后挂载点应已卸载");
    assert!(
        !custom_layer.exists(),
        "S19：回滚后新建的自定义 --layer 必须清干净，残留：{:?}",
        std::fs::read_dir(&custom_layer)
            .ok()
            .map(|d| d.flatten().map(|e| e.file_name()).collect::<Vec<_>>())
    );
    assert!(mounts_under(&lab.root).is_empty());
}

/// S20：`cow connect` 追赶主干时若 `swap` 失败，绝不能吞掉错误或谎报已切到新下层。
#[test]
fn s20_cow_connect_does_not_swallow_catchup_swap_error_or_lie_about_lower() {
    if !fuse_or_skip("s20_cow_connect_does_not_swallow_catchup_swap_error_or_lie_about_lower") {
        return;
    }
    let lab = Scratch::new("s20-catchup-swap");
    let repo = init_cow_repo(&lab);
    let w1 = lab.path("w1");
    aigit(&lab, &repo, &["connect", w1.to_str().unwrap()]);
    let c0 = git(&lab, &repo, &["rev-parse", "refs/aigit/main"]);

    let real_aigit = aigit_plugin_kit::testing::aigit_bin(env!("CARGO_BIN_EXE_aigit-readfs"));
    let wrapper = lab.path("aigit-s20-wrapper.sh");
    let script = format!(
        r#"#!/bin/sh
for a in "$@"; do
  if [ "$a" = "sync" ]; then
    printf 'from-w1-c1\n' > '{w1}/other.txt'
    '{real}' -C '{w1}' land --json >/dev/null || exit 1
    out=$('{real}' "$@")
    rc=$?
    printf 'conflicting-edit-after-sync\n' > ./other.txt
    printf '%s\n' "$out"
    exit $rc
  fi
done
exec '{real}' "$@"
"#,
        w1 = w1.display(),
        real = real_aigit.display(),
    );
    std::fs::write(&wrapper, script).unwrap();
    std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();

    let mut cleanup = MountCleanup {
        layers: vec![],
        root: lab.root.clone(),
    };
    let w2 = lab.path("w2");
    let mut cmd = readfs();
    cmd.current_dir(&repo).args(["cow", "connect"]).arg(&w2);
    env(&lab, &mut cmd);
    cmd.env("AIGIT_EXE", &wrapper);
    let out = cmd.output().unwrap();
    let said = json(&out);
    if let Some(layer_s) = said["layer"].as_str() {
        cleanup.layers.push(PathBuf::from(layer_s));
    }

    let c1 = git(&lab, &repo, &["rev-parse", "refs/aigit/main"]);
    assert_ne!(c0, c1, "前置条件：主干应已推进到 c1");

    assert!(
        !out.status.success(),
        "S20：追赶主干 swap 报冲突时绝不能吞错并返回 ok=true：{said}"
    );
    assert_eq!(said["ok"], false, "S20：{said}");
    assert_eq!(said["error"], "conflict", "S20：{said}");
    assert!(!mounted(&w2), "S20：追赶 swap 失败后应回滚卸载");
}
