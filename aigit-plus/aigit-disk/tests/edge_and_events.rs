//! 残留 trash、跨文件系统、软链接缓存、事件门槛、并发锁与自动一整条（方案第 6、7、9 条）。

mod common;
use aigit_plugin_kit::fsutil;
use aigit_plugin_kit::platform;
use aigit_plugin_kit::testing::wait_for_ok;
use common::{Lab, collect_git_trace, make_tagged_cache};
use serde_json::json;
use std::fs;
use std::path::{Path, PathBuf};

#[test]
fn empties_leftover_trash_and_leaves_worktree_clean() {
    let lab = Lab::new("trash-recovery");
    let wt = lab.connect("wt-clean");
    let cache = make_tagged_cache(&wt, "target", 20_000, 8_192);

    // 模拟上一圈清到一半被杀，在 trash/ 里留下残留目录。
    let trash_dir = lab.data_dir().join("disk/trash");
    let leftover = trash_dir.join("killed-halfway");
    fs::create_dir_all(leftover.join("sub")).unwrap();
    fs::write(leftover.join("sub/half.bin"), b"partial").unwrap();

    let r = lab.disk(&["clean", "--json"]);
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    assert!(!leftover.exists(), "leftover trash must be emptied");
    assert!(!cache.exists());

    // 工作目录里不能多出改名残留，git status 和 aigit status 干净。
    assert_eq!(lab.git(&wt, &["status", "--porcelain"]), "");
    let st = lab.aigit(&wt, &["status"]);
    assert!(
        st["status"].is_null(),
        "aigit status should have no change: {st}"
    );
}

#[cfg(unix)]
#[test]
fn symlink_cache_root_is_untouched_and_reported_as_link() {
    use common::set_tree_age;
    let lab = Lab::new("symlink-cache");
    let wt = lab.connect("wt-link");

    // 仓库外面的真实目录，带 CACHEDIR.TAG。
    let external = lab.root.join("external-real-cache");
    fs::create_dir_all(&external).unwrap();
    fs::write(external.join("CACHEDIR.TAG"), common::TAG_LINE).unwrap();
    fs::write(external.join("precious.txt"), "do-not-delete").unwrap();
    set_tree_age(&external, 20_000);

    // 工作目录里的软链接缓存 + 中心数据目录里的软链接缓存。
    let wt_link = wt.join("link_cache");
    std::os::unix::fs::symlink(&external, &wt_link).unwrap();
    let center_owner = lab.data_dir().join("other");
    fs::create_dir_all(&center_owner).unwrap();
    let center_link = center_owner.join("link_target");
    std::os::unix::fs::symlink(&external, &center_link).unwrap();

    let res = lab.disk(&["clean", "--now", "--json"]);
    assert_eq!(res.code, 0, "{} {}", res.out, res.err);
    assert!(
        res.json["cleaned"].as_array().unwrap().is_empty(),
        "{}",
        res.out
    );
    let kept = res.json["kept"].as_array().unwrap();
    assert_eq!(
        kept.len(),
        2,
        "both worktree and center symlink caches must be reported: {kept:?}"
    );
    for k in kept {
        assert_eq!(k["verdict"], "keep");
        assert_eq!(k["reason"], "link");
    }
    assert!(wt_link.symlink_metadata().unwrap().file_type().is_symlink());
    assert!(
        center_link
            .symlink_metadata()
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(
        fs::read_to_string(external.join("precious.txt")).unwrap(),
        "do-not-delete"
    );
}

#[test]
fn cross_filesystem_cache_is_removed_in_place() {
    let lab = Lab::new("cross-fs");
    let shm = Path::new("/dev/shm");
    if !shm.is_dir() {
        eprintln!("跳过跨文件系统测试：/dev/shm 不存在");
        return;
    }
    let repo_fs = platform::fs_space(&lab.repo()).unwrap().fs_id;
    let shm_fs = match platform::fs_space(shm) {
        Ok(sp) => sp.fs_id,
        Err(e) => {
            eprintln!("跳过跨文件系统测试：无法查询 /dev/shm：{e}");
            return;
        }
    };
    if repo_fs == shm_fs {
        eprintln!("跳过跨文件系统测试：/dev/shm 与临时目录在同一文件系统（fs_id={repo_fs}）");
        return;
    }

    let shm_wt = shm.join(format!("aigit-disk-xfs-{}", std::process::id()));
    let _ = fs::remove_dir_all(&shm_wt);
    struct ShmCleanup(PathBuf);
    impl Drop for ShmCleanup {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    let _guard = ShmCleanup(shm_wt.clone());

    lab.git(
        &lab.repo(),
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "xfs-wt",
            shm_wt.to_str().unwrap(),
        ],
    );
    let cache = make_tagged_cache(&shm_wt, "target", 20_000, 16_384);

    let res = lab.disk(&["clean", "--json"]);
    assert_eq!(res.code, 0, "{} {}", res.out, res.err);
    assert_eq!(
        res.json["cleaned"].as_array().unwrap().len(),
        1,
        "{}",
        res.out
    );
    assert!(
        res.json["failed"].as_array().unwrap().is_empty(),
        "{}",
        res.out
    );
    assert!(!cache.exists(), "cross-fs cache must be deleted in place");

    // 卸载 worktree 记录后再让 Drop 删目录。
    let _ = lab.git_try(
        &lab.repo(),
        &["worktree", "remove", "--force", shm_wt.to_str().unwrap()],
    );
}

#[test]
fn concurrent_lock_exits_busy_immediately() {
    let lab = Lab::new("busy-lock");
    let lock_path = lab.data_dir().join("disk/lock");
    let _held = fsutil::try_lock_exclusive(&lock_path)
        .unwrap()
        .expect("acquire test lock");

    let r_json = lab.disk(&["clean", "--json"]);
    assert_eq!(r_json.code, 0, "{} {}", r_json.out, r_json.err);
    assert_eq!(r_json.json["ok"], true);
    assert_eq!(r_json.json["busy"], true);

    let r_text = lab.disk(&["clean"]);
    assert_eq!(r_text.code, 0);
    assert!(r_text.out.contains("另一圈正在清"), "{}", r_text.out);
}

#[test]
fn on_event_gate_skips_within_interval_and_spawns_only_when_allowed() {
    let lab = Lab::new("event-gate");
    lab.install();
    let wt = lab.connect("wt-gate");
    // 先跑一圈（清理 0 块），写好 state.json。
    let init_clean = lab.disk(&["clean", "--json"]);
    assert_eq!(init_clean.code, 0, "{} {}", init_clean.out, init_clean.err);

    // 放入一块旧缓存；在默认 interval(600s) 之内来事件且空间不紧，不应起 sweep、不应起 ls-files。
    let cache = make_tagged_cache(&wt, "target", 20_000, 8_192);
    let trace_dir = lab.root.join("trace-gate");
    fs::create_dir_all(&trace_dir).unwrap();
    let ev = [json!({"seq": 1, "kind": "version", "time": 1, "change": null, "data": {}})];
    let out = lab.on_event_env(&ev, &[("GIT_TRACE2_EVENT", trace_dir.to_str().unwrap())]);
    assert_eq!(out.code, 0, "{} {}", out.out, out.err);

    let gits = collect_git_trace(&trace_dir);
    assert!(
        !gits.iter().any(|c| c == "ls-files" || c == "worktree"),
        "interval 内不应扫工作目录：{gits:?}"
    );
    assert!(
        gits.len() <= 1,
        "门槛判断最多应起 1 次 git config，实际起了 {} 次：{gits:?}",
        gits.len()
    );
    assert!(cache.exists(), "interval 内未触发 sweep，缓存应仍在");

    // 即使空间紧（minFree=100%），因为上一圈 cleaned == 0，照样等 interval，不触发 sweep！
    lab.config_set("aigit-disk.minFree", "100%");
    let trace_dir2 = lab.root.join("trace-gate-tight-zero");
    fs::create_dir_all(&trace_dir2).unwrap();
    let out2 = lab.on_event_env(&ev, &[("GIT_TRACE2_EVENT", trace_dir2.to_str().unwrap())]);
    assert_eq!(out2.code, 0, "{} {}", out2.out, out2.err);
    let gits2 = collect_git_trace(&trace_dir2);
    assert!(!gits2.iter().any(|c| c == "ls-files"), "{gits2:?}");
    assert!(cache.exists());

    // 现在先把 interval 留大，让上一圈清出 1 块（cleaned == 1）并处于空间紧状态：
    // 紧接着再放入第二块旧缓存并触发 on-event，此时“空间紧 + 上一圈清出过东西”应立刻不等 interval 触发 sweep！
    let c1 = make_tagged_cache(&wt, "target", 20_000, 8_192);
    let run1 = lab.disk(&["clean", "--json"]).json;
    assert_eq!(run1["cleaned"].as_array().unwrap().len(), 1);
    assert!(!c1.exists());

    let c2 = make_tagged_cache(&wt, "target", 20_000, 8_192);
    let out3 = lab.on_event_env(&ev, &[]);
    assert_eq!(out3.code, 0, "{} {}", out3.out, out3.err);
    wait_for_ok(
        "空间紧且上一圈清出过东西时脱开 sweep 清掉 c2",
        || {
            if !c2.exists() {
                Ok(())
            } else {
                Err("c2 still exists")
            }
        },
    );
}

#[test]
fn end_to_end_auto_sweep_triggered_by_real_aigit_event() {
    let lab = Lab::new("e2e-auto");
    lab.install();
    let wt = lab.connect("wt-auto");
    let cache = make_tagged_cache(&wt, "target", 20_000, 16_384);

    // 尚无 state.json；做一次真实的 aigit publish 产生 version 事件，并投递事件。
    lab.write(&wt, "hello.txt", "world\n");
    lab.aigit(&wt, &["publish"]);
    lab.deliver();

    // 等待脱开的 aigit-disk sweep 跑完把旧缓存清掉并写出 state.json。
    wait_for_ok("自动 sweep 清掉旧缓存并写状态", || {
        if !cache.exists() && lab.data_dir().join("disk/state.json").is_file() {
            Ok(())
        } else {
            Err(format!(
                "cache_exists={}, state_exists={}",
                cache.exists(),
                lab.data_dir().join("disk/state.json").is_file()
            ))
        }
    });

    let st = lab.disk(&["status", "--json"]).json;
    assert_eq!(st["last"]["cleaned"], 1, "{st}");
    assert!(st["last"]["freed"].as_u64().unwrap() > 0, "{st}");
}
