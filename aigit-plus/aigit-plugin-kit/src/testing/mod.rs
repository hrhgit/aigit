//! 插件集成测试共用的构建、隔离仓库、锁等待与辅助工具。
//!
//! - [`aigit_bin`] / [`build_bin`]：按源码时间戳决定是否调用 `cargo build`（避免与并发
//!   `cargo clippy` 在 `target/.cargo-lock` 上互等）。
//! - [`test_path`]：构造剥离宿主机已装 `aigit`/`aigit-*` 目录的隔离 `PATH`。
//! - [`TestRepo`] / [`RunOut`]：建临时隔离仓库、硬链接测试二进制、统一清理 7 个 git 指路变量
//!   与 4 个 hook 变量、`Drop` 时统一等中心后台锁释放再删目录。
//! - [`wait_center_idle`]：把内核 `.git/aigit/*.lock` 的释放等待集中在一处。

mod build;
mod repo;

pub use build::{aigit_bin, build_bin, is_bin_fresh};
pub use repo::{MAIN_REF, RunOut, TestRepo};

use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::process::ChildStdin;
use std::time::{Duration, Instant};

/// 内核后台辅助进程可能持有的中心锁文件名。
///
/// 集中保留在此一处的原因（`#42`）：
/// 1. 现有内核命令（`aigit queue ls`、`aigit plugin ls` 等）只报告状态，不提供阻塞等待
///    已脱离后台进程（`runner` 持 `runner.lock`、`spread` 持 `spread.lock`/`branch.lock`、
///    `plugin run` 持 `event.lock`、`refresh` 持 `refresh.lock`）释放句柄的命令；
/// 2. `Drop` 清理临时仓库时，测试可能已故意损坏或删掉 `.git/aigit`，此时再起 `aigit` 子进程会失败。
///
/// 若日后内核新增 `wait-idle` 等排空命令，只需改这里一处即可让所有插件测试一起切换。
const KERNEL_LOCKS: [&str; 6] = [
    "runner.lock",
    "queue.lock",
    "branch.lock",
    "spread.lock",
    "event.lock",
    "refresh.lock",
];

/// 测试专用的 `PATH`：把测试自己的程序目录放最前面，后面接继承的 `PATH`，
/// 但过滤掉任何包含已安装 `aigit` 或 `aigit-*` 程序的目录，防止宿主机上的旧版本混入测试。
pub fn test_path(own: impl IntoIterator<Item = PathBuf>) -> OsString {
    let inherited = std::env::var_os("PATH").unwrap_or_default();
    let kept: Vec<PathBuf> = std::env::split_paths(&inherited)
        .filter(|dir| !holds_aigit(dir))
        .collect();
    for tool in ["git", "sh"] {
        assert!(
            kept.iter().any(|dir| has_program(dir, tool)),
            "{tool} 只出现在含已装 aigit 程序的 PATH 目录里；测试会过滤掉这些目录"
        );
    }
    std::env::join_paths(own.into_iter().chain(kept)).unwrap()
}

fn holds_aigit(dir: &Path) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    entries.flatten().any(|e| {
        let name = e.file_name().to_string_lossy().to_ascii_lowercase();
        let suffix = std::env::consts::EXE_SUFFIX;
        let stem = match name.strip_suffix(suffix) {
            Some(stem) if !suffix.is_empty() => stem,
            _ => &name,
        };
        (stem == "aigit" || stem.starts_with("aigit-")) && e.path().is_file()
    })
}

fn has_program(dir: &Path, name: &str) -> bool {
    dir.join(format!("{name}{}", std::env::consts::EXE_SUFFIX))
        .is_file()
}

/// 是否开启全量/重度测试（`AIGIT_TEST_LONG` 设为非空且非 `0`/`false`/`no`）。
pub fn expensive() -> bool {
    std::env::var("AIGIT_TEST_LONG").is_ok_and(|v| {
        let v = v.trim().to_ascii_lowercase();
        !v.is_empty() && v != "0" && v != "false" && v != "no"
    })
}

/// 把可执行文件 `src` 硬链接（跨文件系统时复制）到 `bin_dir/<name><EXE_SUFFIX>`，已有则覆盖。
pub fn link_bin(bin_dir: &Path, src: impl AsRef<Path>, name: &str) -> PathBuf {
    fs::create_dir_all(bin_dir).unwrap();
    let dst = bin_dir.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
    let _ = fs::remove_file(&dst);
    let src = src.as_ref();
    if fs::hard_link(src, &dst).is_err() {
        fs::copy(src, &dst)
            .unwrap_or_else(|e| panic!("复制 {} 到 {} 失败：{e}", src.display(), dst.display()));
    }
    dst
}

/// 写入脚本并设为可执行（Unix `0o755`，Windows 无操作）。
pub fn write_exec(path: impl AsRef<Path>, content: &str) {
    let path = path.as_ref();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
    crate::platform::set_executable(path).unwrap();
}

/// 等待指定锁文件列表全部连续两次可无阻塞加锁（已释放），最多等 `limit`。
pub fn wait_locks_free(locks: &[PathBuf], limit: Duration) {
    let free = |path: &Path| {
        File::options()
            .write(true)
            .open(path)
            .or_else(|_| File::open(path))
            .map_or(true, |f| f.try_lock().is_ok())
    };
    let until = Instant::now() + limit;
    let mut quiet = 0;
    while quiet < 2 && Instant::now() < until {
        let all = locks.iter().all(|p| free(p));
        quiet = if all { quiet + 1 } else { 0 };
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// 等待中心数据目录 `data_dir` 下的内核后台锁（以及调用方追加的插件锁如 `worker.lock`）全部释放，
/// 防止后台辅助进程在临时目录删除时继续写入或留下竞态。
pub fn wait_center_idle(data_dir: &Path, extra_locks: &[PathBuf], limit: Duration) {
    if !data_dir.is_dir() && extra_locks.is_empty() {
        return;
    }
    let mut locks: Vec<PathBuf> = KERNEL_LOCKS
        .iter()
        .map(|name| data_dir.join(name))
        .collect();
    locks.extend(extra_locks.iter().cloned());
    wait_locks_free(&locks, limit);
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

/// 把 `data` 写进子进程标准输入并关闭管道；子进程提前退出导致的 `BrokenPipe` 忽略，
/// 让调用方继续用退出码和输出做断言。
pub fn write_stdin(mut stdin: ChildStdin, data: &[u8]) {
    if let Err(e) = stdin.write_all(data)
        && e.kind() != ErrorKind::BrokenPipe
    {
        panic!("写入子进程标准输入失败：{e}");
    }
}

#[cfg(test)]
mod tests {
    use super::{wait_center_idle, wait_until};
    use std::fs::File;
    use std::time::Duration;

    #[test]
    fn wait_until_returns_once_condition_holds() {
        let mut tries = 0;
        let elapsed = wait_until("counter", Duration::from_secs(5), || {
            tries += 1;
            tries >= 3
        });
        assert_eq!(tries, 3);
        assert!(elapsed < Duration::from_secs(5));
    }

    #[test]
    fn wait_center_idle_waits_for_held_lock_to_release() {
        let dir = std::env::temp_dir().join(format!(
            "aigit-kit-idle-{}-{}",
            std::process::id(),
            crate::now()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let lock_path = dir.join("runner.lock");
        let file = File::create(&lock_path).unwrap();
        file.lock().unwrap();
        let handle = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(60));
            drop(file);
        });
        let started = std::time::Instant::now();
        wait_center_idle(&dir, &[], Duration::from_secs(2));
        let elapsed = started.elapsed();
        handle.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(elapsed >= Duration::from_millis(40), "elapsed={elapsed:?}");
    }
}
