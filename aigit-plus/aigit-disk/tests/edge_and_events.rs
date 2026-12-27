//! 残留 trash、跨文件系统、软链接缓存、事件门槛、并发锁与自动一整条（方案第 6、7、9 条）。

#[cfg(unix)]
use crate::common;
use crate::common::{Lab, collect_git_trace, make_tagged_cache};
use aigit_plugin_kit::fsutil;
use aigit_plugin_kit::platform;
use aigit_plugin_kit::testing::wait_for_ok;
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

    let res = if platform::supports_process_table() {
        lab.disk(&["clean", "--now", "--json"])
    } else {
        // Without a process table, ordinary clean still
        // reports structural symlink protection, while --now is unsupported.
        let now = lab.disk(&["clean", "--now", "--json"]);
        assert_ne!(now.code, 0, "{} {}", now.out, now.err);
        assert_eq!(now.json["error"], "unsupported", "{}", now.out);
        lab.disk(&["clean", "--json"])
    };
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
fn cross_filesystem_cache_cleans_in_place_without_following_symlinks() {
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

    let outside = lab.root.join("outside-xfs-victim");
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("precious.txt"), "must-stay").unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&outside, cache.join("escape")).unwrap();
        // 新建符号链接自身的 mtime 为当前时间，idle=0 让本次清理直接触及跨设备原地删。
        lab.config_set("aigit-disk.idle", "0");
    }

    let res = lab.disk(&["clean", "--json"]);
    assert_eq!(res.code, 0, "{} {}", res.out, res.err);
    assert_eq!(
        res.json["cleaned"].as_array().unwrap().len(),
        1,
        "cross-fs cache should clean in-place safely: {}",
        res.out
    );
    assert!(
        res.json["failed"].as_array().unwrap().is_empty(),
        "{}",
        res.out
    );
    assert!(!cache.exists(), "cross-fs cache should be removed");
    assert_eq!(
        fs::read_to_string(outside.join("precious.txt")).unwrap(),
        "must-stay"
    );

    let state_raw = fs::read_to_string(lab.data_dir().join("disk/state.json")).unwrap();
    let state: serde_json::Value = serde_json::from_str(&state_raw).unwrap();
    assert_eq!(state["last"]["cleaned"], 1, "{state}");
    assert_eq!(state["caches"]["count"], 0, "{state}");
    assert_eq!(state["caches"]["bytes"], 0, "{state}");
    assert!(state["failures"].as_object().unwrap().is_empty(), "{state}");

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

    let log_path = lab.data_dir().join("disk/sweep.log");
    let before_log = fs::read(&log_path).unwrap();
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

    if !platform::supports_process_table() {
        let st = lab.disk(&["status", "--json"]).json;
        assert_eq!(st["auto"]["on"], false, "{st}");
        assert!(st["auto"]["why"].as_str().is_some(), "{st}");
        assert!(
            fs::read(&log_path).unwrap() == before_log,
            "unsupported platforms must not start an automatic sweep"
        );
        return;
    }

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
fn completion_events_clean_unused_recent_caches_without_waiting_for_interval() {
    if !platform::supports_process_table() {
        return;
    }
    let lab = Lab::new("completion-event");
    lab.install();
    let wt = lab.connect("wt-complete");
    let initial = lab.disk(&["clean", "--json"]);
    assert_eq!(initial.code, 0, "{} {}", initial.out, initial.err);

    let lock = lab.data_dir().join("disk/lock");
    for kind in ["closed", "landed"] {
        let cache = make_tagged_cache(&wt, "target", 0, 8_192);
        let event = [json!({"seq": 1, "kind": kind, "time": 1, "change": null, "data": {}})];
        let out = lab.on_event_env(&event, &[]);
        assert_eq!(out.code, 0, "{} {}", out.out, out.err);
        wait_for_ok(&format!("{kind} event clears the unused cache"), || {
            if cache.exists() {
                Err("cache still exists")
            } else if fsutil::probe_lock_busy(&lock).expect("probe sweep lock") {
                Err("sweep has not completed")
            } else {
                Ok(())
            }
        });
    }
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

    if !platform::supports_process_table() {
        let st = lab.disk(&["status", "--json"]).json;
        assert_eq!(st["auto"]["on"], false, "{st}");
        assert!(st["auto"]["why"].as_str().is_some(), "{st}");
        assert!(
            cache.exists(),
            "automatic cleanup is disabled without a process table"
        );
        assert!(!lab.data_dir().join("disk/state.json").exists());
        assert!(!lab.data_dir().join("disk/sweep.log").exists());
        return;
    }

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

#[test]
fn round_failure_waits_interval_alarms_at_three_and_clears_on_recovery() {
    let lab = Lab::new("round-fail");
    lab.install();
    if !platform::supports_process_table() {
        let st = lab.disk(&["status", "--json"]).json;
        assert_eq!(st["auto"]["on"], false, "{st}");
        let sweep = lab.sweep();
        assert_eq!(sweep.code, 0, "{} {}", sweep.out, sweep.err);
        assert!(
            sweep.out.is_empty(),
            "unsupported automatic sweep is silent"
        );
        assert!(!lab.data_dir().join("disk/state.json").exists());
        return;
    }
    let wt = lab.connect("wt-fail");
    let state_path = lab.data_dir().join("disk/state.json");

    // 写坏工作目录的 git index，让该目录的 git ls-files 必然失败。
    let idx_path = wt.join(lab.git(&wt, &["rev-parse", "--git-path", "index"]));
    let orig_idx = fs::read(&idx_path).unwrap();
    fs::write(&idx_path, b"BROKEN-INDEX").unwrap();

    // 手动 clean 失败不记 round_failure；锁忙（Busy）也不算失败。
    assert_ne!(lab.disk(&["clean", "--json"]).code, 0);
    assert!(!state_path.exists());
    let lock = fsutil::try_lock_exclusive(&lab.data_dir().join("disk/lock"))
        .unwrap()
        .expect("acquire lock");
    assert_eq!(lab.sweep().code, 0);
    assert!(!state_path.exists());
    drop(lock);

    // 第 1 次失败：退出码非 0，写下 round_failure，但不出警报；last/caches 仍为 null。
    assert_ne!(lab.sweep().code, 0);
    let st1 = lab.disk(&["status", "--json"]).json;
    assert_eq!(st1["alarms"].as_array().unwrap().len(), 0, "{st1}");
    assert!(st1["last"].is_null() && st1["caches"].is_null(), "{st1}");
    let sf1: serde_json::Value = serde_json::from_slice(&fs::read(&state_path).unwrap()).unwrap();
    assert_eq!(sf1["round_failure"]["count"], 1, "{sf1}");
    let first_since = sf1["round_failure"]["since"].as_i64().unwrap();

    // 失败一次后在 interval 内喂 on-event：不起新的一圈。
    let log_path = lab.data_dir().join("disk/sweep.log");
    let before_log = fs::read(&log_path).unwrap();
    let trace_dir = lab.root.join("trace-after-fail");
    fs::create_dir_all(&trace_dir).unwrap();
    let ev = [json!({"seq": 1, "kind": "version", "time": 1, "change": null, "data": {}})];
    let ev_out = lab.on_event_env(&ev, &[("GIT_TRACE2_EVENT", trace_dir.to_str().unwrap())]);
    assert_eq!(ev_out.code, 0, "{} {}", ev_out.out, ev_out.err);
    let gits = collect_git_trace(&trace_dir);
    assert!(
        !gits.iter().any(|c| c == "ls-files" || c == "worktree"),
        "失败后 interval 内不应重起 sweep：{gits:?}"
    );
    assert_eq!(fs::read(&log_path).unwrap(), before_log);

    // 第 2 次失败：仍不出警报；第 3 次失败：出不带 dir 的 clean_failed，aigit status 可见。
    assert_ne!(lab.sweep().code, 0);
    assert_eq!(
        lab.disk(&["status", "--json"]).json["alarms"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
    assert_ne!(lab.sweep().code, 0);
    let st3 = lab.disk(&["status", "--json"]).json;
    let alarms = st3["alarms"].as_array().unwrap();
    assert_eq!(alarms.len(), 1, "{st3}");
    assert_eq!(alarms[0]["kind"], "clean_failed");
    assert!(
        alarms[0].get("dir").is_none(),
        "整圈失败不应带 dir：{}",
        alarms[0]
    );
    assert!(
        alarms[0]["text"]
            .as_str()
            .unwrap()
            .starts_with("连着 3 圈没清成："),
        "{}",
        alarms[0]
    );
    assert_eq!(alarms[0]["since"], first_since);

    let core_txt = lab.run(&lab.repo(), &["status"], None);
    assert_eq!(core_txt.code, 0, "{} {}", core_txt.out, core_txt.err);
    assert!(
        core_txt.out.contains("连着 3 圈没清成："),
        "aigit status 应显示整圈失败警报：\n{}",
        core_txt.out
    );

    // 修好后再跑一圈：退出码 0，警报消失，state.json 里不再有 round_failure。
    fs::write(&idx_path, &orig_idx).unwrap();
    let ok_sweep = lab.sweep();
    assert_eq!(ok_sweep.code, 0, "{} {}", ok_sweep.out, ok_sweep.err);
    let st_ok = lab.disk(&["status", "--json"]).json;
    assert_eq!(st_ok["alarms"].as_array().unwrap().len(), 0, "{st_ok}");
    let sf_ok: serde_json::Value = serde_json::from_slice(&fs::read(&state_path).unwrap()).unwrap();
    assert!(
        sf_ok.get("round_failure").is_none(),
        "恢复后 state.json 不应保留 round_failure：{sf_ok}"
    );
}

#[test]
fn corrupted_state_json_reports_status_error_and_auto_sweep_recovers() {
    let lab = Lab::new("corrupt-state");
    lab.install();
    let state_path = lab.data_dir().join("disk/state.json");
    fs::create_dir_all(state_path.parent().unwrap()).unwrap();
    fs::write(&state_path, b"{not-valid-json").unwrap();

    // status 给出能看懂的 state 错误。
    let st_json = lab.disk(&["status", "--json"]);
    assert_ne!(st_json.code, 0);
    assert_eq!(st_json.json["ok"], false);
    assert_eq!(st_json.json["error"], "state");
    assert!(
        st_json.json["message"]
            .as_str()
            .unwrap_or("")
            .contains("state.json"),
        "{}",
        st_json.out
    );
    let st_txt = lab.disk(&["status"]);
    assert_ne!(st_txt.code, 0);
    assert!(st_txt.err.contains("state.json"), "{}", st_txt.err);

    // 喂 on-event 触发自动一圈：照常跑完并重写好 state.json。
    let ev = [json!({"seq": 1, "kind": "version", "time": 1, "change": null, "data": {}})];
    let ev_out = lab.on_event_env(&ev, &[]);
    assert_eq!(ev_out.code, 0, "{} {}", ev_out.out, ev_out.err);
    if !platform::supports_process_table() {
        let still_broken = lab.disk(&["status", "--json"]);
        assert_ne!(still_broken.code, 0);
        assert_eq!(still_broken.json["error"], "state", "{}", still_broken.out);
        assert_eq!(fs::read(&state_path).unwrap(), b"{not-valid-json");
        assert!(!lab.data_dir().join("disk/sweep.log").exists());
        return;
    }
    wait_for_ok("损坏的 state.json 被自动 sweep 重写好", || {
        let st = lab.disk(&["status", "--json"]);
        if st.code == 0 && st.json["ok"] == true && st.json["last"].is_object() {
            Ok(())
        } else {
            Err(format!("code={} out={} err={}", st.code, st.out, st.err))
        }
    });
}
