//! `release/install.sh` 在临时 HOME 中的安装、升级、退回、旧程序随旧版换下与校验测试。
use crate::common::Lab;
use crate::{
    installed_bin_version_out, installed_version_out, make_fake_archive,
    make_fake_archive_with_bins, repo_root, run_install, run_install_with_env,
};
use std::fs;
use std::path::{Path, PathBuf};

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
    let profile = home.join(".profile");

    // 1. --dry-run 不落盘、不改启动文件（明示 .bashrc 与 .profile）
    let (code, out, err) = run_install(&home, &["--dry-run", "--from", v1.to_str().unwrap()]);
    assert_eq!(code, 0, "out={out} err={err}");
    assert!(
        out.contains("[dry-run]") && out.contains(".bashrc") && out.contains(".profile"),
        "{out}"
    );
    assert!(!root.exists() && !bashrc.exists() && !profile.exists());

    // 2. 装 v1，校验 symlink、hosts 与 PATH 同时写入 .bashrc 和 .profile
    let (code, out, err) = run_install(&home, &["--from", v1.to_str().unwrap()]);
    assert_eq!(code, 0, "out={out} err={err}");
    assert!(
        out.contains(".bashrc")
            && out.contains(".profile")
            && out.contains(".local/aigit/current/bin"),
        "must announce both rc and .profile with added PATH line: {out}"
    );
    assert_eq!(
        fs::read_link(root.join("current")).unwrap(),
        PathBuf::from("0.1.0")
    );
    assert_eq!(installed_version_out(&home), "aigit 0.1.0 (deadbeef)");
    assert!(root.join("current/hosts/claude/README.md").is_file());
    let rc_after_v1 = fs::read_to_string(&bashrc).unwrap();
    let prof_after_v1 = fs::read_to_string(&profile).unwrap();
    assert_eq!(rc_after_v1.matches(".local/aigit/current/bin").count(), 1);
    assert_eq!(prof_after_v1.matches(".local/aigit/current/bin").count(), 1);

    // 3. 重跑同一版本：不覆盖目录内容、两处 PATH 都不重复加
    let marker = root.join("0.1.0/.keep-marker");
    fs::write(&marker, "untouched").unwrap();
    let (code, out, err) = run_install(&home, &["--from", v1.to_str().unwrap()]);
    assert_eq!(code, 0, "out={out} err={err}");
    assert!(out.contains("无需改动"), "out={out}");
    assert!(marker.is_file(), "rerun same version must not overwrite");
    assert_eq!(fs::read_to_string(&bashrc).unwrap(), rc_after_v1);
    assert_eq!(fs::read_to_string(&profile).unwrap(), prof_after_v1);

    // 4. 装 v2：current 切到 0.2.0，v1 保留，两处 PATH 都不重复加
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
    assert_eq!(
        fs::read_to_string(&profile)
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
fn install_script_dry_runs_preserve_existing_install_history_and_skills() {
    let lab = Lab::empty("install-dry-run-existing");
    let pkgs = lab.root.join("pkgs");
    fs::create_dir_all(&pkgs).unwrap();
    let (v1, _) = make_fake_archive(&pkgs, "0.1.0");
    let (v2, _) = make_fake_archive(&pkgs, "0.2.0");

    let home = lab.root.join("home");
    fs::create_dir_all(&home).unwrap();
    let root = home.join(".local/aigit");
    for archive in [&v1, &v2] {
        let (code, out, err) = run_install(
            &home,
            &[
                "--no-modify-path",
                "--no-install-skill",
                "--from",
                archive.to_str().unwrap(),
            ],
        );
        assert_eq!(code, 0, "out={out} err={err}");
    }
    assert_eq!(
        fs::read_link(root.join("current")).unwrap(),
        PathBuf::from("0.2.0")
    );

    // Give both installed versions skills so dry-run has work it could plan.
    for version in ["0.1.0", "0.2.0"] {
        let skills = root.join(version).join("skills");
        fs::create_dir_all(skills.join("aigit")).unwrap();
        fs::write(
            skills.join("aigit/SKILL.md"),
            format!("version {version}\n"),
        )
        .unwrap();
        fs::create_dir_all(skills.join("aigit-extra")).unwrap();
        fs::write(
            skills.join("aigit-extra/SKILL.md"),
            format!("extra {version}\n"),
        )
        .unwrap();
    }
    let user_skill = home.join(".agents/skills/aigit");
    fs::create_dir_all(&user_skill).unwrap();
    fs::write(user_skill.join("SKILL.md"), "user-edited\n").unwrap();
    let history_before = fs::read(root.join(".history")).unwrap();
    let user_skill_before = fs::read(user_skill.join("SKILL.md")).unwrap();

    for args in [
        vec!["--version", "0.1.0", "--dry-run"],
        vec!["--version", "0.2.0", "--dry-run"],
        vec!["--rollback", "--dry-run"],
        vec!["--from", v1.to_str().unwrap(), "--dry-run"],
    ] {
        let (code, out, err) = run_install(&home, &args);
        assert_eq!(code, 0, "args={args:?} out={out} err={err}");
        assert!(out.contains("[dry-run]"), "args={args:?} out={out}");
        assert_eq!(
            fs::read_link(root.join("current")).unwrap(),
            PathBuf::from("0.2.0"),
            "args={args:?} changed current"
        );
        assert_eq!(fs::read(root.join(".history")).unwrap(), history_before);
        assert_eq!(
            fs::read(user_skill.join("SKILL.md")).unwrap(),
            user_skill_before
        );
        assert!(
            !home.join(".agents/skills/aigit-extra").exists(),
            "args={args:?} installed a skill during dry-run"
        );
        assert!(!home.join(".bashrc").exists());
        assert!(!home.join(".profile").exists());
    }
}

#[test]
fn install_script_upgrade_drops_removed_readfs_and_reports_it() {
    let lab = Lab::empty("install-upgrade-readfs");
    let pkgs = lab.root.join("pkgs");
    fs::create_dir_all(&pkgs).unwrap();
    let (v1_with_readfs, _) = make_fake_archive_with_bins(&pkgs, "0.1.0", &["aigit-readfs"]);
    let (v2_no_readfs, _) = make_fake_archive(&pkgs, "0.2.0");
    let (v3_no_readfs, _) = make_fake_archive(&pkgs, "0.3.0");

    let home = lab.root.join("home");
    fs::create_dir_all(&home).unwrap();
    let root = home.join(".local/aigit");

    let (code, out, err) = run_install(
        &home,
        &[
            "--no-modify-path",
            "--from",
            v1_with_readfs.to_str().unwrap(),
        ],
    );
    assert_eq!(code, 0, "out={out} err={err}");
    assert_eq!(
        installed_bin_version_out(&home, "aigit-readfs"),
        "aigit-readfs 0.1.0 (deadbeef)"
    );

    let (code, out, err) = run_install(
        &home,
        &["--no-modify-path", "--from", v2_no_readfs.to_str().unwrap()],
    );
    assert_eq!(code, 0, "out={out} err={err}");
    assert!(!root.join("current/bin/aigit-readfs").exists());
    assert!(!root.join("0.2.0/bin/aigit-readfs").exists());
    assert!(root.join("0.1.0/bin/aigit-readfs").is_file());
    assert!(
        out.contains("版本 0.2.0 不包含上一版 0.1.0") && out.contains("aigit-readfs"),
        "upgrade output must report removed aigit-readfs: {out}"
    );

    // 退回旧版仍可拿回旧版 aigit-readfs；再切回新版时再次移除并说明
    let (code, out, err) = run_install(&home, &["--rollback"]);
    assert_eq!(code, 0, "out={out} err={err}");
    assert_eq!(
        installed_bin_version_out(&home, "aigit-readfs"),
        "aigit-readfs 0.1.0 (deadbeef)"
    );
    let (code, out, err) = run_install(&home, &["--no-modify-path", "--version", "0.2.0"]);
    assert_eq!(code, 0, "out={out} err={err}");
    assert!(!root.join("current/bin/aigit-readfs").exists());
    assert!(
        out.contains("aigit-readfs"),
        "switching to 0.2.0 must report removed aigit-readfs: {out}"
    );

    // 程序集合未减少的升级不输出多余提示
    let (code, out, err) = run_install(
        &home,
        &["--no-modify-path", "--from", v3_no_readfs.to_str().unwrap()],
    );
    assert_eq!(code, 0, "out={out} err={err}");
    assert!(!out.contains("不包含"), "unexpected notice: {out}");
}

#[test]
fn install_script_keep_one_and_force_reinstall_report_removed_readfs() {
    let lab = Lab::empty("install-upgrade-readfs-edge");
    let pkgs = lab.root.join("pkgs");
    let pkgs_force = lab.root.join("pkgs-force");
    fs::create_dir_all(&pkgs).unwrap();
    fs::create_dir_all(&pkgs_force).unwrap();
    let (v1_with_readfs, _) = make_fake_archive_with_bins(&pkgs, "0.1.0", &["aigit-readfs"]);
    let (v2_no_readfs, _) = make_fake_archive(&pkgs, "0.2.0");
    let (v1_no_readfs, _) = make_fake_archive(&pkgs_force, "0.1.0");

    // 1. --keep 1 清理旧版时仍先比对并汇报
    let home_keep1 = lab.root.join("home-keep1");
    fs::create_dir_all(&home_keep1).unwrap();
    let (code, out, err) = run_install(
        &home_keep1,
        &[
            "--no-modify-path",
            "--from",
            v1_with_readfs.to_str().unwrap(),
        ],
    );
    assert_eq!(code, 0, "out={out} err={err}");
    let (code, out, err) = run_install(
        &home_keep1,
        &[
            "--no-modify-path",
            "--keep",
            "1",
            "--from",
            v2_no_readfs.to_str().unwrap(),
        ],
    );
    assert_eq!(code, 0, "out={out} err={err}");
    assert!(!home_keep1.join(".local/aigit/0.1.0").exists());
    assert!(
        !home_keep1
            .join(".local/aigit/current/bin/aigit-readfs")
            .exists()
    );
    assert!(
        out.contains("aigit-readfs"),
        "--keep 1 upgrade must still report removed aigit-readfs: {out}"
    );

    // 2. 同版本 --force 重装为不含 aigit-readfs 的包：旧程序随旧目录整份换下，不残留在 current/bin
    let home_force = lab.root.join("home-force");
    fs::create_dir_all(&home_force).unwrap();
    let (code, out, err) = run_install(
        &home_force,
        &[
            "--no-modify-path",
            "--from",
            v1_with_readfs.to_str().unwrap(),
        ],
    );
    assert_eq!(code, 0, "out={out} err={err}");
    assert!(
        home_force
            .join(".local/aigit/current/bin/aigit-readfs")
            .is_file()
    );
    let (code, out, err) = run_install(
        &home_force,
        &[
            "--no-modify-path",
            "--force",
            "--from",
            v1_no_readfs.to_str().unwrap(),
        ],
    );
    assert_eq!(code, 0, "out={out} err={err}");
    assert!(
        !home_force
            .join(".local/aigit/current/bin/aigit-readfs")
            .exists()
    );
    assert!(
        out.contains("重装后的版本 0.1.0") && out.contains("aigit-readfs"),
        "--force reinstall must report removed aigit-readfs: {out}"
    );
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
        !home.join(".bashrc").exists() && !home.join(".profile").exists(),
        "--no-modify-path touched rc or .profile"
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
    let (code, _, err) = run_install(&home, &["--no-modify-path", "--from", v5.to_str().unwrap()]);
    assert_ne!(code, 0);
    assert!(err.contains("核对 sha256"), "err={err}");
    assert!(!root.join("0.5.0").exists());
    assert_eq!(
        fs::read_link(root.join("current")).unwrap(),
        PathBuf::from("0.4.0")
    );

    // 缺少 .sha256 拒装并报明步骤
    fs::remove_file(&v5_sha).unwrap();
    let (code, _, err) = run_install(&home, &["--no-modify-path", "--from", v5.to_str().unwrap()]);
    assert_ne!(code, 0);
    assert!(err.contains("获取 sha256"), "err={err}");
}

fn assert_missing_local(err: &str, dir: &Path) {
    assert!(
        err.contains(dir.to_str().unwrap()) && err.contains("release/package.sh"),
        "err={err}"
    );
    assert!(
        !err.contains("http://") && !err.contains("https://"),
        "{err}"
    );
}

#[test]
fn install_script_local_releases_semver_and_missing_errors() {
    let lab = Lab::empty("install-local-rel");
    let home = lab.root.join("home");
    let rel = home.join("aigit-releases");
    fs::create_dir_all(&home).unwrap();

    // 1. ~/aigit-releases 不存在、仅有别的平台包、或指定版本缺失：报错说清且无默认网址
    let (code, _, err) = run_install(&home, &[]);
    assert_ne!(code, 0);
    assert_missing_local(&err, &rel);

    fs::create_dir_all(rel.join("9.9.9")).unwrap();
    fs::write(
        rel.join("9.9.9/aigit-9.9.9-x86_64-pc-windows-gnu.zip"),
        b"z",
    )
    .unwrap();
    let (code, _, err) = run_install(&home, &[]);
    assert_ne!(code, 0);
    assert_missing_local(&err, &rel);
    let (code, _, err) = run_install(&home, &["--version", "0.9.9"]);
    assert_ne!(code, 0);
    assert!(err.contains("0.9.9"), "err={err}");
    assert_missing_local(&err, &rel);

    // 2. 多版本按 SemVer 挑 0.10.0（不按目录时间、不按字典序、高于 rc、忽略非版本目录）
    for ver in ["0.10.0-rc.2", "0.10.0", "0.2.0", "0.1.0"] {
        let vdir = rel.join(ver);
        fs::create_dir_all(&vdir).unwrap();
        make_fake_archive(&vdir, ver);
    }
    fs::create_dir_all(rel.join("notes")).unwrap();

    let (code, out, err) = run_install(&home, &[]);
    assert_eq!(code, 0, "out={out} err={err}");
    assert_eq!(installed_version_out(&home), "aigit 0.10.0 (deadbeef)");
    assert_eq!(
        fs::read_to_string(home.join(".profile"))
            .unwrap()
            .matches(".local/aigit/current/bin")
            .count(),
        1
    );

    // --version 挑指定版本（从 ~/aigit-releases/0.2.0 装）
    let (code, out, err) = run_install(&home, &["--version", "0.2.0"]);
    assert_eq!(code, 0, "out={out} err={err}");
    assert_eq!(installed_version_out(&home), "aigit 0.2.0 (deadbeef)");

    // 3. AIGIT_RELEASE_DIR 覆盖目录，且预发行版按数字比（rc.10 > rc.2）
    let alt_rel = lab.root.join("alt-releases");
    for ver in ["0.3.0-rc.10", "0.3.0-rc.2"] {
        let vdir = alt_rel.join(ver);
        fs::create_dir_all(&vdir).unwrap();
        make_fake_archive(&vdir, ver);
    }
    let (code, out, err) = run_install_with_env(
        &home,
        &["--no-modify-path"],
        &[("AIGIT_RELEASE_DIR", alt_rel.to_str().unwrap())],
    );
    assert_eq!(code, 0, "out={out} err={err}");
    assert_eq!(installed_version_out(&home), "aigit 0.3.0-rc.10 (deadbeef)");
}

/// 装着自用版时重跑安装，不会被发行目录里旧的稳定版换下去。
#[test]
fn install_script_rerun_never_downgrades() {
    let lab = Lab::empty("install-no-downgrade");
    let home = lab.root.join("home");
    let pkgs = lab.root.join("pkgs");
    fs::create_dir_all(&pkgs).unwrap();
    let release = |version: &str| {
        let dir = home.join("aigit-releases").join(version);
        fs::create_dir_all(&dir).unwrap();
        make_fake_archive(&dir, version);
    };
    let rerun = |args: &[&str]| {
        let (code, out, err) = run_install(&home, args);
        assert_eq!(code, 0, "out={out} err={err}");
        let current = fs::read_link(home.join(".local/aigit/current")).unwrap();
        (current.to_string_lossy().into_owned(), out)
    };
    release("0.4.0");
    let dev = "0.4.1-dev.9+0a1b2c3d";
    let (archive, _) = make_fake_archive(&pkgs, dev);
    rerun(&["--from", archive.to_str().unwrap()]);

    let (current, out) = rerun(&["--dry-run"]);
    assert!(current == dev && !out.contains("将原子切换"), "{out}");
    assert_eq!(rerun(&[]).0, dev);
    // 指明要旧版就照办；发行目录里有更新的就换过去。
    assert_eq!(rerun(&["--version", "0.4.0"]).0, "0.4.0");
    assert_eq!(rerun(&["--version", dev]).0, dev);
    release("0.4.1-dev.10+4e5f6a7b");
    assert_eq!(rerun(&[]).0, "0.4.1-dev.10+4e5f6a7b");
    release("0.4.1");
    assert_eq!(rerun(&[]).0, "0.4.1");
}

#[test]
fn install_script_explicit_url_profile_and_no_hardcoded_urls() {
    let lab = Lab::empty("install-url-profile");
    let home = lab.root.join("home");
    fs::create_dir_all(&home).unwrap();

    // 1. 显式 --base-url / AIGIT_RELEASE_URL 走网络（file:// 模拟），无 --version 时报错
    let (code, _, err) = run_install(&home, &["--base-url", "file:///nonexistent"]);
    assert_ne!(code, 0);
    assert!(err.contains("--version"), "err={err}");
    let mirror = lab.root.join("mirror");
    let m_v4 = mirror.join("v0.4.0");
    fs::create_dir_all(&m_v4).unwrap();
    make_fake_archive(&m_v4, "0.4.0");
    let mirror_url = format!("file://{}", mirror.display());
    let (code, out, err) = run_install_with_env(
        &home,
        &["--no-modify-path", "--version", "0.4.0"],
        &[("AIGIT_RELEASE_URL", &mirror_url)],
    );
    assert_eq!(code, 0, "out={out} err={err}");
    assert_eq!(installed_version_out(&home), "aigit 0.4.0 (deadbeef)");

    // 2. fish 与 sh 下 ~/.profile 均写入 POSIX 语法且不重复
    for (shell, label) in [("/usr/bin/fish", "fish-home"), ("/bin/sh", "sh-home")] {
        let shome = lab.root.join(label);
        let srel = shome.join("aigit-releases/0.1.0");
        fs::create_dir_all(&srel).unwrap();
        make_fake_archive(&srel, "0.1.0");
        for _ in 0..2 {
            let (code, out, err) = run_install_with_env(&shome, &[], &[("SHELL", shell)]);
            assert_eq!(code, 0, "shell={shell} out={out} err={err}");
        }
        let prof = fs::read_to_string(shome.join(".profile")).unwrap();
        assert_eq!(prof.matches("export PATH=").count(), 1, "{shell}: {prof}");
        assert!(!prof.contains("fish_add_path"), "{prof}");
        if shell.ends_with("fish") {
            let cfg = fs::read_to_string(shome.join(".config/fish/conf.d/aigit.fish")).unwrap();
            assert_eq!(cfg.matches("fish_add_path").count(), 1, "{cfg}");
        }
    }

    // 3. 安装脚本不含内置具体网址（默认从本机目录找包，在线地址由参数/环境变量传入）
    for rel_path in ["release/install.sh", "release/install.ps1"] {
        let body = fs::read_to_string(repo_root().join(rel_path)).unwrap();
        for line in body.lines() {
            if line.contains("http://*") || line.contains("(https?|file)://") {
                continue;
            }
            assert!(
                !line.contains("http://") && !line.contains("https://"),
                "{rel_path} must not contain concrete URL: {line}"
            );
        }
    }
}
