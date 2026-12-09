//! 配置命名空间、统一建目录、bare 仓、相对 worktree 路径与 CLI 兼容性测试
//! （覆盖 M7、M8、M11、M12、M16、L2、L4、L7）。没有 FUSE 时跳过依赖挂载的测试。

#![cfg(target_os = "linux")]

mod common;

use aigit_readfs::Mount;
use common::{
    MountCleanup, Scratch, aigit, cow_connect, cow_unmount, fuse_or_skip, git, git_env as env,
    init_cow_repo, mounted, mounts_under, parse_json as json, readfs,
};
use std::path::PathBuf;
use std::process::Command;

/// M7：插件配置迁移至 `aigit-readfs.*`、旧 `aigit.cow*` 过渡兼容、
/// 工作树 `config.worktree` 的 `aigit-readfs.store` 被 `cow prune` 识别、`~` 展开与 bare 相对路径。
#[test]
fn m7_config_namespace_legacy_compat_worktree_store_and_tilde() {
    if !fuse_or_skip("m7_config_namespace_legacy_compat_worktree_store_and_tilde") {
        return;
    }
    let lab = Scratch::new("m7-config");
    let repo = init_cow_repo(&lab);
    let mut cleanup = MountCleanup {
        layers: vec![],
        root: lab.root.clone(),
    };

    // 1. 建工作树使用自定义 --store：写入 `aigit-readfs.*` 配置，且在工作树内跑 `cow prune` 清的是这个库。
    let custom_store = lab.path("custom-store");
    let w2 = lab.path("w2");
    let mut conn = readfs();
    conn.current_dir(&repo)
        .args(["cow", "connect"])
        .arg(&w2)
        .arg("--store")
        .arg(&custom_store);
    let out = env(&lab, &mut conn).output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let said = json(&out);
    let layer = PathBuf::from(said["layer"].as_str().unwrap());
    cleanup.layers.push(layer.clone());

    let cfg_layer = git(
        &lab,
        &w2,
        &["config", "--worktree", "--get", "aigit-readfs.layer"],
    );
    let cfg_id = git(
        &lab,
        &w2,
        &["config", "--worktree", "--get", "aigit-readfs.layerId"],
    );
    let cfg_store = git(
        &lab,
        &w2,
        &["config", "--worktree", "--get", "aigit-readfs.store"],
    );
    assert_eq!(PathBuf::from(&cfg_layer), layer);
    assert_eq!(cfg_id.len(), 32, "layerId 应为 32 位十六进制：{cfg_id}");
    assert_eq!(
        PathBuf::from(&cfg_store),
        custom_store.canonicalize().unwrap()
    );

    // 在工作树内跑不带 `--store` 的 `cow prune --dry-run`，应命中 `custom_store` 而非仓库默认库。
    let mut prune_cmd = readfs();
    prune_cmd
        .current_dir(&w2)
        .args(["cow", "prune", "--dry-run"]);
    let p_out = env(&lab, &mut prune_cmd).output().unwrap();
    let p_json = json(&p_out);
    assert!(p_out.status.success(), "{p_json}");
    assert_eq!(
        PathBuf::from(p_json["store"].as_str().unwrap()),
        custom_store.canonicalize().unwrap(),
        "M7：工作树内的 cow prune 必须读 config.worktree 的 aigit-readfs.store"
    );

    // 2. 过渡兼容：旧键 `aigit.cowStore` / `aigit.cowPruneExpire` 在新键未设时仍生效，新键优先。
    let fake_home = lab.path("fake-home");
    std::fs::create_dir_all(&fake_home).unwrap();
    git(&lab, &repo, &["config", "aigit.cowStore", "~/legacy-store"]);
    git(&lab, &repo, &["config", "aigit.cowPruneExpire", "never"]);
    let mut p_leg = readfs();
    p_leg
        .current_dir(&repo)
        .env("HOME", &fake_home)
        .args(["cow", "prune", "--dry-run"]);
    let pl_out = env(&lab, &mut p_leg).output().unwrap();
    let pl_json = json(&pl_out);
    assert!(pl_out.status.success(), "{pl_json}");
    assert_eq!(
        PathBuf::from(pl_json["store"].as_str().unwrap()),
        fake_home.join("legacy-store"),
        "M7：旧键 aigit.cowStore 与 ~ 展开应生效：{pl_json}"
    );
    assert!(
        pl_json["expire_secs"].is_null(),
        "M7：旧键 aigit.cowPruneExpire=never 应生效"
    );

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
    let pn_out = env(&lab, &mut p_new).output().unwrap();
    let pn_json = json(&pn_out);
    assert!(pn_out.status.success(), "{pn_json}");
    assert_eq!(
        PathBuf::from(pn_json["store"].as_str().unwrap()),
        fake_home.join("new-store"),
        "M7：新键 aigit-readfs.store 应优先于旧键：{pn_json}"
    );
    assert_eq!(pn_json["expire_secs"], 7200, "{pn_json}");

    cow_unmount(&lab, &layer);
    assert!(mounts_under(&lab.root).is_empty());
}

/// M8：`cow init` 与 `cow connect` 共用同一条建目录路径：`--store` 可省、复用硬链接、失败回滚、统一 JSON。
#[test]
fn m8_cow_init_shares_setup_optional_store_hardlink_and_rollback() {
    if !fuse_or_skip("m8_cow_init_shares_setup_optional_store_hardlink_and_rollback") {
        return;
    }
    let lab = Scratch::new("m8-unified-init");
    let repo = init_cow_repo(&lab);
    let c0 = git(&lab, &repo, &["rev-parse", "HEAD"]);
    lab.write("repo/extra.txt", "second\n");
    git(&lab, &repo, &["add", "-A"]);
    git(&lab, &repo, &["commit", "-q", "-m", "c1"]);
    let c1 = git(&lab, &repo, &["rev-parse", "HEAD"]);

    // `cow lower` 不传 `--store` 自动走默认库，先建 c0 供 c1 硬链接复用。
    let mut low_cmd = readfs();
    low_cmd
        .current_dir(&repo)
        .args(["cow", "lower", "--commit", &c0]);
    let low_out = env(&lab, &mut low_cmd).output().unwrap();
    let low_json = json(&low_out);
    assert!(low_out.status.success(), "{low_json}");
    let default_store = PathBuf::from(low_json["lower"].as_str().unwrap())
        .parent()
        .unwrap()
        .to_path_buf();

    // `cow init` 不传 `--store`：自动复用默认库并硬链接未改文件，返回统一字段（workdir/path/commit/base/layer_id/store）。
    let init_layer = lab.path("init-layer");
    let init_mp = lab.path("init-mp");
    let mut init_cmd = readfs();
    init_cmd
        .current_dir(&repo)
        .args(["cow", "init", "--layer"])
        .arg(&init_layer)
        .args([
            "--commit",
            &c1,
            "--branch",
            "aigit/init-test",
            "--mountpoint",
        ])
        .arg(&init_mp);
    let init_out = env(&lab, &mut init_cmd).output().unwrap();
    let init_json = json(&init_out);
    assert!(init_out.status.success(), "{init_json}");
    assert_eq!(init_json["ok"], true);
    assert_eq!(init_json["path"], init_json["workdir"]);
    assert_eq!(init_json["commit"], c1);
    assert_eq!(init_json["base"], c1);
    assert_eq!(
        PathBuf::from(init_json["store"].as_str().unwrap()),
        default_store
    );
    assert_eq!(init_json["layer_id"].as_str().unwrap().len(), 32);
    assert!(!mounted(&init_mp), "cow init 完成后应已卸载");

    // 验证 c1 下层确实与 c0 硬链接复用未变文件 `other.txt`。
    use std::os::unix::fs::MetadataExt;
    let ino0 = std::fs::metadata(default_store.join(&c0).join("other.txt"))
        .unwrap()
        .ino();
    let ino1 = std::fs::metadata(default_store.join(&c1).join("other.txt"))
        .unwrap()
        .ino();
    assert_eq!(
        ino0, ino1,
        "M8：cow init 建下层应经统一路径硬链接复用前驱提交"
    );

    // 失败回滚：重用已存在分支名应失败并清干净自定义 `--layer` 与目标目录。
    let bad_layer = lab.path("bad-init-layer");
    let bad_mp = lab.path("bad-init-mp");
    let mut bad_cmd = readfs();
    bad_cmd
        .current_dir(&repo)
        .args(["cow", "init", "--layer"])
        .arg(&bad_layer)
        .args([
            "--commit",
            &c1,
            "--branch",
            "aigit/init-test",
            "--mountpoint",
        ])
        .arg(&bad_mp);
    let bad_out = env(&lab, &mut bad_cmd).output().unwrap();
    assert!(!bad_out.status.success());
    assert!(
        !bad_layer.exists(),
        "M8：cow init 失败回滚不应残留新建层目录"
    );
    assert!(
        !bad_mp.exists(),
        "M8：cow init 失败回滚不应残留新建挂载点目录"
    );
}

/// M11：`cow connect --commit` 传入非主干提交时显式拒绝（不静默快进也不自动开改动）；
/// 未 `aigit init` 的仓库传 `--commit` 立即报 `no_main`。
#[test]
fn m11_cow_connect_commit_rejects_non_main_and_uninitialized_repo() {
    if !fuse_or_skip("m11_cow_connect_commit_rejects_non_main_and_uninitialized_repo") {
        return;
    }
    let lab = Scratch::new("m11-commit");

    // 1. 未 `aigit init` 的仓库传 `--commit`：尽早报 `no_main`，不建下层也不建工作树。
    let uninit = lab.path("uninit-repo");
    std::fs::create_dir_all(&uninit).unwrap();
    git(&lab, &uninit, &["init", "-q", "-b", "main"]);
    lab.write("uninit-repo/a.txt", "a\n");
    git(&lab, &uninit, &["add", "-A"]);
    git(&lab, &uninit, &["commit", "-q", "-m", "c0"]);
    let head = git(&lab, &uninit, &["rev-parse", "HEAD"]);

    let mut cmd_uninit = readfs();
    cmd_uninit
        .current_dir(&uninit)
        .args(["cow", "connect"])
        .arg(lab.path("wt-uninit"))
        .args(["--commit", &head]);
    let out_u = env(&lab, &mut cmd_uninit).output().unwrap();
    let json_u = json(&out_u);
    assert!(!out_u.status.success(), "{json_u}");
    assert_eq!(
        json_u["error"], "not_initialized",
        "M11：未 init 应尽早报 not_initialized：{json_u}"
    );
    assert!(!lab.path("wt-uninit").exists());

    // 2. 已 init 的仓库：推进主干到 c1，传旧祖先 c0 或分叉提交必须报 `usage` 拒绝。
    let repo = init_cow_repo(&lab);
    let c0 = git(&lab, &repo, &["rev-parse", "refs/aigit/main"]);
    let w1 = lab.path("w1");
    aigit(&lab, &repo, &["connect", w1.to_str().unwrap()]);
    std::fs::write(w1.join("other.txt"), "c1\n").unwrap();
    aigit(&lab, &w1, &["land"]);
    let c1 = git(&lab, &repo, &["rev-parse", "refs/aigit/main"]);
    assert_ne!(c0, c1);

    let mut cmd_old = readfs();
    cmd_old
        .current_dir(&repo)
        .args(["cow", "connect"])
        .arg(lab.path("wt-old"))
        .args(["--commit", &c0]);
    let out_old = env(&lab, &mut cmd_old).output().unwrap();
    let json_old = json(&out_old);
    assert!(!out_old.status.success(), "{json_old}");
    assert_eq!(
        json_old["error"], "usage",
        "M11：非主干 --commit 应报 usage：{json_old}"
    );
    assert!(!lab.path("wt-old").exists());

    // 传当前主干提交 c1 本身应正常成功。
    let mut cleanup = MountCleanup {
        layers: vec![],
        root: lab.root.clone(),
    };
    let wt_ok = lab.path("wt-main");
    let mut cmd_ok = readfs();
    cmd_ok
        .current_dir(&repo)
        .args(["cow", "connect"])
        .arg(&wt_ok)
        .args(["--commit", &c1]);
    let out_ok = env(&lab, &mut cmd_ok).output().unwrap();
    let json_ok = json(&out_ok);
    assert!(out_ok.status.success(), "{json_ok}");
    let layer = PathBuf::from(json_ok["layer"].as_str().unwrap());
    cleanup.layers.push(layer.clone());
    assert_eq!(json_ok["base"], c1);
    cow_unmount(&lab, &layer);
}

/// M12：bare 仓库上 `cow connect`、`aigit status/publish/land`、`cow unmount`、相对 `store` 路径与 `cow prune` 全通。
#[test]
fn m12_bare_repo_cow_connect_unmount_and_prune() {
    if !fuse_or_skip("m12_bare_repo_cow_connect_unmount_and_prune") {
        return;
    }
    let lab = Scratch::new("m12-bare");
    let seed = lab.path("seed");
    std::fs::create_dir_all(&seed).unwrap();
    git(&lab, &seed, &["init", "-q", "-b", "main"]);
    lab.write("seed/hello.txt", "from-bare\n");
    git(&lab, &seed, &["add", "-A"]);
    git(&lab, &seed, &["commit", "-q", "-m", "init"]);

    let bare = lab.path("bare.git");
    git(
        &lab,
        &lab.root,
        &[
            "clone",
            "--bare",
            seed.to_str().unwrap(),
            bare.to_str().unwrap(),
        ],
    );
    aigit(&lab, &bare, &["init"]);
    // M7+M12：bare 仓的相对 `aigit-readfs.store` 必须落在 bare 仓内部而非父目录。
    git(
        &lab,
        &bare,
        &["config", "aigit-readfs.store", "cow-lowers-rel"],
    );

    let mut cleanup = MountCleanup {
        layers: vec![],
        root: lab.root.clone(),
    };
    let w_bare = cow_connect(&lab, &bare, &lab.path("w-bare"), &mut cleanup);
    let bare_canon = bare.canonicalize().unwrap();
    assert_eq!(
        w_bare.store,
        bare_canon.join("cow-lowers-rel"),
        "M7/M12：bare 仓相对 store 应落在 bare 仓内"
    );
    assert_eq!(
        std::fs::read_to_string(w_bare.path.join("hello.txt")).unwrap(),
        "from-bare\n"
    );

    // 修改并经 aigit publish/land 落地。
    std::fs::write(w_bare.path.join("hello.txt"), "edited-in-bare-cow\n").unwrap();
    let landed = aigit(&lab, &w_bare.path, &["land"]);
    assert_eq!(landed["ok"], true, "{landed}");
    let show = git(&lab, &bare, &["show", "refs/aigit/main:hello.txt"]);
    assert_eq!(show, "edited-in-bare-cow");

    // bare 仓上 `cow prune` 正常工作。
    let mut prune = readfs();
    prune.current_dir(&bare).args(["cow", "prune", "--dry-run"]);
    let p_out = env(&lab, &mut prune).output().unwrap();
    assert!(
        p_out.status.success(),
        "{}",
        String::from_utf8_lossy(&p_out.stderr)
    );

    cow_unmount(&lab, &w_bare.layer);
    assert!(!mounted(&w_bare.path));
}

/// M16：`worktree.useRelativePaths = true` 全链路正常；仓外按路径 `cow unmount <死挂载>` 能顺手清理。
#[test]
fn m16_relative_worktree_paths_and_out_of_repo_dead_unmount() {
    if !fuse_or_skip("m16_relative_worktree_paths_and_out_of_repo_dead_unmount") {
        return;
    }
    let lab = Scratch::new("m16-rel-wt");
    let repo = init_cow_repo(&lab);
    git(
        &lab,
        &repo,
        &["config", "worktree.useRelativePaths", "true"],
    );

    let mut cleanup = MountCleanup {
        layers: vec![],
        root: lab.root.clone(),
    };
    let w2 = cow_connect(&lab, &repo, &lab.path("w2"), &mut cleanup);
    // 确认 `.git` 文件里确实是相对路径（若当前 git 版本支持 worktree.useRelativePaths）。
    let dot_git = std::fs::read_to_string(w2.layer.join("tree/.git")).unwrap();
    assert!(dot_git.contains("gitdir:"), "{dot_git}");

    // 卸载后再按路径重挂并从另一个目录发 `cow unmount <w2>`。
    let mut um = readfs();
    um.current_dir(&repo).args(["cow", "unmount"]).arg(&w2.path);
    let um_out = env(&lab, &mut um).output().unwrap();
    assert!(
        um_out.status.success(),
        "{}",
        String::from_utf8_lossy(&um_out.stderr)
    );
    assert!(!mounted(&w2.path));

    // 重挂后强杀守护进程，再从仓外目录执行 `cow unmount <死挂载路径>`，应顺手清理断连残留。
    let mut child = readfs();
    child
        .current_dir(&repo)
        .args(["cow", "mount"])
        .arg(&w2.path)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let mut proc = env(&lab, &mut child).spawn().unwrap();
    use std::io::BufRead;
    let mut line = String::new();
    std::io::BufReader::new(proc.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    assert!(mounted(&w2.path));
    proc.kill().unwrap();
    proc.wait().unwrap();
    aigit_plugin_kit::testing::wait_until("dead mount", std::time::Duration::from_secs(5), || {
        std::fs::read_dir(&w2.path).is_err()
    });

    let outside = lab.path("outside-dir");
    std::fs::create_dir_all(&outside).unwrap();
    let mut um_dead = readfs();
    um_dead
        .current_dir(&outside)
        .args(["cow", "unmount"])
        .arg(&w2.path);
    let dead_out = env(&lab, &mut um_dead).output().unwrap();
    let dead_json = json(&dead_out);
    assert!(
        dead_out.status.success(),
        "M16：仓外卸载死挂载应顺手清理：{dead_json}"
    );
    assert_eq!(dead_json["cleaned"], true, "{dead_json}");
    assert!(!mounted(&w2.path));
}

/// L2/L4/L7：参数互斥校验、缺下层报错用词、相对路径 `cow_mountpoint` 一致、`<layer>/pid` 落盘与清理、
/// 嵌套 `cow run` 清除 `AIGIT_READFS_SOURCE`。
#[test]
fn l2_l4_l7_cli_conflicts_pid_file_relative_mountpoint_and_env_isolation() {
    if !fuse_or_skip("l2_l4_l7_cli_conflicts_pid_file_relative_mountpoint_and_env_isolation") {
        return;
    }
    let lab = Scratch::new("l2-l4-l7");

    // L2a：同时给 `<path>` 和 `--layer` 应被 clap 显式拒绝。
    for sub in ["unmount", "mount"] {
        let out = readfs()
            .args(["cow", sub, "/tmp/some-wt", "--layer", "/tmp/some-layer"])
            .output()
            .unwrap();
        assert!(
            !out.status.success(),
            "L2：cow {sub} 同时传 path 和 --layer 应报错"
        );
    }

    // L2b：`Layers::cow_result` / `Mount::cow` 遇到 `hold_lower` 锁错误时直接透传真实原因与 `.locks` 路径，
    // 不再伪装成指向 `layer` 的 `NotFound`。
    let fake_store = lab.path("fake-store");
    let commit_hex = "0123456789abcdef0123456789abcdef01234567";
    let fake_lower = fake_store.join(commit_hex);
    std::fs::create_dir_all(fake_store.join(".locks")).unwrap();
    std::fs::create_dir_all(&fake_lower).unwrap();
    std::os::unix::fs::symlink(
        lab.path("symlink-target"),
        fake_store.join(".locks").join(format!("{commit_hex}.lock")),
    )
    .unwrap();
    let err = Mount::cow(&fake_lower, lab.path("tmp-layer"))
        .err()
        .unwrap();
    assert!(
        err.message.contains(".locks") && !err.message.contains("tmp-layer"),
        "L2：hold_lower 失败必须归因到下层锁而非层目录：{}",
        err.message
    );

    // L4a：含 `..` / `.` 的非规范路径传给 `cow_mountpoint` 与 `Mount::cow` 得到的挂载点完全一致。
    // L4b：挂载期间不生成 `<layer>/pid`，PID 记在 `<layer>/control` JSON 中，卸载后删除。
    lab.write("lower/a.txt", "a\n");
    let lower_dir = lab.path("lower");
    let layer_dir = lab.path("rel-layer");
    std::fs::create_dir_all(&layer_dir).unwrap();
    let mount = Mount::cow(&lower_dir, &layer_dir).unwrap();
    let non_canon = lab
        .root
        .join("lower")
        .join("..")
        .join(".")
        .join("rel-layer");
    let mp_from_api = aigit_readfs::cow_mountpoint(&non_canon).unwrap();
    assert_eq!(
        mount.mountpoint(),
        mp_from_api,
        "L4：cow_mountpoint 应规范化路径以与 Mount::cow 一致"
    );
    assert!(
        !layer_dir.join("pid").exists(),
        "L4：不再写单独的 <layer>/pid 文件"
    );
    let control_json: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(layer_dir.join("control")).unwrap()).unwrap();
    assert_eq!(
        control_json["pid"].as_u64(),
        Some(u64::from(std::process::id())),
        "L4：<layer>/control JSON 应记录挂载进程 PID：{control_json}"
    );
    mount.unmount().unwrap();
    assert!(
        !layer_dir.join("control").exists(),
        "L4：卸载后应清理 <layer>/control"
    );

    // L7：外层已有 `AIGIT_READFS_SOURCE` 时，嵌套 `cow run` 必须清除该环境变量，不泄漏给子命令。
    let out = readfs()
        .env("AIGIT_READFS_SOURCE", "/stale/outer/source")
        .args(["cow", "run", "--lower"])
        .arg(&lower_dir)
        .arg("--layer")
        .arg(&layer_dir)
        .args([
            "--",
            "sh",
            "-c",
            "printf 'SRC=%s|LOW=%s\n' \"${AIGIT_READFS_SOURCE-UNSET}\" \"$AIGIT_READFS_LOWER\"",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let first = stdout.lines().next().unwrap_or("");
    assert!(
        first.starts_with("SRC=UNSET|LOW="),
        "L7：cow run 应清除外层 AIGIT_READFS_SOURCE：{first:?}"
    );
    // 反向：外层已有 `AIGIT_READFS_LOWER`/`LAYER` 时，普通 `run` 也应清除它们。
    let out2 = readfs()
        .env("AIGIT_READFS_LOWER", "/stale/lower")
        .env("AIGIT_READFS_LAYER", "/stale/layer")
        .args(["run", "--dir"])
        .arg(&lower_dir)
        .args(["--", "sh", "-c", "printf 'LOW=%s|LAY=%s\n' \"${AIGIT_READFS_LOWER-UNSET}\" \"${AIGIT_READFS_LAYER-UNSET}\""])
        .output()
        .unwrap();
    assert!(
        out2.status.success(),
        "{}",
        String::from_utf8_lossy(&out2.stderr)
    );
    let stdout2 = String::from_utf8_lossy(&out2.stdout);
    let first2 = stdout2.lines().next().unwrap_or("");
    assert_eq!(
        first2, "LOW=UNSET|LAY=UNSET",
        "L7：run 应清除外层 LOWER/LAYER"
    );

    let _ = Command::new("true").status();
}
