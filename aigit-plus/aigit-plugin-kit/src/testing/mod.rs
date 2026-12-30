//! 插件集成测试共用的构建、隔离仓库、锁等待与辅助工具。
//!
//! - [`aigit_bin`] / [`build_bin`]：按构建输入时间戳决定是否调用 `cargo build`（避免与并发
//!   `cargo clippy` 在 `target/.cargo-lock` 上互等）。
//! - [`test_path`]：构造剥离宿主机已装 `aigit`/`aigit-*` 目录的隔离 `PATH`。
//! - [`TestRepo`] / [`RunOut`]：建临时隔离仓库、硬链接测试二进制、统一隔离调用者的仓库和会话、
//!   `Drop` 时统一等中心后台锁释放再删目录。
//! - [`wait_center_idle`]：等待中心、订阅者和各工作目录的后台锁释放。

mod build;
mod path;
mod repo;
mod run_lock_owner;
mod wait;

pub use build::{aigit_bin, build_bin, is_bin_fresh, use_built_aigit};
pub use path::test_path;
pub use repo::{MAIN_REF, RunOut, TestRepo};
pub use run_lock_owner::{run_lock_owner, spawn_run_lock_owner};
pub use wait::{
    WAIT_LIMIT, run_output_timeout, wait_center_idle, wait_centers_idle, wait_child_output,
    wait_for, wait_for_ok, wait_locks_free, wait_until, wait_until_ok,
};

use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, Command};

/// 没指定运行位置时，从测试目录启动，避免把调用测试的仓库当成被测仓库。
pub fn test_cwd(cmd: &mut Command, root: &Path) {
    if cmd.get_current_dir().is_none() {
        cmd.current_dir(root);
    }
}

/// 直接运行插件的测试可以再用 `current_dir` 指定自己的仓库。
pub fn test_command(program: impl AsRef<std::ffi::OsStr>) -> Command {
    let mut cmd = Command::new(program);
    isolate_test_env(&mut cmd);
    test_cwd(&mut cmd, &std::env::temp_dir());
    cmd
}

/// 供 tempfile::tempdir_in 创建独立的通信目录。Unix 套接字的完整路径
/// 必须装进 sockaddr_un，不能带上测试工作目录里任意深的 TMPDIR 前缀。
pub fn socket_temp_root() -> PathBuf {
    if cfg!(unix) {
        PathBuf::from("/tmp")
    } else {
        std::env::temp_dir()
    }
}

/// 被测命令和临时仓库都从自己的现场出发。工具链、宿主配置目录和
/// AIGIT_TEST_* 保留。需要特定作者或 hook 的用例在这之后显式传入。
pub fn isolate_test_env(cmd: &mut Command) {
    crate::aigit::clear_detached_env(cmd);
    for name in [
        "AIGIT_EXE",
        "AIGIT_AGENT",
        "CODEX_THREAD_ID",
        "CLAUDE_CODE_SESSION_ID",
        "ANTIGRAVITY_ROOT_CONVERSATION_ID",
        "ANTIGRAVITY_CONVERSATION_ID",
        "DSH_SESSION_ID",
        "AIGIT_AGENT_LOG",
        "AIGIT_AGENT_REPLY",
        "CLAUDE_CODE_MESSAGING_SOCKET",
        "CLAUDE_CODE_MESSAGING_TOKEN",
        "ANTIGRAVITY_SERVER_CSRF_TOKEN",
        "GIT_NAMESPACE",
        "GIT_SHALLOW_FILE",
        "GIT_GRAFT_FILE",
        "GIT_QUARANTINE_PATH",
        "GIT_REPLACE_REF_BASE",
        "GIT_SUPER_PREFIX",
    ] {
        cmd.env_remove(name);
    }
    // The host can inject Git configuration through a counted environment
    // block.  Test repositories must not inherit those entries because they
    // bypass the isolated global config above.
    for (name, _) in std::env::vars_os() {
        let Some(name_text) = name.to_str() else {
            continue;
        };
        if matches!(
            name_text,
            "GIT_CONFIG"
                | "GIT_CONFIG_PARAMETERS"
                | "GIT_CONFIG_SYSTEM"
                | "GIT_CONFIG_GLOBAL"
                | "GIT_CONFIG_LOCAL"
                | "GIT_CONFIG_COUNT"
        ) || name_text.starts_with("GIT_CONFIG_KEY_")
            || name_text.starts_with("GIT_CONFIG_VALUE_")
        {
            cmd.env_remove(name);
        }
    }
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
        copy_bin(src, &dst);
    }
    dst
}

/// 复制一个随后要运行的程序。需要独立副本时用它，否则用 `link_bin`。
///
/// macOS 上优先克隆独立文件。其余 Unix 复制交给 `cp`。若由本进程写，
/// 别的测试线程恰好在这时启动子进程，子进程会短暂继承写句柄，
/// 运行副本时系统就报“文件正忙”。
pub fn copy_bin(src: impl AsRef<Path>, dst: impl AsRef<Path>) {
    let (src, dst) = (src.as_ref(), dst.as_ref());
    #[cfg(target_os = "macos")]
    if clone_bin(src, dst) {
        return;
    }
    let done = if cfg!(unix) {
        Command::new("cp")
            .arg(src)
            .arg(dst)
            .status()
            .map(|s| s.success())
    } else {
        fs::copy(src, dst).map(|_| true)
    };
    assert!(
        matches!(done, Ok(true)),
        "复制 {} 到 {} 失败：{done:?}",
        src.display(),
        dst.display()
    );
}

// clonefile 不打开可继承的写句柄。目标已存在、跨卷或不支持克隆时仍由 cp 复制。
#[cfg(target_os = "macos")]
fn clone_bin(src: &Path, dst: &Path) -> bool {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    if !src.symlink_metadata().is_ok_and(|meta| meta.is_file()) {
        return false;
    }
    let (Ok(src), Ok(dst)) = (
        CString::new(src.as_os_str().as_bytes()),
        CString::new(dst.as_os_str().as_bytes()),
    ) else {
        return false;
    };
    // SAFETY: 两个路径均以 NUL 结尾，且在调用期间有效。
    unsafe { libc::clonefile(src.as_ptr(), dst.as_ptr(), 0) == 0 }
}

/// 在隔离的测试 `PATH` 中放入一个可用的 Python 3.10+，供带 Python shebang 的测试宿主使用。
pub fn link_python3(bin_dir: &Path) -> bool {
    let Some(path) = std::env::var_os("PATH") else {
        return false;
    };
    let Some(target) = find_python3(std::env::split_paths(&path)) else {
        return false;
    };
    #[cfg(unix)]
    {
        let quoted = format!("'{}'", target.to_string_lossy().replace('\'', "'\\''"));
        write_exec(
            bin_dir.join("python3"),
            &format!("#!/bin/sh\nexec {quoted} \"$@\"\n"),
        );
    }
    #[cfg(not(unix))]
    {
        link_bin(bin_dir, target, "python3");
    }
    true
}

fn find_python3(dirs: impl Iterator<Item = PathBuf>) -> Option<PathBuf> {
    for dir in dirs {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        let mut names: Vec<_> = entries
            .flatten()
            .filter_map(|entry| entry.file_name().into_string().ok())
            .filter(|name| {
                let stem = name
                    .strip_suffix(std::env::consts::EXE_SUFFIX)
                    .unwrap_or(name);
                stem == "python3"
                    || stem.strip_prefix("python3.").is_some_and(|minor| {
                        !minor.is_empty() && minor.bytes().all(|byte| byte.is_ascii_digit())
                    })
            })
            .collect();
        names.sort_by_key(|name| name != "python3");
        let mut candidates = names
            .into_iter()
            .filter_map(|name| crate::platform::find_in_dir(&dir, &name));
        if let Some(target) = candidates.find_map(usable_python3) {
            return Some(target);
        }
    }
    None
}

fn usable_python3(candidate: PathBuf) -> Option<PathBuf> {
    let status = Command::new(&candidate)
        .args([
            "-c",
            "import sys; raise SystemExit(0 if sys.version_info >= (3, 10) else 1)",
        ])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .ok()?;
    if status.success() {
        candidate.canonicalize().ok()
    } else {
        None
    }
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
/// 随登记点附带管理的 `aigit.<name>.registered` 和 `aigit.<name>.events`），且 `uninstall` 后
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

    let program_key = plugin_name.map(|n| format!("aigit.{n}.registered"));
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
        .filter(|k| after_uninst.contains(*k))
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
    use std::fs;

    #[test]
    fn copied_programs_are_independent_and_can_be_replaced() {
        let root = tempfile::tempdir().unwrap();
        let src = root.path().join("program");
        let first = root.path().join("first copy");
        let second = root.path().join("second");
        super::write_exec(&src, "#!/bin/sh\nexit 0\n");
        super::copy_bin(&src, &first);
        super::copy_bin(&src, &second);
        #[cfg(unix)]
        assert!(std::process::Command::new(&first).status().unwrap().success());

        fs::write(&first, "changed").unwrap();
        assert_eq!(fs::read(&src).unwrap(), b"#!/bin/sh\nexit 0\n");
        assert_eq!(fs::read(&second).unwrap(), fs::read(&src).unwrap());
        super::copy_bin(&first, &second);
        assert_eq!(fs::read(&second).unwrap(), b"changed");
    }

    #[cfg(unix)]
    #[test]
    fn python_search_checks_candidates_in_path_order_until_one_works() {
        let root = tempfile::tempdir().unwrap();
        let first = root.path().join("first");
        let second = root.path().join("second");
        super::write_exec(first.join("python3"), "#!/bin/sh\nexit 1\n");
        super::write_exec(first.join("python3.12"), "#!/bin/sh\nexit 0\n");
        super::write_exec(second.join("python3"), "#!/bin/sh\nexit 0\n");
        let mut dirs = [first.clone(), second.clone()].into_iter();
        assert_eq!(
            super::find_python3(&mut dirs).unwrap(),
            first.join("python3.12").canonicalize().unwrap()
        );
        assert_eq!(dirs.next(), Some(second));
    }

    #[test]
    fn extract_doc_install_keys_checks_tables_codeblocks_and_catches_missing_keys() {
        let doc =
            "| 命令 | 做什么 |\n| `aigit bigfile install` / `uninstall` | 登记 `aigit.onEvent` |\n";
        let got = super::extract_config_keys(doc, &["aigit."]);
        assert!(!got.is_empty());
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
}
