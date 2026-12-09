//! 稳定版相关测试：`aigit --version` 格式、安装脚本在临时 HOME 里的全流程、全量级真打包检查。
mod common;

use common::{AIGIT, Lab};
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

fn assert_valid_version_output(bin_name: &str, text: &str, json_str: &str) {
    let v: Value = serde_json::from_str(json_str.trim())
        .unwrap_or_else(|e| panic!("invalid json `{json_str}`: {e}"));
    let obj = v.as_object().expect("version json must be an object");
    let mut keys: Vec<&str> = obj.keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(keys, ["commit", "dirty", "name", "version"], "json={v}");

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
        let out = Command::new(AIGIT)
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
}

#[cfg(unix)]
mod unix_install_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn write_exec_script(path: &Path, body: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn make_fake_archive(dir: &Path, version: &str) -> (PathBuf, PathBuf) {
        let target = "x86_64-unknown-linux-gnu";
        let pkg_root = format!("aigit-{version}-{target}");
        let stage = dir.join(format!("stage-{version}"));
        let root = stage.join(&pkg_root);

        write_exec_script(
            &root.join("bin/aigit"),
            &format!("echo 'aigit {version} (deadbeef)'"),
        );
        write_exec_script(
            &root.join("bin/aigit-agent"),
            &format!("echo 'aigit-agent {version} (deadbeef)'"),
        );
        fs::create_dir_all(root.join("hosts/claude")).unwrap();
        fs::write(root.join("hosts/claude/README.md"), "# claude host\n").unwrap();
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

    fn run_install(home: &Path, args: &[&str]) -> (i32, String, String) {
        let script = repo_root().join("release/install.sh");
        let out = Command::new("sh")
            .arg(&script)
            .args(args)
            .env("HOME", home)
            .env("SHELL", "/bin/bash")
            .env_remove("AIGIT_INSTALL_ROOT")
            .env_remove("AIGIT_RELEASE_URL")
            .output()
            .unwrap();
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    }

    fn installed_version_out(home: &Path) -> String {
        let bin = home.join(".local/aigit/current/bin/aigit");
        let out = Command::new(&bin).arg("--version").output().unwrap();
        assert!(out.status.success(), "running {} failed", bin.display());
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    }

    #[test]
    fn install_script_dry_run_install_rerun_upgrade_and_rollback() {
        let lab = Lab::empty("install-lifecycle");
        let pkgs = lab.root.join("pkgs");
        fs::create_dir_all(&pkgs).unwrap();
        let (v1, _) = make_fake_archive(&pkgs, "0.1.0");
        let (v2, _) = make_fake_archive(&pkgs, "0.2.0");

        let home = lab.root.join("home");
        fs::create_dir_all(&home).unwrap();
        let root = home.join(".local/aigit");
        let bashrc = home.join(".bashrc");

        // 1. --dry-run 不落盘、不改启动文件
        let (code, out, err) = run_install(&home, &["--dry-run", "--from", v1.to_str().unwrap()]);
        assert_eq!(code, 0, "out={out} err={err}");
        assert!(
            out.contains("[dry-run]") && out.contains(".bashrc"),
            "{out}"
        );
        assert!(!root.exists() && !bashrc.exists());

        // 2. 装 v1，校验 symlink、hosts 与 PATH 明示写入
        let (code, out, err) = run_install(&home, &["--from", v1.to_str().unwrap()]);
        assert_eq!(code, 0, "out={out} err={err}");
        assert!(
            out.contains(".bashrc") && out.contains(".local/aigit/current/bin"),
            "must announce rc file and added PATH line: {out}"
        );
        assert_eq!(
            fs::read_link(root.join("current")).unwrap(),
            PathBuf::from("0.1.0")
        );
        assert_eq!(installed_version_out(&home), "aigit 0.1.0 (deadbeef)");
        assert!(root.join("current/hosts/claude/README.md").is_file());
        let rc_after_v1 = fs::read_to_string(&bashrc).unwrap();
        assert_eq!(rc_after_v1.matches(".local/aigit/current/bin").count(), 1);

        // 3. 重跑同一版本：不覆盖目录内容、PATH 不重复加
        let marker = root.join("0.1.0/.keep-marker");
        fs::write(&marker, "untouched").unwrap();
        let (code, out, err) = run_install(&home, &["--from", v1.to_str().unwrap()]);
        assert_eq!(code, 0, "out={out} err={err}");
        assert!(out.contains("无需改动"), "out={out}");
        assert!(marker.is_file(), "rerun same version must not overwrite");
        assert_eq!(fs::read_to_string(&bashrc).unwrap(), rc_after_v1);

        // 4. 装 v2：current 切到 0.2.0，v1 保留，PATH 不重复加
        let (code, out, err) = run_install(&home, &["--from", v2.to_str().unwrap()]);
        assert_eq!(code, 0, "out={out} err={err}");
        assert_eq!(
            fs::read_link(root.join("current")).unwrap(),
            PathBuf::from("0.2.0")
        );
        assert_eq!(installed_version_out(&home), "aigit 0.2.0 (deadbeef)");
        assert!(root.join("0.1.0/bin/aigit").is_file());
        assert_eq!(
            fs::read_to_string(&bashrc)
                .unwrap()
                .matches(".local/aigit/current/bin")
                .count(),
            1
        );

        // 5. --rollback 退回 v1，--version 0.2.0 直接切回 v2（不重下）
        let (code, out, err) = run_install(&home, &["--rollback"]);
        assert_eq!(code, 0, "out={out} err={err}");
        assert_eq!(installed_version_out(&home), "aigit 0.1.0 (deadbeef)");
        assert!(root.join("0.2.0/bin/aigit").is_file());

        let (code, out, err) = run_install(&home, &["--version", "0.2.0"]);
        assert_eq!(code, 0, "out={out} err={err}");
        assert_eq!(installed_version_out(&home), "aigit 0.2.0 (deadbeef)");
    }

    #[test]
    fn install_script_retention_url_sha256_and_no_modify_path() {
        let lab = Lab::empty("install-edge");
        let pkgs = lab.root.join("pkgs");
        fs::create_dir_all(&pkgs).unwrap();
        let (v1, _) = make_fake_archive(&pkgs, "0.1.0");
        let (v2, _) = make_fake_archive(&pkgs, "0.2.0");
        let (v3, _) = make_fake_archive(&pkgs, "0.3.0");
        let (v4, _) = make_fake_archive(&pkgs, "0.4.0");
        let (v5, v5_sha) = make_fake_archive(&pkgs, "0.5.0");

        let home = lab.root.join("home");
        fs::create_dir_all(&home).unwrap();
        let root = home.join(".local/aigit");

        // 连续装 4 版（v3 走 file:// URL）：默认留最近 3 个版本，删掉最老的 0.1.0
        for src in [
            v1.to_str().unwrap().to_string(),
            v2.to_str().unwrap().to_string(),
            format!("file://{}", v3.display()),
            v4.to_str().unwrap().to_string(),
        ] {
            let (code, out, err) = run_install(&home, &["--no-modify-path", "--from", &src]);
            assert_eq!(code, 0, "src={src} out={out} err={err}");
        }
        assert!(
            !home.join(".bashrc").exists(),
            "--no-modify-path touched rc"
        );
        assert_eq!(installed_version_out(&home), "aigit 0.4.0 (deadbeef)");
        assert!(root.join("0.4.0").is_dir() && root.join("0.3.0").is_dir());
        assert!(root.join("0.2.0").is_dir() && !root.join("0.1.0").exists());

        // sha256 不对拒装，且不破坏 current
        fs::write(
            &v5_sha,
            format!(
                "{}  {}\n",
                "0".repeat(64),
                v5.file_name().unwrap().to_str().unwrap()
            ),
        )
        .unwrap();
        let (code, _, err) =
            run_install(&home, &["--no-modify-path", "--from", v5.to_str().unwrap()]);
        assert_ne!(code, 0);
        assert!(err.contains("核对 sha256"), "err={err}");
        assert!(!root.join("0.5.0").exists());
        assert_eq!(
            fs::read_link(root.join("current")).unwrap(),
            PathBuf::from("0.4.0")
        );

        // 缺少 .sha256 拒装并报明步骤
        fs::remove_file(&v5_sha).unwrap();
        let (code, _, err) =
            run_install(&home, &["--no-modify-path", "--from", v5.to_str().unwrap()]);
        assert_ne!(code, 0);
        assert!(err.contains("获取 sha256"), "err={err}");
    }

    #[test]
    fn package_script_real_linux_build_and_install() {
        if !common::expensive() {
            return;
        }
        let lab = Lab::empty("package-long");
        let out_dir = lab.root.join("out");
        let pkg_script = repo_root().join("release/package.sh");

        let pkg = Command::new("bash")
            .arg(&pkg_script)
            .args([
                "--target",
                "x86_64-unknown-linux-gnu",
                "--out",
                out_dir.to_str().unwrap(),
            ])
            .output()
            .unwrap();
        assert!(
            pkg.status.success(),
            "package.sh failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&pkg.stdout),
            String::from_utf8_lossy(&pkg.stderr)
        );

        let ver = env!("CARGO_PKG_VERSION");
        let archive_name = format!("aigit-{ver}-x86_64-unknown-linux-gnu.tar.gz");
        let archive = out_dir.join(&archive_name);
        let sha = out_dir.join(format!("{archive_name}.sha256"));
        assert!(archive.is_file(), "missing {}", archive.display());
        assert!(sha.is_file(), "missing {}", sha.display());

        // sha256sum -c 通过
        let chk = Command::new("sha256sum")
            .current_dir(&out_dir)
            .args(["-c", sha.file_name().unwrap().to_str().unwrap()])
            .output()
            .unwrap();
        assert!(
            chk.status.success(),
            "sha256sum -c failed: {}",
            String::from_utf8_lossy(&chk.stderr)
        );

        // 检查压缩包内关键条目
        let list = Command::new("tar")
            .args(["-tzf"])
            .arg(&archive)
            .output()
            .unwrap();
        assert!(list.status.success());
        let entries = String::from_utf8(list.stdout).unwrap();
        for needle in [
            "/bin/aigit\n",
            "/bin/aigit-agent\n",
            "/bin/aigit-bigfile\n",
            "/bin/aigit-readfs\n",
            "/hosts/agy/plugin.json\n",
            "/hosts/claude/.claude-plugin/plugin.json\n",
            "/hosts/codex/.codex-plugin/plugin.json\n",
            "/hosts/dsh/package.json\n",
            "/RELEASE.txt\n",
        ] {
            assert!(
                entries.contains(needle),
                "archive missing `{needle}`; entries:\n{entries}"
            );
        }

        // 用 install.sh 装到临时 HOME 并核对 --version --json
        let home = lab.root.join("fresh-home");
        fs::create_dir_all(&home).unwrap();
        let (code, out, err) = run_install(
            &home,
            &["--no-modify-path", "--from", archive.to_str().unwrap()],
        );
        assert_eq!(code, 0, "install failed: out={out} err={err}");

        for bin in ["aigit", "aigit-agent"] {
            let exe = home.join(".local/aigit/current/bin").join(bin);
            let txt = Command::new(&exe).arg("--version").output().unwrap();
            let js = Command::new(&exe)
                .args(["--version", "--json"])
                .output()
                .unwrap();
            assert!(txt.status.success() && js.status.success());
            assert_valid_version_output(
                bin,
                &String::from_utf8(txt.stdout).unwrap(),
                &String::from_utf8(js.stdout).unwrap(),
            );
        }
    }
}
