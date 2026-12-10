//! `release/package.sh` 的默认排除 `aigit-readfs`、`--with-readfs` 选项、非 Linux 拒绝与全量级真打包测试。
use crate::common::{self, Lab};
use crate::{assert_valid_version_output, repo_root, run_install};
use std::fs;
use std::path::Path;
use std::process::Command;

fn run_package_sh(args: &[&str], envs: &[(&str, &str)]) -> (i32, String, String) {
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

fn included_line(dry_out: &str) -> &str {
    dry_out
        .lines()
        .find(|line| line.contains("包含程序"))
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
        inc.contains("aigit") && inc.contains("aigit-agent"),
        "{inc}"
    );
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

fn verify_archive_sha(out_dir: &Path, archive_name: &str) -> String {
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

fn read_archive_release_txt(archive: &Path, pkg_root: &str) -> String {
    let out = Command::new("tar")
        .args(["-xOf"])
        .arg(archive)
        .arg(format!("{pkg_root}/RELEASE.txt"))
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "tar -xOf RELEASE.txt failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

fn assert_installed_versions(home: &Path, bins: &[&str]) {
    for bin in bins {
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

#[test]
fn package_script_real_linux_build_and_install() {
    if !common::expensive() {
        return;
    }
    let lab = Lab::empty("package-long");
    let out_default = lab.root.join("out-default");
    let out_readfs = lab.root.join("out-readfs");
    let ver = env!("CARGO_PKG_VERSION");
    let pkg_root = format!("aigit-{ver}-x86_64-unknown-linux-gnu");
    let archive_name = format!("{pkg_root}.tar.gz");

    // 1. 默认包：不含 aigit-readfs，RELEASE.txt 写清未带及 --with-readfs
    let (code, out, err) = run_package_sh(
        &[
            "--target",
            "x86_64-unknown-linux-gnu",
            "--out",
            out_default.to_str().unwrap(),
        ],
        &[],
    );
    assert_eq!(code, 0, "default package.sh failed:\n{out}\n{err}");
    let entries = verify_archive_sha(&out_default, &archive_name);
    for needle in [
        "/bin/aigit\n",
        "/bin/aigit-agent\n",
        "/bin/aigit-bigfile\n",
        "/hosts/agy/plugin.json\n",
        "/hosts/claude/.claude-plugin/plugin.json\n",
        "/hosts/codex/.codex-plugin/plugin.json\n",
        "/hosts/dsh/package.json\n",
        "/RELEASE.txt\n",
    ] {
        assert!(entries.contains(needle), "missing `{needle}`:\n{entries}");
    }
    assert!(
        !entries.contains("/bin/aigit-readfs\n") && !entries.contains("aigit-upstream"),
        "default archive must exclude readfs and upstream:\n{entries}"
    );
    let release_txt = read_archive_release_txt(&out_default.join(&archive_name), &pkg_root);
    assert!(
        release_txt.contains("excluded:")
            && release_txt.contains("aigit-readfs")
            && release_txt.contains("--with-readfs"),
        "default RELEASE.txt:\n{release_txt}"
    );

    // 2. --with-readfs 包：包含 aigit-readfs，RELEASE.txt 不列在 excluded 里
    let (code, out, err) = run_package_sh(
        &[
            "--target",
            "x86_64-unknown-linux-gnu",
            "--with-readfs",
            "--out",
            out_readfs.to_str().unwrap(),
        ],
        &[],
    );
    assert_eq!(code, 0, "--with-readfs package.sh failed:\n{out}\n{err}");
    let readfs_entries = verify_archive_sha(&out_readfs, &archive_name);
    assert!(
        readfs_entries.contains("/bin/aigit-readfs\n"),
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

    // 3. 装带 readfs 的包验 --version --json，再用默认包 --force 重装，确认旧 aigit-readfs 随旧目录换下
    let home = lab.root.join("fresh-home");
    fs::create_dir_all(&home).unwrap();
    let (code, out, err) = run_install(
        &home,
        &[
            "--no-modify-path",
            "--from",
            out_readfs.join(&archive_name).to_str().unwrap(),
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
    assert!(!home.join(".local/aigit/current/bin/aigit-readfs").exists());
    assert!(out.contains("aigit-readfs"), "out={out}");
}
