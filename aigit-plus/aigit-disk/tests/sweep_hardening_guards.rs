//! 回归测试（二期加固）：
//! - 回滚遇到普通文件、软链接、空目录、消失父目录时不覆盖且全数保全至持久 `preserved/`；
//! - 杀进程遗留的 `staging/` 条目在后续 `sweep`/`clean`/`prune` 中不被清空；
//! - 复核后及删除中途替换叶子条目（普通文件/软链接）时保留替换物且不触及外部目标；
//! - `disk/lock`、`disk/state.json` 软链接失败关闭且不触及外部目标；
//! - `prune` 遇到不安全 `trash`/`staging` 路径明确返回错误不静默吞掉；
//! - 部分清理后遇并发变化返回 `busy` 且已处理项准确落入输出与 `state.json`；
//! - 移动后工作目录根有活跃 `cwd` 进程时保留并回滚缓存；
//! - 非 Linux 平台写盘命令明确返回 `unsupported` 且不建锁/staging/state，只读与 dry-run 可用。

mod common;

#[cfg(target_os = "linux")]
mod linux_guards {
    use super::common::{DISK, Lab, Out, make_tagged_cache, set_tree_age};
    use aigit_plugin_kit::platform::{self, ProcessGroupChild};
    use aigit_plugin_kit::{fsutil, testing::wait_for_ok};
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::sync::atomic::{AtomicU64, Ordering};

    struct ChildGuard(ProcessGroupChild);

    impl Drop for ChildGuard {
        fn drop(&mut self) {
            let _ = self.0.kill_tree();
        }
    }

    fn paused_at<T>(lab: &Lab, args: &[&str], point: &str, change: impl FnOnce() -> T) -> (Out, T) {
        static GATE_SEQ: AtomicU64 = AtomicU64::new(0);
        let gate = lab.root.join(format!(
            "hgate-{}-{}",
            point,
            GATE_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&gate).unwrap();
        let spec = format!("{point}:{}", gate.display());
        std::thread::scope(|scope| {
            let child = scope.spawn(|| {
                lab.exec(
                    DISK,
                    &lab.repo(),
                    args,
                    &[
                        ("AIGIT_EXE", lab.aigit.to_str().unwrap()),
                        ("AIGIT_DISK_TEST_PAUSE", &spec),
                    ],
                    None,
                )
            });
            wait_for_ok("清理已到达并发屏障", || {
                gate.join("reached")
                    .exists()
                    .then_some(())
                    .ok_or("等待屏障")
            });
            assert_eq!(
                fsutil::probe_lock_busy(&lab.data_dir().join("disk/lock")).unwrap(),
                point != "before_sweep_lock"
            );
            let res = change();
            fs::write(gate.join("go"), b"1").unwrap();
            (child.join().unwrap(), res)
        })
    }

    fn assert_busy_without_failure(out: &Out, lab: &Lab) {
        assert_eq!(out.code, 0, "{} {}", out.out, out.err);
        assert_eq!(out.json["busy"], true, "{}", out.out);
        if let Ok(state) = fs::read_to_string(lab.data_dir().join("disk/state.json")) {
            let json: serde_json::Value = serde_json::from_str(&state).unwrap();
            assert!(json.get("round_failure").is_none(), "{json}");
        }
    }

    fn single_child(dir: &Path) -> PathBuf {
        let entries: Vec<PathBuf> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        assert_eq!(
            entries.len(),
            1,
            "expected 1 entry in {}: {entries:?}",
            dir.display()
        );
        entries.into_iter().next().unwrap()
    }

    fn assert_dir_empty_or_absent(dir: &Path) {
        assert!(
            !dir.exists() || fs::read_dir(dir).unwrap().count() == 0,
            "expected empty dir: {}",
            dir.display()
        );
    }

    #[test]
    fn rollback_never_overwrites_file_symlink_empty_dir_or_missing_parent() {
        #[derive(Clone, Copy)]
        enum Obstruction {
            RegularFile,
            Symlink,
            EmptyDir,
            MissingParent,
        }

        for (tag, kind) in [
            ("file", Obstruction::RegularFile),
            ("symlink", Obstruction::Symlink),
            ("empty-dir", Obstruction::EmptyDir),
            ("missing-parent", Obstruction::MissingParent),
        ] {
            let lab = Lab::new(&format!("rollback-{tag}"));
            let wt = lab.connect("worker");
            let cache = match kind {
                Obstruction::MissingParent => {
                    lab.write(&wt, "sub/keep.txt", "tracked\n");
                    lab.git(&wt, &["add", "sub/keep.txt"]);
                    make_tagged_cache(&wt, "sub/target", 20_000, 4096)
                }
                _ => make_tagged_cache(&wt, "target", 20_000, 4096),
            };
            let staging = lab.data_dir().join("disk/staging");
            let preserved_dir = lab.data_dir().join("disk/preserved");
            let outside_secret = lab.root.join("outside-secret.txt");
            fs::write(&outside_secret, "secret-untouched").unwrap();

            let (out, empty_dir_id) = paused_at(
                &lab,
                &["clean", "--now", "--json"],
                "after_cache_rename_before_verify",
                || {
                    let staged = single_child(&staging);
                    fs::write(staged.join("debug/artifact.bin"), b"modified-staged").unwrap();
                    match kind {
                        Obstruction::RegularFile => {
                            fs::write(&cache, b"user-replacement-file").unwrap();
                            None
                        }
                        Obstruction::Symlink => {
                            std::os::unix::fs::symlink(&outside_secret, &cache).unwrap();
                            None
                        }
                        Obstruction::EmptyDir => {
                            fs::create_dir(&cache).unwrap();
                            Some(platform::file_identity(&cache).unwrap())
                        }
                        Obstruction::MissingParent => {
                            fs::remove_dir_all(cache.parent().unwrap()).unwrap();
                            None
                        }
                    }
                },
            );

            assert_busy_without_failure(&out, &lab);
            assert_dir_empty_or_absent(&staging);

            match kind {
                Obstruction::RegularFile => {
                    assert_eq!(fs::read(&cache).unwrap(), b"user-replacement-file");
                }
                Obstruction::Symlink => {
                    assert!(cache.symlink_metadata().unwrap().file_type().is_symlink());
                    assert_eq!(
                        fs::read_to_string(&outside_secret).unwrap(),
                        "secret-untouched"
                    );
                }
                Obstruction::EmptyDir => {
                    assert_eq!(platform::file_identity(&cache), empty_dir_id);
                    assert_eq!(fs::read_dir(&cache).unwrap().count(), 0);
                }
                Obstruction::MissingParent => {
                    assert!(!cache.parent().unwrap().exists());
                }
            }

            let saved = single_child(&preserved_dir);
            assert_eq!(
                fs::read(saved.join("debug/artifact.bin")).unwrap(),
                b"modified-staged",
                "{tag}: preserved content mismatch"
            );

            // 后续 clean / sweep / prune 均不得清空 preserved/。
            assert_eq!(lab.disk(&["clean", "--now", "--json"]).code, 0);
            assert_eq!(lab.sweep().code, 0);
            assert_eq!(lab.disk(&["prune", "--expire", "now", "--json"]).code, 0);
            assert_eq!(
                fs::read(saved.join("debug/artifact.bin")).unwrap(),
                b"modified-staged",
                "{tag}: preserved entry must survive subsequent rounds"
            );
        }
    }

    #[test]
    fn killed_process_staging_entry_is_preserved_across_clean_sweep_and_prune() {
        let lab = Lab::new("killed-staging-preserve");
        lab.config_set("aigit-disk.minFree", "0%");
        let wt = lab.connect("worker");
        let cache = make_tagged_cache(&wt, "target", 20_000, 4096);
        let staging = lab.data_dir().join("disk/staging");
        let preserved = lab.data_dir().join("disk/preserved");

        let killed = lab.exec(
            DISK,
            &lab.repo(),
            &["clean", "--now"],
            &[
                ("AIGIT_EXE", lab.aigit.to_str().unwrap()),
                ("AIGIT_DISK_FAILPOINT", "after_cache_rename"),
            ],
            None,
        );
        assert_eq!(killed.code, 99, "{} {}", killed.out, killed.err);
        assert_eq!(fs::read_dir(&staging).unwrap().count(), 1);
        assert!(!cache.exists());
        assert!(!lab.data_dir().join("disk/state.json").exists());

        assert_eq!(lab.sweep().code, 0);
        assert_dir_empty_or_absent(&staging);
        let saved = single_child(&preserved);
        assert_eq!(
            fs::metadata(saved.join("debug/artifact.bin"))
                .unwrap()
                .len(),
            4096
        );

        assert_eq!(lab.disk(&["clean", "--now", "--json"]).code, 0);
        assert_eq!(lab.disk(&["prune", "--expire", "now", "--json"]).code, 0);
        assert_eq!(
            fs::metadata(saved.join("debug/artifact.bin"))
                .unwrap()
                .len(),
            4096
        );
    }

    #[test]
    fn leaf_replaced_after_verify_and_mid_delete_preserves_replacement_and_symlink_target() {
        for as_symlink in [false, true] {
            let tag = if as_symlink { "pre-link" } else { "pre-file" };
            let lab = Lab::new(&format!("leaf-{tag}"));
            let cache = make_tagged_cache(&lab.repo(), "target", 20_000, 4096);
            let staging = lab.data_dir().join("disk/staging");
            let outside = lab.root.join("outside-secret.txt");
            fs::write(&outside, "outside-must-survive").unwrap();

            let out = paused_at(
                &lab,
                &["clean", "--now", "--json"],
                "after_verify_before_delete",
                || {
                    let staged = single_child(&staging);
                    let leaf = staged.join("debug/artifact.bin");
                    fs::remove_file(&leaf).unwrap();
                    if as_symlink {
                        std::os::unix::fs::symlink(&outside, &leaf).unwrap();
                    } else {
                        fs::write(&leaf, b"fresh-leaf-pre").unwrap();
                    }
                },
            )
            .0;

            assert_busy_without_failure(&out, &lab);
            assert_dir_empty_or_absent(&staging);
            let restored = cache.join("debug/artifact.bin");
            if as_symlink {
                assert!(
                    restored
                        .symlink_metadata()
                        .unwrap()
                        .file_type()
                        .is_symlink()
                );
                assert_eq!(
                    fs::read_to_string(&outside).unwrap(),
                    "outside-must-survive"
                );
            } else {
                assert_eq!(fs::read(&restored).unwrap(), b"fresh-leaf-pre");
            }
        }

        for as_symlink in [false, true] {
            let tag = if as_symlink { "mid-link" } else { "mid-file" };
            let lab = Lab::new(&format!("leaf-{tag}"));
            let cache = make_tagged_cache(&lab.repo(), "target", 20_000, 4096);
            fs::write(cache.join("debug/second.bin"), vec![b's'; 1024]).unwrap();
            set_tree_age(&cache, 20_000);
            let staging = lab.data_dir().join("disk/staging");
            let outside = lab.root.join("outside-secret.txt");
            fs::write(&outside, "outside-must-survive").unwrap();

            let out = paused_at(
                &lab,
                &["clean", "--now", "--json"],
                "mid_verified_delete",
                || {
                    let staged = single_child(&staging);
                    let leaf = staged.join("debug/second.bin");
                    fs::remove_file(&leaf).unwrap();
                    if as_symlink {
                        std::os::unix::fs::symlink(&outside, &leaf).unwrap();
                    } else {
                        fs::write(&leaf, b"fresh-leaf-mid").unwrap();
                    }
                },
            )
            .0;

            assert_busy_without_failure(&out, &lab);
            assert_dir_empty_or_absent(&staging);
            let saved = single_child(&lab.data_dir().join("disk/preserved"));
            let kept_leaf = saved.join("debug/second.bin");
            if as_symlink {
                assert!(
                    kept_leaf
                        .symlink_metadata()
                        .unwrap()
                        .file_type()
                        .is_symlink()
                );
                assert_eq!(
                    fs::read_to_string(&outside).unwrap(),
                    "outside-must-survive"
                );
            } else {
                assert_eq!(fs::read(&kept_leaf).unwrap(), b"fresh-leaf-mid");
            }
        }
    }

    #[test]
    fn symlink_disk_lock_and_state_files_fail_closed_without_touching_external_target() {
        for entry in ["lock", "state.json"] {
            let lab = Lab::new(&format!("disk-link-{entry}"));
            let wt = lab.connect("worker");
            let cache = make_tagged_cache(&wt, "target", 20_000, 4096);
            let outside = lab.root.join("outside-target.txt");
            fs::write(&outside, "do-not-overwrite").unwrap();

            let disk_dir = lab.data_dir().join("disk");
            fs::create_dir_all(&disk_dir).unwrap();
            std::os::unix::fs::symlink(&outside, disk_dir.join(entry)).unwrap();

            let out = lab.disk(&["clean", "--now", "--json"]);
            assert_ne!(out.code, 0, "{entry}: {} {}", out.out, out.err);
            assert_eq!(out.json["ok"], false, "{entry}: {}", out.out);
            assert_eq!(out.json["error"], "unsafe_path", "{entry}: {}", out.out);
            assert_eq!(fs::read_to_string(&outside).unwrap(), "do-not-overwrite");
            assert!(cache.join("debug/artifact.bin").is_file());
        }
    }

    #[test]
    fn prune_propagates_unsafe_trash_and_staging_symlink_errors() {
        for subdir in ["trash", "staging"] {
            let lab = Lab::new(&format!("prune-unsafe-{subdir}"));
            let wt = lab.connect("prune-wt");
            make_tagged_cache(&wt, "target", 20_000, 4096);

            let outside = lab.root.join(format!("outside-{subdir}"));
            fs::create_dir_all(&outside).unwrap();
            fs::write(outside.join("keep.txt"), "prune-untouched").unwrap();

            let disk_dir = lab.data_dir().join("disk");
            fs::create_dir_all(&disk_dir).unwrap();
            std::os::unix::fs::symlink(&outside, disk_dir.join(subdir)).unwrap();

            let dry = lab.disk(&["prune", "-n", "--expire", "now", "--json"]);
            assert_eq!(dry.code, 0, "{subdir}: {} {}", dry.out, dry.err);

            let real = lab.disk(&["prune", "--expire", "now", "--json"]);
            assert_ne!(real.code, 0, "{subdir}: {} {}", real.out, real.err);
            assert_eq!(real.json["ok"], false, "{subdir}: {}", real.out);
            assert_eq!(real.json["error"], "unsafe_path", "{subdir}: {}", real.out);
            assert_eq!(
                fs::read_to_string(outside.join("keep.txt")).unwrap(),
                "prune-untouched"
            );
            assert!(wt.is_dir());
        }
    }

    #[test]
    fn partial_cleanup_before_busy_records_cleaned_item_and_state_json() {
        let lab = Lab::new("partial-busy-state");
        let wt1 = lab.connect("wt-old");
        let wt2 = lab.connect("wt-new");
        let cache1 = make_tagged_cache(&wt1, "target", 30_000, 4096);
        let cache2 = make_tagged_cache(&wt2, "target", 20_000, 8192);

        let out = paused_at(
            &lab,
            &["clean", "--now", "--json"],
            "after_one_cleaned",
            || {
                fs::write(cache2.join("debug/artifact.bin"), b"changed-second").unwrap();
            },
        )
        .0;

        assert_busy_without_failure(&out, &lab);
        let cleaned = out.json["cleaned"].as_array().unwrap();
        assert_eq!(cleaned.len(), 1, "{}", out.out);
        assert!(
            cleaned[0]["path"]
                .as_str()
                .unwrap()
                .ends_with("wt-old/target"),
            "{}",
            out.out
        );
        let freed = out.json["freed"].as_u64().unwrap();
        assert!(freed > 0, "{}", out.out);
        assert!(!cache1.exists());
        assert_eq!(
            fs::read(cache2.join("debug/artifact.bin")).unwrap(),
            b"changed-second"
        );

        let state_raw = fs::read_to_string(lab.data_dir().join("disk/state.json")).unwrap();
        let state: serde_json::Value = serde_json::from_str(&state_raw).unwrap();
        assert_eq!(state["last"]["cleaned"], 1, "{state}");
        assert_eq!(state["last"]["freed"], freed, "{state}");
        assert_eq!(state["caches"]["count"], 1, "{state}");
        assert!(state["caches"]["bytes"].as_u64().unwrap() > 0, "{state}");
        assert!(state.get("round_failure").is_none(), "{state}");
    }

    #[test]
    fn active_process_cwd_in_worktree_root_protects_cache_after_move() {
        if !platform::supports_process_table() {
            return;
        }
        let lab = Lab::new("post-move-cwd-root");
        let wt = lab.connect("wt-cwd");
        let cache = make_tagged_cache(&wt, "target", 20_000, 4096);
        let wt_norm = fsutil::normalize_path(&wt);

        let (out, _sleeper) = paused_at(
            &lab,
            &["clean", "--now", "--json"],
            "after_cache_rename_before_verify",
            || {
                let (prog, args) = platform::sleep_command(60);
                let mut cmd = Command::new(&prog);
                cmd.args(&args)
                    .current_dir(&wt)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null());
                let guard = ChildGuard(ProcessGroupChild::spawn(&mut cmd).unwrap());
                let pid = guard.0.id();
                wait_for_ok("进程表已可见工作目录根 cwd 进程", || {
                    let table = platform::list_processes().ok_or("no proc table")?;
                    table
                        .procs
                        .iter()
                        .any(|p| p.pid == pid && p.cwd.as_deref() == Some(wt_norm.as_path()))
                        .then_some(())
                        .ok_or("等待 cwd 进程就绪")
                });
                guard
            },
        );

        assert_busy_without_failure(&out, &lab);
        assert!(cache.join("debug/artifact.bin").is_file());
        assert_dir_empty_or_absent(&lab.data_dir().join("disk/staging"));
    }
}

#[cfg(not(target_os = "linux"))]
#[test]
fn non_linux_destructive_commands_return_unsupported_without_touching_disk() {
    use common::{Lab, make_tagged_cache};
    let lab = Lab::new("non-linux-unsupported");
    let wt = lab.connect("worker");
    let cache = make_tagged_cache(&wt, "target", 20_000, 4096);
    let disk_dir = lab.data_dir().join("disk");

    for args in [
        &["clean", "--now", "--json"][..],
        &["sweep", "--json"][..],
        &["prune", "--expire", "now", "--json"][..],
    ] {
        let out = lab.disk(args);
        assert_ne!(out.code, 0, "{args:?}: {} {}", out.out, out.err);
        assert_eq!(out.json["ok"], false, "{args:?}: {}", out.out);
        assert_eq!(out.json["error"], "unsupported", "{args:?}: {}", out.out);
        assert!(!disk_dir.join("lock").exists(), "{args:?} created lock");
        assert!(
            !disk_dir.join("staging").exists(),
            "{args:?} created staging"
        );
        assert!(
            !disk_dir.join("state.json").exists(),
            "{args:?} created state.json"
        );
        assert!(cache.join("debug/artifact.bin").is_file());
    }

    for args in [
        &["clean", "-n", "--json"][..],
        &["prune", "-n", "--json"][..],
        &["du", "--json"][..],
        &["status", "--json"][..],
    ] {
        let out = lab.disk(args);
        assert_eq!(out.code, 0, "{args:?}: {} {}", out.out, out.err);
        assert_eq!(out.json["ok"], true, "{args:?}: {}", out.out);
    }
}
