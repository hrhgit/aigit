//! 插件共用的纯辅助小工具：FNV-1a 散列、路径前缀匹配、相对路径规整、
//! 人类可读相对时间/时长格式、上限 8 线程的并行执行，以及带独立 stdin 写线程的子进程执行。

use std::io::{self, Write};
use std::path::Path;
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

/// 并发扫描/批量处理的工作线程上限。
pub const MAX_WORKERS: usize = 8;

/// 流式 64 位 FNV-1a 散列器（初值 `0xcbf2_9ce4_8422_2325`，乘数 `0x0100_0000_01b3`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fnv1a64(u64);

impl Fnv1a64 {
    pub const OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
    pub const PRIME: u64 = 0x0100_0000_01b3;

    pub const fn new() -> Self {
        Self(Self::OFFSET_BASIS)
    }

    pub fn update(&mut self, bytes: &[u8]) -> &mut Self {
        for &byte in bytes {
            self.0 ^= u64::from(byte);
            self.0 = self.0.wrapping_mul(Self::PRIME);
        }
        self
    }

    pub const fn finish(self) -> u64 {
        self.0
    }
}

impl Default for Fnv1a64 {
    fn default() -> Self {
        Self::new()
    }
}

/// 64 位 FNV-1a 散列。
pub fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut h = Fnv1a64::new();
    h.update(bytes);
    h.finish()
}

/// 两段字符串以 NUL 分隔后的 64 位 FNV-1a 散列（避免 `("ab","c")` 与 `("a","bc")` 相撞）。
pub fn fnv1a64_pair(a: &str, b: &str) -> u64 {
    let mut h = Fnv1a64::new();
    h.update(a.as_bytes()).update(b"\0").update(b.as_bytes());
    h.finish()
}

/// `path` 是否位于目录前缀 `dir` 之下（按 `/` 分段匹配，不把 `ab/x` 误判在 `a` 下）。
pub fn path_under(path: &str, dir: &str) -> bool {
    !dir.is_empty()
        && path
            .strip_prefix(dir)
            .is_some_and(|rest| rest.starts_with('/'))
}

/// 文件 `file` 是否命中目标 `target`（同名文件，或位于目录前缀 `target` 之下）。
pub fn path_matches(file: &str, target: &str) -> bool {
    file == target || path_under(file, target)
}

/// 规整仓库内相对路径：去掉前导 `./` 与多余 `.`、反斜杠转为 `/`、消去安全内部 `..`；
/// 绝对路径、带盘符路径、跳出仓库根的 `..` 或空结果返回 `None`。
pub fn normalize_rel_path(raw: &str) -> Option<String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    let has_drive =
        raw.len() >= 2 && raw.as_bytes()[0].is_ascii_alphabetic() && raw.as_bytes()[1] == b':';
    if raw.starts_with('/') || raw.starts_with('\\') || Path::new(raw).is_absolute() || has_drive {
        return None;
    }
    let mut parts: Vec<&str> = Vec::new();
    for seg in raw.split(['/', '\\']) {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            other => parts.push(other),
        }
    }
    if parts.is_empty() {
        return None;
    }
    Some(parts.join("/"))
}

/// 对 `items` 中每项并发执行 `f`（最多 [`MAX_WORKERS`] 个线程；0 或 1 项时不额外建线程）。
pub fn for_each_parallel<T: Sync>(items: &[T], f: impl Fn(&T) + Sync) {
    for_each_parallel_until(items, None, f);
}

/// 同 [`for_each_parallel`]，到达 `deadline` 后不再启动新条目。
pub fn for_each_parallel_until<T: Sync>(
    items: &[T],
    deadline: Option<Instant>,
    f: impl Fn(&T) + Sync,
) {
    match items {
        [] => {}
        [one] => {
            if deadline.is_none_or(|d| Instant::now() < d) {
                f(one);
            }
        }
        many => {
            let next = AtomicUsize::new(0);
            let workers = many.len().min(MAX_WORKERS);
            std::thread::scope(|scope| {
                for _ in 0..workers {
                    let next = &next;
                    let f = &f;
                    scope.spawn(move || {
                        loop {
                            if deadline.is_some_and(|d| Instant::now() >= d) {
                                break;
                            }
                            let idx = next.fetch_add(1, Ordering::Relaxed);
                            let Some(item) = many.get(idx) else {
                                break;
                            };
                            f(item);
                        }
                    });
                }
            });
        }
    }
}

/// Unix 秒数写成 `2026-12-30 06:38:49 UTC`。
pub fn utc_time(secs: i64) -> String {
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // 从 0000-03-01 数起，闰日落在一年的最后。
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    let (h, m, s) = (rem / 3600, rem % 3600 / 60, rem % 60);
    format!("{year:04}-{month:02}-{day:02} {h:02}:{m:02}:{s:02} UTC")
}

/// 给人看的时间差（多久之前，如 `2 秒前`、`3 分钟前`、`2 小时前`、`3 天前`）。
pub fn format_age(now_secs: i64, ts: i64) -> String {
    let diff = now_secs.saturating_sub(ts);
    format!("{}前", format_duration(diff))
}

/// 给人看的持续时长（如 `5 秒`、`12 分钟`、`2 小时`、`3 天`）。
pub fn format_duration(secs: i64) -> String {
    let secs = secs.max(0);
    if secs < 60 {
        format!("{secs} 秒")
    } else if secs < 3600 {
        format!("{} 分钟", secs / 60)
    } else if secs < 86_400 {
        format!("{} 小时", secs / 3600)
    } else {
        format!("{} 天", secs / 86_400)
    }
}

/// 限时等子进程自己退出；超过 `grace` 还没退就强杀并回收，避免留僵尸进程。
pub fn reap_child(child: &mut Child, grace: Duration) {
    let deadline = Instant::now() + grace;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return,
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10));
            }
            _ => break,
        }
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// 运行一条子进程并等待退出；有 `input` 时另起线程写入 stdin，避免双向管道写满死锁。
pub(crate) fn spawn_with_input(cmd: &mut Command, input: Option<&[u8]>) -> io::Result<Output> {
    let stdin = if input.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    };
    let mut child = cmd
        .stdin(stdin)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let writer = input.map(|data| {
        let mut stdin = child.stdin.take().expect("piped stdin");
        let data = data.to_vec();
        std::thread::spawn(move || {
            let _ = stdin.write_all(&data);
        })
    });
    let out = child.wait_with_output();
    if let Some(w) = writer {
        let _ = w.join();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn utc_time_handles_leap_days_and_the_epoch() {
        for (secs, want) in [
            (0, "1970-01-01 00:00:00 UTC"),
            (-1, "1969-12-31 23:59:59 UTC"),
            (951_782_400, "2000-02-29 00:00:00 UTC"),
            (1_798_612_729, "2026-12-30 06:38:49 UTC"),
        ] {
            assert_eq!(super::utc_time(secs), want);
        }
    }

    #[test]
    fn fnv1a_matches_standard_vectors_and_separates_pairs() {
        assert_eq!(fnv1a64(b""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(fnv1a64(b"a"), 0xaf63_dc4c_8601_ec8c);
        assert_eq!(fnv1a64(b"foobar"), 0x8594_4171_f739_67e8);
        let mut streamed = Fnv1a64::new();
        streamed.update(b"foo").update(b"bar");
        assert_eq!(streamed.finish(), fnv1a64(b"foobar"));
        assert_ne!(fnv1a64_pair("ab", "c"), fnv1a64_pair("a", "bc"));
        assert_eq!(fnv1a64_pair("a", "b"), fnv1a64_pair("a", "b"));
    }

    #[test]
    fn path_prefix_and_rel_path_normalization() {
        assert!(path_under("src/a.rs", "src"));
        assert!(!path_under("src2/a.rs", "src"));
        assert!(!path_under("src", "src"));
        assert!(!path_under("src/a.rs", ""));
        assert!(path_matches("src/a.rs", "src/a.rs"));
        assert!(path_matches("src/a.rs", "src"));
        assert!(!path_matches("src2/a.rs", "src"));

        assert_eq!(
            normalize_rel_path("./src/a.rs").as_deref(),
            Some("src/a.rs")
        );
        assert_eq!(
            normalize_rel_path(r".\src\sub\a.rs").as_deref(),
            Some("src/sub/a.rs")
        );
        assert_eq!(normalize_rel_path("a/b/../c.rs").as_deref(), Some("a/c.rs"));
        assert_eq!(normalize_rel_path("src/a.rs/").as_deref(), Some("src/a.rs"));
        assert_eq!(normalize_rel_path(""), None);
        assert_eq!(normalize_rel_path("./."), None);
        assert_eq!(normalize_rel_path("/etc/passwd"), None);
        assert_eq!(normalize_rel_path(r"C:\a\b"), None);
        assert_eq!(normalize_rel_path("../out.rs"), None);
        assert_eq!(normalize_rel_path("a/../../out.rs"), None);
    }

    #[test]
    fn for_each_parallel_processes_empty_single_and_many() {
        let sum = AtomicUsize::new(0);
        for_each_parallel::<usize>(&[], |_| {
            sum.fetch_add(1, Ordering::Relaxed);
        });
        assert_eq!(sum.load(Ordering::Relaxed), 0);

        for_each_parallel(&[7usize], |n| {
            sum.fetch_add(*n, Ordering::Relaxed);
        });
        assert_eq!(sum.load(Ordering::Relaxed), 7);

        let nums: Vec<usize> = (1..=30).collect();
        for_each_parallel(&nums, |n| {
            sum.fetch_add(*n, Ordering::Relaxed);
        });
        assert_eq!(sum.load(Ordering::Relaxed), 7 + 465);
    }

    #[test]
    fn format_duration_and_age_cover_units_and_clamp_negative() {
        assert_eq!(format_duration(-5), "0 秒");
        assert_eq!(format_duration(0), "0 秒");
        assert_eq!(format_duration(59), "59 秒");
        assert_eq!(format_duration(60), "1 分钟");
        assert_eq!(format_duration(3599), "59 分钟");
        assert_eq!(format_duration(3600), "1 小时");
        assert_eq!(format_duration(86_399), "23 小时");
        assert_eq!(format_duration(86_400), "1 天");
        assert_eq!(format_age(1000, 995), "5 秒前");
        assert_eq!(format_age(1000, 1050), "0 秒前");
        assert_eq!(format_age(10_000, 10_000 - 7200), "2 小时前");
    }

    #[test]
    fn reap_child_waits_for_fast_exit_and_kills_stuck_child() {
        let mut fast = crate::platform::shell_command("exit 0", &[])
            .spawn()
            .unwrap();
        reap_child(&mut fast, Duration::from_millis(500));
        assert!(fast.try_wait().unwrap().is_some());

        let (prog, args) = crate::platform::sleep_command(30);
        let mut slow = Command::new(prog).args(args).spawn().unwrap();
        let t0 = Instant::now();
        reap_child(&mut slow, Duration::from_millis(60));
        assert!(t0.elapsed() < Duration::from_secs(2));
        assert!(slow.try_wait().unwrap().is_some());
    }
}
