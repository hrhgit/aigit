//! 单插件发行包的选包、平台检查和归档内容。

use crate::common::{self, Lab};
use crate::package::{included_line, read_archive_file, run_package_sh, verify_archive_sha};
use crate::repo_root;
use serde_json::{Value, json};
use std::io::Write;
use std::process::{Command, Stdio};

const LINUX: &str = "x86_64-unknown-linux-gnu";
const WINDOWS: &str = "x86_64-pc-windows-gnu";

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
        (&["--plugin", "disk", "--with-multi"], "--with-multi"),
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

#[test]
fn plugin_archive_contains_its_executable_and_manifest() {
    if !common::expensive() {
        return;
    }
    let lab = Lab::empty("package-plugin-real");
    let output = lab.root.join("out");
    let version = env!("CARGO_PKG_VERSION");
    let pkg_root = format!("aigit-disk-{version}-{LINUX}");
    let archive_name = format!("{pkg_root}.tar.gz");
    let (code, out, err) = run_package_sh(
        &[
            "--plugin",
            "disk",
            "--target",
            LINUX,
            "--native-glibc",
            "--out",
            output.to_str().unwrap(),
        ],
        &[],
    );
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
    assert_eq!(manifest["schema"], 1);
    assert_eq!(manifest["id"], "disk");
    assert_eq!(manifest["version"], version);
    assert_eq!(manifest["build"]["target"], LINUX);
    assert_eq!(
        manifest["entrypoints"],
        json!([{"name": "aigit-disk", "path": "bin/aigit-disk"}])
    );
    assert_eq!(manifest["assets"], json!([]));
}
