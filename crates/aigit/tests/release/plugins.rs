//! 单插件发行包的选包、平台检查和归档内容。

use crate::common::{self, Lab};
use crate::package::{included_line, read_archive_file, run_package_sh, verify_archive_sha};
use crate::{native_target, repo_root};
use serde_json::{Value, json};
use std::io::Write;
use std::process::{Command, Stdio};

const LINUX: &str = "x86_64-unknown-linux-gnu";
const WINDOWS: &str = "x86_64-pc-windows-gnu";

#[test]
fn card_is_in_default_and_standalone_packages() {
    for target in [LINUX, WINDOWS, "aarch64-apple-darwin"] {
        let (code, out, err) = run_package_sh(&["--dry-run", "--target", target], &[]);
        assert_eq!(code, 0, "out={out} err={err}");
        assert!(
            included_line(&out)
                .split_whitespace()
                .any(|bin| bin == "aigit-card"),
            "{out}"
        );

        let (code, out, err) =
            run_package_sh(&["--dry-run", "--plugin", "card", "--target", target], &[]);
        assert_eq!(code, 0, "out={out} err={err}");
        assert!(out.contains("release/plugins/card.json"), "{out}");
        assert_eq!(included_line(&out).trim(), "aigit-card", "{out}");
    }
}

#[test]
fn dispatch_is_in_default_and_standalone_packages() {
    for target in [LINUX, WINDOWS, "aarch64-apple-darwin"] {
        let (code, out, err) = run_package_sh(&["--dry-run", "--target", target], &[]);
        assert_eq!(code, 0, "out={out} err={err}");
        assert!(
            included_line(&out)
                .split_whitespace()
                .any(|bin| bin == "aigit-dispatch"),
            "{out}"
        );

        let (code, out, err) = run_package_sh(
            &["--dry-run", "--plugin", "dispatch", "--target", target],
            &[],
        );
        assert_eq!(code, 0, "out={out} err={err}");
        assert!(out.contains("release/plugins/dispatch.json"), "{out}");
        assert_eq!(included_line(&out).trim(), "aigit-dispatch", "{out}");
    }
}

#[test]
fn line_is_in_default_and_standalone_packages() {
    for target in [LINUX, WINDOWS, "aarch64-apple-darwin"] {
        let (code, out, err) = run_package_sh(&["--dry-run", "--target", target], &[]);
        assert_eq!(code, 0, "out={out} err={err}");
        assert!(
            included_line(&out)
                .split_whitespace()
                .any(|bin| bin == "aigit-line"),
            "{out}"
        );

        let (code, out, err) =
            run_package_sh(&["--dry-run", "--plugin", "line", "--target", target], &[]);
        assert_eq!(code, 0, "out={out} err={err}");
        assert!(out.contains("release/plugins/line.json"), "{out}");
        assert_eq!(included_line(&out).trim(), "aigit-line", "{out}");
    }
}

#[test]
fn files_is_in_default_and_standalone_packages() {
    for target in [LINUX, WINDOWS, "aarch64-apple-darwin"] {
        let (code, out, err) = run_package_sh(&["--dry-run", "--target", target], &[]);
        assert_eq!(code, 0, "out={out} err={err}");
        assert!(
            included_line(&out)
                .split_whitespace()
                .any(|bin| bin == "aigit-files"),
            "{out}"
        );

        let (code, out, err) =
            run_package_sh(&["--dry-run", "--plugin", "files", "--target", target], &[]);
        assert_eq!(code, 0, "out={out} err={err}");
        assert!(out.contains("release/plugins/files.json"), "{out}");
        assert_eq!(included_line(&out).trim(), "aigit-files", "{out}");
    }
}

#[test]
fn keep_is_in_default_and_standalone_packages() {
    for target in [LINUX, WINDOWS, "aarch64-apple-darwin"] {
        let (code, out, err) = run_package_sh(&["--dry-run", "--target", target], &[]);
        assert_eq!(code, 0, "out={out} err={err}");
        assert!(
            included_line(&out)
                .split_whitespace()
                .any(|bin| bin == "aigit-keep"),
            "{out}"
        );

        let (code, out, err) =
            run_package_sh(&["--dry-run", "--plugin", "keep", "--target", target], &[]);
        assert_eq!(code, 0, "out={out} err={err}");
        assert!(out.contains("release/plugins/keep.json"), "{out}");
        assert_eq!(included_line(&out).trim(), "aigit-keep", "{out}");
    }
}

#[test]
fn web_is_in_default_and_standalone_packages() {
    for target in [LINUX, WINDOWS, "aarch64-apple-darwin"] {
        let (code, out, err) = run_package_sh(&["--dry-run", "--target", target], &[]);
        assert_eq!(code, 0, "out={out} err={err}");
        assert!(
            included_line(&out)
                .split_whitespace()
                .any(|bin| bin == "aigit-web"),
            "{out}"
        );

        let (code, out, err) =
            run_package_sh(&["--dry-run", "--plugin", "web", "--target", target], &[]);
        assert_eq!(code, 0, "out={out} err={err}");
        assert!(out.contains("release/plugins/web.json"), "{out}");
        assert_eq!(included_line(&out).trim(), "aigit-web", "{out}");
    }
}

#[test]
fn site_is_in_default_and_standalone_packages() {
    for target in [LINUX, WINDOWS, "aarch64-apple-darwin"] {
        let (code, out, err) = run_package_sh(&["--dry-run", "--target", target], &[]);
        assert_eq!(code, 0, "out={out} err={err}");
        assert!(
            included_line(&out)
                .split_whitespace()
                .any(|bin| bin == "aigit-site"),
            "{out}"
        );

        let (code, out, err) =
            run_package_sh(&["--dry-run", "--plugin", "site", "--target", target], &[]);
        assert_eq!(code, 0, "out={out} err={err}");
        assert!(out.contains("release/plugins/site.json"), "{out}");
        assert_eq!(included_line(&out).trim(), "aigit-site", "{out}");
    }
}

#[test]
fn plugin_plan_selects_only_declared_programs_and_resources() {
    let lab = Lab::empty("package-plugin-opts");
    let release_root = lab.root.join("releases");
    let env = [("AIGIT_RELEASE_DIR", release_root.to_str().unwrap())];

    let (code, out, err) =
        run_package_sh(&["--dry-run", "--plugin", "disk", "--target", LINUX], &env);
    assert_eq!(code, 0, "out={out} err={err}");
    assert!(out.contains("release/plugins/disk.json"), "{out}");
    assert_eq!(included_line(&out).trim(), "aigit-disk", "{out}");
    let version = env!("CARGO_PKG_VERSION");
    let expected = release_root.join(format!(
        "plugins/disk/{version}/aigit-disk-{version}-{LINUX}.tar.gz"
    ));
    assert!(out.contains(expected.to_str().unwrap()), "{out}");
    assert!(out.contains("资源目录：无"), "{out}");

    let (code, out, err) = run_package_sh(
        &["--dry-run", "--plugin", "agent", "--target", WINDOWS],
        &env,
    );
    assert_eq!(code, 0, "out={out} err={err}");
    assert_eq!(
        included_line(&out).split_whitespace().collect::<Vec<_>>(),
        [
            "aigit-agent",
            "aigit-who",
            "aigit-agent-agy",
            "aigit-agent-claude",
            "aigit-agent-codex",
            "aigit-agent-dsh"
        ]
    );
    assert!(out.contains("资源目录：hosts"), "{out}");
    assert!(
        out.contains(&format!("aigit-agent-{version}-{WINDOWS}.zip")),
        "{out}"
    );
    assert!(
        !release_root.exists(),
        "dry-run created a release directory"
    );
}

#[test]
fn plugin_plan_refuses_unknown_plugins_invalid_options_and_targets() {
    for (args, expected) in [
        (&["--plugin", "missing-plugin"][..], "missing-plugin.json"),
        (&["--plugin", ""], "插件名不合法"),
        (&["--plugin", "disk", "--plugin", "agent"], "只能指定一个"),
        (&["--plugin", "disk", "--without-multi"], "--without-multi"),
        (&["--plugin", "disk", "--version", "99.0.0"], "99.0.0"),
        (&["--plugin", "readfs", "--target", WINDOWS], WINDOWS),
    ] {
        let mut all = vec!["--dry-run"];
        all.extend_from_slice(args);
        let (code, out, err) = run_package_sh(&all, &[]);
        assert_ne!(code, 0, "args={args:?} out={out}");
        assert!(err.contains(expected), "args={args:?} err={err}");
    }
}

#[test]
fn windows_manifest_uses_the_selected_cargo_version_and_executable_path() {
    let root = repo_root();
    let target = json!({"name": "aigit-disk", "kind": ["bin"]});
    let metadata = json!({
        "workspace_root": root,
        "workspace_members": ["aigit", "disk"],
        "packages": [
            {"id": "aigit", "name": "aigit", "version": "0.3.0", "targets": []},
            {"id": "disk", "name": "aigit-disk", "version": "0.3.2", "targets": [target]},
        ],
    });
    let mut child = Command::new("python3")
        .arg(root.join("release/plugin_package.py"))
        .arg(root.join("release/plugins/disk.json"))
        .args([WINDOWS, "windows", ".exe", "", "deadbeef", "0"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    write!(child.stdin.take().unwrap(), "{metadata}").unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    let plan = String::from_utf8(out.stdout).unwrap();
    let manifest: Value = serde_json::from_str(
        plan.lines()
            .find_map(|line| line.strip_prefix("manifest\t"))
            .unwrap(),
    )
    .unwrap();
    assert_eq!(manifest["version"], "0.3.2");
    assert_eq!(manifest["entrypoints"][0]["path"], "bin/aigit-disk.exe");
    assert_eq!(manifest["build"]["target"], WINDOWS);
}

#[cfg(target_os = "macos")]
#[test]
fn macos_plugin_archive_keeps_one_root_when_staging_has_metadata() {
    use crate::write_exec_script;
    use std::env;

    let lab = Lab::empty("package-plugin-macos-metadata");
    let tools = lab.root.join("tools");
    let target = native_target();
    let target_dir = lab.root.join("target");
    let output = lab.root.join("out");
    write_exec_script(
        &target_dir.join(target).join("release/aigit-disk"),
        "exit 0",
    );
    write_exec_script(
        &tools.join("cargo"),
        "if [ \"$1\" = build ]; then exit 0; fi\nexec \"$AIGIT_TEST_REAL_CARGO\" \"$@\"",
    );
    write_exec_script(
        &tools.join("tar"),
        r#"set -e
/usr/bin/xattr -w com.apple.quarantine '0081;00000000;ReleaseTest;' "$2/$5"
exec /usr/bin/tar "$@""#,
    );
    let path = env::var_os("PATH").unwrap();
    let path = env::join_paths(std::iter::once(tools).chain(env::split_paths(&path))).unwrap();
    let result = Command::new("bash")
        .arg(repo_root().join("release/package.sh"))
        .args(["--plugin", "disk", "--target", target, "--out"])
        .arg(&output)
        .env("PATH", path)
        .env("CARGO_TARGET_DIR", target_dir)
        .env("AIGIT_TEST_REAL_CARGO", env!("CARGO"))
        .env_remove("COPYFILE_DISABLE")
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let version = env!("CARGO_PKG_VERSION");
    let root = format!("aigit-disk-{version}-{target}");
    let checked = Command::new("python3")
        .args([
            "-c",
            "import sys, tarfile\nwith tarfile.open(sys.argv[1]) as archive:\n    names = archive.getnames()\nassert {name.split('/')[0] for name in names} == {sys.argv[2]}, names",
        ])
        .arg(output.join(format!("{root}.tar.gz")))
        .arg(root)
        .output()
        .unwrap();
    assert!(
        checked.status.success(),
        "{}",
        String::from_utf8_lossy(&checked.stderr)
    );
}

#[test]
fn plugin_archive_contains_its_executable_and_manifest() {
    if !common::expensive() {
        return;
    }
    let lab = Lab::empty("package-plugin-real");
    let output = lab.root.join("out");
    let version = env!("CARGO_PKG_VERSION");
    let target = native_target();
    let pkg_root = format!("aigit-disk-{version}-{target}");
    let archive_name = format!("{pkg_root}.tar.gz");
    let mut args = vec![
        "--plugin",
        "disk",
        "--target",
        target,
        "--out",
        output.to_str().unwrap(),
    ];
    if cfg!(target_os = "linux") {
        args.push("--native-glibc");
    }
    let (code, out, err) = run_package_sh(&args, &[]);
    assert_eq!(code, 0, "out={out} err={err}");
    let entries = verify_archive_sha(&output, &archive_name);
    let mut files: Vec<_> = entries
        .lines()
        .filter(|entry| !entry.ends_with('/'))
        .collect();
    files.sort_unstable();
    assert_eq!(
        files,
        [
            format!("{pkg_root}/RELEASE.txt"),
            format!("{pkg_root}/bin/aigit-disk"),
            format!("{pkg_root}/plugin.json"),
        ]
    );

    let archive = output.join(archive_name);
    let manifest: Value =
        serde_json::from_str(&read_archive_file(&archive, &pkg_root, "plugin.json")).unwrap();
    assert_eq!(manifest["schema"], 2);
    assert_eq!(manifest["id"], "disk");
    assert_eq!(manifest["version"], version);
    assert_eq!(manifest["requires"], json!({}));
    assert_eq!(manifest["daemon"], false);
    assert_eq!(manifest["build"]["target"], target);
    assert_eq!(
        manifest["entrypoints"],
        json!([{"name": "aigit-disk", "path": "bin/aigit-disk"}])
    );
    assert_eq!(manifest["assets"], json!([]));
}

#[test]
fn plugin_manifest_carries_versioned_requires_daemon_and_supports_dev_version() {
    let root = repo_root();
    let metadata = json!({
        "workspace_root": root,
        "workspace_members": ["aigit"],
        "packages": [
            {"id": "aigit", "name": "aigit", "version": "0.4.0", "targets": []},
        ],
    });
    let mut child = Command::new("python3")
        .arg(root.join("release/plugin_package.py"))
        .arg(root.join("release/plugins/web.json"))
        .args([
            LINUX,
            "linux",
            "",
            "0.4.1-dev.12+deadbeef",
            "deadbeef",
            "0",
            "1",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    write!(child.stdin.take().unwrap(), "{metadata}").unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let plan = String::from_utf8(out.stdout).unwrap();
    let manifest: Value = serde_json::from_str(
        plan.lines()
            .find_map(|line| line.strip_prefix("manifest\t"))
            .unwrap(),
    )
    .unwrap();
    assert_eq!(manifest["schema"], 2);
    assert_eq!(manifest["version"], "0.4.1-dev.12+deadbeef");
    assert_eq!(manifest["requires"], json!({"card": "^0.4.0"}));
    assert_eq!(manifest["daemon"], true);
    assert!(manifest.get("go").is_none(), "{manifest}");

    let (code, out, err) = run_package_sh(
        &["--dry-run", "--plugin", "web", "--dev", "--target", LINUX],
        &[],
    );
    assert_eq!(code, 0, "out={out} err={err}");
    assert!(out.contains("-dev."), "{out}");
}

/// 默认组合照清单算：包里有的都装，写明冻结的除外。新插件不用另外加名字。
#[test]
fn the_default_set_is_everything_but_frozen_plugins() {
    let lab = Lab::empty("default-set");
    let (bin, bundle) = (lab.root.join("bin"), lab.root.join("bundle"));
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::create_dir_all(&bundle).unwrap();
    std::fs::write(bin.join("aigit"), "").unwrap();
    let mut ids = Vec::new();
    for entry in std::fs::read_dir(repo_root().join("release/plugins")).unwrap() {
        let text = std::fs::read_to_string(entry.unwrap().path()).unwrap();
        let manifest: Value = serde_json::from_str(&text).unwrap();
        for name in manifest["entrypoints"].as_array().unwrap() {
            std::fs::write(bin.join(name.as_str().unwrap()), "").unwrap();
        }
        ids.push(manifest["id"].as_str().unwrap().to_owned());
    }
    let out = Command::new("python3")
        .arg(repo_root().join("release/bundle_manifest.py"))
        .args([&repo_root(), &bin, &bundle])
        .args(["1.0.0", LINUX, "linux", "", "abc", "0", "1.0.0"])
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let release = std::fs::read_to_string(bundle.join("release.json")).unwrap();
    let release: Value = serde_json::from_str(&release).unwrap();
    ids.sort();
    assert_eq!(release["sets"]["all"], json!(ids));
    ids.retain(|id| id != "readfs");
    assert_eq!(release["sets"]["default"], json!(ids));
    let logs = std::fs::read_to_string(bundle.join("plugins/logs/plugin.json")).unwrap();
    assert!(
        !logs.contains("\"go\"") && !logs.contains("frozen"),
        "{logs}"
    );
    let web = std::fs::read_to_string(bundle.join("plugins/web/plugin.json")).unwrap();
    assert!(!web.contains("\"go\"") && !web.contains("frozen"), "{web}");
}
