//! 稳定版相关测试：`aigit --version` 格式、打包脚本选项、安装脚本在临时 HOME 里的全流程、全量级真打包检查。
#[path = "../common/mod.rs"]
mod common;
#[cfg(unix)]
mod glibc;
#[cfg(unix)]
mod install;
#[cfg(unix)]
mod package;
#[cfg(unix)]
mod plugins;

use common::{Lab, aigit_bin};
use serde_json::Value;
#[cfg(unix)]
use serde_json::json;
#[cfg(unix)]
use sha2::{Digest, Sha256};
#[cfg(unix)]
use std::fs;
#[cfg(unix)]
use std::path::{Path, PathBuf};
use std::process::Command;

#[cfg(unix)]
pub(crate) fn repo_root() -> PathBuf {
    aigit_test_kit::manifest_dir()
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

pub(crate) fn assert_valid_version_output(bin_name: &str, text: &str, json_str: &str) {
    let v: Value = serde_json::from_str(json_str.trim())
        .unwrap_or_else(|e| panic!("invalid json `{json_str}`: {e}"));
    let obj = v.as_object().expect("version json must be an object");
    let mut keys: Vec<&str> = obj.keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        ["commit", "dirty", "name", "ok", "version"],
        "json={v}"
    );
    assert_eq!(obj["ok"], true, "json={v}");

    let name = obj["name"].as_str().unwrap();
    let version = obj["version"].as_str().unwrap();
    let commit = obj["commit"].as_str().unwrap();
    let dirty = obj["dirty"].as_bool().unwrap();

    assert_eq!(name, bin_name);
    assert_eq!(version, env!("CARGO_PKG_VERSION"));
    assert!(
        commit == "unknown" || (commit.len() == 8 && commit.chars().all(|c| c.is_ascii_hexdigit())),
        "unexpected commit `{commit}`"
    );

    let expected_text = if dirty {
        format!("{name} {version} ({commit}, dirty)")
    } else {
        format!("{name} {version} ({commit})")
    };
    assert_eq!(text.trim(), expected_text);
}

#[test]
fn aigit_version_text_and_json_match_spec() {
    let lab = Lab::empty("version-spec");
    // 在非 git 目录里也要正常工作。
    let run = |args: &[&str]| {
        let out = Command::new(aigit_bin())
            .current_dir(&lab.root)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "aigit {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            out.stderr.is_empty(),
            "unexpected stderr for {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    };

    let text = run(&["--version"]);
    let short = run(&["-V"]);
    assert_eq!(text, short);

    for json_args in [
        &["--version", "--json"][..],
        &["--json", "--version"][..],
        &["-V", "--json"][..],
        &["--json", "-V"][..],
    ] {
        let json_out = run(json_args);
        assert_valid_version_output("aigit", &text, &json_out);
    }

    // BrokenPipe on stdout exits quietly with 141, matching git and aigit-plugin-kit.
    let (rx, tx) = std::io::pipe().unwrap();
    drop(rx);
    let out = Command::new(aigit_bin())
        .current_dir(&lab.root)
        .args(["--version", "--json"])
        .stdout(std::process::Stdio::from(tx))
        .stderr(std::process::Stdio::piped())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(141));
    assert!(out.stderr.is_empty());
}

#[cfg(unix)]
pub(crate) fn write_exec_script(path: &Path, body: &str) {
    use std::os::unix::fs::PermissionsExt;
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

#[cfg(unix)]
pub(crate) fn native_target() -> &'static str {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "x86_64") => "x86_64-unknown-linux-gnu",
        ("linux", "aarch64") => "aarch64-unknown-linux-gnu",
        ("macos", "x86_64") => "x86_64-apple-darwin",
        ("macos", "aarch64") => "aarch64-apple-darwin",
        (os, arch) => panic!("release installer tests do not support {arch} on {os}"),
    }
}

#[cfg(unix)]
fn hex_lower(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(&mut s, "{b:02x}");
    }
    s
}

#[cfg(unix)]
pub(crate) fn tree_sha256(root: &Path) -> String {
    fn walk(root: &Path, dir: &Path, out: &mut Vec<String>) {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            if path.is_dir() {
                walk(root, &path, out);
            } else if path.is_file() {
                let rel = path
                    .strip_prefix(root)
                    .unwrap()
                    .components()
                    .map(|c| c.as_os_str().to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
                    .join("/");
                out.push(rel);
            }
        }
    }
    let mut files = Vec::new();
    walk(root, root, &mut files);
    files.sort();
    let mut hash = Sha256::new();
    for rel in files {
        hash.update(rel.as_bytes());
        hash.update([0u8]);
        hash.update(fs::read(root.join(&rel)).unwrap());
        hash.update([0u8]);
    }
    hex_lower(&hash.finalize())
}

/// 构造统一发行大包（`release.json` + `core/` 含真 `aigit` 程序 + `plugins/<id>/`）。
#[cfg(unix)]
pub(crate) fn make_fake_archive_with_bins(
    dir: &Path,
    version: &str,
    extra_bins: &[&str],
) -> (PathBuf, PathBuf) {
    let target = native_target();
    let pkg_root = format!("aigit-{version}-{target}");
    let stage = dir.join(format!("stage-{version}"));
    if stage.exists() {
        fs::remove_dir_all(&stage).unwrap();
    }
    let root = stage.join(&pkg_root);

    // 1. core/（使用当前编出的真 `aigit` 以完整测试 `install.sh -> aigit plugins apply` 链路）
    let core_dir = root.join("core");
    fs::create_dir_all(core_dir.join("bin")).unwrap();
    fs::copy(aigit_bin(), core_dir.join("bin/aigit")).unwrap();
    fs::create_dir_all(core_dir.join("skills/aigit")).unwrap();
    fs::write(
        core_dir.join("skills/aigit/SKILL.md"),
        format!("# aigit skill {version}\n"),
    )
    .unwrap();
    fs::write(
        core_dir.join("plugin.json"),
        serde_json::to_vec_pretty(&json!({
            "schema": 2,
            "id": "core",
            "version": version,
            "build": {"target": target, "commit": "deadbeef", "dirty": false},
            "entrypoints": [{"name": "aigit", "path": "bin/aigit"}],
            "requires": {},
            "daemon": false,
            "assets": ["skills"],
            "interfaces": {"kernel_request": 2},
            "capabilities": {"commands": ["aigit"], "points": []},
        }))
        .unwrap(),
    )
    .unwrap();
    let core_sha = tree_sha256(&core_dir);

    // 2. plugins/（默认带 agent，外加 extra_bins 对应的插件）
    let mut plugins_map = serde_json::Map::new();
    let mut default_set = Vec::new();
    for bin in std::iter::once("aigit-agent").chain(extra_bins.iter().copied()) {
        let id = bin.strip_prefix("aigit-").unwrap_or(bin);
        let pdir = root.join("plugins").join(id);
        let script = if id == "multi" {
            format!(
                "if [ \"${{1:-}}\" = \"--help\" ]; then echo 'aigit-multi {version} help'; else echo 'aigit-multi {version} (deadbeef)'; fi"
            )
        } else {
            format!("echo '{bin} {version} (deadbeef)'")
        };
        write_exec_script(&pdir.join("bin").join(bin), &script);
        let mut assets = Vec::new();
        if id == "agent" {
            fs::create_dir_all(pdir.join("hosts/claude")).unwrap();
            fs::write(pdir.join("hosts/claude/README.md"), "# claude host\n").unwrap();
            assets.push("hosts");
        }
        fs::write(
            pdir.join("plugin.json"),
            serde_json::to_vec_pretty(&json!({
                "schema": 2,
                "id": id,
                "version": version,
                "build": {"target": target, "commit": "deadbeef", "dirty": false},
                "entrypoints": [{"name": bin, "path": format!("bin/{bin}")}],
                "requires": {},
                "daemon": false,
                "assets": assets,
                "interfaces": {"kernel_request": 2},
                "capabilities": {"commands": [id], "points": []},
            }))
            .unwrap(),
        )
        .unwrap();
        let sha = tree_sha256(&pdir);
        plugins_map.insert(
            id.to_string(),
            json!({
                "version": version,
                "requires": {},
                "daemon": false,
                "path": format!("plugins/{id}/"),
                "sha256": sha,
            }),
        );
        default_set.push(id.to_string());
    }

    fs::write(
        root.join("release.json"),
        serde_json::to_vec_pretty(&json!({
            "schema": 1,
            "version": version,
            "target": target,
            "commit": "deadbeef",
            "dirty": false,
            "core": {"version": version, "path": "core/", "sha256": core_sha},
            "plugins": plugins_map,
            "sets": {"default": default_set},
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(root.join("RELEASE.txt"), format!("aigit {version}\n")).unwrap();

    let archive_name = format!("{pkg_root}.tar.gz");
    let archive = dir.join(&archive_name);
    let tar = Command::new("tar")
        .args(["-C", stage.to_str().unwrap(), "-czf"])
        .arg(&archive)
        .arg(&pkg_root)
        .output()
        .unwrap();
    assert!(
        tar.status.success(),
        "tar failed: {}",
        String::from_utf8_lossy(&tar.stderr)
    );

    let sha_out = Command::new("sha256sum").arg(&archive).output().unwrap();
    assert!(sha_out.status.success());
    let hash = String::from_utf8(sha_out.stdout)
        .unwrap()
        .split_whitespace()
        .next()
        .unwrap()
        .to_string();
    let sha_file = dir.join(format!("{archive_name}.sha256"));
    fs::write(&sha_file, format!("{hash}  {archive_name}\n")).unwrap();
    (archive, sha_file)
}

#[cfg(unix)]
pub(crate) fn make_fake_archive(dir: &Path, version: &str) -> (PathBuf, PathBuf) {
    make_fake_archive_with_bins(dir, version, &[])
}

#[cfg(unix)]
pub(crate) fn run_install_with_env(
    home: &Path,
    args: &[&str],
    envs: &[(&str, &str)],
) -> (i32, String, String) {
    let script = repo_root().join("release/install.sh");
    let mut cmd = Command::new("sh");
    cmd.arg(&script)
        .args(args)
        .env("HOME", home)
        .env("SHELL", "/bin/bash")
        .env("AIGIT_SKILLS_DIR", home.join(".agents/skills"))
        .env_remove("AIGIT_INSTALL_ROOT")
        .env_remove("AIGIT_RELEASE_URL")
        .env_remove("AIGIT_RELEASE_DIR");
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let out = cmd.output().unwrap();
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[cfg(unix)]
pub(crate) fn run_install(home: &Path, args: &[&str]) -> (i32, String, String) {
    run_install_with_env(home, args, &[])
}

#[cfg(unix)]
pub(crate) fn installed_bin_version_out(home: &Path, bin_name: &str) -> String {
    let bin = home.join(".local/aigit/bin").join(bin_name);
    let out = Command::new(&bin).arg("--version").output().unwrap();
    assert!(out.status.success(), "running {} failed", bin.display());
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

#[cfg(unix)]
pub(crate) fn installed_unit_version(home: &Path, id: &str) -> Option<String> {
    let bin = home.join(".local/aigit/bin/aigit");
    let out = Command::new(&bin)
        .env("HOME", home)
        .env_remove("AIGIT_INSTALL_ROOT")
        .args(["plugins", "list", "--json"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "aigit plugins list failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let val: Value = serde_json::from_slice(&out.stdout).unwrap();
    val["units"]
        .as_array()?
        .iter()
        .find(|u| u["id"].as_str() == Some(id))
        .and_then(|u| u["version"].as_str())
        .map(str::to_string)
}
