//! 按构建输入的时间戳判断目标二进制是否已最新，最新时跳过 `cargo build`，
//! 避免集成测试与并发的 `cargo clippy` 在 `target/.cargo-lock` 上互等（followups #84）。

mod external;

use crate::workspace_root;
use external::{
    BinSource, go_build, is_go_bin_fresh, is_ts_bin_fresh, manifest_bin_source, ts_build,
};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::SystemTime;

/// 当前测试运行对应的构建产物目录（如 `target/debug` 或 `target/release`），供非 Rust 插件测试定位同目录程序。
pub fn target_bin_dir() -> PathBuf {
    let exe = std::env::current_exe().expect("current_exe");
    for ancestor in exe.ancestors().skip(1) {
        if let Some(name) = ancestor.file_name().and_then(|n| n.to_str())
            && matches!(name, "deps" | "build")
            && let Some(profile_dir) = ancestor.parent()
        {
            return profile_dir.to_path_buf();
        }
    }
    let parent = exe.parent().expect("exe parent");
    if let Some(profile) = parent
        .ancestors()
        .find(|p| p.ends_with("debug") || p.ends_with("release"))
    {
        return profile.to_path_buf();
    }
    let target_dir = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .map(|p| {
            if p.is_absolute() {
                p
            } else {
                workspace_root().join(p)
            }
        })
        .unwrap_or_else(|| workspace_root().join("target"));
    let profile = if exe.components().any(|c| c.as_os_str() == "release") {
        "release"
    } else {
        "debug"
    };
    target_dir.join(profile)
}

/// 和 `plugin_bin`（通常是 `aigit_test_kit::cargo_bin!("<插件>")`）在同一个构建目录里的 `aigit`。
/// 每个测试进程第一次用到时检查它是否已比工作区源码新，过期才跑 `cargo build -q -p aigit --bin aigit`，
/// 同时通过 [`aigit_plugin_kit::aigit::set_default_exe`] 登记为本测试进程内调 `aigit` 的默认路径。
pub fn aigit_bin(plugin_bin: impl AsRef<Path>) -> &'static Path {
    static BIN: OnceLock<PathBuf> = OnceLock::new();
    BIN.get_or_init(|| {
        let exe = build_bin(plugin_bin.as_ref(), "aigit", "aigit");
        aigit_plugin_kit::aigit::set_default_exe(&exe);
        exe
    })
}

/// 把本测试进程内经 `aigit-plugin-kit` 调 `aigit` 的默认路径指向本次编出的 `aigit` 并返回其路径。
pub fn use_built_aigit(plugin_bin: impl AsRef<Path>) -> &'static Path {
    aigit_bin(plugin_bin)
}

/// 按源码变化构建工作区里的某个可执行程序，返回与 `plugin_bin` 同目录下的路径。
///
/// 若目标二进制已存在且修改时间严格晚于工作区根清单、`Cargo.lock`、版本信息所用的 Git 文件，
/// 以及 `package` 及其全部工作区内路径依赖的 `Cargo.toml`、`build.rs` 和 `src/`（含目录时间戳），
/// 则直接复用，不再调用 `cargo build`（设 `AIGIT_TEST_REBUILD=1` 可强制重编）。
/// 同一进程里同时准备同一个目标的普通调用共用一次检查和构建，下一轮重新检查。
pub fn build_bin(plugin_bin: &Path, package: &str, bin: &str) -> PathBuf {
    let dir = plugin_bin.parent().expect("bin dir");
    build_in(
        dir,
        package,
        bin,
        manifest_bin_source(workspace_root(), bin),
    )
}

pub(crate) fn external_bin(bin: &str) -> Option<PathBuf> {
    let source = manifest_bin_source(workspace_root(), bin);
    if source == BinSource::Cargo {
        return None;
    }
    Some(build_in(&target_bin_dir(), bin, bin, source))
}

fn build_in(dir: &Path, package: &str, bin: &str, source: BinSource) -> PathBuf {
    let exe = dir.join(format!("{bin}{}", std::env::consts::EXE_SUFFIX));
    let force_rebuild =
        std::env::var("AIGIT_TEST_REBUILD").is_ok_and(|v| !v.trim().is_empty() && v.trim() != "0");
    let ws = workspace_root();
    match source {
        BinSource::Ts(ts_dir) => {
            prepare_bin_with(
                &exe,
                bin,
                force_rebuild,
                || is_ts_bin_fresh(&exe, ws, &ts_dir),
                || {
                    ts_build(dir, &exe, bin, &ts_dir);
                    assert!(exe.is_file(), "编完之后找不到 {bin}：{}", exe.display());
                },
            );
        }
        BinSource::Go(go_dir) => {
            prepare_bin_with(
                &exe,
                bin,
                force_rebuild,
                || is_go_bin_fresh(&exe, ws, &go_dir),
                || {
                    go_build(dir, &exe, bin, &go_dir);
                    assert!(exe.is_file(), "编完之后找不到 {bin}：{}", exe.display());
                },
            );
        }
        BinSource::Cargo => {
            prepare_bin(&exe, package, force_rebuild, || {
                cargo_build(dir, package, bin);
                assert!(exe.is_file(), "编完之后找不到 {bin}：{}", exe.display());
            });
        }
    }
    exe
}

fn prepare_bin(exe: &Path, package: &str, force: bool, build: impl FnOnce()) {
    prepare_bin_with(
        exe,
        package,
        force,
        || is_bin_fresh(exe, workspace_root(), package),
        build,
    );
}

fn prepare_bin_with(
    exe: &Path,
    key: &str,
    force: bool,
    is_fresh: impl FnOnce() -> bool,
    build: impl FnOnce(),
) {
    if force {
        return build();
    }
    build_round(exe, key).get_or_init(|| {
        if is_fresh() {
            return;
        }
        build();
    });
}

// 工作区由测试进程的 CARGO_MANIFEST_DIR 确定，目标路径区分构建目录和程序。
// 只在登记时锁表。OnceLock::get 不等待构建，构建失败时下一位可重试。
fn build_round(exe: &Path, package: &str) -> Arc<OnceLock<()>> {
    type Rounds = BTreeMap<(PathBuf, String), Arc<OnceLock<()>>>;
    static ROUNDS: Mutex<Rounds> = Mutex::new(BTreeMap::new());

    let key = (exe.to_path_buf(), package.to_owned());
    let mut rounds = ROUNDS.lock().unwrap();
    let round = rounds.entry(key).or_default();
    if round.get().is_some() {
        *round = Arc::default();
    }
    Arc::clone(round)
}

fn cargo_build(dir: &Path, package: &str, bin: &str) {
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let mut cmd = Command::new(cargo);
    cmd.args(["build", "-q", "-p", package, "--bin", bin]);
    if dir.file_name().is_some_and(|n| n == "release") {
        cmd.arg("--release");
    }
    cmd.current_dir(workspace_root());
    let status = cmd
        .status()
        .unwrap_or_else(|e| panic!("没能启动 cargo build -p {package} --bin {bin}：{e}"));
    assert!(
        status.success(),
        "cargo build -p {package} --bin {bin} 失败"
    );
}

/// 判断已编好的二进制 `exe` 是否严格新于 `package` 的构建输入。
pub fn is_bin_fresh(exe: &Path, workspace_root: &Path, package: &str) -> bool {
    let Ok(exe_mtime) = fs::metadata(exe).and_then(|m| m.modified()) else {
        return false;
    };
    let Some(newest) = newest_input_mtime(workspace_root, package) else {
        return false;
    };
    exe_mtime > newest
}

fn newest_input_mtime(workspace_root: &Path, package: &str) -> Option<SystemTime> {
    let pkg_dir = find_package_dir(workspace_root, package)?;
    let mut newest = mtime(&workspace_root.join("Cargo.toml"))?;
    let lock = workspace_root.join("Cargo.lock");
    if lock.exists() {
        newest = newest.max(mtime(&lock)?);
    }
    // build.rs embeds the revision and dirty flag even for a checkout that
    // touches only unrelated files. Follow the same Git inputs as Cargo.
    if let Ok(dirs) = aigit_plugin_kit::git::discover_dirs(workspace_root, false) {
        let head = dirs.git_dir.join("HEAD");
        newest = newest.max(mtime(&head)?);
        let contents = fs::read_to_string(head).ok()?;
        let branch = contents.trim().strip_prefix("ref:").map(str::trim);
        let inputs = [
            Some(dirs.git_dir.join("index")),
            Some(dirs.common_dir.join("packed-refs")),
            branch.map(|name| dirs.common_dir.join(name)),
        ];
        for path in inputs.into_iter().flatten() {
            if path.exists() {
                newest = newest.max(mtime(&path)?);
            }
        }
    }

    let mut visited: BTreeSet<PathBuf> = BTreeSet::new();
    let mut queue: VecDeque<PathBuf> = VecDeque::new();
    let start = fs::canonicalize(&pkg_dir).unwrap_or(pkg_dir);
    visited.insert(start.clone());
    queue.push_back(start);

    while let Some(crate_dir) = queue.pop_front() {
        let manifest = crate_dir.join("Cargo.toml");
        newest = newest.max(mtime(&manifest)?);
        let build_rs = crate_dir.join("build.rs");
        if build_rs.exists() {
            newest = newest.max(mtime(&build_rs)?);
        }
        let src_dir = crate_dir.join("src");
        if let Ok(meta) = fs::metadata(&src_dir)
            && meta.is_dir()
        {
            newest = newest_in_tree(&src_dir, newest.max(meta.modified().ok()?))?;
        }
        let text = fs::read_to_string(&manifest).ok()?;
        for rel in parse_path_deps(&text) {
            let dep_dir = crate_dir.join(rel);
            let canon = fs::canonicalize(&dep_dir).unwrap_or(dep_dir);
            if canon.join("Cargo.toml").is_file() && visited.insert(canon.clone()) {
                queue.push_back(canon);
            }
        }
    }
    Some(newest)
}

fn find_package_dir(workspace_root: &Path, package: &str) -> Option<PathBuf> {
    let text = fs::read_to_string(workspace_root.join("Cargo.toml")).ok()?;
    for member in parse_workspace_members(&text) {
        let dir = workspace_root.join(&member);
        let manifest = dir.join("Cargo.toml");
        if let Ok(content) = fs::read_to_string(&manifest)
            && parse_package_name(&content).as_deref() == Some(package)
        {
            return Some(dir);
        }
    }
    None
}

fn parse_workspace_members(toml: &str) -> Vec<String> {
    let mut members = Vec::new();
    let mut in_workspace = false;
    let mut in_members = false;
    for raw in toml.lines() {
        let line = strip_comment(raw).trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') && !in_members {
            in_workspace = line == "[workspace]";
            continue;
        }
        if !in_workspace {
            continue;
        }
        if !in_members {
            if let Some(rest) = line.strip_prefix("members")
                && let Some((_, after_eq)) = rest.split_once('=')
            {
                in_members = true;
                collect_quoted_strings(after_eq, &mut members);
                if after_eq.contains(']') {
                    in_members = false;
                }
            }
        } else {
            collect_quoted_strings(line, &mut members);
            if line.contains(']') {
                in_members = false;
            }
        }
    }
    members
}

fn parse_package_name(toml: &str) -> Option<String> {
    let mut in_package = false;
    for raw in toml.lines() {
        let line = strip_comment(raw).trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') {
            in_package = line == "[package]";
            continue;
        }
        if in_package
            && let Some(rest) = line.strip_prefix("name")
            && rest.trim_start().starts_with('=')
            && let Some((_, after_eq)) = rest.split_once('=')
        {
            let mut vals = Vec::new();
            collect_quoted_strings(after_eq, &mut vals);
            if let Some(name) = vals.into_iter().next() {
                return Some(name);
            }
        }
    }
    None
}

/// 提取 `[dependencies]` / `[build-dependencies]`（含 `target.*.dependencies` /
/// `target.*.build-dependencies`，不含 `dev-dependencies`）里的 `path = "..."`。
fn parse_path_deps(toml: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut active = false;
    for raw in toml.lines() {
        let line = strip_comment(raw).trim();
        if line.is_empty() {
            continue;
        }
        if let Some(header) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            let h = header.trim();
            let is_dev = h.contains("dev-dependencies");
            active = !is_dev && (h.contains("dependencies") || h.contains("build-dependencies"));
            continue;
        }
        if !active {
            continue;
        }
        if let Some(path) = extract_path_attr(line) {
            out.push(path);
        }
    }
    out
}

fn extract_path_attr(line: &str) -> Option<String> {
    let bytes = line.as_bytes();
    let mut i = 0;
    while i + 4 <= bytes.len() {
        let before_ok = i == 0 || !bytes[i - 1].is_ascii_alphanumeric() && bytes[i - 1] != b'_';
        if before_ok && line[i..].starts_with("path") {
            let rest = &line[i + 4..];
            let trimmed = rest.trim_start();
            if let Some(after_eq) = trimmed.strip_prefix('=') {
                let mut vals = Vec::new();
                collect_quoted_strings(after_eq, &mut vals);
                if let Some(first) = vals.into_iter().next() {
                    return Some(first);
                }
            }
        }
        i += 1;
    }
    None
}

fn strip_comment(line: &str) -> &str {
    let mut in_quotes = false;
    let mut escaped = false;
    for (idx, ch) in line.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' if in_quotes => escaped = true,
            '"' => in_quotes = !in_quotes,
            '#' if !in_quotes => return &line[..idx],
            _ => {}
        }
    }
    line
}

fn collect_quoted_strings(s: &str, out: &mut Vec<String>) {
    let mut rest = s;
    while let Some(start) = rest.find('"') {
        let after = &rest[start + 1..];
        let mut end = None;
        let mut escaped = false;
        for (idx, ch) in after.char_indices() {
            if escaped {
                escaped = false;
                continue;
            }
            if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                end = Some(idx);
                break;
            }
        }
        let Some(end) = end else { break };
        out.push(after[..end].to_string());
        rest = &after[end + 1..];
    }
}

fn mtime(path: &Path) -> Option<SystemTime> {
    fs::metadata(path).ok()?.modified().ok()
}

fn newest_in_tree(dir: &Path, mut newest: SystemTime) -> Option<SystemTime> {
    for entry in fs::read_dir(dir).ok()? {
        let entry = entry.ok()?;
        let path = entry.path();
        let meta = fs::metadata(&path).ok()?;
        newest = newest.max(meta.modified().ok()?);
        if meta.is_dir() {
            newest = newest_in_tree(&path, newest)?;
        }
    }
    Some(newest)
}

#[cfg(test)]
mod concurrent;

#[cfg(test)]
mod tests {
    use super::{is_bin_fresh, workspace_root};
    use std::fs;
    use std::time::Duration;

    #[test]
    fn is_bin_fresh_tracks_transitive_path_deps_ignores_dev_deps_and_detects_deletes() {
        let root = std::env::temp_dir().join(format!(
            "aigit-kit-fresh-{}-{}",
            std::process::id(),
            aigit_plugin_kit::now()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("crates/app/src")).unwrap();
        fs::create_dir_all(root.join("crates/core/src")).unwrap();
        fs::create_dir_all(root.join("crates/devonly/src")).unwrap();
        fs::write(
            root.join("Cargo.toml"),
            "[workspace]\nmembers = [\n  \"crates/app\",\n  \"crates/core\",\n  \"crates/devonly\",\n]\n",
        )
        .unwrap();
        fs::write(root.join("Cargo.lock"), "# lock\n").unwrap();
        fs::write(
            root.join("crates/app/Cargo.toml"),
            "[package]\nname = \"app\"\n\n[dependencies]\ncore = { path = \"../core\" }\n\n[dev-dependencies]\ndevonly = { path = \"../devonly\" }\n",
        )
        .unwrap();
        fs::write(root.join("crates/app/src/main.rs"), "fn main() {}\n").unwrap();
        fs::write(
            root.join("crates/core/Cargo.toml"),
            "[package]\nname = \"core\"\n",
        )
        .unwrap();
        fs::write(root.join("crates/core/src/lib.rs"), "pub fn x() {}\n").unwrap();
        fs::write(root.join("crates/core/src/extra.rs"), "pub fn y() {}\n").unwrap();
        fs::write(
            root.join("crates/devonly/Cargo.toml"),
            "[package]\nname = \"devonly\"\n",
        )
        .unwrap();
        fs::write(root.join("crates/devonly/src/lib.rs"), "pub fn d() {}\n").unwrap();

        let exe = root.join("app-bin");
        // Missing exe -> stale.
        assert!(!is_bin_fresh(&exe, &root, "app"));

        // Create exe after sources -> fresh.
        std::thread::sleep(Duration::from_millis(25));
        fs::write(&exe, "bin").unwrap();
        assert!(is_bin_fresh(&exe, &root, "app"));

        // Editing dev-dependency does NOT invalidate the bin.
        std::thread::sleep(Duration::from_millis(25));
        fs::write(
            root.join("crates/devonly/src/lib.rs"),
            "pub fn d() { 1; }\n",
        )
        .unwrap();
        assert!(is_bin_fresh(&exe, &root, "app"));

        // Editing transitive path dependency invalidates the bin.
        std::thread::sleep(Duration::from_millis(25));
        fs::write(root.join("crates/core/src/lib.rs"), "pub fn x() { 2; }\n").unwrap();
        assert!(!is_bin_fresh(&exe, &root, "app"));

        // Rebuild exe -> fresh again.
        std::thread::sleep(Duration::from_millis(25));
        fs::write(&exe, "bin2").unwrap();
        assert!(is_bin_fresh(&exe, &root, "app"));

        // Deleting a file in transitive dep updates dir mtime -> stale.
        std::thread::sleep(Duration::from_millis(25));
        fs::remove_file(root.join("crates/core/src/extra.rs")).unwrap();
        assert!(!is_bin_fresh(&exe, &root, "app"));

        // A checkout can change the embedded commit without changing any sources.
        let git = root.join(".git");
        fs::create_dir_all(git.join("objects")).unwrap();
        fs::create_dir_all(git.join("refs/heads")).unwrap();
        fs::write(git.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        fs::write(git.join("refs/heads/main"), "1".repeat(40)).unwrap();
        std::thread::sleep(Duration::from_millis(25));
        fs::write(&exe, "bin").unwrap();
        assert!(is_bin_fresh(&exe, &root, "app"));
        std::thread::sleep(Duration::from_millis(25));
        fs::write(git.join("refs/heads/main"), "2".repeat(40)).unwrap();
        assert!(!is_bin_fresh(&exe, &root, "app"));

        // Real workspace root resolves `aigit` and sees a newly written file as fresh.
        let ws = workspace_root();
        let fake_plugin = root.join("bin").join("aigit-fake");
        let fake_aigit = root
            .join("bin")
            .join(format!("aigit{}", std::env::consts::EXE_SUFFIX));
        fs::create_dir_all(fake_plugin.parent().unwrap()).unwrap();
        std::thread::sleep(Duration::from_millis(25));
        fs::write(&fake_aigit, "bin").unwrap();
        assert!(is_bin_fresh(&fake_aigit, ws, "aigit"));

        // `build_bin` returns the fresh binary directly without spawning cargo.
        let got = super::build_bin(&fake_plugin, "aigit", "aigit");
        assert_eq!(got, fake_aigit);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn build_bin_skips_cargo_when_binary_is_already_fresh() {
        const CHILD: &str = "AIGIT_KIT_BUILD_BIN_FRESH_CHILD";
        if let Some(plugin) = std::env::var_os(CHILD) {
            let plugin = std::path::PathBuf::from(plugin);
            let got = super::build_bin(&plugin, "aigit", "aigit");
            let expected = plugin
                .parent()
                .unwrap()
                .join(format!("aigit{}", std::env::consts::EXE_SUFFIX));
            assert_eq!(got, expected);
            return;
        }

        let root = std::env::temp_dir().join(format!(
            "aigit-kit-fresh-nocargo-{}-{}",
            std::process::id(),
            aigit_plugin_kit::now()
        ));
        let _ = fs::remove_dir_all(&root);
        let fake_plugin = root.join("bin").join("aigit-fake");
        let fake_aigit = root
            .join("bin")
            .join(format!("aigit{}", std::env::consts::EXE_SUFFIX));
        fs::create_dir_all(fake_plugin.parent().unwrap()).unwrap();
        std::thread::sleep(Duration::from_millis(25));
        fs::write(&fake_aigit, "bin").unwrap();

        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "build::tests::build_bin_skips_cargo_when_binary_is_already_fresh",
                "--exact",
                "--nocapture",
            ])
            .env(CHILD, &fake_plugin)
            .env("CARGO", root.join("no-such-cargo"))
            .env_remove("AIGIT_TEST_REBUILD")
            .output()
            .unwrap();
        let _ = fs::remove_dir_all(&root);
        assert!(
            out.status.success(),
            "build_bin unexpectedly invoked CARGO: {}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
}
