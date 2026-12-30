//! 集成测试共用的等待、锁释放与带截止时间子进程辅助（规则 2、规则 4）。
//!
//! - [`WAIT_LIMIT`]：全测试树统一的等待截止时间（120 秒），只防卡死，不赌高负载下的耗时；
//! - [`wait_for_ok`] / [`wait_until_ok`]：超时时同时报出在等的条件与最后看到的状态；
//! - [`wait_child_output`] / [`run_output_timeout`]：会卡在外部资源（FUSE、子进程）上的调用自带截止时间，到点杀掉并报出卡在哪。

use std::fmt;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

/// 整个测试树共用的条件等待截止时间（防卡死，按高负载机器定）。
pub const WAIT_LIMIT: Duration = Duration::from_secs(120);

/// 中心后台进程可能持有的静态锁文件名。
///
/// 集中保留在此一处的原因（`#42`）：
/// 1. 现有命令没有等待脱离的后台进程释放句柄的接口。
/// 2. 清理前测试可能已故意损坏或删掉 `.git/aigit`，此时再起 `aigit` 子进程会失败。
const CENTER_LOCKS: [&str; 4] = ["runner.lock", "queue.lock", "branch.lock", "refresh.lock"];

fn lock_is_free(path: &Path) -> bool {
    File::options()
        .write(true)
        .open(path)
        .or_else(|_| File::open(path))
        .map_or(true, |f| match f.try_lock() {
            Ok(()) => {
                let _ = f.unlock();
                true
            }
            Err(_) => false,
        })
}

/// 检查 `<data_dir>/event-locks/*.event.lock` 是否全部空闲；目录不存在时直接返回 true，避免无谓扫描。
fn dynamic_event_locks_free(data_dir: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(data_dir.join("event-locks")) else {
        return true;
    };
    entries.flatten().all(|entry| {
        let is_event_lock = entry
            .file_name()
            .to_str()
            .is_some_and(|n| n.ends_with(".event.lock"));
        !is_event_lock || lock_is_free(&entry.path())
    })
}

/// 检查 `<data_dir>/runner-locks/*.lock` 是否全部空闲；目录不存在时直接返回 true。
fn dynamic_runner_locks_free(data_dir: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(data_dir.join("runner-locks")) else {
        return true;
    };
    entries.flatten().all(|entry| {
        let is_runner_lock = entry
            .file_name()
            .to_str()
            .is_some_and(|n| n.ends_with(".lock"));
        !is_runner_lock || lock_is_free(&entry.path())
    })
}

/// 主检出和每个关联工作树都可能独立写入。每次复查时重新枚举，覆盖刚接入的目录。
fn workdir_locks_free(data_dir: &Path) -> bool {
    let Some(common) = data_dir.parent() else {
        return true;
    };
    if !lock_is_free(&common.join("aigit-work.lock")) {
        return false;
    }
    let Ok(entries) = std::fs::read_dir(common.join("worktrees")) else {
        return true;
    };
    entries
        .flatten()
        .all(|entry| lock_is_free(&entry.path().join("aigit-work.lock")))
}

fn center_locks_free(data_dir: &Path) -> bool {
    CENTER_LOCKS
        .iter()
        .all(|name| lock_is_free(&data_dir.join(name)))
        && dynamic_event_locks_free(data_dir)
        && dynamic_runner_locks_free(data_dir)
        && workdir_locks_free(data_dir)
}

/// 等待指定锁文件列表全部连续两次可无阻塞加锁（已释放），最多等 `limit`。
pub fn wait_locks_free(locks: &[PathBuf], limit: Duration) {
    wait_centers_idle(&[], locks, limit);
}

/// 等待一个中心的后台写入和调用方追加的插件锁（如 `worker.lock`）释放。
pub fn wait_center_idle(data_dir: &Path, extra_locks: &[PathBuf], limit: Duration) {
    if !data_dir.is_dir() && extra_locks.is_empty() {
        return;
    }
    wait_centers_idle(&[data_dir.to_path_buf()], extra_locks, limit);
}

/// 各中心共用同一个截止时间，连续两次检查中心、订阅者、工作目录及额外的锁。
/// 收尾时可以在等待结束后继续清理，重放前必须确认返回 true。
pub fn wait_centers_idle(data_dirs: &[PathBuf], extra_locks: &[PathBuf], limit: Duration) -> bool {
    let until = Instant::now() + limit;
    let mut quiet = 0;
    while quiet < 2 && Instant::now() < until {
        let all = extra_locks.iter().all(|p| lock_is_free(p))
            && data_dirs.iter().all(|dir| center_locks_free(dir));
        quiet = if all { quiet + 1 } else { 0 };
        std::thread::sleep(Duration::from_millis(5));
    }
    quiet == 2
}

/// 轮询等待 `done()` 成立，超过 `limit` 则 panic；返回实际耗时。
pub fn wait_until(what: &str, limit: Duration, mut done: impl FnMut() -> bool) -> Duration {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < limit, "等了 {limit:?} 还没有：{what}");
        std::thread::sleep(Duration::from_millis(25));
    }
    start.elapsed()
}

/// 使用统一截止时间 [`WAIT_LIMIT`] 轮询等待 `done()` 成立；返回实际耗时。
pub fn wait_for(what: &str, done: impl FnMut() -> bool) -> Duration {
    wait_until(what, WAIT_LIMIT, done)
}

/// 轮询等待 `check()` 返回 `Ok(v)`；超过 `limit` 则 panic，同时写出在等的条件与最后看到的状态。
pub fn wait_until_ok<T, E: fmt::Display>(
    what: &str,
    limit: Duration,
    mut check: impl FnMut() -> Result<T, E>,
) -> T {
    let start = Instant::now();
    loop {
        match check() {
            Ok(val) => return val,
            Err(state) => {
                assert!(
                    start.elapsed() < limit,
                    "等了 {limit:?} 还没有：{what}；最后看到：{state}"
                );
                std::thread::sleep(Duration::from_millis(25));
            }
        }
    }
}

/// 使用统一截止时间 [`WAIT_LIMIT`] 轮询等待 `check()` 返回 `Ok(v)`，超时报出条件与最后状态。
pub fn wait_for_ok<T, E: fmt::Display>(what: &str, check: impl FnMut() -> Result<T, E>) -> T {
    wait_until_ok(what, WAIT_LIMIT, check)
}

/// 等待已启动的子进程在 `limit` 内结束并收集输出；超时则杀掉子进程并 panic 报出卡在哪。
pub fn wait_child_output(what: &str, mut child: Child, limit: Duration) -> Output {
    let stdout = child.stdout.take().map(|mut pipe| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = pipe.read_to_end(&mut buf);
            buf
        })
    });
    let stderr = child.stderr.take().map(|mut pipe| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = pipe.read_to_end(&mut buf);
            buf
        })
    });
    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if start.elapsed() < limit => {
                std::thread::sleep(Duration::from_millis(15));
            }
            Ok(None) => {
                let pid = child.id();
                let _ = child.kill();
                let _ = child.wait();
                let out = stdout
                    .and_then(|h| h.join().ok())
                    .map(|b| String::from_utf8_lossy(&b).into_owned())
                    .unwrap_or_default();
                let err = stderr
                    .and_then(|h| h.join().ok())
                    .map(|b| String::from_utf8_lossy(&b).into_owned())
                    .unwrap_or_default();
                panic!(
                    "等了 {limit:?} 子进程（pid={pid}）仍未结束，已杀掉：{what}\nstdout:\n{out}\nstderr:\n{err}"
                );
            }
            Err(e) => panic!("等待子进程失败（{what}）：{e}"),
        }
    };
    let out = stdout.and_then(|h| h.join().ok()).unwrap_or_default();
    let err = stderr.and_then(|h| h.join().ok()).unwrap_or_default();
    Output {
        status,
        stdout: out,
        stderr: err,
    }
}

/// 启动 `cmd` 并在 `limit` 内收集标准输出与标准错误；超时则杀掉子进程并报出卡在哪。
pub fn run_output_timeout(what: &str, cmd: &mut Command, limit: Duration) -> Output {
    let child = cmd
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap_or_else(|e| panic!("启动子进程失败（{what}）：{e}"));
    wait_child_output(what, child, limit)
}

#[cfg(test)]
mod tests {
    use super::{WAIT_LIMIT, run_output_timeout, wait_center_idle, wait_until, wait_until_ok};
    use std::fs::File;
    use std::process::Command;
    use std::time::Duration;

    #[test]
    fn wait_until_returns_once_condition_holds() {
        assert_eq!(WAIT_LIMIT, Duration::from_secs(120));
        let mut tries = 0;
        let elapsed = wait_until("counter", Duration::from_secs(5), || {
            tries += 1;
            tries >= 3
        });
        assert_eq!(tries, 3);
        assert!(elapsed < Duration::from_secs(5));
    }

    #[test]
    fn wait_until_ok_returns_value_and_reports_last_state_on_timeout() {
        let mut tries = 0usize;
        let got = wait_until_ok("counter reaches 3", Duration::from_secs(5), || {
            tries += 1;
            if tries >= 3 {
                Ok(tries)
            } else {
                Err(format!("tries={tries}"))
            }
        });
        assert_eq!(got, 3);

        let err = std::panic::catch_unwind(|| {
            wait_until_ok::<(), _>("never ready", Duration::from_millis(60), || {
                Err("state=still_waiting")
            });
        })
        .unwrap_err();
        let msg = err
            .downcast_ref::<String>()
            .map(String::as_str)
            .or_else(|| err.downcast_ref::<&str>().copied())
            .unwrap_or("");
        assert!(
            msg.contains("never ready") && msg.contains("state=still_waiting"),
            "timeout message must include condition and last observed state: {msg}"
        );
    }

    #[test]
    fn wait_center_idle_waits_for_held_lock_to_release() {
        let dir = std::env::temp_dir().join(format!(
            "aigit-kit-idle-{}-{}",
            std::process::id(),
            aigit_plugin_kit::now()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let lock_path = dir.join("runner.lock");
        let file = File::create(&lock_path).unwrap();
        file.lock().unwrap();
        let handle = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(60));
            let _ = file.unlock();
            drop(file);
        });
        let started = std::time::Instant::now();
        wait_center_idle(&dir, &[], Duration::from_secs(2));
        let elapsed = started.elapsed();
        handle.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(elapsed >= Duration::from_millis(40), "elapsed={elapsed:?}");
    }

    #[test]
    fn center_probe_tracks_main_and_new_linked_worktrees_but_ignores_retired_locks() {
        let common = std::env::temp_dir().join(format!(
            "aigit-kit-worklocks-{}-{}",
            std::process::id(),
            aigit_plugin_kit::now()
        ));
        let data = common.join("aigit");
        std::fs::create_dir_all(&data).unwrap();
        let retired = ["spread.lock", "event.lock"].map(|name| {
            let file = File::create(data.join(name)).unwrap();
            file.lock().unwrap();
            file
        });
        assert!(super::center_locks_free(&data));
        assert!(!common.join("aigit-work.lock").exists());
        for gitdir in [common.clone(), common.join("worktrees").join(".linked")] {
            std::fs::create_dir_all(&gitdir).unwrap();
            let held = File::create(gitdir.join("aigit-work.lock")).unwrap();
            held.lock().unwrap();
            assert!(!super::center_locks_free(&data));
            let _ = held.unlock();
            drop(held);
            assert!(super::center_locks_free(&data));
        }
        let runner_locks = data.join("runner-locks");
        std::fs::create_dir_all(&runner_locks).unwrap();
        let entry_held = File::create(runner_locks.join("7.lock")).unwrap();
        entry_held.lock().unwrap();
        assert!(!super::center_locks_free(&data));
        let centers = std::slice::from_ref(&data);
        assert!(!super::wait_centers_idle(
            centers,
            &[],
            Duration::from_millis(20)
        ));
        let _ = entry_held.unlock();
        drop(entry_held);
        assert!(super::center_locks_free(&data));
        assert!(super::wait_centers_idle(centers, &[], WAIT_LIMIT));
        for file in retired {
            let _ = file.unlock();
        }
        std::fs::remove_dir_all(common).unwrap();
    }

    #[test]
    fn wait_center_idle_waits_for_dynamic_event_lock_to_release() {
        let dir = std::env::temp_dir().join(format!(
            "aigit-kit-evlock-{}-{}",
            std::process::id(),
            aigit_plugin_kit::now()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let locks_dir = dir.join("event-locks");
        std::fs::create_dir_all(&locks_dir).unwrap();
        let lock_path = locks_dir.join("p-demo-64656d6f.event.lock");
        let file = File::create(&lock_path).unwrap();
        file.lock().unwrap();
        let released = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let released_child = released.clone();
        let handle = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(60));
            released_child.store(true, std::sync::atomic::Ordering::SeqCst);
            let _ = file.unlock();
            drop(file);
        });
        wait_center_idle(&dir, &[], Duration::from_secs(2));
        assert!(
            released.load(std::sync::atomic::Ordering::SeqCst),
            "wait_center_idle returned before dynamic event lock was released"
        );
        handle.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn run_output_timeout_kills_hanging_child_and_names_what_hung() {
        const SLEEP_CHILD: &str = "AIGIT_KIT_WAIT_SLEEP_CHILD";
        if std::env::var_os(SLEEP_CHILD).is_some() {
            std::thread::sleep(Duration::from_secs(30));
            return;
        }
        let mut cmd = Command::new(std::env::current_exe().unwrap());
        cmd.args([
            "wait::tests::run_output_timeout_kills_hanging_child_and_names_what_hung",
            "--exact",
        ])
        .env(SLEEP_CHILD, "1");
        let err = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            run_output_timeout("hang-probe", &mut cmd, Duration::from_millis(120));
        }))
        .unwrap_err();
        let msg = err
            .downcast_ref::<String>()
            .map(String::as_str)
            .or_else(|| err.downcast_ref::<&str>().copied())
            .unwrap_or("");
        assert!(
            msg.contains("hang-probe") && msg.contains("已杀掉"),
            "timeout must report what hung and kill child: {msg}"
        );
    }
}
