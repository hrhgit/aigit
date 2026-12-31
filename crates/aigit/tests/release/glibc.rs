//! `release/package.sh` 的 Linux glibc 2.28 打包行为、缺失工具报错、`--native-glibc` 选项与 ELF 核对测试。
use crate::common::Lab;
use crate::package::{assert_default_linux_archive, included_line, read_archive_release_txt};
use crate::{repo_root, write_exec_script};
use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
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

fn find_in_path(name: &str) -> Option<PathBuf> {
    let path_env = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_env) {
        let cand = dir.join(name);
        if cand.is_file() {
            return Some(cand);
        }
    }
    None
}

/// 清单里写明用 Go 写的程序。
fn go_programs() -> BTreeSet<String> {
    let dir = fs::read_dir(repo_root().join("release/plugins")).unwrap();
    dir.flat_map(|entry| {
        let text = fs::read_to_string(entry.unwrap().path()).unwrap();
        let manifest: serde_json::Value = serde_json::from_str(&text).unwrap();
        let go = manifest["go"].as_object().cloned().unwrap_or_default();
        go.into_iter().map(|(name, _)| name)
    })
    .collect()
}

/// 构造隔离的 PATH 目录，只链接基础系统工具，精确控制 `cargo-zigbuild`、`zig`、`objdump`、`readelf` 等是否存在。
fn make_isolated_bin(dir: &Path, skip: &[&str]) {
    fs::create_dir_all(dir).unwrap();
    let tools = [
        "awk",
        "basename",
        "bash",
        "cargo",
        "cat",
        "chmod",
        "cp",
        "cut",
        "date",
        "dirname",
        "du",
        "env",
        "git",
        "grep",
        "gzip",
        "mkdir",
        "mktemp",
        "mv",
        "objdump",
        "python3",
        "readelf",
        "rm",
        "rustc",
        "sh",
        "sha256sum",
        "shasum",
        "sort",
        "tar",
        "tr",
        "uname",
    ];
    for tool in tools {
        if skip.contains(&tool) {
            continue;
        }
        if let Some(real) = find_in_path(tool) {
            symlink(real, dir.join(tool)).unwrap();
        }
    }
    if !skip.contains(&"go") {
        // 只认 `go build … -o <程序> <目录>`，写一个占位程序，把环境和参数记在旁边。
        write_exec_script(
            &dir.join("go"),
            r#"printf '%s %s %s %s\n' "$CGO_ENABLED" "$GOOS" "$GOARCH" "$*" >> "$(dirname "$0")/go.log"
while [ "$1" != "-o" ]; do shift; done
mkdir -p "$(dirname "$2")"
printf '#!/bin/sh\necho stub\n' > "$2"
chmod +x "$2""#,
        );
    }
    if !skip.contains(&"deno") {
        // 只认 `deno compile … --output <程序> <入口>`，写一个占位程序，把参数记在旁边。
        write_exec_script(
            &dir.join("deno"),
            r#"printf '%s\n' "$*" >> "$(dirname "$0")/deno.log"
out=""
while [ $# -gt 0 ]; do
    if [ "$1" = "--output" ]; then
        out="$2"
        shift 2
    else
        shift
    fi
done
mkdir -p "$(dirname "$out")"
printf '#!/bin/sh\necho stub\n' > "$out"
chmod +x "$out""#,
        );
    }
    write_exec_script(
        &dir.join("rustup"),
        "printf '%s\\n' x86_64-unknown-linux-gnu",
    );
}

fn install_fake_cargo(bin_dir: &Path, real_cargo: &Path, log_file: &Path, target_dir: &Path) {
    let body = format!(
        r#"if [ "${{1:-}}" = "metadata" ]; then
    exec "{real_cargo}" "$@"
fi
printf '%s\n' "$*" > "{log_file}"
sub="$1"; shift
triple=""
while [ $# -gt 0 ]; do
    case "$1" in
        --target) triple="${{2%%.*}}"; shift 2 ;;
        *) shift ;;
    esac
done
out_dir="{target_dir}/$triple/release"
mkdir -p "$out_dir"
for b in aigit aigit-agent aigit-who aigit-agent-agy aigit-agent-claude aigit-agent-codex aigit-agent-dsh aigit-bigfile aigit-board aigit-card aigit-crosscheck aigit-disk aigit-dispatch aigit-files aigit-github aigit-issue aigit-line aigit-graph aigit-mergedriver aigit-message aigit-multi aigit-parallel aigit-park aigit-platform aigit-readfs aigit-daemon aigit-review aigit-server aigit-settings aigit-setup aigit-site aigit-test aigit-versions; do
    if [ "$b" = "${{AIGIT_TEST_OMIT_BIN:-}}" ]; then continue; fi
    printf '#!/bin/sh\necho stub\n' > "$out_dir/$b"
    chmod +x "$out_dir/$b"
done"#,
        real_cargo = real_cargo.display(),
        log_file = log_file.display(),
        target_dir = target_dir.display(),
    );
    write_exec_script(&bin_dir.join("cargo"), &body);
}

#[test]
fn package_script_refuses_missing_host_adapters() {
    for missing in ["aigit-agent-agy", "aigit-agent-codex", "aigit-agent-dsh"] {
        let lab = Lab::empty(&format!("package-missing-{missing}"));
        let bin = lab.root.join("bin");
        let target = lab.root.join("target");
        let output = lab.root.join("out");
        make_isolated_bin(&bin, &["cargo", "objdump", "readelf"]);
        let cargo = find_in_path("cargo").expect("cargo in PATH");
        install_fake_cargo(&bin, &cargo, &lab.root.join("cargo.log"), &target);
        write_exec_script(&bin.join("objdump"), "exit 0");
        let (code, out, err) = run_package_sh(
            &[
                "--target",
                "x86_64-unknown-linux-gnu",
                "--native-glibc",
                "--out",
                output.to_str().unwrap(),
            ],
            &[
                ("PATH", bin.to_str().unwrap()),
                ("CARGO_TARGET_DIR", target.to_str().unwrap()),
                ("AIGIT_TEST_OMIT_BIN", missing),
            ],
        );
        assert_ne!(code, 0, "{missing}: out={out}");
        assert!(
            err.contains("未找到编译产物") && err.contains(&format!("/{missing}")),
            "{missing}: {err}"
        );
        assert!(
            !output.exists(),
            "{missing}: missing artifact must not publish an archive"
        );
    }
}

#[test]
fn package_script_dry_run_glibc_and_native_flag() {
    let ver = env!("CARGO_PKG_VERSION");

    // 1. Linux gnu 默认走 cargo zigbuild --target <triple>.2.28，包名仍为 <triple>。
    for target in ["x86_64-unknown-linux-gnu", "aarch64-unknown-linux-gnu"] {
        let (code, out, err) = run_package_sh(&["--dry-run", "--target", target], &[]);
        assert_eq!(code, 0, "target={target} out={out} err={err}");
        assert!(
            out.contains(&format!("cargo zigbuild --target {target}.2.28"))
                && out.contains("Linux 需要 glibc 2.28 以上"),
            "dry-run must report zigbuild glibc 2.28:\n{out}"
        );
        assert!(
            out.contains(&format!("aigit-{ver}-{target}.tar.gz")),
            "archive name must not include .2.28 suffix:\n{out}"
        );
    }

    // 2. Linux gnu 带 --native-glibc 走本机 cargo build。
    let (code, out, err) = run_package_sh(
        &[
            "--dry-run",
            "--target",
            "x86_64-unknown-linux-gnu",
            "--native-glibc",
        ],
        &[],
    );
    assert_eq!(code, 0, "out={out} err={err}");
    assert!(
        out.contains("cargo build --target x86_64-unknown-linux-gnu")
            && out.contains("--native-glibc"),
        "native-glibc dry-run:\n{out}"
    );

    // 3. 非 Linux gnu 目标显式拒绝 --native-glibc。
    for target in ["x86_64-pc-windows-gnu", "aarch64-apple-darwin"] {
        let (code, out, err) =
            run_package_sh(&["--dry-run", "--target", target, "--native-glibc"], &[]);
        assert_ne!(code, 0, "target={target} must reject --native-glibc: {out}");
        assert!(
            err.contains("--native-glibc") && err.contains(target),
            "target={target} err={err}"
        );
    }
}

#[test]
fn package_script_refuses_when_zigbuild_or_zig_missing() {
    let lab = Lab::empty("package-missing-zig");
    let out_dir = lab.root.join("out");

    for (label, have_zigbuild, have_zig, expect_missing) in [
        ("both", false, false, &["cargo-zigbuild", "zig"][..]),
        ("no-zig", true, false, &["zig"][..]),
        ("no-zigbuild", false, true, &["cargo-zigbuild"][..]),
    ] {
        let bin = lab.root.join(format!("bin-{label}"));
        make_isolated_bin(&bin, &[]);
        if have_zigbuild {
            write_exec_script(&bin.join("cargo-zigbuild"), "exit 0");
        }
        if have_zig {
            write_exec_script(&bin.join("zig"), "echo 0.17.1");
        }
        let (code, out, err) = run_package_sh(
            &[
                "--target",
                "x86_64-unknown-linux-gnu",
                "--out",
                out_dir.to_str().unwrap(),
            ],
            &[("PATH", bin.to_str().unwrap())],
        );
        assert_ne!(code, 0, "{label}: must fail when tools missing; out={out}");
        assert!(
            err.contains("缺 cargo-zigbuild/zig")
                && err.contains("docs/release.md")
                && err.contains("--native-glibc"),
            "{label}: err={err}"
        );
        for missing in expect_missing {
            assert!(err.contains(missing), "{label}: missing {missing}: {err}");
        }
        assert!(
            !out_dir.exists(),
            "{label}: must not create output archive on failure"
        );
    }
}

#[test]
fn package_script_verifies_elf_glibc_bounds_and_writes_release_txt() {
    let lab = Lab::empty("package-glibc-check");
    let ver = env!("CARGO_PKG_VERSION");
    let target = "x86_64-unknown-linux-gnu";
    let pkg_root = format!("aigit-{ver}-{target}");
    let archive_name = format!("{pkg_root}.tar.gz");
    let real_cargo = find_in_path("cargo").expect("cargo in PATH");

    // 1. zigbuild 产物最高 GLIBC_2.28（并混入 GLIBC_2.9 验证数值比较）：通过并写入 RELEASE.txt。
    let bin_ok = lab.root.join("bin-ok");
    let target_ok = lab.root.join("target-ok");
    let log_ok = lab.root.join("cargo-ok.log");
    let out_ok = lab.root.join("out-ok");
    make_isolated_bin(&bin_ok, &["cargo", "objdump", "readelf"]);
    install_fake_cargo(&bin_ok, &real_cargo, &log_ok, &target_ok);
    write_exec_script(&bin_ok.join("cargo-zigbuild"), "exit 0");
    write_exec_script(&bin_ok.join("zig"), "echo 0.17.1");
    write_exec_script(
        &bin_ok.join("objdump"),
        "printf '00000000 DF *UND* 0 GLIBC_2.2.5 foo\\n00000000 DF *UND* 0 GLIBC_2.9 bar\\n00000000 DF *UND* 0 GLIBC_2.28 baz\\n'",
    );
    let (code, out, err) = run_package_sh(
        &["--target", target, "--out", out_ok.to_str().unwrap()],
        &[
            ("PATH", bin_ok.to_str().unwrap()),
            ("CARGO_TARGET_DIR", target_ok.to_str().unwrap()),
        ],
    );
    assert_eq!(code, 0, "ok zigbuild failed:\nout={out}\nerr={err}");
    let cargo_args = fs::read_to_string(&log_ok).unwrap();
    assert!(
        cargo_args.contains("zigbuild")
            && cargo_args.contains("--target x86_64-unknown-linux-gnu.2.28")
            && cargo_args.contains("-p aigit-host-agy")
            && cargo_args.contains("-p aigit-host-codex")
            && cargo_args.contains("-p aigit-host-dsh"),
        "cargo_args={cargo_args}"
    );
    // Rust 程序都要核对。Go 程序是静态编译的，按清单认，不核对。
    let checked: Vec<&str> = out
        .lines()
        .filter_map(|line| line.trim().strip_suffix(": GLIBC_2.28"))
        .collect();
    let go = go_programs();
    assert!(!go.is_empty());
    let (_, plan, _) = run_package_sh(
        &["--dry-run", "--target", target],
        &[("PATH", bin_ok.to_str().unwrap())],
    );
    for name in included_line(&plan).split_whitespace() {
        assert_eq!(checked.contains(&name), !go.contains(name), "{name}：{out}");
    }
    for name in [
        "aigit",
        "aigit-agent-agy",
        "aigit-agent-codex",
        "aigit-agent-dsh",
    ] {
        assert!(checked.contains(&name), "{name}：{out}");
    }
    let release_txt = assert_default_linux_archive(&out_ok, &archive_name, &pkg_root);
    assert!(
        release_txt.contains("Linux 需要 glibc 2.28 以上"),
        "RELEASE.txt:\n{release_txt}"
    );

    // 2. 有程序超过 GLIBC_2.28（例如 aigit 含 GLIBC_2.34）：核对必须失败且不写出压缩包。
    let out_bad = lab.root.join("out-bad");
    write_exec_script(
        &bin_ok.join("objdump"),
        r#"case "$2" in
    */aigit) printf '00000000 DF *UND* 0 GLIBC_2.34 fstat\n' ;;
    *) printf '00000000 DF *UND* 0 GLIBC_2.28 baz\n' ;;
esac"#,
    );
    let (code, out, err) = run_package_sh(
        &["--target", target, "--out", out_bad.to_str().unwrap()],
        &[
            ("PATH", bin_ok.to_str().unwrap()),
            ("CARGO_TARGET_DIR", target_ok.to_str().unwrap()),
        ],
    );
    assert_ne!(code, 0, "glibc > 2.28 must fail; out={out}");
    assert!(
        err.contains("aigit") && err.contains("GLIBC_2.34") && err.contains("2.28"),
        "err={err}"
    );
    assert!(
        !out_bad.join(&archive_name).exists(),
        "failed glibc check must not emit archive"
    );

    // 3. 无 objdump 时自动退回 readelf 核对，超限同样拦截。
    let bin_re = lab.root.join("bin-readelf");
    let out_re = lab.root.join("out-readelf");
    make_isolated_bin(&bin_re, &["cargo", "objdump", "readelf"]);
    install_fake_cargo(&bin_re, &real_cargo, &log_ok, &target_ok);
    write_exec_script(&bin_re.join("cargo-zigbuild"), "exit 0");
    write_exec_script(&bin_re.join("zig"), "echo 0.17.1");
    write_exec_script(
        &bin_re.join("readelf"),
        "printf '  0x0010: Name: GLIBC_2.35\\n'",
    );
    let (code, out, err) = run_package_sh(
        &["--target", target, "--out", out_re.to_str().unwrap()],
        &[
            ("PATH", bin_re.to_str().unwrap()),
            ("CARGO_TARGET_DIR", target_ok.to_str().unwrap()),
        ],
    );
    assert_ne!(code, 0, "readelf fallback must reject > 2.28; out={out}");
    assert!(
        err.contains("GLIBC_2.35") && err.contains("2.28"),
        "err={err}"
    );
}

#[test]
fn package_script_native_glibc_uses_cargo_build_and_records_min_glibc() {
    let lab = Lab::empty("package-native-glibc");
    let ver = env!("CARGO_PKG_VERSION");
    let target = "x86_64-unknown-linux-gnu";
    let pkg_root = format!("aigit-{ver}-{target}");
    let archive_name = format!("{pkg_root}.tar.gz");
    let real_cargo = find_in_path("cargo").expect("cargo in PATH");

    // --native-glibc：不要求 cargo-zigbuild / zig，改用 cargo build 并在 RELEASE.txt 写明实际最高 glibc。
    let bin_nat = lab.root.join("bin-native");
    let target_nat = lab.root.join("target-native");
    let log_nat = lab.root.join("cargo-native.log");
    let out_nat = lab.root.join("out-native");
    make_isolated_bin(&bin_nat, &["cargo", "objdump", "readelf"]);
    install_fake_cargo(&bin_nat, &real_cargo, &log_nat, &target_nat);
    write_exec_script(
        &bin_nat.join("objdump"),
        "printf '00000000 DF *UND* 0 GLIBC_2.17 a\\n00000000 DF *UND* 0 GLIBC_2.39 b\\n'",
    );
    let (code, out, err) = run_package_sh(
        &[
            "--target",
            target,
            "--native-glibc",
            "--out",
            out_nat.to_str().unwrap(),
        ],
        &[
            ("PATH", bin_nat.to_str().unwrap()),
            ("CARGO_TARGET_DIR", target_nat.to_str().unwrap()),
        ],
    );
    assert_eq!(code, 0, "native-glibc failed:\nout={out}\nerr={err}");
    let cargo_args = fs::read_to_string(&log_nat).unwrap();
    assert!(
        cargo_args.starts_with("build ")
            && cargo_args.contains("--target x86_64-unknown-linux-gnu")
            && !cargo_args.contains(".2.28"),
        "cargo_args={cargo_args}"
    );
    let release_txt = read_archive_release_txt(&out_nat.join(&archive_name), &pkg_root);
    assert!(
        release_txt.contains("Linux 需要 glibc 2.39 以上")
            && release_txt.contains("--native-glibc"),
        "native RELEASE.txt:\n{release_txt}"
    );
}

/// 只有 Go 程序的插件包不碰 cargo 的编译，也不要 zig、交叉链接器和 glibc 核对。
#[test]
fn go_plugins_are_built_for_every_target_without_the_rust_toolchain() {
    let lab = Lab::empty("package-go");
    let (bin, target) = (lab.root.join("bin"), lab.root.join("target"));
    make_isolated_bin(&bin, &["cargo", "objdump", "readelf"]);
    let cargo = find_in_path("cargo").expect("cargo in PATH");
    let cargo_log = lab.root.join("cargo.log");
    install_fake_cargo(&bin, &cargo, &cargo_log, &target);
    let package = |triple: &str| {
        let out = lab.root.join(triple);
        run_package_sh(
            &[
                "--plugin",
                "logs",
                "--target",
                triple,
                "--out",
                out.to_str().unwrap(),
            ],
            &[
                ("PATH", bin.to_str().unwrap()),
                ("CARGO_TARGET_DIR", target.to_str().unwrap()),
            ],
        )
    };
    for (triple, platform) in [
        ("x86_64-unknown-linux-gnu", "linux amd64"),
        ("aarch64-unknown-linux-gnu", "linux arm64"),
        ("x86_64-pc-windows-gnu", "windows amd64"),
        ("aarch64-apple-darwin", "darwin arm64"),
    ] {
        let (code, out, err) = package(triple);
        assert_eq!(code, 0, "{triple}: out={out} err={err}");
        let log = fs::read_to_string(bin.join("go.log")).unwrap();
        let last = log.lines().last().unwrap();
        assert!(last.starts_with(&format!("0 {platform} build ")), "{last}");
        assert!(
            last.contains(".Version=") && last.contains(".Commit="),
            "{last}"
        );
        assert!(last.ends_with("./aigit-plus/aigit-logs"), "{last}");
    }
    assert!(!cargo_log.exists(), "不该叫 cargo 编译");

    fs::remove_file(bin.join("go")).unwrap();
    let (code, _, err) = package("x86_64-unknown-linux-gnu");
    assert_ne!(code, 0);
    assert!(err.contains("未找到 go"), "{err}");
}

/// 只有 TypeScript 程序的插件包不碰 cargo 编译，五个目标都走 deno compile。
#[test]
fn ts_plugins_are_built_for_every_target_without_the_rust_toolchain() {
    let lab = Lab::empty("package-ts");
    let (bin, target) = (lab.root.join("bin"), lab.root.join("target"));
    make_isolated_bin(&bin, &["cargo", "objdump", "readelf"]);
    let cargo = find_in_path("cargo").expect("cargo in PATH");
    let cargo_log = lab.root.join("cargo.log");
    install_fake_cargo(&bin, &cargo, &cargo_log, &target);
    write_exec_script(
        &bin.join("objdump"),
        "printf '00000000 DF *UND* 0 GLIBC_2.27 foo\\n'",
    );
    let package = |triple: &str| {
        let out = lab.root.join(triple);
        run_package_sh(
            &[
                "--plugin",
                "web",
                "--target",
                triple,
                "--out",
                out.to_str().unwrap(),
            ],
            &[
                ("PATH", bin.to_str().unwrap()),
                ("CARGO_TARGET_DIR", target.to_str().unwrap()),
            ],
        )
    };
    for (triple, deno_target) in [
        ("x86_64-unknown-linux-gnu", "x86_64-unknown-linux-gnu"),
        ("aarch64-unknown-linux-gnu", "aarch64-unknown-linux-gnu"),
        ("x86_64-pc-windows-gnu", "x86_64-pc-windows-msvc"),
        ("aarch64-apple-darwin", "aarch64-apple-darwin"),
        ("x86_64-apple-darwin", "x86_64-apple-darwin"),
    ] {
        let (code, out, err) = package(triple);
        assert_eq!(code, 0, "{triple}: out={out} err={err}");
        let log = fs::read_to_string(bin.join("deno.log")).unwrap();
        let last = log.lines().last().unwrap();
        assert!(
            last.contains("compile ") && last.contains(&format!("--target {deno_target}")),
            "{last}"
        );
    }
    assert!(!cargo_log.exists(), "不该叫 cargo 编译");

    fs::remove_file(bin.join("deno")).unwrap();
    let (code, _, err) = package("aarch64-apple-darwin");
    assert_ne!(code, 0);
    assert!(err.contains("未找到 deno"), "{err}");
}
