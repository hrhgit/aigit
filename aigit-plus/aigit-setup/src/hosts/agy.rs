//! Antigravity（`agy`）宿主的探测、安装与卸载。
//!
//! 照 `aigit-plus/aigit-agent/hosts/agy/README.md`：
//! - 默认（项目级）：把插件包目录复制到 `<repo>/.agents/plugins/aigit-agent/`；
//! - 全局（`--global`）：运行 `agy plugin install <pkg>`（装到 `~/.gemini/config/plugins/aigit-agent/`）。

use super::{Host, HostInspection, format_host_failure, run_host_cmd};
use crate::owned;
use crate::{Error, Result, platform};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

const PLUGIN_NAME: &str = "aigit-agent";
/// 项目级插件目录（相对工作目录根）。
pub const PROJECT_REL: &str = ".agents/plugins/aigit-agent";

pub fn project_dir(repo_root: &Path) -> PathBuf {
    repo_root.join(".agents").join("plugins").join(PLUGIN_NAME)
}

fn global_plugins_dir() -> Option<PathBuf> {
    platform::home_dir().map(|h| h.join(".gemini").join("config").join("plugins"))
}

/// 跨多个工作目录共享的 `agy` 一次性只读探测结果：
/// 全局插件列表（`agy plugin list --json`）与源插件包内容各只读一次。
pub(crate) struct AgyGlobal {
    program: PathBuf,
    package: Option<PathBuf>,
    searched_packages: Vec<PathBuf>,
    package_files: Option<BTreeMap<PathBuf, Vec<u8>>>,
    global_installed: bool,
    global_disabled: bool,
    affects_global: Vec<String>,
}

impl AgyGlobal {
    pub(crate) fn probe(
        program: PathBuf,
        package: Option<PathBuf>,
        searched_packages: Vec<PathBuf>,
        cwd: Option<&Path>,
    ) -> Self {
        let global_root = global_plugins_dir();
        let (global_installed, global_disabled) = match &global_root {
            Some(dir) if dir.exists() => query_global(&program, dir, cwd),
            _ => (false, false),
        };
        let affects_global = match &global_root {
            Some(d) => vec![d.join(PLUGIN_NAME).display().to_string()],
            None => vec!["~/.gemini/config/plugins/aigit-agent/".into()],
        };
        let package_files = package.as_deref().and_then(|src| collect_files(src).ok());
        Self {
            program,
            package,
            searched_packages,
            package_files,
            global_installed,
            global_disabled,
            affects_global,
        }
    }

    /// 检查单个工作目录的项目级 `.agents/plugins/aigit-agent/`（纯本地读，不起子进程）。
    pub(crate) fn inspect_dir(&self, repo_root: Option<&Path>) -> HostInspection {
        let proj_dir = repo_root.map(project_dir);
        // 插件目录或它的上层是软链接时不往里读，也不算装好（安装会停下说明）。
        let real = repo_root.is_none_or(project_dir_real);
        let project_installed = real
            && proj_dir.as_ref().is_some_and(|d| {
                is_file_or_symlink(&d.join("plugin.json"))
                    && is_file_or_symlink(&d.join("hooks.json"))
            });
        let project_outdated = match (project_installed, repo_root, &proj_dir, &self.package_files)
        {
            (true, Some(root), Some(dst), Some(src_files)) => {
                !package_matches_dir(root, dst, src_files)
            }
            (true, Some(root), Some(dst), None) => match self.package.as_deref() {
                Some(src) => collect_files(src)
                    .map(|src_files| !package_matches_dir(root, dst, &src_files))
                    .unwrap_or(true),
                None => {
                    !is_regular_file(&dst.join("plugin.json"))
                        || !is_regular_file(&dst.join("hooks.json"))
                }
            },
            _ => false,
        };
        let affects_project = match &proj_dir {
            Some(d) => vec![d.display().to_string()],
            None => vec![".agents/plugins/aigit-agent/".into()],
        };

        HostInspection {
            host: Host::Agy,
            program: self.program.clone(),
            package: self.package.clone(),
            searched_packages: self.searched_packages.clone(),
            project_installed,
            project_outdated,
            project_disabled: false,
            local_installed: false,
            global_installed: self.global_installed,
            global_disabled: self.global_disabled,
            dsh_installed_profiles: Vec::new(),
            dsh_missing_profiles: Vec::new(),
            affects_project,
            affects_global: self.affects_global.clone(),
            note: None,
        }
    }
}

pub fn inspect(
    program: PathBuf,
    package: Option<PathBuf>,
    searched_packages: Vec<PathBuf>,
    repo_root: Option<&Path>,
) -> HostInspection {
    let global = AgyGlobal::probe(program, package, searched_packages, repo_root);
    global.inspect_dir(repo_root)
}

fn query_global(program: &Path, plugins_dir: &Path, repo_root: Option<&Path>) -> (bool, bool) {
    let cwd = repo_root.unwrap_or_else(|| Path::new("."));
    if let Ok(out) = run_host_cmd(program, cwd, &["plugin", "list", "--json"])
        && out.success
        && let Ok(Value::Array(items)) = serde_json::from_str::<Value>(out.stdout.trim())
    {
        for item in items {
            if item["name"].as_str() == Some(PLUGIN_NAME) {
                let enabled = item["enabled"].as_bool().unwrap_or(true);
                return (enabled, !enabled);
            }
        }
        return (false, false);
    }
    let dir = plugins_dir.join(PLUGIN_NAME);
    let exists = dir.join("plugin.json").is_file() && dir.join("hooks.json").is_file();
    (exists, false)
}

pub fn install(
    program: &Path,
    pkg_dir: &Path,
    repo_root: Option<&Path>,
    cwd: &Path,
    global: bool,
) -> Result<(bool, Option<String>)> {
    if !global {
        let root = repo_root.ok_or_else(|| {
            Error::new(
                "bare_repo",
                "裸仓库没有工作目录，无法安装项目级 agy 插件；请加 --global 或 --skip agent",
            )
        })?;
        let note = sync_project(pkg_dir, root)?;
        return Ok((note.is_some(), note.filter(|n| !n.is_empty())));
    }
    let pkg = pkg_dir.to_string_lossy().into_owned();
    let out = run_host_cmd(program, cwd, &["plugin", "install", &pkg])?;
    if !out.success {
        return Err(Error::new(
            "host_install",
            format_host_failure("agy", "plugin install", &out),
        ));
    }
    Ok((true, None))
}

pub fn remove(program: &Path, repo_root: Option<&Path>, cwd: &Path, global: bool) -> Result<bool> {
    if !global {
        let Some(root) = repo_root else {
            return Ok(false);
        };
        return remove_project(root).map(|r| r.changed);
    }
    let out = run_host_cmd(program, cwd, &["plugin", "uninstall", PLUGIN_NAME])?;
    if !out.success {
        return Err(Error::new(
            "host_remove",
            format_host_failure("agy", "plugin uninstall", &out),
        ));
    }
    Ok(true)
}

/// 项目级卸载的结果：删了什么、因不能证明归属而留下了什么。
#[derive(Debug, Default)]
pub struct ProjectRemoval {
    pub changed: bool,
    pub kept: Vec<String>,
}

/// 插件目录 `.agents/plugins/aigit-agent` 和它的各级上层凡是存在的都是真目录（不是软链接）。
pub fn project_dir_real(repo_root: &Path) -> bool {
    aigit_plugin_kit::owned::parents_real(repo_root, &format!("{PROJECT_REL}/x"))
}

/// 撤项目级 `.agents/plugins/aigit-agent/`：只删清单证明是本程序从零放下、之后没改过且未被 git 跟踪的
/// 文件，别的原样留下；目录空了才删目录，`.agents/plugins`、`.agents` 同理。目录经过软链接时一概不动。
pub fn remove_project(repo_root: &Path) -> Result<ProjectRemoval> {
    let dst = project_dir(repo_root);
    if fs::symlink_metadata(&dst).is_err() {
        return Ok(ProjectRemoval::default());
    }
    let mut out = ProjectRemoval::default();
    if !project_dir_real(repo_root) {
        out.kept.push(PROJECT_REL.to_string());
        return Ok(out);
    }
    let tracked = owned::tracked_under(repo_root, PROJECT_REL)?;
    for rel in owned::host_files(repo_root, Host::Agy) {
        if owned::removable(repo_root, &rel, &tracked) {
            fs::remove_file(repo_root.join(&rel))
                .map_err(|e| Error::new("io", format!("删除 {rel} 失败：{e}")))?;
            out.changed = true;
        } else {
            out.kept.push(rel);
        }
    }
    owned::refresh(repo_root)?;
    let mut dir = dst.clone();
    remove_empty_tree(&dst);
    while dir != repo_root && is_dir_empty(&dir) && fs::remove_dir(&dir).is_ok() {
        out.changed = true;
        match dir.parent() {
            Some(p) if p != repo_root => dir = p.to_path_buf(),
            _ => break,
        }
    }
    Ok(out)
}

/// 把插件包铺到项目级目录。动手前记下各目标路径的底子（`owned::baseline`）：
/// - 原来没有、或仍是本程序记过的那份：写成插件包的内容，装好后认领；
/// - 安装前就有、内容和插件包一样的普通文件：不动，也不认领（可能是用户自己放的）；
/// - 挡在包内路径上、又不能证明归属的（改过的生成物、软链接、旧版留下的不同内容）：先挪进备份再写，
///   新写的算从零创建；被 git 跟踪的不碰，停下说明；
/// - 插件包里没有的未知文件原样留下。
///
/// 插件目录或包内某层目录是软链接、或包内文件的位置被目录占着时停下说明，不往软链接里写。
/// 返回 `None` 表示什么都没改，`Some("")` 表示改了但没有要说明的。
fn sync_project(pkg_dir: &Path, repo_root: &Path) -> Result<Option<String>> {
    let pkg = collect_files(pkg_dir)
        .map_err(|e| Error::new("io", format!("读取 {} 失败：{e}", pkg_dir.display())))?;
    let targets: Vec<String> = pkg.keys().map(|k| target_rel(k)).collect();
    for rel in &targets {
        check_target(repo_root, rel)?;
    }
    let tracked = owned::tracked_under(repo_root, PROJECT_REL)?;
    let mut base = owned::baseline(repo_root, &targets);
    let mut backups = Vec::new();
    for rel in owned::host_files(repo_root, Host::Agy) {
        let Some(src) = pkg.get(Path::new(inner_rel(&rel))) else {
            continue;
        };
        if base.may_claim(&rel) || same_file(&repo_root.join(&rel), src) {
            continue;
        }
        if tracked.contains(&rel) {
            return Err(Error::new(
                "host_install",
                format!("{rel} 已被 git 跟踪且内容和插件包不同，不覆盖；请先处理这个文件"),
            ));
        }
        backups.push(owned::backup(repo_root, &rel)?);
        base.vacated(&rel);
    }
    let mut wrote = !backups.is_empty();
    for (inner, bytes) in &pkg {
        let rel = target_rel(inner);
        let to = repo_root.join(&rel);
        if !base.may_claim(&rel) || same_file(&to, bytes) {
            continue;
        }
        if let Some(parent) = to.parent() {
            fs::create_dir_all(parent).map_err(|e| {
                Error::new("io", format!("创建目录 {} 失败：{e}", parent.display()))
            })?;
        }
        fs::write(&to, bytes)
            .map_err(|e| Error::new("io", format!("写入 {} 失败：{e}", to.display())))?;
        wrote = true;
    }
    base.record(PROJECT_REL_PATTERN, |rel, bytes| {
        pkg.get(Path::new(inner_rel(rel)))
            .is_some_and(|src| src == bytes)
    })?;
    if backups.is_empty() {
        return Ok(wrote.then(String::new));
    }
    let list: Vec<String> = backups.iter().map(|p| p.display().to_string()).collect();
    Ok(Some(format!(
        "插件目录里不能证明是本程序放的文件已挪到备份：{}",
        list.join("、")
    )))
}

/// 清单里 `agy` 生成物路径的写法（和 `aigit.generated` 一致）。
const PROJECT_REL_PATTERN: &str = ".agents/plugins/aigit-agent/";

fn target_rel(inner: &Path) -> String {
    let inner = inner.to_string_lossy().replace('\\', "/");
    format!("{PROJECT_REL}/{inner}")
}

/// 包内文件的落点：上层不能经过软链接，落点本身不能是目录。
fn check_target(repo_root: &Path, rel: &str) -> Result<()> {
    if !aigit_plugin_kit::owned::parents_real(repo_root, rel) {
        return Err(Error::new(
            "host_install",
            format!("{rel} 的上层目录是软链接，不往里写；请先处理"),
        ));
    }
    if fs::symlink_metadata(repo_root.join(rel)).is_ok_and(|m| m.file_type().is_dir()) {
        return Err(Error::new(
            "host_install",
            format!("{rel} 是目录，挡住了插件文件，请先处理"),
        ));
    }
    Ok(())
}

fn is_regular_file(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_file())
}

fn is_file_or_symlink(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_file() || m.file_type().is_symlink())
}

fn same_file(path: &Path, bytes: &[u8]) -> bool {
    is_regular_file(path) && fs::read(path).is_ok_and(|b| b == bytes)
}

/// 核对插件包里的每个文件在目标目录里都是真实普通文件（上层不含软链接）且逐字节一致；
/// 包外额外用户文件不参与比较，免得把保留的用户文件误判成插件包过期。
fn package_matches_dir(
    repo_root: &Path,
    dst: &Path,
    src_files: &BTreeMap<PathBuf, Vec<u8>>,
) -> bool {
    src_files.iter().all(|(inner, bytes)| {
        let rel = target_rel(inner);
        aigit_plugin_kit::owned::parents_real(repo_root, &rel) && same_file(&dst.join(inner), bytes)
    })
}

fn inner_rel(rel: &str) -> &str {
    rel.strip_prefix(PROJECT_REL)
        .map(|s| s.trim_start_matches('/'))
        .unwrap_or(rel)
}

fn remove_empty_tree(dir: &Path) {
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    for entry in rd.flatten() {
        if entry.file_type().is_ok_and(|t| t.is_dir()) {
            remove_empty_tree(&entry.path());
            let _ = fs::remove_dir(entry.path());
        }
    }
}

fn is_dir_empty(dir: &Path) -> bool {
    fs::read_dir(dir)
        .ok()
        .is_some_and(|mut it| it.next().is_none())
}

/// 插件包里的全部文件（相对插件包根）→ 内容。
pub fn collect_files(root: &Path) -> std::io::Result<BTreeMap<PathBuf, Vec<u8>>> {
    let mut out = BTreeMap::new();
    collect_files_rec(root, root, &mut out)?;
    Ok(out)
}

fn collect_files_rec(
    root: &Path,
    dir: &Path,
    out: &mut BTreeMap<PathBuf, Vec<u8>>,
) -> std::io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if entry.file_type()?.is_dir() {
            collect_files_rec(root, &path, out)?;
        } else if let Ok(rel) = path.strip_prefix(root) {
            out.insert(rel.to_path_buf(), fs::read(&path)?);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct TmpDir(PathBuf);

    impl TmpDir {
        fn new(label: &str) -> Self {
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "aigit-setup-agy-{label}-{}-{n}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TmpDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn probe_local(pkg: Option<PathBuf>, global_installed: bool) -> AgyGlobal {
        let package_files = pkg.as_deref().and_then(|src| collect_files(src).ok());
        AgyGlobal {
            program: PathBuf::from("agy"),
            package: pkg,
            searched_packages: Vec::new(),
            package_files,
            global_installed,
            global_disabled: false,
            affects_global: Vec::new(),
        }
    }

    fn seed_pkg(root: &Path) {
        fs::create_dir_all(root.join("assets")).unwrap();
        fs::write(root.join("plugin.json"), "{\"name\":\"aigit-agent\"}\n").unwrap();
        fs::write(root.join("hooks.json"), "{\"hooks\":{}}\n").unwrap();
        fs::write(root.join("assets/logo.svg"), "<svg/>\n").unwrap();
    }

    #[test]
    fn inspect_dir_allows_extras_and_flags_missing_or_edited_package_files() {
        let tmp = TmpDir::new("extras");
        let pkg = tmp.0.join("pkg");
        let repo = tmp.0.join("repo");
        let dst = project_dir(&repo);
        seed_pkg(&pkg);
        seed_pkg(&dst);
        fs::write(dst.join("user-custom.json"), "{}\n").unwrap();
        fs::create_dir_all(dst.join("notes")).unwrap();
        fs::write(dst.join("notes/extra.md"), "extra\n").unwrap();

        let probed = probe_local(Some(pkg), false);
        let ok = probed.inspect_dir(Some(&repo));
        assert!(ok.project_installed && !ok.project_outdated && ok.is_ready(false));

        fs::remove_file(dst.join("assets/logo.svg")).unwrap();
        let missing = probed.inspect_dir(Some(&repo));
        assert!(missing.project_installed && missing.project_outdated && !missing.is_ready(false));

        fs::write(dst.join("assets/logo.svg"), "<svg>edited</svg>\n").unwrap();
        let edited = probed.inspect_dir(Some(&repo));
        assert!(edited.project_installed && edited.project_outdated && !edited.is_ready(false));
    }

    #[cfg(unix)]
    #[test]
    fn inspect_dir_flags_package_symlinks_even_without_package_or_with_same_bytes() {
        let tmp = TmpDir::new("symlinks");
        let pkg = tmp.0.join("pkg");
        let repo = tmp.0.join("repo");
        let dst = project_dir(&repo);
        seed_pkg(&pkg);
        seed_pkg(&dst);

        let outside = tmp.0.join("outside-hooks.json");
        fs::write(&outside, fs::read(pkg.join("hooks.json")).unwrap()).unwrap();
        fs::remove_file(dst.join("hooks.json")).unwrap();
        std::os::unix::fs::symlink(&outside, dst.join("hooks.json")).unwrap();

        let with_pkg = probe_local(Some(pkg), false);
        let insp = with_pkg.inspect_dir(Some(&repo));
        assert!(insp.project_installed && insp.project_outdated);

        // 即使包未定位（package == None），manifest 路径为软链接也仍须标为过期。
        let no_pkg = probe_local(None, true);
        let insp_no_pkg = no_pkg.inspect_dir(Some(&repo));
        assert!(insp_no_pkg.project_installed && insp_no_pkg.project_outdated);

        // 悬空软链接同理。
        fs::remove_file(dst.join("hooks.json")).unwrap();
        std::os::unix::fs::symlink(tmp.0.join("missing.json"), dst.join("hooks.json")).unwrap();
        let broken = with_pkg.inspect_dir(Some(&repo));
        assert!(broken.project_installed && broken.project_outdated && !broken.is_ready(false));
        let broken_no_pkg = no_pkg.inspect_dir(Some(&repo));
        assert!(
            broken_no_pkg.project_installed
                && broken_no_pkg.project_outdated
                && !broken_no_pkg.is_ready(false)
        );
    }
}
