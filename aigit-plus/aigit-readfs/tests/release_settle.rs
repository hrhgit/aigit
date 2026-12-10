//! 异步释放收尾等待测试：刚关文件立刻换层不误报；故意留进程占着时卸载仍答忙、换层仍报正被打开来写，
//! 且换层等待期间不阻塞并发 FUSE 读。没有 FUSE 时跳过。

#![cfg(target_os = "linux")]

mod common;

use aigit_readfs::Mount;
use aigit_readfs::timeouts::RELEASE_SETTLE;
use common::{
    Scratch, fuse_or_skip, mounted, parse_json as json, readfs, run_in, run_timeout, send_sig,
    spawn_cow_mount, wait_for_file,
};
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

struct KillOnDrop(Option<Child>);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

struct KillPidOnDrop(Option<u32>);

impl Drop for KillPidOnDrop {
    fn drop(&mut self) {
        if let Some(pid) = self.0.take() {
            let _ = send_sig(pid, "-KILL");
        }
    }
}

fn spawn_fd_holder(script: &str, ready: &Path, what: &str) -> Child {
    let child = Command::new("sh")
        .args(["-c", script])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    wait_for_file(ready, what);
    child
}

/// 关上可写文件句柄后立刻换层（含 `O_APPEND` 不改内容与覆写同新下层内容），连续多轮均不误报“正被打开来写”。
#[test]
fn swap_immediately_after_closing_writable_file_never_false_conflicts() {
    if !fuse_or_skip("swap_immediately_after_closing_writable_file_never_false_conflicts") {
        return;
    }
    let lab = Scratch::new("settle-swap-close");
    lab.write("l1/a.txt", "v1\n");
    lab.write("l1/b.txt", "same\n");
    lab.write("l2/a.txt", "v2\n");
    lab.write("l2/b.txt", "same\n");
    let (l1, l2, layer, mp) = (
        lab.path("l1"),
        lab.path("l2"),
        lab.path("layer"),
        lab.path("mp"),
    );

    let mount = Mount::cow_at(&l1, &layer, &mp).unwrap();
    let mut cur_is_l1 = true;
    for round in 0..20 {
        let next = if cur_is_l1 { &l2 } else { &l1 };
        let next_body = if cur_is_l1 { "v2\n" } else { "v1\n" };
        if round % 2 == 0 {
            OpenOptions::new()
                .append(true)
                .open(mp.join("a.txt"))
                .unwrap();
        } else {
            let mut f = OpenOptions::new()
                .write(true)
                .truncate(true)
                .open(mp.join("a.txt"))
                .unwrap();
            f.write_all(next_body.as_bytes()).unwrap();
            drop(f);
        }
        let said = aigit_readfs::swap(&layer, next, None, &[PathBuf::from("a.txt")])
            .unwrap_or_else(|e| panic!("round {round} 刚关文件立刻换层误报：{e}"));
        assert_eq!(said["mounted"], true, "round {round}: {said}");
        assert_eq!(
            said["dropped"],
            serde_json::json!(["a.txt"]),
            "round {round}: {said}"
        );
        assert_eq!(
            std::fs::read_to_string(mp.join("a.txt")).unwrap(),
            next_body
        );
        cur_is_l1 = !cur_is_l1;
    }
    mount.unmount().unwrap();
}

/// 故意留后台进程开着文件来写时，换层等满收尾上限仍报 `conflict（正被打开来写）`，且等待期间不阻塞并发读。
#[test]
fn swap_still_conflicts_when_held_open_without_blocking_reads() {
    if !fuse_or_skip("swap_still_conflicts_when_held_open_without_blocking_reads") {
        return;
    }
    let lab = Scratch::new("settle-swap-held");
    lab.write("l1/a.txt", "v1\n");
    lab.write("l1/other.txt", "other\n");
    lab.write("l2/a.txt", "v2\n");
    lab.write("l2/other.txt", "other\n");
    let (l1, l2, layer, mp) = (
        lab.path("l1"),
        lab.path("l2"),
        lab.path("layer"),
        lab.path("mp"),
    );

    let mount = Mount::cow_at(&l1, &layer, &mp).unwrap();
    let ready = lab.path("writer.ready");
    let script = format!(
        "exec 3>>'{}'; echo ok > '{}'; exec sleep 30",
        mp.join("a.txt").display(),
        ready.display()
    );
    let holder = KillOnDrop(Some(spawn_fd_holder(
        &script,
        &ready,
        "holder opened writable fd",
    )));

    let stop_readers = Arc::new(AtomicBool::new(false));
    let reads = Arc::new(AtomicUsize::new(0));
    let (stop_r, reads_r, other_p) = (
        Arc::clone(&stop_readers),
        Arc::clone(&reads),
        mp.join("other.txt"),
    );
    let reader = std::thread::spawn(move || {
        while !stop_r.load(Ordering::Relaxed) {
            assert_eq!(std::fs::read_to_string(&other_p).unwrap(), "other\n");
            reads_r.fetch_add(1, Ordering::Relaxed);
            std::thread::sleep(Duration::from_millis(20));
        }
    });

    let started = Instant::now();
    let err = aigit_readfs::swap(&layer, &l2, None, &[PathBuf::from("a.txt")]).unwrap_err();
    let elapsed = started.elapsed();
    stop_readers.store(true, Ordering::Relaxed);
    reader.join().unwrap();

    eprintln!(
        "swap 真被写句柄占着耗时：{} ms（上限 {} ms，期间并发读 {} 次）",
        elapsed.as_millis(),
        RELEASE_SETTLE.as_millis(),
        reads.load(Ordering::Relaxed)
    );
    assert_eq!(err.code, "conflict", "{err}");
    assert!(err.message.contains("正被打开来写"), "{err}");
    assert!(
        elapsed >= RELEASE_SETTLE.saturating_sub(Duration::from_millis(200)),
        "应等到收尾上限才报正被打开来写：elapsed={elapsed:?}"
    );
    assert!(
        reads.load(Ordering::Relaxed) >= 5,
        "收尾等待期间不能持 cow.op 写锁阻塞并发 FUSE 读：reads={}",
        reads.load(Ordering::Relaxed)
    );
    assert_eq!(
        aigit_readfs::read_lower(&layer).unwrap(),
        Some(l1.canonicalize().unwrap())
    );
    drop(holder);
    mount.unmount().unwrap();
}

/// 写句柄在收尾时间内（约 150ms）关闭时，换层在收尾窗口内成功。
#[test]
fn swap_succeeds_when_held_write_closes_within_settle_window() {
    if !fuse_or_skip("swap_succeeds_when_held_write_closes_within_settle_window") {
        return;
    }
    let lab = Scratch::new("settle-swap-delayed");
    lab.write("l1/a.txt", "v1\n");
    lab.write("l2/a.txt", "v2\n");
    let (l1, l2, layer, mp) = (
        lab.path("l1"),
        lab.path("l2"),
        lab.path("layer"),
        lab.path("mp"),
    );

    let mount = Mount::cow_at(&l1, &layer, &mp).unwrap();
    let ready = lab.path("delayed.ready");
    let script = format!(
        "exec 3>>'{}'; echo ok > '{}'; sleep 0.15; exec 3>&-",
        mp.join("a.txt").display(),
        ready.display()
    );
    let mut delayed = spawn_fd_holder(&script, &ready, "delayed holder opened fd");

    let t0 = Instant::now();
    let said = aigit_readfs::swap(&layer, &l2, None, &[PathBuf::from("a.txt")]).unwrap();
    let elapsed = t0.elapsed();
    let _ = delayed.wait();
    eprintln!("swap 等到 150ms 后释放成功耗时：{} ms", elapsed.as_millis());
    assert_eq!(said["mounted"], true, "{said}");
    assert_eq!(std::fs::read_to_string(mp.join("a.txt")).unwrap(), "v2\n");
    mount.unmount().unwrap();
}

/// 故意留后台进程占着挂载点时，`cow unmount` 等满收尾上限仍报 `busy`（S14 不变）；
/// 进程在收尾时间内退出时，`cow unmount` 干净卸载成功。
#[test]
fn cow_unmount_waits_for_held_process_and_still_reports_busy() {
    if !fuse_or_skip("cow_unmount_waits_for_held_process_and_still_reports_busy") {
        return;
    }
    let lab = Scratch::new("settle-unmount-cow");
    lab.write("lower/a.txt", "a\n");
    let (lower, layer, mp) = (lab.path("lower"), lab.path("layer"), lab.path("mp"));

    let (mut guard, _) = spawn_cow_mount(&lower, &layer, &mp);
    let mp_canon = guard.mp.clone();

    // 1. 长期占用：等到收尾上限仍报 busy 且保持挂载存活。
    let ready = lab.path("um-holder.ready");
    let script = format!(
        "exec 3<'{}'; echo ok > '{}'; exec sleep 30",
        mp_canon.join("a.txt").display(),
        ready.display()
    );
    let holder_child = spawn_fd_holder(&script, &ready, "unmount holder opened fd");
    let holder_pid = holder_child.id();
    let holder = KillOnDrop(Some(holder_child));

    let t0 = Instant::now();
    let mut um_cmd = readfs();
    um_cmd.args(["cow", "unmount", "--layer"]).arg(&layer);
    let um_out = run_timeout("cow unmount while held", &mut um_cmd);
    let um_elapsed = t0.elapsed();
    let um_json = json(&um_out);
    eprintln!(
        "cow unmount 真被进程占着耗时：{} ms（上限 {} ms）",
        um_elapsed.as_millis(),
        RELEASE_SETTLE.as_millis()
    );
    assert_eq!(um_out.status.code(), Some(125), "{um_json}");
    assert_eq!(um_json["error"], "busy", "{um_json}");
    assert!(
        um_json["data"]["holders"]
            .as_array()
            .is_some_and(|hs| hs.iter().any(|h| h["pid"] == holder_pid)),
        "data.holders 应包含占用进程 {holder_pid}：{um_json}"
    );
    assert!(
        um_elapsed >= RELEASE_SETTLE.saturating_sub(Duration::from_millis(200)),
        "应等到收尾上限才报 busy：elapsed={um_elapsed:?}"
    );
    assert!(mounted(&mp_canon), "S14：报 busy 时绝不能卸掉挂载点");
    drop(holder);

    // 2. 进程在收尾时间内退出：干净卸载成功。
    let short_ready = lab.path("short-holder.ready");
    let short_script = format!(
        "exec 3<'{}'; echo ok > '{}'; sleep 0.15",
        mp_canon.join("a.txt").display(),
        short_ready.display()
    );
    let mut short_holder = spawn_fd_holder(&short_script, &short_ready, "short holder opened fd");

    let t1 = Instant::now();
    let mut ok_cmd = readfs();
    ok_cmd.args(["cow", "unmount", "--layer"]).arg(&layer);
    let ok_out = run_timeout("cow unmount after short holder", &mut ok_cmd);
    let ok_elapsed = t1.elapsed();
    let _ = short_holder.wait();
    let ok_json = json(&ok_out);
    eprintln!(
        "cow unmount 等到 150ms 后释放成功耗时：{} ms",
        ok_elapsed.as_millis()
    );
    assert!(ok_out.status.success(), "{ok_json}");
    assert_eq!(ok_json["lazy_unmount"], false, "{ok_json}");
    assert!(!mounted(&mp_canon));
    assert!(guard.child.take().unwrap().wait().unwrap().success());
}

/// `aigit-readfs run` 中命令故意留一个后台进程占着挂载点时，等满收尾上限后仍回退 `lazy_unmount: true`。
#[test]
fn run_waits_for_background_child_before_lazy_unmount() {
    if !fuse_or_skip("run_waits_for_background_child_before_lazy_unmount") {
        return;
    }
    let lab = Scratch::new("settle-unmount-run");
    let src = lab.path("run-src");
    lab.write("run-src/a.txt", "a\n");
    let bg_pid_file = lab.path("bg.pid");
    let run_script = format!(
        "sleep 30 </dev/null >/dev/null 2>&1 & echo $! > '{}'",
        bg_pid_file.display()
    );
    let t0 = Instant::now();
    let (code, run_json, run_out) = run_in(&src, &["sh", "-c", &run_script]);
    let elapsed = t0.elapsed();
    let bg_pid = std::fs::read_to_string(&bg_pid_file)
        .ok()
        .and_then(|s| s.trim().parse::<u32>().ok());
    let _kill_bg = KillPidOnDrop(bg_pid);
    let stderr = String::from_utf8_lossy(&run_out.stderr);
    eprintln!(
        "aigit-readfs run 留后台进程耗时：{} ms（上限 {} ms）",
        elapsed.as_millis(),
        RELEASE_SETTLE.as_millis()
    );
    assert_eq!(code, 0, "{stderr}");
    assert_eq!(run_json["ok"], true, "{run_json}");
    assert_eq!(run_json["lazy_unmount"], true, "{run_json}");
    assert!(stderr.contains("懒卸载"), "{stderr}");
    assert!(
        elapsed >= RELEASE_SETTLE.saturating_sub(Duration::from_millis(200)),
        "应等到收尾上限才退化懒卸载：elapsed={elapsed:?}"
    );
}
