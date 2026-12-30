//! 常驻同步程序升级自退出、旧版本 `status` 提示、连不上本机中心诊断与零僵尸子进程测试。

use crate::common::{Cluster, WAIT_LIMIT, spawn_daemon, wait_until};
#[cfg(unix)]
use crate::common::{ManagedChild, multi_bin, wait_for_ok};
#[cfg(unix)]
use aigit_plugin_kit::platform;
use serde_json::{Value, json};
use std::fs;
#[cfg(unix)]
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::process::{Command, Stdio};
#[cfg(unix)]
use std::time::Duration;

#[cfg(unix)]
fn copy_with_marker(src: &Path, dst: &Path, marker: Option<&str>) {
    if let Some(p) = dst.parent() {
        fs::create_dir_all(p).unwrap();
    }
    // A fork from another test can inherit an open writable executable
    // until it execs. Keep the write descriptor in a separate process.
    let status = Command::new("sh")
        .args([
            "-c",
            "cat \"$1\" > \"$2\" && printf '%s' \"$3\" >> \"$2\"",
            "copy-daemon",
        ])
        .arg(src)
        .arg(dst)
        .arg(marker.unwrap_or_default())
        .status()
        .expect("copy test daemon");
    assert!(status.success(), "copy test daemon: {status}");
    platform::set_executable(dst).unwrap();
}

#[cfg(unix)]
fn atomic_symlink(target: &str, link: &Path) {
    use std::os::unix::fs::symlink;
    let tmp = link.with_extension(format!("tmp-{}", std::process::id()));
    let _ = fs::remove_file(&tmp);
    symlink(target, &tmp).unwrap();
    fs::rename(&tmp, link).unwrap();
}

// 日志在交接之前写，exec 后 PID 也可以相同。让目标程序核对实际运行的文件。
#[cfg(unix)]
fn running_target(machine: &crate::common::Machine, bin: &Path) -> bool {
    let out = machine
        .inner
        .command(bin, machine.repo())
        .env("AIGIT_EXE", &machine.inner.aigit)
        .args(["status", "--json"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{:?} {} {}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let status: Value = serde_json::from_slice(&out.stdout).unwrap_or_default();
    status["running"] == true
        && status["daemon_verified"] == true
        && status["daemon_outdated"] == false
}

/// 构造只含 `git` 与 `sh`、不含 `aigit` 的临时 `PATH` 目录。
#[cfg(unix)]
fn path_without_aigit(root: &Path) -> PathBuf {
    use std::os::unix::fs::symlink;
    let dir = root.join("no-aigit-path");
    fs::create_dir_all(&dir).unwrap();
    for tool in ["git", "sh"] {
        let real = platform::on_path(tool)
            .unwrap_or_else(|| panic!("expected `{tool}` on PATH during test"));
        let dst = dir.join(tool);
        let _ = fs::remove_file(&dst);
        symlink(real, dst).unwrap();
    }
    dir
}

#[cfg(unix)]
#[test]
fn daemon_hands_off_to_new_binary_without_an_event() {
    let cluster = Cluster::new("upgrade-self-exit", &["alpha"]);
    let a = &cluster.machines[0];
    a.install_origin();
    a.config_unset("aigit-multi.paused");
    a.config("aigit-multi.pollInterval", "1");
    a.config("aigit-multi.pushInterval", "0");
    a.config("aigit-multi.idleExit", "180");

    let inst_root = cluster.root.join("install-root");
    let v1_bin = inst_root.join("0.1.0").join("bin").join("aigit-multi");
    let v2_bin = inst_root.join("0.2.0").join("bin").join("aigit-multi");
    copy_with_marker(Path::new(multi_bin()), &v1_bin, None);
    copy_with_marker(Path::new(multi_bin()), &v2_bin, Some("\n#aigit-multi-v2\n"));

    let cur_link = inst_root.join("current");
    atomic_symlink("0.1.0", &cur_link);
    let prog_via_current = cur_link.join("bin").join("aigit-multi");
    a.config("aigit.multi.program", prog_via_current.to_str().unwrap());

    // 通过真实事件拉起 v1 常驻程序。
    let wa = a.connect("wa");
    a.write(&wa, "v1.txt", "before upgrade\n");
    a.publish_live(&wa);
    let kick1 = a.inner.aigit_raw(a.repo(), &["plugin", "run"], &[], None);
    assert_eq!(kick1.code, 0, "{} {}", kick1.out, kick1.err);

    wait_until("v1 daemon running", WAIT_LIMIT, || {
        let st = a.status_json();
        st["running"] == true && st["daemon_version"].is_string() && a.daemon_pid().is_some()
    });
    let pid1 = a.daemon_pid().unwrap();
    let st1 = a.status_json();
    assert_eq!(st1["daemon_version"], aigit_multi::current_version());
    assert_eq!(st1["daemon_outdated"], false);

    // 模拟 install.sh 原子切换 current -> 0.2.0（保留 0.1.0 原封不动）。
    atomic_symlink("0.2.0", &cur_link);

    wait_until(
        "v2 daemon running without another event",
        WAIT_LIMIT,
        || {
            running_target(a, &prog_via_current)
                && a.daemon_pid() == Some(pid1)
                && fs::read_to_string(a.data_dir().join("multi/daemon.log"))
                    .is_ok_and(|log| log.contains("程序文件已更新"))
                && (!cfg!(target_os = "linux")
                    || fs::canonicalize(format!("/proc/{pid1}/exe")).ok()
                        == fs::canonicalize(&v2_bin).ok())
        },
    );
    let log = fs::read_to_string(a.data_dir().join("multi").join("daemon.log")).unwrap_or_default();
    assert!(
        log.contains("程序文件已更新"),
        "daemon.log 应记录程序更新退出：{log}"
    );

    // 新程序也能处理随后的落地。
    a.write(&wa, "v2.txt", "after upgrade\n");
    let pub2 = a.publish_live(&wa);
    let cid = pub2["status"]["change"]["id"].as_str().unwrap().to_string();
    let ver = pub2["status"]["version"]["commit"]
        .as_str()
        .unwrap()
        .to_string();
    let kick2 = a.inner.aigit_raw(a.repo(), &["plugin", "run"], &[], None);
    assert_eq!(kick2.code, 0, "{} {}", kick2.out, kick2.err);

    wait_until("v2 daemon running and synced", WAIT_LIMIT, || {
        a.status_json()["running"] == true
            && a.daemon_pid() == Some(pid1)
            && cluster
                .remote_refs()
                .contains_key(&format!("refs/aigit/v/{cid}/{ver}"))
    });
    let pid2 = a.daemon_pid().unwrap();
    assert_eq!(pid2, pid1);
    #[cfg(target_os = "linux")]
    {
        let exe2 = fs::read_link(format!("/proc/{pid2}/exe")).unwrap();
        assert_eq!(
            fs::canonicalize(&exe2).unwrap(),
            fs::canonicalize(&v2_bin).unwrap(),
            "新拉起的常驻应是 0.2.0 程序，实际为 {}",
            exe2.display()
        );
    }
}

#[cfg(unix)]
#[test]
fn daemon_ignores_unreadable_binary_then_hands_off_when_replaced() {
    let cluster = Cluster::new("upgrade-unreadable", &["alpha"]);
    let a = &cluster.machines[0];
    a.install_origin();
    a.config_unset("aigit-multi.paused");
    a.config("aigit-multi.pollInterval", "1");
    a.config("aigit-multi.pushInterval", "0");
    a.config("aigit-multi.idleExit", "180");

    let bin_path = cluster.root.join("ephemeral-bin").join("aigit-multi");
    copy_with_marker(Path::new(multi_bin()), &bin_path, None);

    let mut cmd = a.inner.command(&bin_path, a.repo());
    cmd.args(["run"])
        .env("AIGIT_EXE", &a.inner.aigit)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let daemon = ManagedChild::spawn(&mut cmd);

    wait_until("daemon up", WAIT_LIMIT, || {
        a.status_json()["running"] == true && a.daemon_pid().is_some()
    });
    let pid = a.daemon_pid().unwrap();

    // 删除程序文件（读不到）：经过多轮常驻不得退出，仍正常同步新改动。
    fs::remove_file(&bin_path).unwrap();
    std::thread::sleep(Duration::from_millis(1500));
    let wa = a.connect("wa");
    a.write(&wa, "still-alive.txt", "sync while exe missing\n");
    let p = a.publish(&wa);
    let cid = p["status"]["change"]["id"].as_str().unwrap().to_string();
    let ver = p["status"]["version"]["commit"]
        .as_str()
        .unwrap()
        .to_string();
    wait_until("daemon keeps syncing when exe missing", WAIT_LIMIT, || {
        cluster
            .remote_refs()
            .contains_key(&format!("refs/aigit/v/{cid}/{ver}"))
    });
    assert_eq!(a.status_json()["running"], true);
    assert_eq!(a.daemon_pid(), Some(pid));

    // 放回一份内容不同的新程序：原进程交接后继续同步。
    copy_with_marker(Path::new(multi_bin()), &bin_path, Some("\n#replacement\n"));
    wait_until("daemon hands off", WAIT_LIMIT, || {
        fs::read_to_string(a.data_dir().join("multi/daemon.log"))
            .is_ok_and(|log| log.contains("程序文件已更新"))
            && a.daemon_pid() == Some(pid)
            && running_target(a, &bin_path)
    });
    a.stop_sync();
    let out = daemon.wait_output("daemon stops when paused", WAIT_LIMIT);
    assert!(
        out.status.success(),
        "daemon failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(a.status_json()["running"], false);
}

#[test]
fn status_reports_outdated_daemon_version_and_handles_missing_state() {
    let cluster = Cluster::new("status-version", &["alpha"]);
    let a = &cluster.machines[0];
    a.install_origin();
    a.config_unset("aigit-multi.paused");
    a.config("aigit-multi.pollInterval", "60");
    a.config("aigit-multi.idleExit", "180");

    let st_path = a.data_dir().join("multi").join("state.json");
    let _ = fs::remove_file(&st_path);
    let mut daemon = spawn_daemon(a, &[]);
    wait_until(
        "daemon finished first round with version",
        WAIT_LIMIT,
        || {
            let st = a.status_json();
            st["running"] == true
                && st["daemon_version"].is_string()
                && st["last_round"]["ok"] == true
                && st["current_round"].is_null()
        },
    );

    let cur_ver = aigit_multi::current_version();
    let st = a.status_json();
    assert_eq!(st["version"], cur_ver);
    assert_eq!(st["daemon_version"], cur_ver);
    assert_eq!(st["daemon_outdated"], false);

    // 模拟 state.json 里记着旧版常驻版本：status JSON 与文字输出都要明说。
    let mut raw: Value = serde_json::from_str(&fs::read_to_string(&st_path).unwrap()).unwrap();
    let original = raw.clone();
    raw["daemon_exe"]["stamp"]["len"] = json!(0);
    fs::write(&st_path, serde_json::to_vec(&raw).unwrap()).unwrap();
    assert_eq!(a.status_json()["daemon_outdated"], true);
    raw = original;
    raw["daemon_version"] = json!("aigit-multi 0.0.1 (00000000)");
    fs::write(&st_path, serde_json::to_vec_pretty(&raw).unwrap()).unwrap();

    let outdated = a.status_json();
    assert_eq!(outdated["running"], true);
    assert_eq!(outdated["version"], cur_ver);
    assert_eq!(outdated["daemon_version"], "aigit-multi 0.0.1 (00000000)");
    assert_eq!(outdated["daemon_outdated"], true);
    assert_eq!(outdated["alarms"], json!([]));

    let text = a.multi(&["status"]).out;
    assert!(
        text.contains("同步程序还在跑旧版本，下一轮会自己换"),
        "status 文字输出应提示旧版本：{text}"
    );

    // 删掉 state.json：不崩溃，也不误报旧版本。
    fs::remove_file(&st_path).unwrap();
    let missing = a.status_json();
    assert_eq!(missing["running"], true);
    assert!(missing["daemon_version"].is_null());
    assert_eq!(missing["daemon_outdated"], false);

    // 强杀常驻后即便 state.json 留着旧版本，status 见未运行也不误报。
    fs::write(&st_path, serde_json::to_vec_pretty(&raw).unwrap()).unwrap();
    daemon.kill_and_wait();
    let stopped = a.status_json();
    assert_eq!(stopped["running"], false);
    assert!(stopped["daemon_version"].is_null());
    assert_eq!(stopped["daemon_outdated"], false);
}

#[cfg(unix)]
#[test]
fn daemon_reports_unreachable_center_without_spam() {
    let cluster = Cluster::new("center-unreachable", &["alpha"]);
    let a = &cluster.machines[0];
    a.install_origin();
    a.config_unset("aigit-multi.paused");
    a.config("aigit-multi.pollInterval", "1");
    a.config("aigit-multi.pushInterval", "0");
    a.config("aigit-multi.idleExit", "180");

    let no_aigit_dir = path_without_aigit(&cluster.root);
    let lonely_bin = cluster.root.join("lonely-bin").join("aigit-multi");
    copy_with_marker(Path::new(multi_bin()), &lonely_bin, None);

    let mut cmd = a.inner.command(&lonely_bin, a.repo());
    cmd.args(["run"])
        .env_remove("AIGIT_EXE")
        .env("PATH", &no_aigit_dir)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut broken = ManagedChild::spawn(&mut cmd);

    wait_for_ok("status reports center error", || {
        let st = a.status_json();
        if st["running"] == true && st["last_round"]["error_code"] == "center" {
            Ok(())
        } else {
            Err(format!("status={st}"))
        }
    });
    // 等过多次退避重试后核对日志没有同一原因刷屏。
    std::thread::sleep(Duration::from_millis(1600));
    let log_path = a.data_dir().join("multi").join("daemon.log");
    let log = fs::read_to_string(&log_path).unwrap_or_default();
    let center_lines = log.lines().filter(|l| l.contains("连不上本机中心")).count();
    assert_eq!(
        center_lines, 1,
        "同一中心连接失败原因应只记一行日志（实际 {center_lines} 行）：\n{log}"
    );

    let st = a.status_json();
    assert_eq!(st["last_round"]["ok"], false);
    assert_eq!(st["last_round"]["error_code"], "center");
    let alarms = st["alarms"].as_array().unwrap();
    assert!(
        alarms.iter().any(|al| al["kind"] == "center"
            && al["text"]
                .as_str()
                .is_some_and(|t| t.starts_with("同步程序连不上本机中心："))),
        "alarms 应含 center 警报：{st}"
    );
    let text = a.multi(&["status"]).out;
    assert!(
        text.contains("同步程序连不上本机中心："),
        "status 文字输出应含连不上本机中心原因：{text}"
    );
    broken.kill_and_wait();
}

#[cfg(unix)]
#[test]
fn daemon_finds_aigit_via_sibling_or_aigit_exe_without_path() {
    let cluster = Cluster::new("center-aigit-lookup", &["alpha"]);
    let a = &cluster.machines[0];
    a.install_origin();
    a.config_unset("aigit-multi.paused");
    a.config("aigit-multi.pollInterval", "1");
    a.config("aigit-multi.pushInterval", "0");
    a.config("aigit-multi.idleExit", "180");

    let no_aigit_dir = path_without_aigit(&cluster.root);

    // 1. 同目录有 aigit（无 AIGIT_EXE、PATH 无 aigit）：优先用同目录 aigit 并同步。
    let pair_dir = cluster.root.join("pair-bin");
    let pair_multi = pair_dir.join("aigit-multi");
    let pair_aigit = pair_dir.join("aigit");
    copy_with_marker(Path::new(multi_bin()), &pair_multi, None);
    std::os::unix::fs::symlink(&a.inner.aigit, &pair_aigit).unwrap();

    let wa = a.connect("wa");
    a.write(&wa, "sibling.txt", "found sibling aigit\n");
    let pub1 = a.publish(&wa);
    let c1 = pub1["status"]["change"]["id"].as_str().unwrap().to_string();
    let v1 = pub1["status"]["version"]["commit"]
        .as_str()
        .unwrap()
        .to_string();

    let mut cmd = a.inner.command(&pair_multi, a.repo());
    cmd.args(["run"])
        .env_remove("AIGIT_EXE")
        .env("PATH", &no_aigit_dir)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut sibling_daemon = ManagedChild::spawn(&mut cmd);

    wait_until("sibling aigit syncs", WAIT_LIMIT, || {
        let st = a.status_json();
        st["last_round"]["ok"] == true
            && st["alarms"].as_array().is_some_and(Vec::is_empty)
            && cluster
                .remote_refs()
                .contains_key(&format!("refs/aigit/v/{c1}/{v1}"))
    });
    sibling_daemon.kill_and_wait();

    // 2. 经 on-event 且带 AIGIT_EXE（PATH 无 aigit、无同目录 aigit）：继承 AIGIT_EXE 正常同步。
    let lonely_bin = cluster.root.join("lonely-bin").join("aigit-multi");
    copy_with_marker(Path::new(multi_bin()), &lonely_bin, None);
    a.write(&wa, "via-env.txt", "inherited AIGIT_EXE\n");
    let pub2 = a.publish(&wa);
    let c2 = pub2["status"]["change"]["id"].as_str().unwrap().to_string();
    let v2 = pub2["status"]["version"]["commit"]
        .as_str()
        .unwrap()
        .to_string();

    let on_ev = Command::new(&lonely_bin)
        .current_dir(a.repo().join(".git"))
        .args(["on-event"])
        .env("AIGIT_EXE", &a.inner.aigit)
        .env("PATH", &no_aigit_dir)
        .env("GIT_CONFIG_GLOBAL", a.inner.root.join("gitconfig"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(
        on_ev.status.success(),
        "on-event failed: {}",
        String::from_utf8_lossy(&on_ev.stderr)
    );
    wait_until(
        "on-event daemon inherits AIGIT_EXE and syncs",
        WAIT_LIMIT,
        || {
            cluster
                .remote_refs()
                .contains_key(&format!("refs/aigit/v/{c2}/{v2}"))
        },
    );
}

#[cfg(target_os = "linux")]
fn descendant_zombies(root_pid: u32) -> Vec<(u32, u32, String)> {
    let Ok(entries) = fs::read_dir("/proc") else {
        return Vec::new();
    };
    let mut procs: Vec<(u32, u32, char, String)> = Vec::new();
    for entry in entries.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|s| s.parse::<u32>().ok())
        else {
            continue;
        };
        let Ok(stat) = fs::read_to_string(entry.path().join("stat")) else {
            continue;
        };
        let Some((before, after)) = stat.rsplit_once(')') else {
            continue;
        };
        let comm = before
            .split_once('(')
            .map(|(_, c)| c.to_string())
            .unwrap_or_default();
        let mut fields = after.split_whitespace();
        let Some(state) = fields.next().and_then(|s| s.chars().next()) else {
            continue;
        };
        let Some(ppid) = fields.next().and_then(|s| s.parse::<u32>().ok()) else {
            continue;
        };
        procs.push((pid, ppid, state, comm));
    }

    let mut tree = std::collections::HashSet::from([root_pid]);
    loop {
        let mut added = false;
        for &(pid, ppid, _, _) in &procs {
            if tree.contains(&ppid) && tree.insert(pid) {
                added = true;
            }
        }
        if !added {
            break;
        }
    }
    procs
        .into_iter()
        .filter(|(pid, _, state, _)| *pid != root_pid && tree.contains(pid) && *state == 'Z')
        .map(|(pid, ppid, _, comm)| (pid, ppid, comm))
        .collect()
}

#[cfg(target_os = "linux")]
#[test]
fn daemon_leaves_no_zombie_children_after_multiple_rounds() {
    let cluster = Cluster::new("no-zombies", &["alpha", "beta"]);
    let (a, b) = (&cluster.machines[0], &cluster.machines[1]);
    a.install_origin();
    b.install_origin();
    a.config_unset("aigit-multi.paused");
    a.config("aigit-multi.pollInterval", "1");
    a.config("aigit-multi.pushInterval", "0");
    a.config("aigit-multi.idleExit", "180");

    // 启动 alpha 常驻（不设 AIGIT_NO_RUNNER，让每轮写入中心时真实触发 plugin run / queue run）。
    let _daemon = spawn_daemon(a, &[]);
    wait_until("alpha daemon up", WAIT_LIMIT, || {
        a.status_json()["running"] == true && a.daemon_pid().is_some()
    });
    let daemon_pid = a.daemon_pid().unwrap();

    // 连续跑 4 轮：beta 发改动并落地，alpha 常驻拉回并写入本机中心（触发事件投递和主干推进）。
    let wb = b.connect("wb");
    for i in 0..4 {
        b.write(&wb, &format!("round_{i}.txt"), &format!("payload {i}\n"));
        let p = b.publish(&wb);
        let cid = p["status"]["change"]["id"].as_str().unwrap().to_string();
        b.run_once_ok();

        wait_until("alpha receives beta change", WAIT_LIMIT, || {
            a.open_changes().iter().any(|c| c["id"] == cid)
        });

        b.land(&wb);
        let target_main = b.main_commit();
        b.run_once_ok();

        wait_until("alpha advances to beta landing", WAIT_LIMIT, || {
            a.main_commit() == target_main
        });
    }

    // 再等一个轮询周期，确认常驻进程及所有后代（含 aigit request --stream）没有未回收的僵尸子进程
    // （pollInterval=1 时单次瞬时快照可能正好撞上子进程刚退出、等待 try_wait 轮询回收的几十毫秒窗口；
    // 真正泄漏的僵尸在常驻存活期间永远不会被回收，连续观察 2 秒必现）。
    std::thread::sleep(Duration::from_millis(1200));
    assert_eq!(a.status_json()["running"], true);
    let mut last_zombies = Vec::new();
    let clean = (0..40).any(|_| {
        last_zombies = descendant_zombies(daemon_pid);
        if last_zombies.is_empty() {
            true
        } else {
            std::thread::sleep(Duration::from_millis(50));
            false
        }
    });
    assert!(
        clean,
        "常驻进程（pid={daemon_pid}）底下存在未回收的僵尸子进程：{last_zombies:?}"
    );
}
