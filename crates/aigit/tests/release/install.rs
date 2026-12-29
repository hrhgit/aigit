//! `release/install.sh` 薄引导脚本在临时 HOME 中的安装、升级、退回、旧格式拒绝与校验测试。
use crate::common::Lab;
use crate::{
    installed_bin_version_out, installed_unit_version, make_fake_archive, repo_root, run_install,
    run_install_with_env, write_exec_script,
};
use std::fs;
use std::path::Path;
use std::process::Command;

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

    // 2. 装 v1，校验统一入口 ~/.local/aigit/bin、hosts、技能与 PATH 同时写入 .bashrc 和 .profile
    let (code, out, err) = run_install(&home, &["--from", v1.to_str().unwrap()]);
    assert_eq!(code, 0, "out={out} err={err}");
    assert!(
        out.contains(".bashrc") && out.contains(".profile") && out.contains(".local/aigit/bin"),
        "must announce both rc and .profile with unified bin PATH line: {out}"
    );
    assert_eq!(
        installed_unit_version(&home, "core").as_deref(),
        Some("0.1.0")
    );
    assert_eq!(
        installed_bin_version_out(&home, "aigit-agent"),
        "aigit-agent 0.1.0 (deadbeef)"
    );
    assert!(
        root.join("plugins/agent/0.1.0/hosts/claude/README.md")
            .is_file()
    );
    assert!(home.join(".agents/skills/aigit/SKILL.md").is_file());
    let rc_after_v1 = fs::read_to_string(&bashrc).unwrap();
    let prof_after_v1 = fs::read_to_string(&profile).unwrap();
    assert_eq!(rc_after_v1.matches(".local/aigit/bin").count(), 1);
    assert_eq!(prof_after_v1.matches(".local/aigit/bin").count(), 1);

    // 3. 重跑同一版本：不覆盖目录内容、两处 PATH 都不重复加
    let marker = root.join("core/0.1.0/.keep-marker");
    fs::write(&marker, "untouched").unwrap();
    let (code, out, err) = run_install(&home, &["--from", v1.to_str().unwrap()]);
    assert_eq!(code, 0, "out={out} err={err}");
    assert!(out.contains("已是最新"), "out={out}");
    assert!(marker.is_file(), "rerun same version must not overwrite");
    assert_eq!(fs::read_to_string(&bashrc).unwrap(), rc_after_v1);
    assert_eq!(fs::read_to_string(&profile).unwrap(), prof_after_v1);

    // 4. 装 v2：core 与 agent 切到 0.2.0，v1 保留，两处 PATH 都不重复加
    let (code, out, err) = run_install(&home, &["--from", v2.to_str().unwrap()]);
    assert_eq!(code, 0, "out={out} err={err}");
    assert_eq!(
        installed_unit_version(&home, "core").as_deref(),
        Some("0.2.0")
    );
    assert_eq!(
        installed_bin_version_out(&home, "aigit-agent"),
        "aigit-agent 0.2.0 (deadbeef)"
    );
    assert!(root.join("core/0.1.0/bin/aigit").is_file());
    assert_eq!(
        fs::read_to_string(&bashrc)
            .unwrap()
            .matches(".local/aigit/bin")
            .count(),
        1
    );
    assert_eq!(
        fs::read_to_string(&profile)
            .unwrap()
            .matches(".local/aigit/bin")
            .count(),
        1
    );

    // 5. --rollback 委托 `aigit plugins rollback` 整批退回 v1；再装 v2 切回 0.2.0
    let (code, out, err) = run_install(&home, &["--rollback"]);
    assert_eq!(code, 0, "out={out} err={err}");
    assert_eq!(
        installed_unit_version(&home, "core").as_deref(),
        Some("0.1.0")
    );
    assert_eq!(
        installed_bin_version_out(&home, "aigit-agent"),
        "aigit-agent 0.1.0 (deadbeef)"
    );
    assert!(root.join("core/0.2.0/bin/aigit").is_file());

    let (code, out, err) = run_install(&home, &["--from", v2.to_str().unwrap()]);
    assert_eq!(code, 0, "out={out} err={err}");
    assert_eq!(
        installed_unit_version(&home, "core").as_deref(),
        Some("0.2.0")
    );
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
        installed_unit_version(&home, "core").as_deref(),
        Some("0.2.0")
    );

    let user_skill = home.join(".agents/skills/aigit");
    fs::create_dir_all(&user_skill).unwrap();
    fs::write(user_skill.join("SKILL.md"), "user-edited\n").unwrap();
    let current_before = fs::read(root.join("core/current.json")).unwrap();
    let user_skill_before = fs::read(user_skill.join("SKILL.md")).unwrap();

    for args in [
        vec!["--rollback", "--dry-run"],
        vec!["--from", v1.to_str().unwrap(), "--dry-run"],
    ] {
        let (code, out, err) = run_install(&home, &args);
        assert_eq!(code, 0, "args={args:?} out={out} err={err}");
        assert!(out.contains("[dry-run]"), "args={args:?} out={out}");
        assert_eq!(
            fs::read(root.join("core/current.json")).unwrap(),
            current_before,
            "args={args:?} changed current.json"
        );
        assert_eq!(
            fs::read(user_skill.join("SKILL.md")).unwrap(),
            user_skill_before
        );
        assert!(!home.join(".bashrc").exists());
        assert!(!home.join(".profile").exists());
    }
}

#[test]
fn install_script_url_sha256_legacy_rejection_and_no_modify_path() {
    let lab = Lab::empty("install-edge");
    let pkgs = lab.root.join("pkgs");
    fs::create_dir_all(&pkgs).unwrap();
    let (v1, _) = make_fake_archive(&pkgs, "0.1.0");
    let (v2, _) = make_fake_archive(&pkgs, "0.2.0");
    let (v3, v3_sha) = make_fake_archive(&pkgs, "0.3.0");

    let home = lab.root.join("home");
    fs::create_dir_all(&home).unwrap();
    let root = home.join(".local/aigit");

    // v1 本地路径，v2 走 file:// URL，均传 --no-modify-path
    for src in [
        v1.to_str().unwrap().to_string(),
        format!("file://{}", v2.display()),
    ] {
        let (code, out, err) = run_install(&home, &["--no-modify-path", "--from", &src]);
        assert_eq!(code, 0, "src={src} out={out} err={err}");
    }
    assert!(
        !home.join(".bashrc").exists() && !home.join(".profile").exists(),
        "--no-modify-path touched rc or .profile"
    );
    assert_eq!(
        installed_unit_version(&home, "core").as_deref(),
        Some("0.2.0")
    );

    // sha256 不对拒装，且不破坏现有安装
    fs::write(
        &v3_sha,
        format!(
            "{}  {}\n",
            "0".repeat(64),
            v3.file_name().unwrap().to_str().unwrap()
        ),
    )
    .unwrap();
    let (code, _, err) = run_install(&home, &["--no-modify-path", "--from", v3.to_str().unwrap()]);
    assert_ne!(code, 0);
    assert!(err.contains("核对 sha256"), "err={err}");
    assert!(!root.join("core/0.3.0").exists());
    assert_eq!(
        installed_unit_version(&home, "core").as_deref(),
        Some("0.2.0")
    );

    // 缺少 .sha256 拒装并报明步骤
    fs::remove_file(&v3_sha).unwrap();
    let (code, _, err) = run_install(&home, &["--no-modify-path", "--from", v3.to_str().unwrap()]);
    assert_ne!(code, 0);
    assert!(err.contains("获取 sha256"), "err={err}");

    // 缺少 release.json 的旧格式包：明确拒绝，保留现有安装
    let legacy_stage = pkgs.join("legacy-stage");
    let legacy_root = legacy_stage.join("aigit-0.9.0-legacy");
    write_exec_script(&legacy_root.join("bin/aigit"), "echo legacy");
    let legacy_tar = pkgs.join("aigit-0.9.0-legacy.tar.gz");
    let tar = Command::new("tar")
        .args(["-C", legacy_stage.to_str().unwrap(), "-czf"])
        .arg(&legacy_tar)
        .arg("aigit-0.9.0-legacy")
        .output()
        .unwrap();
    assert!(tar.status.success());
    let sha_out = Command::new("sha256sum").arg(&legacy_tar).output().unwrap();
    fs::write(
        pkgs.join("aigit-0.9.0-legacy.tar.gz.sha256"),
        String::from_utf8(sha_out.stdout).unwrap(),
    )
    .unwrap();
    let (code, _, err) = run_install(
        &home,
        &["--no-modify-path", "--from", legacy_tar.to_str().unwrap()],
    );
    assert_ne!(code, 0);
    assert!(err.contains("release.json"), "err={err}");
    assert_eq!(
        installed_unit_version(&home, "core").as_deref(),
        Some("0.2.0")
    );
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
    assert_eq!(
        installed_unit_version(&home, "core").as_deref(),
        Some("0.10.0")
    );
    assert_eq!(
        fs::read_to_string(home.join(".profile"))
            .unwrap()
            .matches(".local/aigit/bin")
            .count(),
        1
    );

    // --version 挑指定版本（显式切到 0.2.0）
    let (code, out, err) = run_install(&home, &["--version", "0.2.0"]);
    assert_eq!(code, 0, "out={out} err={err}");
    assert_eq!(
        installed_unit_version(&home, "core").as_deref(),
        Some("0.2.0")
    );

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
    assert_eq!(
        installed_unit_version(&home, "core").as_deref(),
        Some("0.3.0-rc.10")
    );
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
        (installed_unit_version(&home, "core").unwrap(), out)
    };
    release("0.4.0");
    let dev = "0.4.1-dev.9+0a1b2c3d";
    let (archive, _) = make_fake_archive(&pkgs, dev);
    rerun(&["--from", archive.to_str().unwrap()]);

    let (current, out) = rerun(&["--dry-run"]);
    assert!(current == dev && out.contains("无需改动"), "{out}");
    assert_eq!(rerun(&[]).0, dev);
    // 指明要旧版就照办；发行目录里有更新的就换过去。
    assert_eq!(rerun(&["--version", "0.4.0"]).0, "0.4.0");
    rerun(&["--from", archive.to_str().unwrap()]);
    assert_eq!(installed_unit_version(&home, "core").as_deref(), Some(dev));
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
    assert_eq!(
        installed_unit_version(&home, "core").as_deref(),
        Some("0.4.0")
    );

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

#[test]
fn installed_but_unaligned_still_sets_path_and_propagates_exit_code() {
    let lab = Lab::empty("install-unaligned");
    let home = lab.root.join("home");
    fs::create_dir_all(&home).unwrap();
    let stage = lab.root.join("stage");
    write_exec_script(&stage.join("core/bin/aigit"), "exit 3");
    fs::write(stage.join("release.json"), "{}").unwrap();
    let archive = lab.root.join("partial.tar.gz");
    assert!(
        Command::new("tar")
            .arg("-czf")
            .arg(&archive)
            .arg("-C")
            .arg(&lab.root)
            .arg("stage")
            .status()
            .unwrap()
            .success()
    );
    let digest = Command::new("sha256sum").arg(&archive).output().unwrap();
    fs::write(lab.root.join("partial.tar.gz.sha256"), digest.stdout).unwrap();
    let (code, stdout, stderr) = run_install(&home, &["--from", archive.to_str().unwrap()]);
    assert_eq!(code, 3, "{stdout}{stderr}");
    for file in [".bashrc", ".profile"] {
        assert!(
            fs::read_to_string(home.join(file))
                .unwrap()
                .contains(".local/aigit/bin")
        );
    }
}
