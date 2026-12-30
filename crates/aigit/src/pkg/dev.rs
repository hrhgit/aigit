//! 本机源码仓直装（`aigit plugins dev`）：自动计算递增开发版本号、编译所需目标并走统一事务安装。

use super::archive::StagedUnit;
use super::manifest::{
    BuildInfo, Capabilities, Entry, KERNEL_PROTOCOL, PluginManifest, TARGET, tree_sha256,
};
use super::store::PkgStore;
use super::{PkgOutput, install::Options};
use aigit_core::error::{Error, Result, err};
use semver::Version;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use tempfile::TempDir;

#[derive(Deserialize)]
struct SourcePluginDef {
    schema: u32,
    id: String,
    entrypoints: Vec<String>,
    /// 用 Go 写的入口，和它在仓库里的包目录。
    #[serde(default)]
    go: BTreeMap<String, String>,
    /// 用 TypeScript（Deno）写的入口，和它在仓库里的目录。
    #[serde(default)]
    ts: BTreeMap<String, String>,
    #[serde(default)]
    requires: BTreeMap<String, String>,
    #[serde(default)]
    daemon: bool,
    #[serde(default)]
    interfaces: BTreeMap<String, i64>,
    #[serde(default)]
    capabilities: Capabilities,
    #[serde(default)]
    assets: BTreeMap<String, String>,
    #[serde(default)]
    platforms: Vec<String>,
}

/// 在 aigit 源码仓内自动生成递增开发版本、按需编译并通过统一事务热装到本机及全部仓库。
pub(super) fn run_dev(
    store: &PkgStore,
    start: &Path,
    ids: &[String],
    all: bool,
    options: Options,
) -> Result<PkgOutput> {
    let dry_run = options.dry_run;
    let repo_root = find_source_repo(start)?;
    let cargo_version = workspace_version(&repo_root)?;
    let (mut version, commit, dirty) = compute_dev_version(&repo_root, &cargo_version)?;
    let build = BuildInfo {
        target: TARGET.into(),
        cargo_version: Some(cargo_version),
        commit,
        dirty,
    };
    let defs = load_source_defs(&repo_root)?;

    let mut requested: Vec<String> = if all || (dry_run && ids.is_empty()) {
        let mut list = vec!["core".to_string()];
        for (id, def) in &defs {
            if platform_matches(&def.platforms) {
                list.push(id.clone());
            }
        }
        list
    } else if ids.is_empty() {
        return err(
            "usage",
            "请指定要编译安装的单元名（如 core web card），或使用 --all",
        );
    } else {
        ids.to_vec()
    };

    // 校验请求 ID 存在，并自动补入本机未满足的源码内传递依赖。
    let installed = {
        let _lock = if dry_run { None } else { Some(store.lock()?) };
        store.installed_specs()?
    };
    let mut to_build: BTreeSet<String> = BTreeSet::new();
    let mut stack: Vec<String> = requested.clone();
    while let Some(id) = stack.pop() {
        if !to_build.insert(id.clone()) {
            continue;
        }
        if id == "core" {
            continue;
        }
        let def = defs.get(&id).ok_or_else(|| {
            Error::new(
                "not_found",
                format!("源码仓 release/plugins/ 下找不到插件 {id}"),
            )
        })?;
        if !platform_matches(&def.platforms) {
            return err("target", format!("插件 {id} 不支持当前平台 {TARGET}"));
        }
        for (dep, req) in &def.requires {
            let satisfied = installed
                .get(dep)
                .and_then(|s| super::manifest::version_matches(&s.version, req).ok())
                .unwrap_or(false);
            if !satisfied && !to_build.contains(dep) {
                stack.push(dep.clone());
            }
        }
    }
    requested.sort();
    requested.dedup();

    // 收集需要编译的 binary 列表。
    let mut bins: BTreeSet<String> = BTreeSet::new();
    let mut go_bins: BTreeMap<&str, &str> = BTreeMap::new();
    let mut ts_bins: BTreeMap<&str, &str> = BTreeMap::new();
    for id in &to_build {
        if id == "core" {
            bins.insert("aigit".into());
        } else {
            for ep in &defs[id].entrypoints {
                if let Some(dir) = defs[id].go.get(ep) {
                    go_bins.insert(ep, dir);
                } else if let Some(dir) = defs[id].ts.get(ep) {
                    ts_bins.insert(ep, dir);
                } else {
                    bins.insert(ep.clone());
                }
            }
        }
    }

    if !dry_run && !bins.is_empty() {
        cargo_build_bins(&repo_root, &bins, &build)?;
    }

    // 暂存统一 `plugin.json (schema 2)` 目录。
    let stage = TempDir::new()?;
    let release_bin_dir = if dry_run {
        PathBuf::new()
    } else {
        let out = Command::new("cargo")
            .current_dir(&repo_root)
            .args(["metadata", "--format-version", "1", "--no-deps"])
            .output()?;
        let metadata: serde_json::Value = serde_json::from_slice(&out.stdout)?;
        PathBuf::from(
            metadata["target_directory"]
                .as_str()
                .ok_or_else(|| Error::new("build", "无法确定 Cargo 输出目录"))?,
        )
        .join(TARGET)
        .join("release")
    };
    if !dry_run {
        go_build_bins(&repo_root, &go_bins, &release_bin_dir, &build)?;
        ts_build_bins(&repo_root, &ts_bins, &release_bin_dir, &build)?;
    }
    let mut staged_owned: BTreeMap<String, StagedUnit> = BTreeMap::new();
    for id in &to_build {
        let unit = if id == "core" {
            stage_core_unit(
                stage.path(),
                &repo_root,
                &release_bin_dir,
                &version,
                &build,
                dry_run,
            )?
        } else {
            stage_plugin_unit(
                stage.path(),
                &repo_root,
                &release_bin_dir,
                &defs[id],
                &version,
                &build,
                dry_run,
            )?
        };
        staged_owned.insert(id.clone(), unit);
    }
    if !dry_run {
        // 同一提交下也可能有不同的构建。按单元名顺序汇总写入最终版号前的内容。
        let mut hash = Sha256::new();
        for unit in staged_owned.values() {
            hash.update(unit.sha256.as_bytes());
        }
        let digest = super::manifest::hex_lower(&hash.finalize());
        version.build = semver::BuildMetadata::new(&format!("{}.{}", build.commit, &digest[..16]))
            .map_err(|e| Error::new("version", e.to_string()))?;
        for unit in staged_owned.values_mut() {
            unit.manifest.version = version.clone();
            fs::write(
                unit.dir.join("plugin.json"),
                serde_json::to_vec_pretty(&unit.manifest)?,
            )?;
            unit.sha256 = tree_sha256(&unit.dir)?;
        }
    }
    let staged = staged_owned.iter().map(|(k, v)| (k.clone(), v)).collect();
    let mut output = options.install(store, staged, |_| Ok(requested))?;
    output.value["version"] = serde_json::json!(version);
    output.text = format!("源码开发版 {version}\n{}", output.text);
    Ok(output)
}

fn find_source_repo(start: &Path) -> Result<PathBuf> {
    let mut cur = Some(start);
    while let Some(dir) = cur {
        if dir.join("Cargo.toml").is_file() && dir.join("release").join("plugins").is_dir() {
            return Ok(dir.to_path_buf());
        }
        cur = dir.parent();
    }
    err(
        "not_a_source_repo",
        "未在 aigit 源码仓内（需要 Cargo.toml 与 release/plugins/）",
    )
}

fn workspace_version(root: &Path) -> Result<Version> {
    let doc = fs::read_to_string(root.join("Cargo.toml"))?
        .parse::<toml_edit::DocumentMut>()
        .map_err(|e| Error::new("version", format!("无法解析 Cargo.toml：{e}")))?;
    let raw = doc
        .get("workspace")
        .and_then(|w| w.get("package"))
        .and_then(|p| p.get("version"))
        .and_then(|v| v.as_str())
        .ok_or_else(|| Error::new("version", "Cargo.toml 缺少 workspace.package.version"))?;
    Version::parse(raw).map_err(|e| Error::new("version", format!("工作区版本无效：{e}")))
}

fn compute_dev_version(repo_root: &Path, ws: &Version) -> Result<(Version, String, bool)> {
    let mut next_stable = Version::new(ws.major, ws.minor, ws.patch);
    let head = git_stdout(repo_root, &["rev-parse", "HEAD"])?;
    let commit = head[..8].to_string();
    let tag = git_stdout(
        repo_root,
        &[
            "describe",
            "--tags",
            "--abbrev=0",
            "--always",
            "--match",
            "v[0-9]*",
            "--exclude",
            "v*-*",
            "HEAD",
        ],
    )?;
    let range = if let Some(raw) = tag.strip_prefix('v') {
        let stable = Version::parse(raw)
            .map_err(|e| Error::new("version", format!("稳定标签 {tag} 无效：{e}")))?;
        if next_stable <= stable {
            next_stable = Version::new(stable.major, stable.minor, stable.patch + 1);
        }
        format!("refs/tags/{tag}..HEAD")
    } else {
        "HEAD".to_string()
    };
    let since = git_stdout(repo_root, &["rev-list", "--count", &range])?;
    let dirty = !git_stdout(
        repo_root,
        &["status", "--porcelain", "--untracked-files=no"],
    )?
    .is_empty();
    let raw = format!("{next_stable}-dev.{since}+{commit}");
    let version = Version::parse(&raw)
        .map_err(|e| Error::new("version", format!("生成开发版本号 {raw:?} 失败：{e}")))?;
    Ok((version, commit, dirty))
}

fn git_stdout(dir: &Path, args: &[&str]) -> Result<String> {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .map_err(|e| Error::new("git", format!("调用 git 失败：{e}")))?;
    if !out.status.success() {
        return err(
            "git",
            format!(
                "git {} 失败：{}",
                args.join(" "),
                String::from_utf8_lossy(&out.stderr).trim()
            ),
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn load_source_defs(repo_root: &Path) -> Result<BTreeMap<String, SourcePluginDef>> {
    let mut map = BTreeMap::new();
    for entry in fs::read_dir(repo_root.join("release/plugins"))? {
        let entry = entry?;
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let def: SourcePluginDef = serde_json::from_slice(&fs::read(&path)?)
            .map_err(|e| Error::new("manifest", format!("解析 {} 失败：{e}", path.display())))?;
        if def.schema != 1
            || path.file_stem() != Some(def.id.as_ref())
            || !super::manifest::valid_id(&def.id)
        {
            return err("manifest", format!("源码插件定义无效：{}", path.display()));
        }
        for (name, src) in &def.assets {
            if name == "bin"
                || !super::manifest::valid_id(name)
                || !Path::new(src)
                    .components()
                    .all(|c| matches!(c, std::path::Component::Normal(_)))
                || !repo_root.join(src).is_dir()
            {
                return err(
                    "manifest",
                    format!("插件 {} 的资源 {name} 路径无效：{src}", def.id),
                );
            }
        }
        map.insert(def.id.clone(), def);
    }
    Ok(map)
}

fn platform_matches(platforms: &[String]) -> bool {
    if platforms.is_empty() {
        return true;
    }
    platforms.iter().any(|p| match p.as_str() {
        "linux" => std::env::consts::OS == "linux",
        "macos" | "darwin" => std::env::consts::OS == "macos",
        "windows" => std::env::consts::OS == "windows",
        other => TARGET.contains(other),
    })
}

fn cargo_build_bins(repo_root: &Path, bins: &BTreeSet<String>, build: &BuildInfo) -> Result<()> {
    let mut cmd = Command::new("cargo");
    cmd.current_dir(repo_root)
        .arg("build")
        .arg("--release")
        .args(["--target", TARGET])
        .env("AIGIT_BUILD_COMMIT", &build.commit)
        .env("AIGIT_BUILD_DIRTY", if build.dirty { "1" } else { "0" })
        .stdin(Stdio::null())
        .stdout(std::io::stderr());
    for bin in bins {
        cmd.arg("--bin").arg(bin);
    }
    let status = cmd
        .status()
        .map_err(|e| Error::new("build", format!("启动 cargo build 失败：{e}")))?;
    if !status.success() {
        return err("build", "cargo build --release 失败");
    }
    Ok(())
}

/// 链接选项和 `release/package.sh` 一致。
fn go_build_bins(
    repo_root: &Path,
    bins: &BTreeMap<&str, &str>,
    out: &Path,
    build: &BuildInfo,
) -> Result<()> {
    if bins.is_empty() {
        return Ok(());
    }
    fs::create_dir_all(out)?;
    const KIT: &str = "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit";
    let version = build
        .cargo_version
        .as_ref()
        .map_or_else(String::new, ToString::to_string);
    let dirty = u8::from(build.dirty);
    let flags = format!(
        "-s -w -X {KIT}.Version={version} -X {KIT}.Commit={} -X {KIT}.Dirty={dirty}",
        build.commit
    );
    for (name, dir) in bins {
        let exe = out.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
        let status = Command::new("go")
            .current_dir(repo_root)
            .args(["build", "-trimpath", "-ldflags", &flags, "-o"])
            .arg(exe)
            .arg(format!("./{dir}"))
            .env("CGO_ENABLED", "0")
            .stdin(Stdio::null())
            .stdout(std::io::stderr())
            .status()
            .map_err(|e| {
                Error::new(
                    "build",
                    format!("{name} 是用 Go 写的，启动 go build 失败：{e}"),
                )
            })?;
        if !status.success() {
            return err("build", format!("go build {dir} 失败"));
        }
    }
    Ok(())
}

fn path_to_file_url(path: &Path) -> String {
    let raw = path.to_string_lossy().replace('\\', "/");
    let mut encoded = String::with_capacity(raw.len() + 8);
    if raw.starts_with('/') {
        encoded.push_str("file://");
    } else {
        encoded.push_str("file:///");
    }
    for byte in raw.as_bytes() {
        match byte {
            b'%' => encoded.push_str("%25"),
            b' ' => encoded.push_str("%20"),
            b'#' => encoded.push_str("%23"),
            b'?' => encoded.push_str("%3F"),
            _ => encoded.push(*byte as char),
        }
    }
    encoded
}

/// 编译选项和 `release/package.sh` 一致。
fn ts_build_bins(
    repo_root: &Path,
    bins: &BTreeMap<&str, &str>,
    out: &Path,
    build: &BuildInfo,
) -> Result<()> {
    if bins.is_empty() {
        return Ok(());
    }
    fs::create_dir_all(out)?;
    let version = build
        .cargo_version
        .as_ref()
        .map_or_else(String::new, ToString::to_string);
    let entry_dir = TempDir::new()?;
    let config = repo_root.join("deno.json");
    for (name, dir) in bins {
        let main_path = fs::canonicalize(repo_root.join(dir).join("src").join("main.ts"))
            .unwrap_or_else(|_| repo_root.join(dir).join("src").join("main.ts"));
        let entry_path = entry_dir.path().join(format!("{name}.entry.ts"));
        let meta = serde_json::json!({
            "name": name,
            "version": version,
            "commit": build.commit,
            "dirty": build.dirty,
        });
        let main_url = serde_json::to_string(&path_to_file_url(&main_path))?;
        let entry_src = format!(
            "import {{ setBuildInfo }} from \"@aigit/web-kit/kit/version.ts\";\n\
             import {{ runMain }} from {main_url};\n\
             setBuildInfo({meta});\n\
             await runMain();\n"
        );
        fs::write(&entry_path, entry_src)?;
        let exe = out.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
        let status = Command::new("deno")
            .current_dir(repo_root)
            .args(["compile", "--config"])
            .arg(&config)
            .args(["--allow-all", "--no-prompt", "--output"])
            .arg(&exe)
            .arg(&entry_path)
            .stdin(Stdio::null())
            .stdout(std::io::stderr())
            .status()
            .map_err(|e| {
                Error::new(
                    "build",
                    format!("{name} 是用 TypeScript 写的，启动 deno compile 失败：{e}"),
                )
            })?;
        if !status.success() {
            return err("build", format!("deno compile {dir} 失败"));
        }
    }
    Ok(())
}

fn stage_core_unit(
    stage: &Path,
    repo_root: &Path,
    release_bin_dir: &Path,
    version: &Version,
    build: &BuildInfo,
    dry_run: bool,
) -> Result<StagedUnit> {
    let dir = stage.join("core");
    let bin_dir = dir.join("bin");
    fs::create_dir_all(&bin_dir)?;
    let exe_name = format!("aigit{}", std::env::consts::EXE_SUFFIX);
    if dry_run {
        fs::write(bin_dir.join(&exe_name), b"dry-run")?;
    } else {
        fs::copy(release_bin_dir.join(&exe_name), bin_dir.join(&exe_name))?;
    }
    let mut assets = Vec::new();
    let skills_src = repo_root.join("skills");
    if skills_src.is_dir() {
        for skill in fs::read_dir(skills_src)? {
            let skill = skill?;
            if skill.file_type()?.is_dir() && skill.path().join("SKILL.md").is_file() {
                copy_tree(&skill.path(), &dir.join("skills").join(skill.file_name()))?;
            }
        }
        if dir.join("skills").is_dir() {
            assets.push("skills".into());
        }
    }
    let manifest = PluginManifest {
        schema: 2,
        id: "core".into(),
        version: version.clone(),
        build: build.clone(),
        entrypoints: vec![Entry {
            name: "aigit".into(),
            path: Path::new("bin").join(&exe_name),
        }],
        requires: BTreeMap::new(),
        daemon: false,
        assets,
        interfaces: BTreeMap::from([("kernel_request".into(), KERNEL_PROTOCOL)]),
        capabilities: Capabilities {
            commands: vec!["aigit".into()],
            points: vec![],
        },
    };
    fs::write(
        dir.join("plugin.json"),
        serde_json::to_vec_pretty(&manifest)?,
    )?;
    let loaded = PluginManifest::load(&dir, Some("core"))?;
    let sha256 = tree_sha256(&dir)?;
    Ok(StagedUnit {
        manifest: loaded,
        dir,
        sha256,
    })
}

#[allow(clippy::too_many_arguments)]
fn stage_plugin_unit(
    stage: &Path,
    repo_root: &Path,
    release_bin_dir: &Path,
    def: &SourcePluginDef,
    version: &Version,
    build: &BuildInfo,
    dry_run: bool,
) -> Result<StagedUnit> {
    let dir = stage.join(&def.id);
    let bin_dir = dir.join("bin");
    fs::create_dir_all(&bin_dir)?;
    let mut entrypoints = Vec::new();
    for name in &def.entrypoints {
        let exe_name = format!("{name}{}", std::env::consts::EXE_SUFFIX);
        if dry_run {
            fs::write(bin_dir.join(&exe_name), b"dry-run")?;
        } else {
            let src = release_bin_dir.join(&exe_name);
            if !src.is_file() {
                return err(
                    "build",
                    format!(
                        "编译产物缺少 {}（请检查插件定义 {}）",
                        src.display(),
                        def.id
                    ),
                );
            }
            fs::copy(&src, bin_dir.join(&exe_name))?;
        }
        entrypoints.push(Entry {
            name: name.clone(),
            path: Path::new("bin").join(&exe_name),
        });
    }
    let mut assets = Vec::new();
    for (asset_name, rel_src) in &def.assets {
        let src = repo_root.join(rel_src);
        copy_tree(&src, &dir.join(asset_name))?;
        assets.push(asset_name.clone());
    }
    let manifest = PluginManifest {
        schema: 2,
        id: def.id.clone(),
        version: version.clone(),
        build: build.clone(),
        entrypoints,
        requires: def.requires.clone(),
        daemon: def.daemon,
        assets,
        interfaces: def.interfaces.clone(),
        capabilities: def.capabilities.clone(),
    };
    fs::write(
        dir.join("plugin.json"),
        serde_json::to_vec_pretty(&manifest)?,
    )?;
    let loaded = PluginManifest::load(&dir, Some(&def.id))?;
    let sha256 = tree_sha256(&dir)?;
    Ok(StagedUnit {
        manifest: loaded,
        dir,
        sha256,
    })
}

fn copy_tree(src: &Path, dst: &Path) -> Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let s = entry.path();
        let meta = fs::symlink_metadata(&s)?;
        if meta.file_type().is_symlink() {
            continue;
        }
        let d = dst.join(entry.file_name());
        if meta.is_dir() {
            copy_tree(&s, &d)?;
        } else if meta.is_file() {
            fs::copy(&s, &d)?;
        }
    }
    Ok(())
}
