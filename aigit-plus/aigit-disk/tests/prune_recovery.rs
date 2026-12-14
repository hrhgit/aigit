//! `aigit disk prune` 确定性并发替换、移动后中断与重新执行、持久保留位置找回的端到端测试。
//! 全部使用确定性暂停点（`AIGIT_DISK_TEST_PAUSE`）与故障注入（`AIGIT_DISK_FAILPOINT`），不依赖 `sleep`。

mod common;

use aigit_plugin_kit::fsutil;
use aigit_plugin_kit::testing::{RunOut, TestRepo, wait_for_ok};
use common::setup_lab::{find_dir, run_setup, setup_lab};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;

const PLUGIN_ONLY: &str = "{\"enabledPlugins\":{\"aigit-agent@aigit\":true}}\n";

/// 暂停守卫：`Drop` 时自动写 `go`，防止断言失败后子进程卡在暂停点。
struct PauseGuard(PathBuf);

impl PauseGuard {
    fn new(dir: PathBuf) -> Self {
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn spec(&self, point: &str) -> String {
        format!("{point}:{}", self.0.display())
    }

    fn wait_reached(&self) {
        let reached = self.0.join("reached");
        wait_for_ok("子进程到达确定性暂停点", || {
            if reached.exists() {
                Ok(())
            } else {
                Err("not reached yet")
            }
        });
    }

    fn release(&self) {
        fsutil::write_atomic(&self.0.join("go"), b"1\n", false, false).unwrap();
    }
}

impl Drop for PauseGuard {
    fn drop(&mut self) {
        let _ = fs::write(self.0.join("go"), b"1\n");
    }
}

fn spawn_prune_with_env(
    repo: &TestRepo,
    wt: &Path,
    extra_env: &[(&str, &str)],
) -> std::process::Child {
    let mut cmd = repo.command(&repo.aigit, &repo.repo);
    cmd.args([
        "disk",
        "prune",
        "--expire",
        "now",
        wt.to_str().unwrap(),
        "--json",
    ])
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    cmd.spawn().expect("spawn aigit disk prune")
}

fn finish_child(child: std::process::Child) -> RunOut {
    let out = child.wait_with_output().expect("wait prune child");
    let code = out.status.code().unwrap_or(-1);
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    let json = serde_json::from_str(&stdout).unwrap_or_default();
    RunOut {
        code,
        out: stdout,
        err: stderr,
        json,
    }
}

fn run_paused_prune(
    repo: &TestRepo,
    wt: &Path,
    point: &str,
    tag: &str,
    on_pause: impl FnOnce(),
) -> RunOut {
    let pause = PauseGuard::new(repo.root.join(tag));
    let spec = pause.spec(point);
    let child = spawn_prune_with_env(repo, wt, &[("AIGIT_DISK_TEST_PAUSE", &spec)]);
    pause.wait_reached();
    on_pause();
    pause.release();
    finish_child(child)
}

fn prune_one(repo: &TestRepo, wt: &Path, dry_run: bool) -> RunOut {
    let mut args = vec!["disk", "prune", "--expire", "now", wt.to_str().unwrap()];
    if dry_run {
        args.push("-n");
    }
    args.push("--json");
    repo.aigit_plain(&repo.repo, &args, &[], None)
}

fn first_staged_rel(repo: &TestRepo) -> String {
    let stage_root = repo.data_dir().join("disk/prune-stage");
    let run_dir = fs::read_dir(&stage_root)
        .expect("prune-stage dir must exist before first rename")
        .next()
        .expect("prune-stage run dir must exist")
        .unwrap()
        .path();
    let meta: serde_json::Value =
        serde_json::from_slice(&fs::read(run_dir.join("meta.json")).unwrap()).unwrap();
    meta["files"][0]["rel"]
        .as_str()
        .expect("first proven rel in meta.json")
        .to_string()
}

#[test]
fn prune_blocks_replacements_commits_locks_and_staged_restored_between_eval_and_stage() {
    let repo = setup_lab("race-before-stage");
    let wt_edit = repo.connect("wt-edit");
    let wt_dir = repo.connect("wt-dir-replace");
    let wt_commit = repo.connect("wt-commit");
    let wt_staged = repo.connect("wt-staged");
    let wt_lock = repo.connect("wt-lock");
    let wt_raced = repo.connect("wt-raced-rename");
    run_setup(&repo);

    let r1 = run_paused_prune(&repo, &wt_edit, "before_stage", "p-edit", || {
        repo.write(&wt_edit, ".claude/settings.json", "{\"user\":\"late\"}\n");
    });
    assert_eq!(
        find_dir(&r1.json, "wt-edit")["reason"],
        "generated_unproven",
        "{}",
        r1.out
    );
    assert_eq!(
        repo.read(&wt_edit, ".claude/settings.json"),
        "{\"user\":\"late\"}\n"
    );

    let r2 = run_paused_prune(&repo, &wt_dir, "before_stage", "p-dir", || {
        fs::remove_file(wt_dir.join(".claude/settings.json")).unwrap();
        fs::create_dir_all(wt_dir.join(".claude/settings.json")).unwrap();
        repo.write(&wt_dir, ".claude/settings.json/secret.txt", "keep\n");
    });
    assert_eq!(
        find_dir(&r2.json, "wt-dir-replace")["reason"],
        "generated_unproven",
        "{}",
        r2.out
    );
    assert_eq!(
        repo.read(&wt_dir, ".claude/settings.json/secret.txt"),
        "keep\n"
    );

    let r3 = run_paused_prune(&repo, &wt_commit, "before_stage", "p-commit", || {
        repo.write(&wt_commit, "local.txt", "unlanded\n");
        repo.git(&wt_commit, &["add", "local.txt"]);
        repo.git(&wt_commit, &["commit", "-qm", "local"]);
    });
    assert_eq!(
        find_dir(&r3.json, "wt-commit")["reason"],
        "not_in_trunk",
        "{}",
        r3.out
    );
    assert!(wt_commit.join("local.txt").is_file());

    let r4 = run_paused_prune(&repo, &wt_staged, "before_stage", "p-staged", || {
        repo.write(&wt_staged, "README.md", "# staged-only\n");
        repo.git(&wt_staged, &["add", "README.md"]);
        repo.write(&wt_staged, "README.md", "# demo\n");
    });
    assert_eq!(
        find_dir(&r4.json, "wt-staged")["reason"],
        "dirty",
        "{}",
        r4.out
    );
    assert_eq!(
        repo.git(&wt_staged, &["show", ":README.md"]),
        "# staged-only"
    );

    let r5 = run_paused_prune(&repo, &wt_lock, "before_stage", "p-lock", || {
        repo.git(&repo.repo, &["worktree", "lock", wt_lock.to_str().unwrap()]);
    });
    assert_eq!(
        find_dir(&r5.json, "wt-lock")["reason"],
        "locked",
        "{}",
        r5.out
    );
    assert!(wt_lock.is_dir());

    let mut raced_rel = String::new();
    let r6 = run_paused_prune(&repo, &wt_raced, "before_stage_rename", "p-raced", || {
        raced_rel = first_staged_rel(&repo);
        repo.write(&wt_raced, &raced_rel, "{\"user\":\"raced-edit\"}\n");
    });
    assert_eq!(
        find_dir(&r6.json, "wt-raced-rename")["reason"],
        "generated_unproven",
        "{}",
        r6.out
    );
    assert_eq!(
        repo.read(&wt_raced, &raced_rel),
        "{\"user\":\"raced-edit\"}\n"
    );
}

#[test]
fn prune_recovers_interrupted_stage_across_clean_dry_run_and_rerun() {
    let repo = setup_lab("interrupt-recover");
    let wt_crash = repo.connect("wt-crash-edited");
    let wt_after_rm = repo.connect("wt-crash-after-rm");
    run_setup(&repo);

    // 1. 预检通过后改写待挪文件，紧接着 rename 挪出后立刻崩溃（exit 99）。
    let pause = PauseGuard::new(repo.root.join("p-crash"));
    let spec = pause.spec("before_stage_rename");
    let child = spawn_prune_with_env(
        &repo,
        &wt_crash,
        &[
            ("AIGIT_DISK_TEST_PAUSE", &spec),
            ("AIGIT_DISK_FAILPOINT", "after_stage_rename"),
        ],
    );
    pause.wait_reached();
    let target_rel = first_staged_rel(&repo);
    repo.write(
        &wt_crash,
        &target_rel,
        "{\"user\":\"crash-must-survive\"}\n",
    );
    pause.release();
    let crashed = finish_child(child);
    assert_eq!(crashed.code, 99, "expected exit 99: {}", crashed.err);
    assert!(!wt_crash.join(&target_rel).exists());

    // clean 不清 prune-stage/；prune -n 报未恢复暂存；实跑 prune 先恢复用户编辑再挡住回收。
    let cl = repo.aigit_plain(&repo.repo, &["disk", "clean", "--json"], &[], None);
    assert_eq!(cl.code, 0, "{} {}", cl.out, cl.err);
    let dry = prune_one(&repo, &wt_crash, true);
    assert_eq!(
        find_dir(&dry.json, "wt-crash-edited")["reason"],
        "generated_unproven"
    );

    let rerun = prune_one(&repo, &wt_crash, false);
    assert_eq!(
        find_dir(&rerun.json, "wt-crash-edited")["reason"],
        "generated_unproven"
    );
    assert_eq!(
        repo.read(&wt_crash, &target_rel),
        "{\"user\":\"crash-must-survive\"}\n"
    );

    // 2. git worktree remove 成功后、清理暂存前崩溃 -> 重跑 prune 核对后清理残留。
    let after_rm = finish_child(spawn_prune_with_env(
        &repo,
        &wt_after_rm,
        &[("AIGIT_DISK_FAILPOINT", "after_worktree_remove")],
    ));
    assert_eq!(after_rm.code, 99, "expected exit 99: {}", after_rm.err);
    assert!(!wt_after_rm.exists());
    let stage_root = repo.data_dir().join("disk/prune-stage");
    assert!(fs::read_dir(&stage_root).unwrap().next().is_some());

    let cleanup_run = prune_one(&repo, &wt_crash, false);
    assert_eq!(
        cleanup_run.code, 0,
        "{} {}",
        cleanup_run.out, cleanup_run.err
    );
    assert!(
        fs::read_dir(&stage_root)
            .map(|mut r| r.next().is_none())
            .unwrap_or(true)
    );
}

#[test]
fn prune_preserves_staged_file_in_durable_location_recoverable_by_user() {
    let repo = setup_lab("preserve-e2e");
    let wt = repo.connect("wt-pres-e2e");
    run_setup(&repo);

    let res = run_paused_prune(&repo, &wt, "after_stage", "p-pres", || {
        repo.write(&wt, ".claude/settings.json", "{\"user\":\"brand-new\"}\n");
    });
    assert_eq!(res.code, 0, "{} {}", res.out, res.err);
    let d = find_dir(&res.json, "wt-pres-e2e");
    assert_eq!(d["reason"], "generated_unproven", "{d}");
    let msg = d["message"].as_str().unwrap();
    assert!(
        msg.contains("disk/preserved") && msg.contains(".claude/settings.json"),
        "{msg}"
    );
    assert_eq!(
        repo.read(&wt, ".claude/settings.json"),
        "{\"user\":\"brand-new\"}\n"
    );

    let preserved_root = repo.data_dir().join("disk/preserved");
    let run_dir = fs::read_dir(&preserved_root)
        .unwrap()
        .next()
        .expect("preserved run dir")
        .unwrap()
        .path();
    let saved_file = run_dir.join("wt-pres-e2e/.claude/settings.json");
    let saved_meta = run_dir.join("meta.json");
    assert_eq!(fs::read_to_string(&saved_file).unwrap(), PLUGIN_ONLY);
    let meta_json: serde_json::Value =
        serde_json::from_slice(&fs::read(&saved_meta).unwrap()).unwrap();
    assert!(
        meta_json["worktree"]
            .as_str()
            .unwrap()
            .ends_with("wt-pres-e2e")
    );

    assert_eq!(
        repo.aigit_plain(&repo.repo, &["disk", "clean", "--json"], &[], None)
            .code,
        0
    );
    assert_eq!(prune_one(&repo, &wt, false).code, 0);
    assert_eq!(fs::read_to_string(&saved_file).unwrap(), PLUGIN_ONLY);
}

#[cfg(unix)]
#[test]
fn prune_restore_never_writes_through_symlinked_parent_dir() {
    let repo = setup_lab("preserve-symlink-parent");
    let wt_sym = repo.connect("wt-pres-sym");
    run_setup(&repo);
    let outside = repo.root.join("outside-target");
    fs::create_dir_all(&outside).unwrap();

    let res = run_paused_prune(&repo, &wt_sym, "after_stage", "p-sym", || {
        fs::remove_dir_all(wt_sym.join(".claude")).unwrap();
        std::os::unix::fs::symlink(&outside, wt_sym.join(".claude")).unwrap();
    });
    assert_eq!(res.code, 0, "{} {}", res.out, res.err);
    assert_eq!(
        find_dir(&res.json, "wt-pres-sym")["verdict"],
        "keep",
        "{}",
        res.out
    );
    assert!(!outside.join("settings.json").exists());
}

#[cfg(target_os = "linux")]
fn stage_after_worktree_remove(repo: &TestRepo, wt_name: &str) -> (String, PathBuf, String) {
    let wt = repo.connect(wt_name);
    run_setup(repo);
    let crashed = finish_child(spawn_prune_with_env(
        repo,
        &wt,
        &[("AIGIT_DISK_FAILPOINT", "after_worktree_remove")],
    ));
    assert_eq!(crashed.code, 99, "expected exit 99: {}", crashed.err);
    assert!(!wt.exists());
    let stage_root = repo.data_dir().join("disk/prune-stage");
    let run_dir = fs::read_dir(&stage_root)
        .unwrap()
        .next()
        .expect("staged run dir")
        .unwrap()
        .path();
    let run_id = run_dir.file_name().unwrap().to_string_lossy().into_owned();
    let meta: serde_json::Value =
        serde_json::from_slice(&fs::read(run_dir.join("meta.json")).unwrap()).unwrap();
    let rel = meta["files"][0]["rel"].as_str().unwrap().to_string();
    let staged_file = run_dir.join("files").join(&rel);
    assert!(staged_file.is_file());
    (run_id, staged_file, rel)
}

#[cfg(target_os = "linux")]
#[test]
fn prune_recovery_quarantine_preserves_replaced_candidate_and_crash_after_quarantine() {
    use aigit_plugin_kit::platform;
    use std::os::unix::fs::symlink;

    // 1. 路径与摘要预检通过后、进入隔离槽前，同名替换（新 inode 新内容、新 inode 同内容、原地改写、软链接）均不得删除。
    enum Mode {
        NewInodeNewBody,
        NewInodeSameBody,
        InPlaceEdit,
        Symlink,
    }
    let cases = [
        ("new-body", Mode::NewInodeNewBody),
        ("same-body", Mode::NewInodeSameBody),
        ("inplace", Mode::InPlaceEdit),
        ("symlink", Mode::Symlink),
    ];

    for (tag, mode) in cases {
        let repo = setup_lab(&format!("recover-qbar-{tag}"));
        let wt_keep = repo.connect("wt-keep");
        let (run_id, staged_file, rel) = stage_after_worktree_remove(&repo, "wt-gone");
        let orig_bytes = fs::read(&staged_file).unwrap();
        let outside_secret = repo.root.join("outside-secret.txt");
        fs::write(&outside_secret, "must-not-touch\n").unwrap();

        let mut expected_id = None;
        let mut expected_body = Vec::new();
        let out = run_paused_prune(
            &repo,
            &wt_keep,
            "before_prune_quarantine",
            &format!("p-qbar-{tag}"),
            || {
                assert!(fsutil::probe_lock_busy(&repo.data_dir().join("disk/lock")).unwrap());
                match mode {
                    Mode::NewInodeNewBody => {
                        let body = b"{\"user\":\"new-inode-must-survive\"}\n";
                        fs::remove_file(&staged_file).unwrap();
                        fs::write(&staged_file, body).unwrap();
                        expected_id = platform::file_identity(&staged_file);
                        expected_body = body.to_vec();
                    }
                    Mode::NewInodeSameBody => {
                        fs::remove_file(&staged_file).unwrap();
                        fs::write(&staged_file, &orig_bytes).unwrap();
                        expected_id = platform::file_identity(&staged_file);
                        expected_body = orig_bytes.clone();
                    }
                    Mode::InPlaceEdit => {
                        let body = b"{\"user\":\"inplace-edit-must-survive\"}\n";
                        fs::write(&staged_file, body).unwrap();
                        expected_id = platform::file_identity(&staged_file);
                        expected_body = body.to_vec();
                    }
                    Mode::Symlink => {
                        fs::remove_file(&staged_file).unwrap();
                        symlink(&outside_secret, &staged_file).unwrap();
                    }
                }
            },
        );
        assert_eq!(out.code, 0, "{tag}: {} {}", out.out, out.err);
        let notes = out.json["notes"].as_array().expect("notes array");
        assert!(
            notes.iter().any(|n| n
                .as_str()
                .is_some_and(|s| s.contains("disk/preserved") && s.contains(&run_id))),
            "{tag}: expected preserved note in {notes:?}"
        );
        assert!(
            fs::read_dir(repo.data_dir().join("disk/prune-stage"))
                .unwrap()
                .next()
                .is_none(),
            "{tag}: prune-stage should be drained"
        );
        assert!(
            fs::read_dir(repo.data_dir().join("disk/quarantine"))
                .unwrap()
                .next()
                .is_none(),
            "{tag}: quarantine should be empty"
        );

        let preserved_file = repo
            .data_dir()
            .join("disk/preserved")
            .join(format!("recovered-{run_id}"))
            .join("files")
            .join(&rel);
        match mode {
            Mode::Symlink => {
                assert!(
                    fs::symlink_metadata(&preserved_file)
                        .unwrap()
                        .file_type()
                        .is_symlink()
                );
                assert_eq!(
                    fs::read_to_string(&outside_secret).unwrap(),
                    "must-not-touch\n"
                );
            }
            Mode::NewInodeNewBody | Mode::NewInodeSameBody | Mode::InPlaceEdit => {
                assert_eq!(fs::read(&preserved_file).unwrap(), expected_body, "{tag}");
                assert_eq!(
                    platform::file_identity(&preserved_file),
                    expected_id,
                    "{tag}: new inode identity must survive intact"
                );
            }
        }

        assert_eq!(
            repo.aigit_plain(&repo.repo, &["disk", "clean", "--now", "--json"], &[], None)
                .code,
            0
        );
        assert_eq!(
            repo.aigit_plain(
                &repo.repo,
                &["disk", "prune", "--expire", "now", "--json"],
                &[],
                None
            )
            .code,
            0
        );
        assert!(fs::symlink_metadata(&preserved_file).is_ok(), "{tag}");
    }

    // 2. 原子隔离后、删除前崩溃 -> 下轮 prepare_workspace 将隔离槽原样转入 preserved/，绝不清空。
    let repo = setup_lab("recover-qcrash");
    let wt_keep = repo.connect("wt-keep");
    let (_run_id, staged_file, rel) = stage_after_worktree_remove(&repo, "wt-gone");
    let body = b"{\"user\":\"crash-after-quarantine\"}\n";
    fs::remove_file(&staged_file).unwrap();
    fs::write(&staged_file, body).unwrap();
    let new_id = platform::file_identity(&staged_file).unwrap();

    // 经隔离路径触发崩溃：先不改文件，在 before_prune_quarantine 替换并设 after_prune_quarantine 崩溃。
    let repo2 = setup_lab("recover-qcrash-real");
    let wt_keep2 = repo2.connect("wt-keep");
    let (_run_id2, staged_file2, rel2) = stage_after_worktree_remove(&repo2, "wt-gone");
    let pause = PauseGuard::new(repo2.root.join("p-qcrash"));
    let spec = pause.spec("before_prune_quarantine");
    let child = spawn_prune_with_env(
        &repo2,
        &wt_keep2,
        &[
            ("AIGIT_DISK_TEST_PAUSE", &spec),
            ("AIGIT_DISK_FAILPOINT", "after_prune_quarantine"),
        ],
    );
    pause.wait_reached();
    fs::remove_file(&staged_file2).unwrap();
    fs::write(&staged_file2, body).unwrap();
    let crash_id = platform::file_identity(&staged_file2).unwrap();
    pause.release();
    assert_eq!(finish_child(child).code, 99);

    let next = prune_one(&repo2, &wt_keep2, false);
    assert_eq!(next.code, 0, "{} {}", next.out, next.err);
    let preserved_root = repo2.data_dir().join("disk/preserved");
    let q_saved = fs::read_dir(&preserved_root)
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("quarantined-"))
        })
        .expect("quarantined slot must be preserved");
    let inner_run = fs::read_dir(&q_saved)
        .unwrap()
        .next()
        .expect("quarantined run dir")
        .unwrap()
        .path();
    let recovered = inner_run.join("files").join(&rel2);
    assert_eq!(fs::read(&recovered).unwrap(), body);
    assert_eq!(platform::file_identity(&recovered), Some(crash_id));

    // 第一个 repo2/repo 的清理校验：修改后直接重跑 prune（不经屏障）也原样保全。
    let direct = prune_one(&repo, &wt_keep, false);
    assert_eq!(direct.code, 0, "{} {}", direct.out, direct.err);
    let saved_direct = fs::read_dir(repo.data_dir().join("disk/preserved"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path()
        .join("wt-gone")
        .join(&rel);
    assert_eq!(fs::read(&saved_direct).unwrap(), body);
    assert_eq!(platform::file_identity(&saved_direct), Some(new_id));
}
