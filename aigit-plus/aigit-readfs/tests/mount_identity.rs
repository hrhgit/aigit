//! 统一挂载身份核对（`verify_mount_identity`）、层状态单点事实、临时重挂隔离与相对工作树路径测试
//! （C1、C11、C13、M14/M16/M18）。没有 FUSE 时跳过。

#![cfg(target_os = "linux")]

mod common;

use aigit_readfs::Mount;
use common::{
    MountCleanup, Scratch, cow_connect, cow_unmount, fuse_or_skip, git, git_env as env,
    global_clean_lock, init_cow_repo, mounted, parse_json as json, readfs, wait_until,
};
use std::path::PathBuf;
use std::time::Duration;

/// M14 / C11 #2：层目录不存在或被 `mv` 走时报错，且尚不存在的新层目录绝不能绕过 M18 顶替已登记工作树。
#[test]
fn moved_or_nonexistent_layer_rejected_on_registered_worktree() {
    if !fuse_or_skip("moved_or_nonexistent_layer_rejected_on_registered_worktree") {
        return;
    }
    let lab = Scratch::new("id-m14");
    let repo = init_cow_repo(&lab);

    // 不存在的层目录 `cow status` 必须报错。
    let missing_st = readfs()
        .args(["cow", "status", "--layer"])
        .arg(lab.path("no-such-layer"))
        .output()
        .unwrap();
    assert!(!missing_st.status.success());

    let mut cleanup = MountCleanup::new(lab.root.clone());
    let custom = lab.path("orig-layer");
    let w2 = lab.path("w2");
    let mut conn = readfs();
    conn.current_dir(&repo)
        .args(["cow", "connect"])
        .arg(&w2)
        .arg("--layer")
        .arg(&custom);
    let out = env(&lab, &mut conn).output().unwrap();
    assert!(out.status.success(), "{out:?}");
    let layer_canon = PathBuf::from(json(&out)["layer"].as_str().unwrap());
    cleanup.layers.push(layer_canon.clone());
    cow_unmount(&lab, &layer_canon);

    // C11 #2：尚不存在的新层目录企图挂到已登记工作树 w2，必须报 `conflict`（绝不能因 canonicalize 失败跳过核对）。
    lab.write("evil-lower/x.txt", "x\n");
    let mut steal_new = readfs();
    steal_new
        .current_dir(&repo)
        .args(["cow", "mount", "--lower"])
        .arg(lab.path("evil-lower"))
        .arg("--layer")
        .arg(lab.path("brand-new-nonexistent-layer"))
        .arg("--mountpoint")
        .arg(&w2);
    let out_new = env(&lab, &mut steal_new).output().unwrap();
    assert_eq!(json(&out_new)["error"], "conflict", "C11 #2：{out_new:?}");
    assert!(!mounted(&w2));

    // mv 走层目录后：按路径重挂与按移动后 `--layer` 重挂均拒绝。
    let moved = lab.path("moved-layer");
    std::fs::rename(&layer_canon, &moved).unwrap();
    let mut by_path = readfs();
    by_path.current_dir(&repo).args(["cow", "mount"]).arg(&w2);
    assert!(!env(&lab, &mut by_path).output().unwrap().status.success());

    let mut by_moved = readfs();
    by_moved
        .current_dir(&repo)
        .args(["cow", "mount", "--layer"])
        .arg(&moved);
    let rm_out = env(&lab, &mut by_moved).output().unwrap();
    assert_eq!(json(&rm_out)["error"], "conflict", "{rm_out:?}");
    assert!(!mounted(&w2));
}

/// C11 #4：工作树登记了 `aigit-readfs.layerId` 时，删掉 `<layer>/id` 绝不能绕过身份核对，
/// `cow mount`、`cow unmount`、`cow run --mountpoint` 与 `Mount::cow_at` 全部报 `conflict`。
#[test]
fn missing_layer_id_rejected_across_all_mount_and_unmount_entries() {
    if !fuse_or_skip("missing_layer_id_rejected_across_all_mount_and_unmount_entries") {
        return;
    }
    let lab = Scratch::new("id-missing-id");
    let repo = init_cow_repo(&lab);
    let mut cleanup = MountCleanup::new(lab.root.clone());
    let w1 = cow_connect(&lab, &repo, &lab.path("w1"), &mut cleanup);
    let lower = aigit_readfs::read_lower(&w1.layer).unwrap().unwrap();
    cow_unmount(&lab, &w1.layer);

    // 删掉 `<layer>/id`。
    std::fs::remove_file(w1.layer.join("id")).unwrap();

    // 1. `cow mount <w1>` 必须报 conflict。
    let mut m1 = readfs();
    m1.current_dir(&repo).args(["cow", "mount"]).arg(&w1.path);
    let out1 = env(&lab, &mut m1).output().unwrap();
    assert_eq!(json(&out1)["error"], "conflict", "{out1:?}");

    // 2. `cow mount --layer <L> --mountpoint <w1>` 必须报 conflict。
    let mut m2 = readfs();
    m2.current_dir(&repo)
        .args(["cow", "mount", "--layer"])
        .arg(&w1.layer)
        .arg("--mountpoint")
        .arg(&w1.path);
    let out2 = env(&lab, &mut m2).output().unwrap();
    assert_eq!(json(&out2)["error"], "conflict", "{out2:?}");

    // 3. `cow unmount <w1>` 按工作树查层并核对 layerId 时同样报 conflict。
    let mut um = readfs();
    um.current_dir(&repo).args(["cow", "unmount"]).arg(&w1.path);
    let out_um = env(&lab, &mut um).output().unwrap();
    assert_eq!(json(&out_um)["error"], "conflict", "{out_um:?}");

    // 4. `Mount::cow_at` 库入口同样核对身份并报 conflict。
    let err = Mount::cow_at(&lower, &w1.layer, &w1.path).err().unwrap();
    assert_eq!(err.code, "conflict", "{}", err.message);
    assert!(!mounted(&w1.path));
}

/// M18 / C11 #3 & #5：自定义 `store` 在仓外无 `--repo` 时仍经 `<store>/.repo` 识别工作树并拦截异层顶替；
/// `cow mount`、`cow run --mountpoint` 与 `Mount::cow_at` 全部受保护。
#[test]
fn foreign_layer_cannot_steal_worktree_via_any_entry_or_custom_store() {
    if !fuse_or_skip("foreign_layer_cannot_steal_worktree_via_any_entry_or_custom_store") {
        return;
    }
    let lab = Scratch::new("id-m18-custom-store");
    let repo = init_cow_repo(&lab);
    let custom_store = lab.path("outside-custom-store");
    let mut cleanup = MountCleanup::new(lab.root.clone());

    let w1 = lab.path("w1");
    let mut conn = readfs();
    conn.current_dir(&repo)
        .args(["cow", "connect"])
        .arg(&w1)
        .arg("--store")
        .arg(&custom_store);
    let out = env(&lab, &mut conn).output().unwrap();
    assert!(out.status.success(), "{out:?}");
    let said = json(&out);
    let w1_path = PathBuf::from(said["path"].as_str().unwrap());
    let w1_layer = PathBuf::from(said["layer"].as_str().unwrap());
    let w1_lower = PathBuf::from(said["lower"].as_str().unwrap());
    cleanup.layers.push(w1_layer.clone());
    cow_unmount(&lab, &w1_layer);

    let outside = lab.path("outside-cwd");
    std::fs::create_dir_all(&outside).unwrap();
    let foreign_layer = lab.path("foreign-layer");
    std::fs::create_dir_all(&foreign_layer).unwrap();

    // 1. 仓外无 `--repo`，经自定义 store 下的 `<store>/.repo` 查到仓库，拒绝 `cow mount` 顶替（C11 #3）。
    let mut steal_mount = readfs();
    steal_mount
        .current_dir(&outside)
        .args(["cow", "mount", "--lower"])
        .arg(&w1_lower)
        .arg("--layer")
        .arg(&foreign_layer)
        .arg("--mountpoint")
        .arg(&w1_path);
    let out_m = env(&lab, &mut steal_mount).output().unwrap();
    assert_eq!(json(&out_m)["error"], "conflict", "C11 #3：{out_m:?}");

    // 2. `cow run --mountpoint` 同样调用统一核对并报 conflict（C11 #5）。
    let mut steal_run = readfs();
    steal_run
        .current_dir(&outside)
        .args(["cow", "run", "--lower"])
        .arg(&w1_lower)
        .arg("--layer")
        .arg(&foreign_layer)
        .arg("--mountpoint")
        .arg(&w1_path)
        .args(["--", "true"]);
    let out_r = env(&lab, &mut steal_run).output().unwrap();
    assert_eq!(json(&out_r)["error"], "conflict", "C11 #5：{out_r:?}");

    // 3. `Mount::cow_at` 库入口同样拒绝异层顶替（C11 #5）。
    let err = Mount::cow_at(&w1_lower, &foreign_layer, &w1_path)
        .err()
        .unwrap();
    assert_eq!(err.code, "conflict", "{}", err.message);
    assert!(!mounted(&w1_path));
}

/// C1 #2 & #4 & C13：
/// - `cow run --mountpoint /tmp/alt` 只写活记录，不覆盖工作树“家”挂载点，不建 `<layer>/mountpoint`；
/// - 活 `Mount` 在线换下层后，`Mount::lower()` 与 `Mount::translate()` 实时反映新下层。
#[test]
fn temp_mount_preserves_home_and_live_mount_tracks_online_swap() {
    if !fuse_or_skip("temp_mount_preserves_home_and_live_mount_tracks_online_swap") {
        return;
    }
    let lab = Scratch::new("id-c1-live");
    let repo = init_cow_repo(&lab);
    let mut cleanup = MountCleanup::new(lab.root.clone());
    let w1 = cow_connect(&lab, &repo, &lab.path("w1"), &mut cleanup);
    cow_unmount(&lab, &w1.layer);

    // 临时挂到 /alt 目录跑一次 `cow run --mountpoint`：不写 `<layer>/mountpoint`，结束后“家”仍是 `w1.path`。
    let alt = lab.path("alt-mp");
    let mut run_alt = readfs();
    run_alt
        .current_dir(&repo)
        .args(["cow", "run", "--layer"])
        .arg(&w1.layer)
        .arg("--mountpoint")
        .arg(&alt)
        .args(["--", "cat", "other.txt"]);
    let out = env(&lab, &mut run_alt).output().unwrap();
    assert!(out.status.success(), "{out:?}");
    assert!(!w1.layer.join("mountpoint").exists());
    assert_eq!(
        aigit_readfs::read_mountpoint(&w1.layer).unwrap(),
        Some(w1.path.clone()),
        "C1 #2：临时挂载绝不能覆盖工作树家挂载点"
    );

    // C1 #4 & C13：活 `Mount` 在线 `swap` 后 `lower()` 与 `translate()` 立即返回新下层。
    lab.write("lo1/a.txt", "1\n");
    lab.write("lo2/a.txt", "2\n");
    let lo1 = lab.path("lo1").canonicalize().unwrap();
    let lo2 = lab.path("lo2").canonicalize().unwrap();
    let layer = lab.path("live-swap-layer");
    let mount = Mount::cow_at(&lo1, &layer, lab.path("live-swap-mp")).unwrap();
    assert_eq!(mount.lower(), Some(lo1.clone()));
    assert_eq!(
        mount.translate(&lo1.join("a.txt")),
        Some(mount.mountpoint().join("a.txt"))
    );

    aigit_readfs::swap(&layer, &lo2, None, &[PathBuf::from("a.txt")]).unwrap();
    assert_eq!(
        mount.lower(),
        Some(lo2.clone()),
        "C1 #4：lower() 应实时反映新下层"
    );
    assert_eq!(
        mount.translate(&lo2.join("a.txt")),
        Some(mount.mountpoint().join("a.txt")),
        "C1 #4：translate() 应实时映射到新下层"
    );
    assert_eq!(mount.translate(&lo1.join("a.txt")), None);
    mount.unmount().unwrap();
}

/// M16：`worktree.useRelativePaths = true` 全链路正常；仓外按路径 `cow unmount <死挂载>` 顺手清理。
#[test]
fn relative_worktree_paths_and_out_of_repo_dead_unmount() {
    if !fuse_or_skip("relative_worktree_paths_and_out_of_repo_dead_unmount") {
        return;
    }
    let lab = Scratch::new("id-m16");
    let repo = init_cow_repo(&lab);
    git(
        &lab,
        &repo,
        &["config", "worktree.useRelativePaths", "true"],
    );

    let mut cleanup = MountCleanup::new(lab.root.clone());
    let w2 = cow_connect(&lab, &repo, &lab.path("w2"), &mut cleanup);
    let dot_git = std::fs::read_to_string(w2.layer.join("tree/.git")).unwrap();
    assert!(dot_git.contains("gitdir:"), "{dot_git}");

    let mut um = readfs();
    um.current_dir(&repo).args(["cow", "unmount"]).arg(&w2.path);
    assert!(env(&lab, &mut um).output().unwrap().status.success());
    assert!(!mounted(&w2.path));

    // 按工作目录路径重挂后强杀，再从仓外按路径 `cow unmount` 清理。
    // 持全局 clean 锁，避免并发的全局 `aigit-readfs clean` 抢先卸掉死挂载。
    let _clean_lock = global_clean_lock();
    let mut remount = readfs();
    remount
        .current_dir(&repo)
        .args(["cow", "mount"])
        .arg(&w2.path)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let mut proc = env(&lab, &mut remount).spawn().unwrap();
    use std::io::BufRead;
    let mut line = String::new();
    std::io::BufReader::new(proc.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    assert!(mounted(&w2.path));
    proc.kill().unwrap();
    proc.wait().unwrap();
    wait_until("dead mount", Duration::from_secs(5), || {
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
    assert!(dead_out.status.success(), "{dead_json}");
    assert_eq!(dead_json["cleaned"], true, "{dead_json}");
    assert!(!mounted(&w2.path));
}
