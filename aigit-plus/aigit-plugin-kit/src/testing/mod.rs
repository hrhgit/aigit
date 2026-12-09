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

pub use build::{aigit_bin, build_bin, is_bin_fresh, use_built_aigit};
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

/// 从帮助文本中提取所有以给定前缀（如 `aigit.`、`merge.`）开头的 git 配置键（规整为小写集合）。
pub fn extract_config_keys(text: &str, prefixes: &[&str]) -> std::collections::BTreeSet<String> {
    let mut keys = std::collections::BTreeSet::new();
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let is_key_char = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_');
        if !is_key_char(bytes[i]) {
            i += 1;
            continue;
        }
        let start = i;
        while i < bytes.len() && is_key_char(bytes[i]) {
            i += 1;
        }
        let tok = text[start..i].trim_matches('.');
        if prefixes
            .iter()
            .any(|p| tok.starts_with(p) && tok.len() > p.len())
        {
            keys.insert(tok.to_ascii_lowercase());
        }
    }
    keys
}

/// 读取仓库本地（`--local`）git 配置的全部键名（小写集合）。
pub fn local_config_keys(repo: &TestRepo) -> std::collections::BTreeSet<String> {
    let out = repo.git_try(&repo.repo, &["config", "--local", "--list"]);
    if out.code != 0 {
        return std::collections::BTreeSet::new();
    }
    out.out
        .lines()
        .filter_map(|line| {
            line.split_once('=')
                .map(|(k, _)| k.trim().to_ascii_lowercase())
        })
        .filter(|k| !k.is_empty())
        .collect()
}

/// 断言插件 `--help`（主帮助的 `install`/`uninstall` 行以及 `install --help`、`uninstall --help`）
/// 列出的配置键，与实际运行 `install` 后本地 git 配置里新增的键完全一致（排除 `aigit plugin add`
/// 随登记点附带管理的 `aigit.<name>.program` 和 `aigit.<name>.events`），且 `uninstall` 后
/// 这些键（含 `aigit.<name>.events`）全部撤干净。
/// 返回 `install` 实际新增的配置键集合，供继续核对设计文档。
pub fn assert_help_matches_install_config(
    repo: &TestRepo,
    plugin_bin: &str,
    plugin_name: Option<&str>,
    prefixes: &[&str],
) -> std::collections::BTreeSet<String> {
    let top_help = repo.exec(plugin_bin, &repo.repo, &["--help"], &[], None);
    assert_eq!(top_help.code, 0, "{} {}", top_help.out, top_help.err);
    let install_line = top_help
        .out
        .lines()
        .find(|l| l.trim_start().starts_with("install "))
        .unwrap_or_else(|| panic!("missing install line in --help:\n{}", top_help.out));
    let uninstall_line = top_help
        .out
        .lines()
        .find(|l| l.trim_start().starts_with("uninstall "))
        .unwrap_or_else(|| panic!("missing uninstall line in --help:\n{}", top_help.out));
    let install_help = repo.exec(plugin_bin, &repo.repo, &["install", "--help"], &[], None);
    assert_eq!(
        install_help.code, 0,
        "{} {}",
        install_help.out, install_help.err
    );
    let uninstall_help = repo.exec(plugin_bin, &repo.repo, &["uninstall", "--help"], &[], None);
    assert_eq!(
        uninstall_help.code, 0,
        "{} {}",
        uninstall_help.out, uninstall_help.err
    );

    let aigit_exe = repo.aigit.to_string_lossy().into_owned();
    let envs = [("AIGIT_EXE", aigit_exe.as_str())];
    let before = local_config_keys(repo);
    let inst = repo.exec(plugin_bin, &repo.repo, &["install", "--json"], &envs, None);
    assert_eq!(inst.code, 0, "install failed: {} {}", inst.out, inst.err);
    let after = local_config_keys(repo);

    let program_key = plugin_name.map(|n| format!("aigit.{n}.program"));
    let events_key = plugin_name.map(|n| format!("aigit.{n}.events"));
    let all_added: std::collections::BTreeSet<String> =
        after.difference(&before).cloned().collect();
    let added: std::collections::BTreeSet<String> = all_added
        .iter()
        .filter(|k| {
            program_key.as_deref() != Some(k.as_str()) && events_key.as_deref() != Some(k.as_str())
        })
        .cloned()
        .collect();
    assert!(!added.is_empty(), "install added no git config keys");

    let top_install_keys = extract_config_keys(install_line, prefixes);
    let top_uninstall_keys = extract_config_keys(uninstall_line, prefixes);
    let sub_install_keys = extract_config_keys(&install_help.out, prefixes);
    let sub_uninstall_keys = extract_config_keys(&uninstall_help.out, prefixes);

    assert_eq!(
        top_install_keys, added,
        "--help install 行列出的键与实际新增配置不一致：\nline={install_line}\nadded={added:?}"
    );
    assert_eq!(
        top_uninstall_keys, added,
        "--help uninstall 行列出的键与实际新增配置不一致：\nline={uninstall_line}\nadded={added:?}"
    );
    assert_eq!(
        sub_install_keys, added,
        "install --help 列出的键与实际新增配置不一致：\n{}\nadded={added:?}",
        install_help.out
    );
    assert_eq!(
        sub_uninstall_keys, added,
        "uninstall --help 列出的键与实际新增配置不一致：\n{}\nadded={added:?}",
        uninstall_help.out
    );

    let uninst = repo.exec(
        plugin_bin,
        &repo.repo,
        &["uninstall", "--json"],
        &envs,
        None,
    );
    assert_eq!(
        uninst.code, 0,
        "uninstall failed: {} {}",
        uninst.out, uninst.err
    );
    let after_uninst = local_config_keys(repo);
    let leftover: Vec<&String> = all_added
        .iter()
        .filter(|k| program_key.as_deref() != Some(k.as_str()) && after_uninst.contains(*k))
        .collect();
    assert!(
        leftover.is_empty(),
        "uninstall left keys behind: {leftover:?}"
    );
    added
}

/// 从设计文档里提取某条安装/卸载命令说明（该行；非表格行且紧跟围栏代码块时一并读取代码块）中列出的配置键。
pub fn extract_doc_install_keys(
    doc: &str,
    cmd: &str,
    prefixes: &[&str],
) -> Option<std::collections::BTreeSet<String>> {
    let needle = format!("`{cmd}`");
    let lines: Vec<&str> = doc.lines().collect();
    let idx = lines.iter().position(|l| l.contains(&needle))?;
    let mut keys = extract_config_keys(lines[idx], prefixes);
    if !lines[idx].trim_start().starts_with('|') {
        let mut j = idx + 1;
        while j < lines.len() && lines[j].trim().is_empty() {
            j += 1;
        }
        if j < lines.len() && lines[j].trim_start().starts_with("```") {
            j += 1;
            while j < lines.len() && !lines[j].trim_start().starts_with("```") {
                keys.extend(extract_config_keys(lines[j], prefixes));
                j += 1;
            }
        }
    }
    Some(keys)
}

/// 断言设计文档（相对工作区根的路径 `doc_rel`）中每条 `cmds` 说明列出的配置键与 `added` 完全一致。
pub fn assert_doc_matches_install_config(
    doc_rel: &str,
    cmds: &[&str],
    added: &std::collections::BTreeSet<String>,
    prefixes: &[&str],
) {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("workspace root");
    let path = root.join(doc_rel);
    let text = fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("读取文档 {} 失败：{e}", path.display()));
    for cmd in cmds {
        let keys = extract_doc_install_keys(&text, cmd, prefixes)
            .unwrap_or_else(|| panic!("文档 {doc_rel} 中未找到 `{cmd}` 说明行"));
        assert_eq!(
            &keys, added,
            "文档 {doc_rel} 中 `{cmd}` 列出的配置键与实际安装新增键不一致：\ndoc={keys:?}\nadded={added:?}"
        );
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
    fn extract_doc_install_keys_checks_tables_codeblocks_and_catches_missing_keys() {
        let doc =
            "| 命令 | 做什么 |\n| `aigit bigfile install` / `uninstall` | 登记 `aigit.onEvent` |\n";
        let got = super::extract_doc_install_keys(doc, "aigit bigfile install", &["aigit."])
            .expect("table row found");
        let want: std::collections::BTreeSet<String> = ["aigit.onevent", "aigit.status"]
            .into_iter()
            .map(str::to_string)
            .collect();
        assert_ne!(got, want, "漏写 aigit.status 必须被检出");

        let md = "`aigit mergedriver install` 写配置：\n\n```\nmerge.aigit-mergedriver.name = x\nmerge.default = aigit-mergedriver\n```\n";
        let got_md = super::extract_doc_install_keys(md, "aigit mergedriver install", &["merge."])
            .expect("codeblock found");
        assert!(got_md.contains("merge.aigit-mergedriver.name"));
        assert!(got_md.contains("merge.default"));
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
