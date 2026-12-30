//! DSH private bundle staging, digest-tracked self-upgrade, and read-only inspection.

use aigit_host_kit::setup::{BundleState, read_bundle_tree};
use aigit_plugin_kit::{fsutil, owned, owned::parents_real, platform};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::path::{Component, Path, PathBuf};

const PACKAGE: &str = "aigit-agent";

const RUNTIME: &[(&str, &[u8])] = &[
    (
        "package.json",
        include_bytes!("../../../../hosts/dsh/package.json"),
    ),
    (
        "cordis.patch.yml",
        include_bytes!("../../../../hosts/dsh/cordis.patch.yml"),
    ),
    (
        "lib/index.js",
        include_bytes!("../../../../hosts/dsh/lib/index.js"),
    ),
    (
        "lib/spawn.js",
        include_bytes!("../../../../hosts/dsh/lib/spawn.js"),
    ),
    (
        "lib/payload.js",
        include_bytes!("../../../../hosts/dsh/lib/payload.js"),
    ),
    (
        "lib/subagents.js",
        include_bytes!("../../../../hosts/dsh/lib/subagents.js"),
    ),
    (
        "lib/types.js",
        include_bytes!("../../../../hosts/dsh/lib/types.js"),
    ),
    (
        "lib/wake.js",
        include_bytes!("../../../../hosts/dsh/lib/wake.js"),
    ),
];

#[derive(Serialize, Deserialize)]
struct PackageSource {
    source: String,
    adapter: String,
    #[serde(default)]
    files: BTreeMap<String, String>,
}

pub(super) struct PreparedBundle {
    pub(super) bundle: PathBuf,
    pub(super) state: BundleState,
}

/// Inspect (and optionally create/self-upgrade when `write == true`) the private DSH bundle.
/// Strictly zero-write when `write == false` (`plan` / `check` / `remove_plan`).
pub(super) fn prepare(
    adapter: &Path,
    dsh_home: &Path,
    write: bool,
    removing: bool,
) -> Result<PreparedBundle, String> {
    let source = match std::env::var_os("AIGIT_AGENT_DSH_PACKAGE").filter(|p| !p.is_empty()) {
        Some(path) => PathBuf::from(path),
        None => bundled_path(adapter)?,
    };
    if !source.is_absolute()
        || source.to_str().is_none()
        || source.components().any(|part| part == Component::ParentDir)
        || !source.is_dir()
    {
        return Err(format!(
            "请指定已存在、无 .. 的 DSH bundle 绝对目录：{}",
            source.display()
        ));
    }
    verify(&source)?;

    let root = dsh_home.join("aigit-agent-dsh");
    let bundle = root.join("bundle");
    let source_arg = source.to_str().ok_or("DSH bundle 路径应为 UTF-8")?;
    let adapter_str = adapter.to_str().ok_or("aigit-agent-dsh 路径应为 UTF-8")?;
    let patch = format!(
        "- insert:\n    - id: {PACKAGE}\n      name: {PACKAGE}\n      config:\n        executable: {}\n",
        serde_json::to_string(adapter_str).map_err(|e| e.to_string())?
    );
    let mut files: Vec<(&str, &[u8])> = vec![RUNTIME[0], (RUNTIME[1].0, patch.as_bytes())];
    files.extend(RUNTIME[2..].iter().copied());

    let state = inspect_private(&root, dsh_home, source_arg, adapter_str, &files)?;
    if let BundleState::Modified(why) = state {
        return Err(why);
    }
    if write && !removing && state != BundleState::Current {
        fs::create_dir_all(dsh_home)
            .map_err(|e| format!("无法创建 DSH_HOME {}：{e}", dsh_home.display()))?;
        let digests: BTreeMap<String, String> = files
            .iter()
            .map(|(rel, bytes)| ((*rel).to_string(), owned::bytes_digest(bytes)))
            .collect();
        let marker_bytes = serde_json::to_vec(&PackageSource {
            source: source_arg.to_string(),
            adapter: adapter_str.to_string(),
            files: digests,
        })
        .map_err(|e| e.to_string())?;
        publish_or_replace(&root, &marker_bytes, &files)?;
        return Ok(PreparedBundle {
            bundle,
            state: BundleState::Current,
        });
    }
    Ok(PreparedBundle { bundle, state })
}

fn inspect_private(
    root: &Path,
    home: &Path,
    source_arg: &str,
    adapter_str: &str,
    files: &[(&str, &[u8])],
) -> Result<BundleState, String> {
    match root.symlink_metadata() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(BundleState::Absent),
        Ok(meta) if meta.is_dir() => {}
        _ => return Err(format!("DSH 私有 bundle 路径异常，保留 {}", root.display())),
    }
    if !parents_real(home, "aigit-agent-dsh/package-source.json") {
        return Err(format!(
            "DSH 私有 bundle 路径含链接，保留 {}",
            root.display()
        ));
    }
    // Reject unexpected extra entries at the root of `aigit-agent-dsh/`.
    for entry in fs::read_dir(root).map_err(|e| format!("读取 {} 失败：{e}", root.display()))?
    {
        let entry = entry.map_err(|e| format!("读取 {} 失败：{e}", root.display()))?;
        let name = entry.file_name();
        if name != "bundle" && name != "package-source.json" {
            return Ok(BundleState::Modified(format!(
                "DSH 私有 bundle 来源或适配器路径不符（含额外条目），保留 {}",
                root.display()
            )));
        }
    }
    let marker_path = root.join("package-source.json");
    let Ok(marker_bytes) = fs::read(&marker_path) else {
        return Ok(BundleState::Modified(format!(
            "DSH 私有 bundle 来源或适配器路径不符，保留 {}",
            root.display()
        )));
    };
    let Ok(recorded) = serde_json::from_slice::<PackageSource>(&marker_bytes) else {
        return Ok(BundleState::Modified(format!(
            "DSH 私有 bundle 来源或适配器路径不符，保留 {}",
            root.display()
        )));
    };
    let bundle = root.join("bundle");
    let actual = read_bundle_tree(&bundle).map_err(|_| {
        format!(
            "DSH 私有 bundle 有额外、缺失或改动的文件，保留 {}",
            bundle.display()
        )
    })?;
    let exact_files = actual.len() == files.len()
        && files
            .iter()
            .all(|(rel, bytes)| actual.get(*rel).is_some_and(|b| b == bytes));
    if exact_files && recorded.source == source_arg && recorded.adapter == adapter_str {
        return Ok(BundleState::Current);
    }
    // Self-upgrade when files match previously recorded digests (or legacy pre-digest marker
    // whose only difference is the executable path in cordis.patch.yml).
    let matches_recorded = !recorded.files.is_empty()
        && actual.len() == recorded.files.len()
        && recorded.files.iter().all(|(rel, d)| {
            actual
                .get(rel)
                .is_some_and(|b| owned::bytes_digest(b) == *d)
        });
    let matches_pre_digest = recorded.files.is_empty()
        && actual.len() == files.len()
        && files.iter().all(|(rel, bytes)| {
            actual.get(*rel).is_some_and(|b| {
                if *rel == "cordis.patch.yml" {
                    std::str::from_utf8(b).is_ok_and(|s| s.contains(&format!("id: {PACKAGE}")))
                } else {
                    b == bytes
                }
            })
        });
    if matches_recorded || matches_pre_digest {
        return Ok(BundleState::Outdated);
    }
    Ok(BundleState::Modified(format!(
        "DSH 私有 bundle 有额外、缺失或改动的文件，保留 {}",
        bundle.display()
    )))
}

fn bundled_path(adapter: &Path) -> Result<PathBuf, String> {
    if !adapter.is_absolute() || adapter.to_str().is_none() {
        return Err("当前 aigit-agent-dsh 必须有 UTF-8 绝对路径".into());
    }
    // Independent launchers live under current/bin, while assets follow the running adapter.
    let actual = platform::invoked_exe()
        .and_then(fs::canonicalize)
        .map_err(|e| format!("无法定位 DSH 适配器 {}：{e}", adapter.display()))?;
    let actual = platform::git_printed_path(&actual).ok_or("DSH 适配器路径应为 UTF-8")?;
    let bin = actual.parent().ok_or("无法定位 DSH 适配器目录")?;
    let root = bin.parent().ok_or("无法定位 DSH 安装根目录")?;
    let root = adapter
        .parent()
        .and_then(Path::parent)
        .filter(|invoked_root| fsutil::same_dir(invoked_root, root))
        .map(Path::to_path_buf)
        .unwrap_or(root.to_path_buf());
    let installed = root.join("hosts/dsh");
    if bin.file_name().is_some_and(|name| name == "bin") || installed.symlink_metadata().is_ok() {
        if !parents_real(&root, "hosts/dsh/package.json") {
            return Err(format!("DSH 随包目录含链接或异常：{}", installed.display()));
        }
        return Ok(installed);
    }
    // 开发版从正在运行的 target/<profile> 或 target/<triple>/<profile> 找源码。
    root.ancestors()
        .find(|dir| dir.file_name().is_some_and(|name| name == "target"))
        .and_then(Path::parent)
        .map(|dir| dir.join("aigit-plus/aigit-agent/hosts/dsh"))
        .filter(|dir| dir.is_dir())
        .ok_or_else(|| {
            format!(
                "找不到 DSH bundle {} 或当前工作区的 hosts/dsh，请设置 AIGIT_AGENT_DSH_PACKAGE",
                installed.display()
            )
        })
}

fn publish_or_replace(
    root: &Path,
    marker_bytes: &[u8],
    files: &[(&str, &[u8])],
) -> Result<(), String> {
    let temp = fsutil::temp_path(root);
    let fill = (|| -> std::io::Result<()> {
        fs::create_dir(&temp)?;
        let staged_bundle = temp.join("bundle");
        fs::create_dir(&staged_bundle)?;
        for &(rel, bytes) in files {
            let path = staged_bundle.join(rel);
            fs::create_dir_all(path.parent().unwrap())?;
            fs::File::create_new(path)?.write_all(bytes)?;
        }
        fs::File::create_new(temp.join("package-source.json"))?.write_all(marker_bytes)?;
        Ok(())
    })();
    if let Err(error) = fill {
        let _ = fs::remove_dir_all(&temp);
        return Err(format!(
            "创建 DSH 私有 bundle {} 失败：{error}",
            root.display()
        ));
    }
    let old = root
        .symlink_metadata()
        .is_ok()
        .then(|| fsutil::temp_path(root));
    if let Some(prev) = &old
        && let Err(error) = fs::rename(root, prev)
    {
        let _ = fs::remove_dir_all(&temp);
        return Err(format!(
            "替换 DSH 私有 bundle {} 失败：{error}",
            root.display()
        ));
    }
    if let Err(error) = fs::rename(&temp, root) {
        let _ = fs::remove_dir_all(&temp);
        if let Some(prev) = &old {
            let _ = fs::rename(prev, root);
        }
        return Err(format!(
            "写入 DSH 私有 bundle {} 失败：{error}",
            root.display()
        ));
    }
    if let Some(prev) = old {
        let _ = fs::remove_dir_all(prev);
    }
    Ok(())
}

fn verify(path: &Path) -> Result<(), String> {
    for &(rel, expected) in RUNTIME {
        let file = path.join(rel);
        if !parents_real(path, rel)
            || !file.symlink_metadata().is_ok_and(|m| m.is_file())
            || !fs::read(&file).is_ok_and(|data| data == expected)
        {
            return Err(format!(
                "DSH bundle 入口过期、文件缺失或与随包版本不符，请核对 {} 并使用配套的 aigit-agent-dsh",
                file.display()
            ));
        }
    }
    Ok(())
}

pub(super) fn verify_copy(module: &Path, package: &Path) -> Result<(), String> {
    verify_tree(module, package)
}

fn verify_tree(actual: &Path, expected: &Path) -> Result<(), String> {
    let problem = || {
        format!(
            "DSH 同名包有额外、缺失或改动的文件，保留 {}",
            actual.display()
        )
    };
    let root_meta = actual.symlink_metadata().map_err(|_| problem())?;
    if !root_meta.is_dir() || !expected.symlink_metadata().is_ok_and(|meta| meta.is_dir()) {
        return Err(problem());
    }
    let mut pending = vec![PathBuf::new()];
    while let Some(relative) = pending.pop() {
        let actual_dir = actual.join(&relative);
        let expected_dir = expected.join(&relative);
        let expected_names: BTreeSet<_> = fs::read_dir(&expected_dir)
            .map_err(|_| problem())?
            .map(|entry| entry.map(|item| item.file_name()).map_err(|_| problem()))
            .collect::<Result<_, _>>()?;
        let mut actual_names = BTreeSet::new();
        for entry in fs::read_dir(&actual_dir).map_err(|_| problem())? {
            let entry = entry.map_err(|_| problem())?;
            let name = entry.file_name();
            actual_names.insert(name.clone());
            let rel = relative.join(&name);
            let actual_path = entry.path();
            let expected_path = expected.join(&rel);
            let actual_type = entry.file_type().map_err(|_| problem())?;
            let expected_type = expected_path.symlink_metadata().map_err(|_| problem())?;
            if actual_type.is_dir() && expected_type.is_dir() {
                pending.push(rel);
            } else if actual_type.is_file()
                && expected_type.is_file()
                && fs::read(actual_path).map_err(|_| problem())?
                    == fs::read(expected_path).map_err(|_| problem())?
            {
                continue;
            } else {
                return Err(problem());
            }
        }
        if actual_names != expected_names {
            return Err(problem());
        }
    }
    Ok(())
}
