//! `release/package.sh` 的默认排除 `aigit-readfs` / `aigit-multi`、`--with-readfs` /
//! `--with-multi` 选项、非 Linux 拒绝与全量级真打包测试。
use crate::common::{self, Lab};
use crate::{assert_valid_version_output, native_target, repo_root, run_install};
use std::fs;
use std::path::Path;
use std::process::Command;

pub(super) fn run_package_sh(args: &[&str], envs: &[(&str, &str)]) -> (i32, String, String) {
    let mut cmd = Command::new("bash");
    cmd.arg(repo_root().join("release/package.sh")).args(args);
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

pub(super) fn included_line(dry_out: &str) -> &str {
    dry_out
        .lines()
        .find(|line| line.contains("包含程序"))
        .and_then(|line| line.split_once('：').map(|(_, bins)| bins))
        .unwrap_or_else(|| panic!("missing 包含程序 line in:\n{dry_out}"))
}

#[test]
fn package_script_dry_run_readfs_defaults_and_flag() {
    let lab = Lab::empty("package-readfs-opts");
    let dry_rel = lab.root.join("dry-rel");
    let dry_rel_str = dry_rel.to_str().unwrap();
    let ver = env!("CARGO_PKG_VERSION");

    // 1. Linux 默认包：不含 aigit-readfs，也不含已停用的 aigit-upstream；排除清单写清怎么带上
    let (code, out, err) = run_package_sh(
        &["--dry-run", "--target", "x86_64-unknown-linux-gnu"],
        &[("AIGIT_RELEASE_DIR", dry_rel_str)],
    );
    assert_eq!(code, 0, "out={out} err={err}");
    assert!(
        out.contains(&format!(
            "{}/{ver}/aigit-{ver}-x86_64-unknown-linux-gnu.tar.gz",
            dry_rel.display()
        )),
        "out={out}"
    );
    assert!(
        !out.contains("aigit-upstream"),
        "已停用的 aigit-upstream 不得出现在打包计划里：out={out}"
    );
    let inc = included_line(&out);
    assert!(
        !inc.contains("aigit-readfs"),
        "default Linux package must exclude readfs: {inc}"
    );
    assert!(
        out.contains("排除程序：") && out.contains("aigit-readfs") && out.contains("--with-readfs"),
        "dry-run must explain readfs exclusion and --with-readfs:\n{out}"
    );

    // 2. Linux 加 --with-readfs：包含 aigit-readfs，无排除清单
    let (code, out, err) = run_package_sh(
        &[
            "--dry-run",
            "--target",
            "x86_64-unknown-linux-gnu",
            "--with-readfs",
        ],
        &[("AIGIT_RELEASE_DIR", dry_rel_str)],
    );
    assert_eq!(code, 0, "out={out} err={err}");
    let inc = included_line(&out);
    assert!(
        inc.contains("aigit-readfs"),
        "--with-readfs must include readfs: {inc}"
    );
    // 排除清单里可以有别的程序（比如默认不进包的 aigit-multi），但不能有 readfs。
    assert!(
        !out.contains("aigit-readfs (默认不包含"),
        "--with-readfs on Linux should not exclude readfs:\n{out}"
    );

    // 3. 非 Linux 目标默认也不含 aigit-readfs；带 --with-readfs 明确报错，不悄悄忽略
    for target in ["x86_64-pc-windows-gnu", "aarch64-apple-darwin"] {
        let (code, out, err) = run_package_sh(&["--dry-run", "--target", target], &[]);
        assert_eq!(code, 0, "target={target} out={out} err={err}");
        assert!(!included_line(&out).contains("aigit-readfs"), "{out}");
        assert!(
            out.contains("排除程序：") && out.contains("aigit-readfs") && out.contains("Linux"),
            "target={target} out={out}"
        );

        for extra in [&["--dry-run"][..], &[]] {
            let mut args = vec!["--target", target, "--with-readfs"];
            args.extend_from_slice(extra);
            let (code, out, err) = run_package_sh(&args, &[]);
            assert_ne!(
                code, 0,
                "target={target} args={args:?} must fail; out={out}"
            );
            assert!(
                err.contains("--with-readfs") && err.contains("Linux") && err.contains(target),
                "target={target} err={err}"
            );
        }
    }
}

/// 自用版排在上个稳定版之后、下个稳定版之前，后来的提交总比先前的新。
fn lto_line(dry_out: &str) -> &str {
    dry_out
        .lines()
        .find(|line| line.contains("LTO："))
        .unwrap_or_else(|| panic!("missing LTO line in:\n{dry_out}"))
}

#[test]
fn package_script_dev_version_counts_commits_since_the_last_stable_tag() {
    let lab = Lab::empty("package-dev-version");
    let src = lab.root.join("src");
    fs::create_dir_all(src.join("release")).unwrap();
    fs::create_dir_all(src.join("aigit/src")).unwrap();
    for script in ["release/package.sh", "release/plugin_package.py"] {
        fs::copy(repo_root().join(script), src.join(script)).unwrap();
    }
    fs::write(src.join("aigit/src/main.rs"), "fn main() {}\n").unwrap();
    let set_version = |version: &str| {
        let manifest =
            format!("[package]\nname = \"aigit\"\nversion = \"{version}\"\nedition = \"2024\"\n");
        fs::write(src.join("aigit/Cargo.toml"), manifest).unwrap();
    };
    fs::write(
        src.join("Cargo.toml"),
        "[workspace]\nmembers = [\"aigit\"]\nresolver = \"3\"\n",
    )
    .unwrap();
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
            .args(args)
            .current_dir(&src)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {out:?}");
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    };
    let commit = || {
        git(&["add", "-A"]);
        git(&["commit", "-q", "--allow-empty", "-m", "c"]);
        git(&["rev-parse", "HEAD"])[..8].to_owned()
    };
    let package = |args: &[&str]| {
        let out = Command::new("bash")
            .arg(src.join("release/package.sh"))
            .args(["--dry-run", "--target", "x86_64-unknown-linux-gnu"])
            .args(args)
            .env("AIGIT_RELEASE_DIR", lab.root.join("rel"))
            .env_remove("CARGO_PROFILE_RELEASE_LTO")
            .output()
            .unwrap();
        let text = [out.stdout, out.stderr].concat();
        (
            out.status.success(),
            String::from_utf8_lossy(&text).into_owned(),
        )
    };
    let expect = |version: String| {
        let (ok, text) = package(&["--dev"]);
        assert!(ok, "{text}");
        let name = format!("/{version}/aigit-{version}-x86_64-unknown-linux-gnu.tar.gz");
        assert!(text.contains(&name), "want {name}:\n{text}");
        assert!(lto_line(&text).ends_with("off"), "自用版不做 LTO：{text}");
    };

    git(&["init", "-q", "-b", "main"]);
    set_version("0.4.9");
    let first = commit();
    expect(format!("0.4.9-dev.1+{first}"));
    let (ok, text) = package(&[]);
    assert!(
        ok && lto_line(&text).ends_with("按 Cargo.toml"),
        "正式版照 Cargo.toml 做 LTO：{text}"
    );

    git(&["tag", "v0.4.9"]);
    let one = commit();
    expect(format!("0.4.10-dev.1+{one}"));
    // 预发布标签不算稳定版；版本号已经先改好时，就是那一版的自用版。
    git(&["tag", "v0.5.0-rc.1"]);
    set_version("0.5.0");
    let two = commit();
    expect(format!("0.5.0-dev.2+{two}"));

    git(&["tag", "v0.6.9"]);
    expect(format!("0.6.10-dev.0+{two}"));
    let (ok, text) = package(&["--dev", "--version", "0.5.0"]);
    assert!(!ok && text.contains("--dev"), "{text}");
}

#[test]
fn package_script_dry_run_multi_defaults_and_flag() {
    let pro = [
        "aigit-board",
        "aigit-message",
        "aigit-multi",
        "aigit-versions",
        "aigit-github",
        "aigit-server",
        "aigit-site",
    ];
    let lab = Lab::empty("package-multi-opts");
    let dry_rel = lab.root.join("dry-rel");
    let dry_rel_str = dry_rel.to_str().unwrap();

    // 1. 所有平台默认都不含 aigit-multi，且排除说明提示 --with-multi。
    for target in [
        "x86_64-unknown-linux-gnu",
        "x86_64-pc-windows-gnu",
        "aarch64-apple-darwin",
    ] {
        let (code, out, err) = run_package_sh(
            &["--dry-run", "--target", target],
            &[("AIGIT_RELEASE_DIR", dry_rel_str)],
        );
        assert_eq!(code, 0, "target={target} out={out} err={err}");
        let inc = included_line(&out);
        for bin in [
            "aigit",
            "aigit-agent",
            "aigit-who",
            "aigit-agent-agy",
            "aigit-agent-claude",
            "aigit-agent-codex",
            "aigit-agent-dsh",
            "aigit-logs",
            "aigit-platform",
            "aigit-review",
        ] {
            assert!(inc.split_whitespace().any(|s| s == bin), "{target}: {inc}");
        }
        for host_pkg in ["hosts/agy", "hosts/codex"] {
            assert!(out.split_whitespace().any(|s| s == host_pkg), "{out}");
        }
        for name in pro {
            assert!(
                !inc.split_whitespace().any(|bin| bin == name),
                "{target}: {inc}"
            );
        }
        assert!(
            out.contains("排除程序：")
                && out.contains("aigit-multi")
                && out.contains("--with-multi"),
            "default {target} dry-run must explain --with-multi:\n{out}"
        );

        // 2. 加 --with-multi 后 Linux、Windows、macOS 均带入 aigit-multi。
        let (code, out, err) = run_package_sh(
            &["--dry-run", "--target", target, "--with-multi"],
            &[("AIGIT_RELEASE_DIR", dry_rel_str)],
        );
        assert_eq!(code, 0, "target={target} --with-multi out={out} err={err}");
        let inc = included_line(&out);
        for name in pro {
            assert!(
                inc.split_whitespace().any(|bin| bin == name),
                "{target}: {inc}"
            );
        }
        assert!(
            !out.contains("aigit-multi (默认不包含"),
            "--with-multi on {target} must not exclude aigit-multi:\n{out}"
        );
    }

    // 3. Linux 同时带 --with-readfs --with-multi：两者都在，无排除程序一节。
    let (code, out, err) = run_package_sh(
        &[
            "--dry-run",
            "--target",
            "x86_64-unknown-linux-gnu",
            "--with-readfs",
            "--with-multi",
        ],
        &[("AIGIT_RELEASE_DIR", dry_rel_str)],
    );
    assert_eq!(code, 0, "out={out} err={err}");
    let inc = included_line(&out);
    assert!(
        inc.contains("aigit-readfs") && inc.contains("aigit-multi"),
        "{inc}"
    );
    assert!(
        !out.contains("排除程序："),
        "both flags on Linux should leave nothing excluded:\n{out}"
    );
}

fn build_real_aigit_pkg(pkgs: &Path, ver: &str, with_multi: bool) -> std::path::PathBuf {
    if with_multi {
        crate::make_fake_archive_with_bins(pkgs, ver, &["aigit-multi"]).0
    } else {
        crate::make_fake_archive_with_bins(pkgs, ver, &[]).0
    }
}

#[test]
fn install_script_with_multi_dispatches_help_and_follows_upgrade_rollback() {
    let lab = Lab::empty("install-multi-dispatch");
    let pkgs = lab.root.join("pkgs");
    fs::create_dir_all(&pkgs).unwrap();
    let home = lab.root.join("home");
    fs::create_dir_all(&home).unwrap();
    let root = home.join(".local/aigit");

    let v1 = build_real_aigit_pkg(&pkgs, "0.1.0", true);
    let v2 = build_real_aigit_pkg(&pkgs, "0.2.0", true);

    let run_aigit_multi = |args: &[&str]| {
        let bin_dir = root.join("bin");
        let path_env = std::env::join_paths(
            std::iter::once(bin_dir.clone()).chain(
                std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
                    .filter(|dir| !dir.join("aigit-multi").is_file()),
            ),
        )
        .unwrap();
        let out = Command::new(bin_dir.join("aigit"))
            .current_dir(&lab.root)
            .env("HOME", &home)
            .env("PATH", path_env)
            .arg("multi")
            .args(args)
            .output()
            .unwrap();
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    };

    let (code, out, err) =
        run_install(&home, &["--no-modify-path", "--from", v1.to_str().unwrap()]);
    assert_eq!(code, 0, "v1 install: out={out} err={err}");
    let (code, out, err) = run_aigit_multi(&["--help"]);
    assert_eq!(code, 0, "aigit multi --help failed: out={out} err={err}");
    assert!(out.contains("aigit-multi 0.1.0 help"), "out={out}");

    // 升级到 0.2.0（仍含 aigit-multi）：aigit multi 跟着底座切到新版。
    let (code, out, err) =
        run_install(&home, &["--no-modify-path", "--from", v2.to_str().unwrap()]);
    assert_eq!(code, 0, "v2 install: out={out} err={err}");
    let (code, out, err) = run_aigit_multi(&["--help"]);
    assert_eq!(code, 0, "v2 aigit multi --help failed: out={out} err={err}");
    assert!(out.contains("aigit-multi 0.2.0 help"), "out={out}");

    // 退回 0.1.0：aigit-multi 跟着退回。
    let (code, out, err) = run_install(&home, &["--rollback"]);
    assert_eq!(code, 0, "rollback: out={out} err={err}");
    let (code, out, err) = run_aigit_multi(&["--help"]);
    assert_eq!(
        code, 0,
        "post-rollback aigit multi --help failed: out={out} err={err}"
    );
    assert!(out.contains("aigit-multi 0.1.0 help"), "out={out}");
}

pub(super) fn verify_archive_sha(out_dir: &Path, archive_name: &str) -> String {
    let archive = out_dir.join(archive_name);
    let sha = out_dir.join(format!("{archive_name}.sha256"));
    assert!(archive.is_file(), "missing {}", archive.display());
    assert!(sha.is_file(), "missing {}", sha.display());

    let chk = Command::new("sha256sum")
        .current_dir(out_dir)
        .args(["-c", sha.file_name().unwrap().to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        chk.status.success(),
        "sha256sum -c failed: {}",
        String::from_utf8_lossy(&chk.stderr)
    );

    let list = Command::new("tar")
        .args(["-tzf"])
        .arg(&archive)
        .output()
        .unwrap();
    assert!(list.status.success());
    String::from_utf8(list.stdout).unwrap()
}

pub(super) fn read_archive_file(archive: &Path, pkg_root: &str, relative: &str) -> String {
    let out = Command::new("tar")
        .args(["-xOf"])
        .arg(archive)
        .arg(format!("{pkg_root}/{relative}"))
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "tar -xOf {relative} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

pub(super) fn read_archive_release_txt(archive: &Path, pkg_root: &str) -> String {
    read_archive_file(archive, pkg_root, "RELEASE.txt")
}

fn assert_agy_hooks(archive: &Path, pkg_root: &str) {
    let raw = read_archive_file(archive, pkg_root, "plugins/agent/hosts/agy/hooks.json");
    let template: serde_json::Value = serde_json::from_str(&raw).unwrap();
    let hooks = template["aigit"].as_object().unwrap();
    let events = [
        "SessionStart",
        "PreInvocation",
        "PreToolUse",
        "PostToolUse",
        "Stop",
    ];
    assert_eq!(hooks.len(), events.len());
    for event in events {
        let entries = hooks[event].as_array().unwrap();
        assert_eq!(entries.len(), 1, "{event}");
        let cmd = entries[0]
            .get("hooks")
            .and_then(|v| v.as_array())
            .map(|h| {
                assert_eq!(h.len(), 1, "{event}");
                &h[0]
            })
            .unwrap_or(&entries[0]);
        assert_eq!(cmd["type"], "command", "{event}");
        assert_eq!(cmd["command"], format!("aigit-agent-agy hook {event}"));
    }
}

fn assert_codex_hooks(archive: &Path, pkg_root: &str) {
    let raw = read_archive_file(
        archive,
        pkg_root,
        "plugins/agent/hosts/codex/hooks/hooks.json",
    );
    let template: serde_json::Value = serde_json::from_str(&raw).unwrap();
    let hooks = template["hooks"].as_object().unwrap();
    let events = [
        "SessionStart",
        "UserPromptSubmit",
        "PreToolUse",
        "PostToolUse",
        "SubagentStop",
        "Stop",
        "Interrupt",
        "SessionEnd",
    ];
    assert_eq!(hooks.len(), events.len());
    for event in events {
        let groups = &hooks[event];
        assert_eq!(groups.as_array().unwrap().len(), 1, "{event}");
        let commands = groups[0]["hooks"].as_array().unwrap();
        assert_eq!(commands.len(), 1, "{event}");
        assert_eq!(commands[0]["type"], "command");
        assert_eq!(
            commands[0]["command"],
            format!("aigit-agent-codex hook {event}")
        );
    }
}

fn assert_dsh_adapter_bundle(archive: &Path, pkg_root: &str) {
    for path in [
        "plugins/agent/hosts/dsh/src/spawn.ts",
        "plugins/agent/hosts/dsh/lib/spawn.js",
    ] {
        let command = read_archive_file(archive, pkg_root, path);
        assert!(
            command.contains("config.executable ?? 'aigit-agent-dsh'")
                && command.contains("const nativeEvent = payload.dsh_event")
                && command.contains("spawn(executable, ['hook', nativeEvent]")
                && !command.contains("['hook', 'dsh',"),
            "{path} must launch the standalone adapter with the native dsh event"
        );
    }
}

fn assert_installed_versions(home: &Path, bins: &[&str]) {
    for bin in bins {
        let exe = home.join(".local/aigit/bin").join(bin);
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

pub(super) fn assert_default_linux_archive(
    out_default: &Path,
    archive_name: &str,
    pkg_root: &str,
) -> String {
    let entries = verify_archive_sha(out_default, archive_name);
    for needle in [
        "/release.json\n",
        "/core/plugin.json\n",
        "/core/bin/aigit\n",
        "/plugins/agent/plugin.json\n",
        "/plugins/agent/bin/aigit-agent\n",
        "/plugins/agent/bin/aigit-who\n",
        "/plugins/agent/bin/aigit-agent-agy\n",
        "/plugins/agent/bin/aigit-agent-claude\n",
        "/plugins/agent/bin/aigit-agent-codex\n",
        "/plugins/agent/bin/aigit-agent-dsh\n",
        "/plugins/card/bin/aigit-card\n",
        "/plugins/bigfile/bin/aigit-bigfile\n",
        "/plugins/platform/bin/aigit-platform\n",
        "/plugins/review/bin/aigit-review\n",
        "/plugins/web/bin/aigit-web\n",
        "/install.sh\n",
        "/plugins/agent/hosts/agy/plugin.json\n",
        "/plugins/agent/hosts/agy/hooks.json\n",
        "/plugins/agent/hosts/claude/.claude-plugin/plugin.json\n",
        "/plugins/agent/hosts/codex/.codex-plugin/plugin.json\n",
        "/plugins/agent/hosts/codex/.agents/plugins/marketplace.json\n",
        "/plugins/agent/hosts/codex/hooks/hooks.json\n",
        "/plugins/agent/hosts/dsh/package.json\n",
        "/plugins/agent/hosts/dsh/src/spawn.ts\n",
        "/RELEASE.txt\n",
    ] {
        assert!(entries.contains(needle), "missing `{needle}`:\n{entries}");
    }
    assert!(
        !entries.contains("/plugins/readfs/")
            && !entries.contains("/plugins/multi/")
            && !entries.contains("aigit-plugins")
            && !entries.contains("aigit-upgrade")
            && !entries.contains("aigit-upstream"),
        "default archive must exclude readfs, multi, retired crates and upstream:\n{entries}"
    );
    let archive = out_default.join(archive_name);
    assert_agy_hooks(&archive, pkg_root);
    assert_codex_hooks(&archive, pkg_root);
    assert_dsh_adapter_bundle(&archive, pkg_root);
    let release_txt = read_archive_release_txt(&archive, pkg_root);
    for item in [
        "aigit-agent-agy",
        "aigit-agent-codex",
        "aigit-agent-dsh",
        "aigit-platform",
        "aigit-review",
        "hosts/agy",
        "hosts/codex",
    ] {
        assert!(
            release_txt
                .lines()
                .any(|line| line == format!("  - {item}")),
            "{release_txt}"
        );
    }
    assert!(
        release_txt.contains("excluded:")
            && release_txt.contains("aigit-readfs")
            && release_txt.contains("--with-readfs")
            && release_txt.contains("aigit-multi")
            && release_txt.contains("--with-multi"),
        "default RELEASE.txt:\n{release_txt}"
    );
    release_txt
}

#[test]
#[cfg(target_os = "linux")]
fn package_script_real_linux_build_and_install() {
    if !common::expensive() {
        return;
    }
    let lab = Lab::empty("package-long");
    let out_default = lab.root.join("out-default");
    let out_readfs = lab.root.join("out-readfs");
    let ver = env!("CARGO_PKG_VERSION");
    let target = native_target();
    let pkg_root = format!("aigit-{ver}-{target}");
    let archive_name = format!("{pkg_root}.tar.gz");

    // 1. 默认包：不含 aigit-readfs 和 aigit-multi，RELEASE.txt 写清未带原因及参数
    let (code, out, err) = run_package_sh(
        &["--target", target, "--out", out_default.to_str().unwrap()],
        &[],
    );
    assert_eq!(code, 0, "default package.sh failed:\n{out}\n{err}");
    assert_default_linux_archive(&out_default, &archive_name, &pkg_root);

    // 2. --with-readfs 包：包含 aigit-readfs，RELEASE.txt 不列在 excluded 里
    let (code, out, err) = run_package_sh(
        &[
            "--target",
            target,
            "--with-readfs",
            "--out",
            out_readfs.to_str().unwrap(),
        ],
        &[],
    );
    assert_eq!(code, 0, "--with-readfs package.sh failed:\n{out}\n{err}");
    let readfs_entries = verify_archive_sha(&out_readfs, &archive_name);
    assert!(
        readfs_entries.contains("/plugins/readfs/bin/aigit-readfs\n"),
        "{readfs_entries}"
    );
    let readfs_txt = read_archive_release_txt(&out_readfs.join(&archive_name), &pkg_root);
    // `excluded:` 一节现在总在（列着 aigit-multi），只看它里面没有 aigit-readfs。
    let readfs_excluded = readfs_txt
        .split_once("excluded:")
        .map_or("", |(_, rest)| rest.split("\n\n").next().unwrap_or(""));
    assert!(
        readfs_txt.contains("- aigit-readfs\n") && !readfs_excluded.contains("aigit-readfs"),
        "with-readfs RELEASE.txt:\n{readfs_txt}"
    );

    // 3. 装带 readfs 的包验 --version --json，再用默认包 --force 重装，确认清单外的独立 readfs 仍然可用
    let home = lab.root.join("fresh-home");
    fs::create_dir_all(&home).unwrap();
    let (code, out, err) = run_install(
        &home,
        &[
            "--no-modify-path",
            "--from",
            out_readfs.join(&archive_name).to_str().unwrap(),
            "--set",
            "all",
        ],
    );
    assert_eq!(code, 0, "install failed: out={out} err={err}");
    assert_installed_versions(&home, &["aigit", "aigit-agent", "aigit-readfs"]);

    let (code, out, err) = run_install(
        &home,
        &[
            "--no-modify-path",
            "--force",
            "--from",
            out_default.join(&archive_name).to_str().unwrap(),
        ],
    );
    assert_eq!(code, 0, "force reinstall failed: out={out} err={err}");
    assert_installed_versions(
        &home,
        &[
            "aigit-agent-agy",
            "aigit-who",
            "aigit-agent-claude",
            "aigit-agent-codex",
            "aigit-agent-dsh",
            "aigit-logs",
            "aigit-platform",
            "aigit-review",
        ],
    );
    assert_installed_versions(&home, &["aigit-readfs"]);
}

#[test]
fn package_script_real_native_multi_build_and_install() {
    if !common::expensive() {
        return;
    }
    let lab = Lab::empty("package-long-multi");
    let out_multi = lab.root.join("out-multi");
    let ver = env!("CARGO_PKG_VERSION");
    let target = native_target();
    let pkg_root = format!("aigit-{ver}-{target}");
    let archive_name = format!("{pkg_root}.tar.gz");

    let (code, out, err) = run_package_sh(
        &[
            "--target",
            target,
            "--with-multi",
            "--out",
            out_multi.to_str().unwrap(),
        ],
        &[],
    );
    assert_eq!(code, 0, "--with-multi package.sh failed:\n{out}\n{err}");
    let entries = verify_archive_sha(&out_multi, &archive_name);
    for name in [
        "board", "message", "multi", "versions", "github", "server", "site",
    ] {
        assert!(
            entries.contains(&format!("/plugins/{name}/bin/aigit-{name}\n")),
            "{entries}"
        );
    }
    assert!(!entries.contains("/plugins/readfs/"), "{entries}");

    let release_txt = read_archive_release_txt(&out_multi.join(&archive_name), &pkg_root);
    let excluded = release_txt
        .split_once("excluded:")
        .map_or("", |(_, rest)| rest.split("\n\n").next().unwrap_or(""));
    assert!(
        release_txt.contains("- aigit-multi\n")
            && !excluded.contains("aigit-multi")
            && excluded.contains("aigit-readfs"),
        "with-multi RELEASE.txt:\n{release_txt}"
    );

    let home = lab.root.join("multi-home");
    fs::create_dir_all(&home).unwrap();
    let (code, out, err) = run_install(
        &home,
        &[
            "--no-modify-path",
            "--set",
            "all",
            "--from",
            out_multi.join(&archive_name).to_str().unwrap(),
        ],
    );
    assert_eq!(code, 0, "install failed: out={out} err={err}");
    assert_installed_versions(
        &home,
        &[
            "aigit",
            "aigit-agent",
            "aigit-board",
            "aigit-message",
            "aigit-multi",
            "aigit-versions",
            "aigit-github",
            "aigit-server",
            "aigit-site",
        ],
    );

    let bin_dir = home.join(".local/aigit/bin");
    let base_path = std::env::var("PATH").unwrap_or_default();
    let help = Command::new(bin_dir.join("aigit"))
        .current_dir(&lab.root)
        .env("HOME", &home)
        .env("PATH", format!("{}:{base_path}", bin_dir.display()))
        .args(["multi", "--help"])
        .output()
        .unwrap();
    assert!(
        help.status.success(),
        "aigit multi --help failed: stdout={} stderr={}",
        String::from_utf8_lossy(&help.stdout),
        String::from_utf8_lossy(&help.stderr)
    );
    let help_out = String::from_utf8_lossy(&help.stdout);
    assert!(help_out.contains("aigit-multi"), "help={help_out}");
}
