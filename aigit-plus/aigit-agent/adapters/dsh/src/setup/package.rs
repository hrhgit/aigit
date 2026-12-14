use aigit_plugin_kit::{fsutil, owned::parents_real, platform};
use serde_json::json;
use std::collections::BTreeSet;
use std::fs;
use std::io::Write;
use std::path::{Component, Path, PathBuf};

const PACKAGE: &str = "aigit-agent";

// The previous bridge had the same npm name and version. Verify the actual
// entry point and its imports against the bundle built with this adapter.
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

pub(super) fn locate(program: &str, adapter: &Path, dsh_home: &Path) -> Result<PathBuf, String> {
    let path = match std::env::var_os("AIGIT_AGENT_DSH_PACKAGE").filter(|p| !p.is_empty()) {
        Some(path) => PathBuf::from(path),
        None => bundled_path(program, Path::new(program))?,
    };
    if !path.is_absolute()
        || path.to_str().is_none()
        || path.components().any(|part| part == Component::ParentDir)
        || !path.is_dir()
    {
        return Err(format!(
            "请指定已存在、无 .. 的 DSH bundle 绝对目录：{}",
            path.display()
        ));
    }
    verify(&path)?;
    install_package(&path, adapter, dsh_home)
}

fn bundled_path(program: &str, invoked: &Path) -> Result<PathBuf, String> {
    if !invoked.is_absolute() || invoked.to_str().is_none() {
        return Err("当前 aigit-agent-dsh 必须有 UTF-8 绝对路径".into());
    }
    let actual =
        fs::canonicalize(program).map_err(|e| format!("无法定位 DSH 适配器 {program}：{e}"))?;
    let actual = platform::git_printed_path(&actual).ok_or("DSH 适配器路径应为 UTF-8")?;
    let bin = actual.parent().ok_or("无法定位 DSH 适配器目录")?;
    let root = bin.parent().ok_or("无法定位 DSH 安装根目录")?;
    // Preserve current/bin across upgrades, but a link to just the binary
    // must never select a package from the link owner's directory.
    let root = invoked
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
    // Cargo build output may live outside the source tree.
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../hosts/dsh");
    fs::canonicalize(&source)
        .ok()
        .and_then(|dir| platform::git_printed_path(&dir))
        .ok_or_else(|| {
            format!(
                "找不到 DSH bundle {} 或 {}，请设置 AIGIT_AGENT_DSH_PACKAGE",
                installed.display(),
                source.display()
            )
        })
}

fn install_package(source: &Path, adapter: &Path, home: &Path) -> Result<PathBuf, String> {
    fs::create_dir_all(home).map_err(|e| format!("无法创建 DSH_HOME {}：{e}", home.display()))?;
    let root = home.join("aigit-agent-dsh");
    let bundle = root.join("bundle");
    let source_arg = source.to_str().ok_or("DSH bundle 路径应为 UTF-8")?;
    let adapter = adapter.to_str().ok_or("aigit-agent-dsh 路径应为 UTF-8")?;
    let patch = format!(
        "- insert:\n    - id: {PACKAGE}\n      name: {PACKAGE}\n      config:\n        executable: {}\n",
        serde_json::to_string(adapter).map_err(|e| e.to_string())?
    );
    let mut files: Vec<(&str, &[u8])> = vec![RUNTIME[0], (RUNTIME[1].0, RUNTIME[1].1)];
    files[1] = (RUNTIME[1].0, patch.as_bytes());
    files.extend(RUNTIME[2..].iter().copied());
    let marker = root.join("package-source.json");
    let expected_marker = serde_json::to_vec(&json!({
        "source": source_arg,
        "adapter": adapter,
    }))
    .map_err(|e| e.to_string())?;
    match root.symlink_metadata() {
        Ok(meta) if meta.is_dir() => {
            if !parents_real(home, "aigit-agent-dsh/package-source.json") {
                return Err(format!(
                    "DSH 私有 bundle 路径含链接，保留 {}",
                    root.display()
                ));
            }
            let actual = fs::read(&marker).map_err(|_| {
                format!(
                    "DSH 私有 bundle 来源或适配器路径不符，保留 {}",
                    root.display()
                )
            })?;
            if actual != expected_marker {
                return Err(format!(
                    "DSH 私有 bundle 来源或适配器路径不符，保留 {}",
                    root.display()
                ));
            }
            verify_files(&bundle, &files)?;
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            publish(&root, &expected_marker, &files)?;
        }
        _ => return Err(format!("DSH 私有 bundle 路径异常，保留 {}", root.display())),
    }
    Ok(bundle)
}

fn verify_files(root: &Path, files: &[(&str, &[u8])]) -> Result<(), String> {
    let problem = || {
        format!(
            "DSH 私有 bundle 有额外、缺失或改动的文件，保留 {}",
            root.display()
        )
    };
    if !root.symlink_metadata().is_ok_and(|meta| meta.is_dir()) {
        return Err(problem());
    }
    let mut expected_files = BTreeSet::new();
    let mut expected_dirs = BTreeSet::new();
    for (rel, _) in files {
        let relative = PathBuf::from(rel);
        expected_files.insert(relative.clone());
        let mut parent = relative.parent();
        while let Some(dir) = parent.filter(|dir| !dir.as_os_str().is_empty()) {
            expected_dirs.insert(dir.to_path_buf());
            parent = dir.parent();
        }
    }
    let mut seen_files = BTreeSet::new();
    let mut pending = vec![PathBuf::new()];
    while let Some(relative) = pending.pop() {
        let directory = root.join(&relative);
        for entry in fs::read_dir(&directory).map_err(|_| problem())? {
            let entry = entry.map_err(|_| problem())?;
            let rel = relative.join(entry.file_name());
            let path = entry.path();
            let kind = entry.file_type().map_err(|_| problem())?;
            if kind.is_dir() && expected_dirs.contains(&rel) {
                pending.push(rel);
            } else if kind.is_file() && expected_files.contains(&rel) {
                let expected = files
                    .iter()
                    .find(|(name, _)| Path::new(name) == rel)
                    .unwrap()
                    .1;
                if fs::read(path).map_err(|_| problem())? != expected {
                    return Err(problem());
                }
                seen_files.insert(rel);
            } else {
                return Err(problem());
            }
        }
    }
    if seen_files != expected_files {
        return Err(problem());
    }
    Ok(())
}

fn publish(root: &Path, marker_bytes: &[u8], files: &[(&str, &[u8])]) -> Result<(), String> {
    let temp = fsutil::temp_path(root);
    let result = (|| {
        fs::create_dir(&temp)?;
        let staged_bundle = temp.join("bundle");
        fs::create_dir(&staged_bundle)?;
        for &(rel, bytes) in files {
            let path = staged_bundle.join(rel);
            fs::create_dir_all(path.parent().unwrap())?;
            fs::File::create_new(path)?.write_all(bytes)?;
        }
        fs::File::create_new(temp.join("package-source.json"))?.write_all(marker_bytes)?;
        fs::rename(&temp, root)
    })();
    if let Err(error) = result {
        let _ = fs::remove_dir_all(&temp);
        return Err(format!(
            "创建 DSH 私有 bundle {} 失败：{error}",
            root.display()
        ));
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

// pnpm can materialize file: dependencies as a directory. Removing it also
// removes any files a user has added there, so verify every installed file.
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
