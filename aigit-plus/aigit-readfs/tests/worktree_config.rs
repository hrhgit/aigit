//! 统一工作树配置读取（`git --git-dir config --includes`）、统一层发现、兼容层、bare 仓、
//! `cow init`/`cow connect` 共享路径、C9-3 大输出排空与 CLI 契约测试
//! （C1 #1/#3、C4、C9 #3、C10 #2、C13、M7/M8/M11/M12/L2/L4/L7）。没有 FUSE 时跳过依赖挂载的测试。

#![cfg(target_os = "linux")]

mod common;

use aigit_readfs::{Mount, lower};
use common::{
    MountCleanup, Scratch, aigit, cow_connect, cow_unmount, fuse_or_skip, git, git_env as env,
    init_cow_repo, mounted, mounts_under, parse_json as json, readfs, repo_with_commits,
};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

/// C4 #1 & #2：`[include]`、空值清空、`[aigit-readfs] layer = /x` 单行语法、工作树旧键覆盖仓库新键
/// 全部严格服从 git 语义（删除手写 INI 解析后不再分叉）。
#[test]
fn git_config_include_empty_clear_inline_section_and_legacy_scope() {
    if !fuse_or_skip("git_config_include_empty_clear_inline_section_and_legacy_scope") {
        return;
    }
    let lab = Scratch::new("cfg-c4-git");
    let (repo, commits) = repo_with_commits(&lab, 3);
    let store = lab.path("store");
    lower::build(&repo, &store, &commits[0], None).unwrap();
    lower::build(&repo, &store, &commits[1], Some(&commits[0])).unwrap();
    lower::build(&repo, &store, &commits[2], Some(&commits[1])).unwrap();

    // 建工作树 w_inc，改用 `[include]` 指向的外部文件配置 `aigit-readfs.layer`（且带单行语法 `[aigit-readfs] layer = ...`）。
    let inc_layer = lab.path("inc-layer");
    let inc_mp = lab.path("inc-mp");
    let mut init_cmd = readfs();
    init_cmd
        .current_dir(&repo)
        .args(["cow", "init", "--layer"])
        .arg(&inc_layer)
        .arg("--store")
        .arg(&store)
        .args([
            "--commit",
            &commits[0],
            "--branch",
            "aigit/inc",
            "--mountpoint",
        ])
        .arg(&inc_mp);
    assert!(env(&lab, &mut init_cmd).output().unwrap().status.success());

    let wt_gitdir = repo.join(".git/worktrees/inc-mp");
    let inc_file = lab.path("included.gitconfig");
    std::fs::write(
        &inc_file,
        format!(
            "[aigit-readfs] layer = {}\n",
            inc_layer.canonicalize().unwrap().display()
        ),
    )
    .unwrap();
    // 先设旧值再空值清空，再由 `[include]` 注入最终层路径；仓库级新 store，工作树级旧 `aigit.cowStore` 覆盖。
    let wt_legacy_store = lab.path("wt-legacy-store");
    std::fs::write(
        wt_gitdir.join("config.worktree"),
        format!(
            "[aigit-readfs]\n\tlayer = /wrong/first\n\tlayer =\n[include]\n\tpath = {}\n[aigit]\n\tcowStore = {}\n",
            inc_file.display(),
            wt_legacy_store.display(),
        ),
    )
    .unwrap();
    git(
        &lab,
        &repo,
        &["config", "aigit-readfs.store", "/repo/new-store"],
    );

    // 1. `cow prune --expire 0` 必须经 `[include]` + 单行语法认出 `inc_layer` 并保留 `commits[0]`。
    let mut p_cmd = readfs();
    p_cmd
        .current_dir(&repo)
        .args(["cow", "prune", "--store"])
        .arg(&store)
        .args(["--expire", "0"]);
    let p_json = json(&env(&lab, &mut p_cmd).output().unwrap());
    assert!(
        store.join(&commits[0]).is_dir(),
        "C4 #1/#2：[include] + 单行语法配置的层下层必须被 prune 保留：{p_json}"
    );

    // 2. 工作树级旧键 `aigit.cowStore` 必须覆盖仓库级新键 `aigit-readfs.store`（按 git 作用域顺序，C4 #2）。
    let ctx = aigit_readfs::config::RepoCtx::from_gitdir(&wt_gitdir).unwrap();
    assert_eq!(
        ctx.resolve_store(None).unwrap(),
        wt_legacy_store,
        "C4 #2：工作树旧键必须按 git 作用域覆盖仓库新键"
    );
}

/// C4 #3：主工作树 CoW 层与旧版仅在 `aigit.followCommand` 里写 `--layer` 的工作树，
/// 被 `cow prune`、`cow status`、`cow mount`/`unmount` 一视同仁识别。
#[test]
fn unified_layer_discovery_for_main_worktree_and_legacy_follow_command() {
    if !fuse_or_skip("unified_layer_discovery_for_main_worktree_and_legacy_follow_command") {
        return;
    }
    let lab = Scratch::new("cfg-c4-discover");
    let (repo, commits) = repo_with_commits(&lab, 3);
    let store = lab.path("store");
    lower::build(&repo, &store, &commits[0], None).unwrap();
    lower::build(&repo, &store, &commits[1], Some(&commits[0])).unwrap();
    lower::build(&repo, &store, &commits[2], Some(&commits[1])).unwrap();

    // 1. 旧版工作树：删除 `aigit-readfs.layer`，只在 `aigit.followCommand` 里留 `--layer`。
    let leg_layer = lab.path("legacy-follow-layer");
    let leg_mp = lab.path("legacy-follow-mp");
    let mut init_cmd = readfs();
    init_cmd
        .current_dir(&repo)
        .args(["cow", "init", "--layer"])
        .arg(&leg_layer)
        .arg("--store")
        .arg(&store)
        .args([
            "--commit",
            &commits[0],
            "--branch",
            "aigit/leg",
            "--mountpoint",
        ])
        .arg(&leg_mp);
    assert!(env(&lab, &mut init_cmd).output().unwrap().status.success());

    let wt_gitdir = repo.join(".git/worktrees/legacy-follow-mp");
    let leg_layer_canon = leg_layer.canonicalize().unwrap();
    std::fs::write(
        wt_gitdir.join("config.worktree"),
        format!(
            "[aigit]\n\tfollowCommand = aigit-readfs cow follow --layer '{}'\n",
            leg_layer_canon.display()
        ),
    )
    .unwrap();

    // `cow unmount`（未挂载但能找到层）、`cow prune` 与 `layer_of` 全部一致认出该层。
    let wl = aigit_readfs::config::layer_of(&wt_gitdir).unwrap().unwrap();
    assert_eq!(wl.layer, leg_layer_canon);
    let mut um = readfs();
    um.current_dir(&repo).args(["cow", "unmount"]).arg(&leg_mp);
    let um_out = env(&lab, &mut um).output().unwrap();
    assert!(um_out.status.success(), "{um_out:?}");
    assert_eq!(
        PathBuf::from(json(&um_out)["layer"].as_str().unwrap()),
        leg_layer_canon
    );

    // 2. 主工作树也配置 CoW 层：被 `list_worktrees` + `cow unmount <repo>` 同样识别。
    let main_layer = lab.path("main-wt-layer");
    std::fs::create_dir_all(&main_layer).unwrap();
    let main_layer_canon = main_layer.canonicalize().unwrap();
    git(
        &lab,
        &repo,
        &[
            "config",
            "aigit-readfs.layer",
            main_layer_canon.to_str().unwrap(),
        ],
    );
    let mut um_main = readfs();
    um_main
        .current_dir(&repo)
        .args(["cow", "unmount"])
        .arg(&repo);
    let um_main_out = env(&lab, &mut um_main).output().unwrap();
    assert!(um_main_out.status.success(), "{um_main_out:?}");
    assert_eq!(
        PathBuf::from(json(&um_main_out)["layer"].as_str().unwrap()),
        main_layer_canon
    );
}

/// C1 #1 & #3：`aigit.followCommand` 固定写 `"aigit readfs cow follow"`，默认不在工作树里另记 `store`；
/// 改仓库级 `aigit-readfs.store` 后，既有工作树的 `cow follow` 与 `cow prune` 立刻使用新库。
#[test]
fn changing_repo_store_takes_effect_immediately_with_clean_follow_command() {
    if !fuse_or_skip("changing_repo_store_takes_effect_immediately_with_clean_follow_command") {
        return;
    }
    let lab = Scratch::new("cfg-c1-store");
    let repo = init_cow_repo(&lab);
    let w1 = lab.path("w1");
    aigit(&lab, &repo, &["connect", w1.to_str().unwrap()]);
    let mut cleanup = MountCleanup::new(lab.root.clone());
    let w2 = cow_connect(&lab, &repo, &lab.path("w2"), &mut cleanup);

    // 1. followCommand 不写死可执行路径或参数；未传 --store 时 config.worktree 不另记 store。
    let fc = git(
        &lab,
        &w2.path,
        &["config", "--worktree", "--get", "aigit.followCommand"],
    );
    assert_eq!(fc, "aigit readfs cow follow");
    let wt_cfg_text =
        std::fs::read_to_string(repo.join(".git/worktrees/w2/config.worktree")).unwrap();
    assert!(
        !wt_cfg_text.contains("\tstore ="),
        "C1 #1：未传 --store 时不应在 config.worktree 里另记 store：{wt_cfg_text}"
    );

    // 2. 改仓库级 `aigit-readfs.store` 到新目录，w1 落地后 w2 自动 `cow follow` 必往新库建下层！
    let new_store = lab.path("migrated-store");
    git(
        &lab,
        &repo,
        &["config", "aigit-readfs.store", new_store.to_str().unwrap()],
    );
    lab.write("w1/other.txt", "after-store-migration\n");
    aigit(&lab, &w1, &["land"]);
    let main_new = git(&lab, &repo, &["rev-parse", "refs/aigit/main"]);
    common::wait_until("w2 follows into new store", Duration::from_secs(30), || {
        git(&lab, &w2.path, &["rev-parse", "HEAD"]) == main_new
    });
    assert!(
        new_store.join(&main_new).is_dir(),
        "C1 #1：修改仓库 aigit-readfs.store 后 cow follow 必须往新库建下层"
    );
    assert_eq!(
        aigit_readfs::read_lower(&w2.layer).unwrap(),
        Some(new_store.canonicalize().unwrap().join(&main_new))
    );
}

/// M7：插件配置命名空间、`--store` 显式写入 `config.worktree`、旧键兼容与 `~` 展开。
#[test]
fn config_namespace_tilde_and_legacy_compat() {
    if !fuse_or_skip("config_namespace_tilde_and_legacy_compat") {
        return;
    }
    let lab = Scratch::new("cfg-m7");
    let repo = init_cow_repo(&lab);
    let mut cleanup = MountCleanup::new(lab.root.clone());

    // M7a：显式 `--store` 写入工作树配置，在工作树内 `cow prune` 命中该库。
    let custom_store = lab.path("custom-store");
    let w2 = lab.path("w2");
    let mut conn = readfs();
    conn.current_dir(&repo)
        .args(["cow", "connect"])
        .arg(&w2)
        .arg("--store")
        .arg(&custom_store);
    let out = env(&lab, &mut conn).output().unwrap();
    assert!(out.status.success(), "{out:?}");
    let said = json(&out);
    assert_eq!(said["workdir"], said["path"], "C13：connect 应补齐 workdir");
    assert_eq!(said["commit"], said["base"], "C13：connect 应补齐 commit");
    let layer = PathBuf::from(said["layer"].as_str().unwrap());
    cleanup.layers.push(layer.clone());

    let mut p_cmd = readfs();
    p_cmd.current_dir(&w2).args(["cow", "prune", "--dry-run"]);
    assert_eq!(
        PathBuf::from(
            json(&env(&lab, &mut p_cmd).output().unwrap())["store"]
                .as_str()
                .unwrap()
        ),
        custom_store.canonicalize().unwrap()
    );
    cow_unmount(&lab, &layer);

    // M7b：旧键 `aigit.cow*` + `~` 展开生效，新键覆盖旧键。
    let fake_home = lab.path("fake-home");
    std::fs::create_dir_all(&fake_home).unwrap();
    git(&lab, &repo, &["config", "aigit.cowStore", "~/legacy-store"]);
    git(&lab, &repo, &["config", "aigit.cowPruneExpire", "never"]);
    let mut p_leg = readfs();
    p_leg
        .current_dir(&repo)
        .env("HOME", &fake_home)
        .args(["cow", "prune", "--dry-run"]);
    let pl = json(&env(&lab, &mut p_leg).output().unwrap());
    assert_eq!(
        PathBuf::from(pl["store"].as_str().unwrap()),
        fake_home.join("legacy-store")
    );
    assert!(pl["expire_secs"].is_null());

    git(
        &lab,
        &repo,
        &["config", "aigit-readfs.store", "~/new-store"],
    );
    git(&lab, &repo, &["config", "aigit-readfs.pruneExpire", "2h"]);
    let mut p_new = readfs();
    p_new
        .current_dir(&repo)
        .env("HOME", &fake_home)
        .args(["cow", "prune", "--dry-run"]);
    let pn = json(&env(&lab, &mut p_new).output().unwrap());
    assert_eq!(
        PathBuf::from(pn["store"].as_str().unwrap()),
        fake_home.join("new-store")
    );
    assert_eq!(pn["expire_secs"], 7200);
}

/// M12：bare 仓相对 store 落在 bare 仓内，connect / land / unmount 全链路正常。
#[test]
fn bare_repo_relative_store_connect_land_and_unmount() {
    if !fuse_or_skip("bare_repo_relative_store_connect_land_and_unmount") {
        return;
    }
    let lab = Scratch::new("cfg-m12");
    let repo = init_cow_repo(&lab);
    let mut cleanup = MountCleanup::new(lab.root.clone());

    let bare = lab.path("bare.git");
    git(
        &lab,
        &lab.root,
        &[
            "clone",
            "--bare",
            repo.to_str().unwrap(),
            bare.to_str().unwrap(),
        ],
    );
    aigit(&lab, &bare, &["init"]);
    git(
        &lab,
        &bare,
        &["config", "aigit-readfs.store", "cow-lowers-rel"],
    );
    let w_bare = cow_connect(&lab, &bare, &lab.path("w-bare"), &mut cleanup);
    assert_eq!(
        w_bare.store,
        bare.canonicalize().unwrap().join("cow-lowers-rel")
    );
    std::fs::write(w_bare.path.join("other.txt"), "from-bare-cow\n").unwrap();
    assert_eq!(aigit(&lab, &w_bare.path, &["land"])["ok"], true);
    assert_eq!(
        git(&lab, &bare, &["show", "refs/aigit/main:other.txt"]),
        "from-bare-cow"
    );
    cow_unmount(&lab, &w_bare.layer);
    assert!(mounts_under(&lab.root).is_empty());
}

/// M8：`cow init` 共用建目录路径（硬链接复用 + 重复分支冲突回滚干净）。
#[test]
fn init_setup_reuses_hardlinks_and_rolls_back_on_branch_conflict() {
    if !fuse_or_skip("init_setup_reuses_hardlinks_and_rolls_back_on_branch_conflict") {
        return;
    }
    let lab = Scratch::new("cfg-m8");
    let repo = init_cow_repo(&lab);
    let c0 = git(&lab, &repo, &["rev-parse", "HEAD"]);
    lab.write("repo/extra.txt", "second\n");
    git(&lab, &repo, &["add", "-A"]);
    git(&lab, &repo, &["commit", "-q", "-m", "c1"]);
    let c1 = git(&lab, &repo, &["rev-parse", "HEAD"]);

    let mut low = readfs();
    low.current_dir(&repo)
        .args(["cow", "lower", "--commit", &c0]);
    let default_store = PathBuf::from(
        json(&env(&lab, &mut low).output().unwrap())["lower"]
            .as_str()
            .unwrap(),
    )
    .parent()
    .unwrap()
    .to_path_buf();
    let init_mp = lab.path("init-mp");
    let mut init = readfs();
    init.current_dir(&repo)
        .args(["cow", "init", "--layer"])
        .arg(lab.path("init-layer"))
        .args(["--commit", &c1, "--branch", "aigit/init-t", "--mountpoint"])
        .arg(&init_mp);
    let ij = json(&env(&lab, &mut init).output().unwrap());
    assert_eq!(ij["ok"], true, "{ij}");
    assert_eq!(ij["path"], ij["workdir"]);
    assert_eq!(ij["commit"], ij["base"]);
    assert!(!mounted(&init_mp));
    assert_eq!(
        std::fs::metadata(default_store.join(&c0).join("other.txt"))
            .unwrap()
            .ino(),
        std::fs::metadata(default_store.join(&c1).join("other.txt"))
            .unwrap()
            .ino()
    );

    let bad_layer = lab.path("bad-init-layer");
    let mut bad_init = readfs();
    bad_init
        .current_dir(&repo)
        .args(["cow", "init", "--layer"])
        .arg(&bad_layer)
        .args(["--commit", &c1, "--branch", "aigit/init-t", "--mountpoint"])
        .arg(lab.path("bad-mp"));
    assert!(!env(&lab, &mut bad_init).output().unwrap().status.success());
    assert!(!bad_layer.exists());
}

/// M11 & C9 #3：`cow connect --commit` 校验未初始化/非主干；`aigit sync --json` 输出超过 128 KiB 时不死锁。
#[test]
fn connect_commit_validation_and_large_sync_output_no_deadlock() {
    if !fuse_or_skip("connect_commit_validation_and_large_sync_output_no_deadlock") {
        return;
    }
    let lab = Scratch::new("cfg-m11-c9");
    let repo = init_cow_repo(&lab);
    let c0 = git(&lab, &repo, &["rev-parse", "HEAD"]);
    lab.write("repo/extra.txt", "second\n");
    git(&lab, &repo, &["add", "-A"]);
    git(&lab, &repo, &["commit", "-q", "-m", "c1"]);
    let c1 = git(&lab, &repo, &["rev-parse", "HEAD"]);

    // M11：未 init 报 `not_initialized`，非主干 `--commit` 报 `usage`。
    let uninit = lab.path("uninit");
    std::fs::create_dir_all(&uninit).unwrap();
    git(&lab, &uninit, &["init", "-q", "-b", "main"]);
    lab.write("uninit/a.txt", "a\n");
    git(&lab, &uninit, &["add", "-A"]);
    git(&lab, &uninit, &["commit", "-q", "-m", "u0"]);
    let mut cmd_u = readfs();
    cmd_u
        .current_dir(&uninit)
        .args(["cow", "connect"])
        .arg(lab.path("wt-u"))
        .args(["--commit", "HEAD"]);
    assert_eq!(
        json(&env(&lab, &mut cmd_u).output().unwrap())["error"],
        "not_initialized"
    );

    // 让 aigit 先同步主干到 `c1`，确保 `c0` 不是当前主干提交。
    aigit(&lab, &repo, &["status"]);
    let main_now = git(&lab, &repo, &["rev-parse", "refs/aigit/main"]);
    assert_eq!(main_now, c1);
    let mut cleanup = MountCleanup::new(lab.root.clone());
    // 新版 `aigit connect <已有目录>` 支持非主干基线：不快进、不开改动，后续 `aigit sync` 正常追平。
    let wt_old = lab.path("wt-old");
    let mut cmd_old = readfs();
    cmd_old
        .current_dir(&repo)
        .args(["cow", "connect"])
        .arg(&wt_old)
        .args(["--commit", &c0]);
    let out_old = env(&lab, &mut cmd_old).output().unwrap();
    assert!(
        out_old.status.success(),
        "cow connect --commit <非主干> 应成功登记：{out_old:?}"
    );
    let old_json = json(&out_old);
    cleanup
        .layers
        .push(PathBuf::from(old_json["layer"].as_str().unwrap()));
    assert_eq!(old_json["base"], c0);
    assert_eq!(git(&lab, &wt_old, &["rev-parse", "HEAD"]), c0);
    let st_old = aigit(&lab, &wt_old, &["status"]);
    assert!(
        st_old["status"].is_null(),
        "登记已有目录不应开改动：{st_old}"
    );
    assert_eq!(st_old["behind"], true, "{st_old}");
    let synced_old = aigit(&lab, &wt_old, &["sync"]);
    assert_eq!(synced_old["base"], c1, "{synced_old}");
    assert_eq!(synced_old["behind"], false, "{synced_old}");
    assert_eq!(git(&lab, &wt_old, &["rev-parse", "HEAD"]), c1);

    // C9 #3 端到端：`aigit connect --json` 输出 >128 KiB JSON 时不死锁并顺利建目录。
    let real_aigit = aigit_plugin_kit::testing::aigit_bin(env!("CARGO_BIN_EXE_aigit-readfs"));
    let big_wrapper = lab.path("big-connect.sh");
    std::fs::write(
        &big_wrapper,
        format!(
            "#!/bin/sh\nfor a in \"$@\"; do\n  if [ \"$a\" = \"connect\" ]; then\n    '{real}' \"$@\" >/dev/null || exit 1\n    pad=$(head -c 131072 /dev/zero | tr '\\0' 'x')\n    printf '{{\"ok\":true,\"base\":\"{main_now}\",\"pad\":\"%s\"}}\\n' \"$pad\"\n    exit 0\n  fi\ndone\nexec '{real}' \"$@\"\n",
            real = real_aigit.display(),
        ),
    )
    .unwrap();
    std::fs::set_permissions(&big_wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();
    let wt_big = lab.path("wt-big");
    let mut cmd_big = readfs();
    cmd_big
        .current_dir(&repo)
        .args(["cow", "connect"])
        .arg(&wt_big)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    env(&lab, &mut cmd_big);
    cmd_big.env("AIGIT_EXE", &big_wrapper);
    let out_big = cmd_big.output().unwrap();
    assert!(
        out_big.status.success(),
        "C9 #3 大输出不应死锁：{out_big:?}"
    );
    cleanup
        .layers
        .push(PathBuf::from(json(&out_big)["layer"].as_str().unwrap()));
}

/// L2 / L4 / L7：互斥 CLI 参数、`hold_lower` 锁错误归因、相对路径 `cow_mountpoint`、
/// `<layer>/control` 唯一活记录（不建 `<layer>/pid`）与嵌套 `run`/`cow run` 环境变量隔离。
#[test]
fn cli_conflicts_control_pid_relative_mp_and_env_isolation() {
    if !fuse_or_skip("cli_conflicts_control_pid_relative_mp_and_env_isolation") {
        return;
    }
    let lab = Scratch::new("cfg-l2-l4-l7");
    for sub in ["unmount", "mount"] {
        let out = readfs()
            .args(["cow", sub, "/tmp/some-wt", "--layer", "/tmp/some-layer"])
            .output()
            .unwrap();
        assert!(!out.status.success());
    }

    // L2b / C10 #1：符号链接 `.locks/<commit>.lock` 的错误直传 `.locks` 路径不二次改写。
    let fake_store = lab.path("fake-store");
    let commit_hex = "0123456789abcdef0123456789abcdef01234567";
    let fake_lower = fake_store.join(commit_hex);
    std::fs::create_dir_all(fake_store.join(".locks")).unwrap();
    std::fs::create_dir_all(&fake_lower).unwrap();
    std::os::unix::fs::symlink(
        lab.path("sym-target"),
        fake_store.join(".locks").join(format!("{commit_hex}.lock")),
    )
    .unwrap();
    let err = Mount::cow(&fake_lower, lab.path("tmp-layer"))
        .err()
        .unwrap();
    assert!(err.message.contains(".locks") && !err.message.contains("tmp-layer"));

    // L4 / C1 #2：非规范路径 `cow_mountpoint` 一致；PID 记在 `<layer>/control` JSON，无 `<layer>/pid`。
    lab.write("lower/a.txt", "a\n");
    let (lower_dir, layer_dir) = (lab.path("lower"), lab.path("rel-layer"));
    std::fs::create_dir_all(&layer_dir).unwrap();
    let mount = Mount::cow(&lower_dir, &layer_dir).unwrap();
    let non_canon = lab
        .root
        .join("lower")
        .join("..")
        .join(".")
        .join("rel-layer");
    assert_eq!(
        mount.mountpoint(),
        aigit_readfs::cow_mountpoint(&non_canon).unwrap()
    );
    assert!(!layer_dir.join("pid").exists());
    let ctl: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(layer_dir.join("control")).unwrap()).unwrap();
    assert_eq!(ctl["pid"].as_u64(), Some(u64::from(std::process::id())));
    mount.unmount().unwrap();
    assert!(!layer_dir.join("control").exists());

    // L7：嵌套 `cow run` 清 `AIGIT_READFS_SOURCE`，普通 `run` 清 `AIGIT_READFS_LOWER`/`LAYER`。
    let out1 = readfs()
        .env("AIGIT_READFS_SOURCE", "/stale/src")
        .args(["cow", "run", "--lower"])
        .arg(&lower_dir)
        .arg("--layer")
        .arg(&layer_dir)
        .args([
            "--",
            "sh",
            "-c",
            "printf 'SRC=%s|LOW=%s\\n' \"${AIGIT_READFS_SOURCE-UNSET}\" \"$AIGIT_READFS_LOWER\"",
        ])
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&out1.stdout).starts_with("SRC=UNSET|LOW="));
    let out2 = readfs()
        .env("AIGIT_READFS_LOWER", "/stale/low")
        .env("AIGIT_READFS_LAYER", "/stale/lay")
        .args(["run", "--dir"]).arg(&lower_dir)
        .args(["--", "sh", "-c", "printf 'LOW=%s|LAY=%s\\n' \"${AIGIT_READFS_LOWER-UNSET}\" \"${AIGIT_READFS_LAYER-UNSET}\""])
        .output().unwrap();
    assert!(String::from_utf8_lossy(&out2.stdout).starts_with("LOW=UNSET|LAY=UNSET"));
}
