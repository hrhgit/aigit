//! `aigit-readfs run` 信号转发：早到信号不挂死、独立进程组连带终止孙进程、吞信号 2 秒兜底强杀。

mod common;

use common::{Scratch, fuse_or_skip, mounted, readfs};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn send_sig(sig: &str, pid: u32) {
    let _ = Command::new("kill").args([sig, &pid.to_string()]).status();
}

fn wait_line(path: &std::path::Path) -> String {
    let start = Instant::now();
    loop {
        if let Ok(text) = std::fs::read_to_string(path)
            && text.ends_with('\n')
        {
            return text.trim().to_string();
        }
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "等待 {} 超时",
            path.display()
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// 非交互运行 `aigit-readfs run` 时，收到 `SIGTERM` 必须向独立进程组转发，连带终止孙进程并干净卸载。
#[cfg(unix)]
#[test]
fn sigterm_kills_grandchild_process_group_and_unmounts_cleanly() {
    if !fuse_or_skip("sigterm_kills_grandchild_process_group_and_unmounts_cleanly") {
        return;
    }
    let lab = Scratch::new("sig-pgrp");
    let src = lab.path("src");
    lab.write("src/a.txt", "a\n");
    let mp_file = lab.path("mp.txt");
    let gpid_file = lab.path("gpid.txt");
    let out_file = lab.path("out.json");
    let script = format!(
        "sleep 30 & g=$!; echo $g > '{}'; echo \"$AIGIT_READFS_MOUNT\" > '{}'; wait",
        gpid_file.display(),
        mp_file.display(),
    );
    let mut child = readfs()
        .arg("run")
        .arg("--dir")
        .arg(&src)
        .arg("--out")
        .arg(&out_file)
        .args(["--", "sh", "-c", &script])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let mp = PathBuf::from(wait_line(&mp_file));
    let gpid: u32 = wait_line(&gpid_file).parse().unwrap();
    assert!(mounted(&mp));
    assert!(aigit_plugin_kit::platform::is_process_alive(gpid));

    send_sig("-TERM", child.id());
    let start = Instant::now();
    let status = child.wait().unwrap();
    assert!(
        start.elapsed() < Duration::from_secs(5),
        "进程组终止不应长时间卡住"
    );
    assert_eq!(status.code(), Some(143), "{status:?}");
    assert!(!mounted(&mp), "SIGTERM 后挂载点必须干净卸载");
    assert!(
        !aigit_plugin_kit::platform::is_process_alive(gpid),
        "孙进程 {gpid} 应随进程组一起终止，不应成孤儿"
    );
    let json: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&out_file).unwrap()).unwrap();
    assert_eq!(json["ok"], true);
    assert_eq!(json["lazy_unmount"], false, "无残留孙进程不应退化为懒卸载");
}

/// 审查 #28 复现场景：挂载早期收到 `SIGHUP`（对 `nohup sleep` 无效）时，监听线程不提前退出，
/// 仍能走 2 秒 `SIGKILL` 兜底并响应后续 `SIGTERM`，绝不挂满整个 `sleep`。
#[cfg(unix)]
#[test]
fn early_sighup_does_not_hang_nohup_child() {
    if !fuse_or_skip("early_sighup_does_not_hang_nohup_child") {
        return;
    }
    let lab = Scratch::new("sig-early");
    let src = lab.path("src");
    lab.write("src/a.txt", "a\n");
    let out_file = lab.path("out.json");

    let start = Instant::now();
    let mut child = readfs()
        .arg("run")
        .arg("--dir")
        .arg(&src)
        .arg("--out")
        .arg(&out_file)
        .args(["--", "nohup", "sleep", "15"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    // 在挂载阶段（约 15ms）发 SIGHUP。
    std::thread::sleep(Duration::from_millis(15));
    send_sig("-HUP", child.id());

    // 无论 SIGHUP 落在 block_stop 前（内核直接以 SIGHUP 终止）、启动前（跳过启动立即卸载）
    // 还是启动后（2 秒 SIGKILL 兜底），都应在远短于 15 秒内干净退出。
    let deadline = Instant::now() + Duration::from_secs(6);
    let status = loop {
        if let Some(st) = child.try_wait().unwrap() {
            break st;
        }
        assert!(
            Instant::now() < deadline,
            "早到 SIGHUP 导致 aigit-readfs 挂起超过 6 秒（已过 {:?}）",
            start.elapsed()
        );
        std::thread::sleep(Duration::from_millis(25));
    };
    let (code, sig) = aigit_readfs::exit_code(&status);
    assert!(
        code == 129 || code == 137,
        "应以 SIGHUP(129) 或 SIGKILL(137) 退出，实际 code={code} sig={sig:?}"
    );
    if status.code().is_some() {
        let text = std::fs::read_to_string(&out_file).unwrap();
        let json: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(json["ok"], true);
        let mp = PathBuf::from(json["mountpoint"].as_str().unwrap());
        assert!(!mounted(&mp), "退出后不能留残留挂载点");
    }
}

/// 子进程和孙进程都吞掉 `SIGTERM` 时，2 秒后必须补发 `SIGKILL` 到整个进程组并干净卸载。
#[cfg(unix)]
#[test]
fn ignored_sigterm_escalates_to_sigkill_and_cleans_process_group() {
    if !fuse_or_skip("ignored_sigterm_escalates_to_sigkill_and_cleans_process_group") {
        return;
    }
    let lab = Scratch::new("sig-kill");
    let src = lab.path("src");
    lab.write("src/a.txt", "a\n");
    let mp_file = lab.path("mp.txt");
    let gpid_file = lab.path("gpid.txt");
    let out_file = lab.path("out.json");
    let script = format!(
        "trap '' TERM; (trap '' TERM; exec sleep 20) & g=$!; echo $g > '{}'; echo \"$AIGIT_READFS_MOUNT\" > '{}'; wait",
        gpid_file.display(),
        mp_file.display(),
    );
    let mut child = readfs()
        .arg("run")
        .arg("--dir")
        .arg(&src)
        .arg("--out")
        .arg(&out_file)
        .args(["--", "sh", "-c", &script])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let mp = PathBuf::from(wait_line(&mp_file));
    let gpid: u32 = wait_line(&gpid_file).parse().unwrap();
    assert!(mounted(&mp));

    let sent = Instant::now();
    send_sig("-TERM", child.id());
    let status = child.wait().unwrap();
    let elapsed = sent.elapsed();
    assert!(
        elapsed < Duration::from_secs(6),
        "2 秒 SIGKILL 兜底应及时生效，实际耗时 {elapsed:?}"
    );
    assert_eq!(status.code(), Some(137), "{status:?}");
    assert!(!mounted(&mp), "SIGKILL 兜底后挂载点必须干净卸载");
    assert!(
        !aigit_plugin_kit::platform::is_process_alive(gpid),
        "吞掉 SIGTERM 的孙进程 {gpid} 应被进程组 SIGKILL 清理"
    );
    let json: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&out_file).unwrap()).unwrap();
    assert_eq!(json["ok"], true);
    assert_eq!(json["lazy_unmount"], false);
}

/// 子进程忽略首个 `SIGHUP` 后，后续 `SIGTERM` 在宽限期内仍应立即转发并终止子进程。
#[cfg(unix)]
#[test]
fn followup_sigterm_forwarded_during_grace_window() {
    if !fuse_or_skip("followup_sigterm_forwarded_during_grace_window") {
        return;
    }
    let lab = Scratch::new("sig-followup");
    let src = lab.path("src");
    lab.write("src/a.txt", "a\n");
    let mp_file = lab.path("mp.txt");
    let script = format!(
        "trap '' HUP; echo \"$AIGIT_READFS_MOUNT\" > '{}'; exec sleep 20",
        mp_file.display()
    );
    let mut child = readfs()
        .arg("run")
        .arg("--dir")
        .arg(&src)
        .args(["--", "sh", "-c", &script])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let mp = PathBuf::from(wait_line(&mp_file));
    assert!(mounted(&mp));
    send_sig("-HUP", child.id());
    std::thread::sleep(Duration::from_millis(120));
    // `trap '' HUP` 吞掉了 SIGHUP；此时再发 SIGTERM 应立即生效，不必等到 2s 或 20s。
    let sent_term = Instant::now();
    send_sig("-TERM", child.id());
    let status = child.wait().unwrap();
    assert!(
        sent_term.elapsed() < Duration::from_secs(1),
        "后续 SIGTERM 应在宽限期内立刻转发生效，耗时 {:?}",
        sent_term.elapsed()
    );
    assert_eq!(status.code(), Some(143));
    assert!(!mounted(&mp));
}
