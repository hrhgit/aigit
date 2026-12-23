//! `aigit disk prune` 默认级集成测试：覆盖全部 6 类“留下”原因、`-n` 预演、
//! 跟过主干的“并入主干”合并提交、内容在主干但未合并/主干后改、保留分支、已关改动与其它目录不受影响、
//! `git worktree remove` 不加 `--force` 拒绝报错、参数校验与锁忙。

mod common;

use aigit_plugin_kit::fsutil;
use aigit_plugin_kit::platform::{self, ProcessGroupChild};
use common::{Lab, make_plain_dir, make_tagged_cache, set_worktree_age};
use serde_json::Value;
use std::fs::{self, File, OpenOptions};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::SystemTime;

struct ChildGuard(ProcessGroupChild);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill_tree();
    }
}

fn find_dir<'a>(json: &'a Value, suffix: &str) -> &'a Value {
    json["dirs"]
        .as_array()
        .expect("dirs array")
        .iter()
        .find(|d| d["dir"].as_str().is_some_and(|p| p.ends_with(suffix)))
        .unwrap_or_else(|| panic!("missing dir ending with {suffix} in {json}"))
}

#[test]
fn prune_keeps_for_every_condition_and_dry_run_touches_nothing() {
    if common::process_table_is_incomplete() {
        return;
    }
    let lab = Lab::new("prune-keep-all");

    // 1. 锁住的工作目录（条件 1：locked）。
    let wt_locked = lab.connect("wt-locked");
    lab.git(
        &lab.repo(),
        &[
            "worktree",
            "lock",
            "--reason",
            "manual pin",
            wt_locked.to_str().unwrap(),
        ],
    );

    // 2a. 有开着的改动（条件 2：open_change）。
    let wt_open_change = lab.connect("wt-open-change");
    lab.write(&wt_open_change, "wip.txt", "open change\n");
    lab.git(&wt_open_change, &["add", "wip.txt"]);
    lab.git(&wt_open_change, &["commit", "-qm", "wip"]);
    lab.aigit(&wt_open_change, &["publish"]);

    // 2b. 被 aigit hold 占着（条件 2：held）。
    let wt_held = lab.connect("wt-held");
    lab.aigit(&wt_held, &["hold", "busy-job", "--for", "600"]);

    let wt_open_fd = lab.connect("wt-open-fd");
    let wt_cwd = lab.connect("wt-cwd");
    let (open_guard, open_pid, cwd_guard, cwd_pid) = if platform::complete_process_table().is_ok() {
        // 2c. 有进程打开里面的文件（条件 2：open）。
        let open_file = File::open(wt_open_fd.join("README.md")).unwrap();
        let (prog, args) = platform::sleep_command(60);
        let mut open_cmd = Command::new(&prog);
        open_cmd
            .args(&args)
            .stdin(Stdio::from(open_file))
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let open_guard = ChildGuard(ProcessGroupChild::spawn(&mut open_cmd).unwrap());
        let open_pid = open_guard.0.id();

        // 2d. 有进程当前目录在里面（条件 2：cwd）。
        let (prog2, args2) = platform::sleep_command(60);
        let mut cwd_cmd = Command::new(&prog2);
        cwd_cmd
            .args(&args2)
            .current_dir(&wt_cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let cwd_guard = ChildGuard(ProcessGroupChild::spawn(&mut cwd_cmd).unwrap());
        let cwd_pid = cwd_guard.0.id();
        (
            Some(open_guard),
            Some(open_pid),
            Some(cwd_guard),
            Some(cwd_pid),
        )
    } else {
        (None, None, None, None)
    };

    // 3a/3b. 工作区不干净：改了没提交 / 有未跟踪文件（条件 3：dirty）。
    let wt_dirty_mod = lab.connect("wt-dirty-mod");
    lab.write(&wt_dirty_mod, "README.md", "# modified\n");
    let wt_dirty_untracked = lab.connect("wt-dirty-untracked");
    lab.write(&wt_dirty_untracked, "new_untracked.txt", "untracked\n");

    // 4. 内容未进主干：有本地未落地提交（条件 4：not_in_trunk）。
    let wt_unlanded = lab.connect("wt-unlanded");
    lab.write(&wt_unlanded, "local_only.txt", "not landed\n");
    lab.git(&wt_unlanded, &["add", "local_only.txt"]);
    lab.git(&wt_unlanded, &["commit", "-qm", "local only"]);

    // 5. 有非缓存、非生成物的被忽略文件（条件 5：other_ignored）。
    let wt_env = lab.connect("wt-env");
    lab.write(&wt_env, ".env", "API_KEY=secret\n");
    let _other_ign = make_plain_dir(&wt_env, "other_ignored", 20_000, 1024);

    // 6. 可删的旧目录 + 刚碰过的新目录（条件 6：recent）。
    let wt_recent = lab.connect("wt-recent");
    let wt_old_ready = lab.connect("wt-old-ready");
    let ready_cache = make_tagged_cache(&wt_old_ready, "target", 700_000, 8_192);
    set_worktree_age(&wt_old_ready, 700_000); // > 7d

    // 默认 7d 下跑 -n（dry-run）：逐条核对每一种留下原因，且不动任何文件、不建锁。
    let dry = lab.disk(&["prune", "-n", "--json"]);
    assert_eq!(dry.code, 0, "{} {}", dry.out, dry.err);
    assert_eq!(dry.json["ok"], true);
    assert_eq!(dry.json["dry_run"], true);
    assert_eq!(dry.json["expire"], "7d");

    // 1a: 主检出。
    let main_name = lab
        .repo()
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let row_main = find_dir(&dry.json, &main_name);
    assert_eq!(row_main["verdict"], "keep");
    assert_eq!(row_main["pruned"], false);
    assert_eq!(row_main["reason"], "main");

    // 1b: locked。
    let row_locked = find_dir(&dry.json, "wt-locked");
    assert_eq!(row_locked["reason"], "locked");
    assert!(
        row_locked["message"]
            .as_str()
            .unwrap()
            .contains("manual pin"),
        "{row_locked}"
    );

    // 2a: open_change。
    let row_change = find_dir(&dry.json, "wt-open-change");
    assert_eq!(row_change["reason"], "open_change");
    assert!(row_change["change"].is_string(), "{row_change}");

    // 2b: held。
    assert_eq!(find_dir(&dry.json, "wt-held")["reason"], "held");

    if let (Some(open_pid), Some(cwd_pid)) = (open_pid, cwd_pid) {
        // 2c: open。
        let row_open = find_dir(&dry.json, "wt-open-fd");
        assert_eq!(row_open["reason"], "open");
        assert!(
            row_open["pids"]
                .as_array()
                .unwrap()
                .iter()
                .any(|p| p.as_u64() == Some(u64::from(open_pid))),
            "{row_open}"
        );

        // 2d: cwd。
        let row_cwd = find_dir(&dry.json, "wt-cwd");
        assert_eq!(row_cwd["reason"], "cwd");
        assert!(
            row_cwd["pids"]
                .as_array()
                .unwrap()
                .iter()
                .any(|p| p.as_u64() == Some(u64::from(cwd_pid))),
            "{row_cwd}"
        );
    }

    // 3: dirty。
    assert_eq!(find_dir(&dry.json, "wt-dirty-mod")["reason"], "dirty");
    assert_eq!(find_dir(&dry.json, "wt-dirty-untracked")["reason"], "dirty");

    // 4: not_in_trunk。
    assert_eq!(find_dir(&dry.json, "wt-unlanded")["reason"], "not_in_trunk");

    // 5: other_ignored（必须列出具体文件）。
    let row_env = find_dir(&dry.json, "wt-env");
    assert_eq!(row_env["reason"], "other_ignored");
    let ignored_list: Vec<&str> = row_env["ignored"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(ignored_list.contains(&".env"), "{row_env}");
    assert!(ignored_list.contains(&"other_ignored/"), "{row_env}");

    // 6: recent。
    let row_recent = find_dir(&dry.json, "wt-recent");
    assert_eq!(row_recent["reason"], "recent");
    assert!(row_recent["written"].as_i64().unwrap() > 0);

    // 可删项在 -n 下标 verdict=prune, pruned=false，目录与缓存均原样留着，且不建锁。
    let row_ready = find_dir(&dry.json, "wt-old-ready");
    assert_eq!(row_ready["verdict"], "prune");
    assert_eq!(row_ready["pruned"], false);
    assert!(row_ready["reason"].is_null());
    assert!(wt_old_ready.is_dir());
    assert!(ready_cache.is_dir());
    assert!(!lab.data_dir().join("disk/lock").exists());

    // 先清掉 wt-old-ready 里的缓存会抬高工作目录本身的目录 mtime，但非缓存文件和 git 管理目录仍是旧的，
    // 所以默认 7d 下依然应判定可删（不会因清缓存而误判成 recent）。
    let cl = lab.disk(&["clean", wt_old_ready.to_str().unwrap(), "--json"]);
    assert_eq!(cl.code, 0, "{} {}", cl.out, cl.err);
    assert!(!ready_cache.exists());
    let after_clean = lab.disk(&["prune", "-n", wt_old_ready.to_str().unwrap(), "--json"]);
    assert_eq!(
        find_dir(&after_clean.json, "wt-old-ready")["verdict"],
        "prune",
        "cleaning cache must not reset worktree last_touched_time: {}",
        after_clean.out
    );

    // 在 wt-old-ready 目录里直接运行 prune，自己站在这个目录里时也挡下（cwd）。
    let self_expire = if platform::complete_process_table().is_ok() {
        "now"
    } else {
        "1h"
    };
    let self_in = lab.disk_in(
        &wt_old_ready,
        &[
            "prune",
            "-n",
            "--expire",
            self_expire,
            wt_old_ready.to_str().unwrap(),
            "--json",
        ],
    );
    assert_eq!(self_in.code, 0, "{} {}", self_in.out, self_in.err);
    assert_eq!(find_dir(&self_in.json, "wt-old-ready")["reason"], "cwd");

    // 只把 git 管理目录里的 HEAD 改成当前时间，工作区文件仍是 8 天前 -> 仍应按 recent 留下。
    let wt_admin_dirs = aigit_plugin_kit::git::discover_dirs(&wt_old_ready, false).unwrap();
    let head_file = OpenOptions::new()
        .write(true)
        .open(wt_admin_dirs.git_dir.join("HEAD"))
        .unwrap();
    head_file.set_modified(SystemTime::now()).unwrap();
    let after_head_touch = lab.disk(&["prune", "-n", wt_old_ready.to_str().unwrap(), "--json"]);
    assert_eq!(
        after_head_touch.code, 0,
        "{} {}",
        after_head_touch.out, after_head_touch.err
    );
    assert_eq!(
        find_dir(&after_head_touch.json, "wt-old-ready")["reason"],
        "recent"
    );

    // 配置 aigit-disk.pruneExpire 生效。
    set_worktree_age(&wt_recent, 7_200); // 2h ago
    lab.config_set("aigit-disk.pruneExpire", "3h");
    let cfg_keep = lab.disk(&["prune", "-n", wt_recent.to_str().unwrap(), "--json"]);
    assert_eq!(cfg_keep.json["expire"], "3h");
    assert_eq!(find_dir(&cfg_keep.json, "wt-recent")["reason"], "recent");

    lab.config_set("aigit-disk.pruneExpire", "1h");
    let cfg_ok = lab.disk(&["prune", "-n", wt_recent.to_str().unwrap(), "--json"]);
    assert_eq!(cfg_ok.json["expire"], "1h");
    assert_eq!(find_dir(&cfg_ok.json, "wt-recent")["verdict"], "prune");

    drop(open_guard);
    drop(cwd_guard);
}

#[test]
fn prune_removes_catchup_worktree_with_cache_keeps_branch_closed_change_and_others() {
    if common::process_table_is_incomplete() {
        return;
    }
    let lab = Lab::new("prune-catchup");
    lab.config_add("aigit-disk.cache", "node_modules");

    let wt_done = lab.connect("wt-done");
    let wt_other = lab.connect("wt-other");

    // 1. wt-done 做本地提交并落地进主干，随后同步留下“并入主干”合并提交。
    lab.write(&wt_done, "feature.txt", "from wt-done\n");
    lab.git(&wt_done, &["add", "feature.txt"]);
    lab.git(&wt_done, &["commit", "-qm", "add feature"]);
    let pub_out = lab.aigit(&wt_done, &["publish"]);
    let change_id = pub_out["status"]["change"]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("missing change id in publish output: {pub_out}"))
        .to_string();
    let landed = lab.aigit(&wt_done, &["land"]);
    assert_eq!(landed["ok"], true, "{landed}");
    lab.settle();
    lab.aigit(&wt_done, &["sync"]);

    // 确认 wt-done 的 HEAD 确实是“并入主干”合并提交且不是主干祖先。
    let done_head = lab.git(&wt_done, &["rev-parse", "HEAD"]);
    let main_ref = lab.git(&lab.repo(), &["rev-parse", "refs/aigit/main"]);
    assert_ne!(
        lab.git_try(
            &lab.repo(),
            &["merge-base", "--is-ancestor", &done_head, &main_ref]
        )
        .code,
        0,
        "catch-up merge commit should not be an ancestor of refs/aigit/main"
    );

    // 2. wt-other 继续推进主干（甚至改了同一个文件 feature.txt），wt-done 不再同步。
    lab.write(&wt_other, "feature.txt", "updated by wt-other\n");
    lab.write(&wt_other, "other.txt", "other\n");
    lab.git(&wt_other, &["add", "-A"]);
    lab.git(&wt_other, &["commit", "-qm", "wt-other update"]);
    let landed2 = lab.aigit(&wt_other, &["land"]);
    assert_eq!(landed2["ok"], true, "{landed2}");
    lab.settle();

    // 3. 给 wt-done 放上带标记缓存和配置缓存；先确认 du 报 in_trunk == true。
    let _tag_cache = make_tagged_cache(&wt_done, "target", 20_000, 16_384);
    let _cfg_cache = make_plain_dir(&wt_done, "node_modules", 20_000, 8_192);
    let du = lab.disk(&["du", "--json"]);
    assert_eq!(du.code, 0, "{} {}", du.out, du.err);
    let done_du = find_dir(&du.json, "wt-done");
    assert_eq!(
        done_du["in_trunk"], true,
        "catch-up merge worktree must report in_trunk=true in du: {done_du}"
    );

    // 4. 运行文字版 prune -n 验证输出里提示分支名和 git worktree add。
    let expire = if platform::complete_process_table().is_ok() {
        "now"
    } else {
        set_worktree_age(&wt_done, 7_200);
        "1h"
    };
    let dry_txt = lab.disk(&["prune", "-n", "--expire", expire, wt_done.to_str().unwrap()]);
    assert_eq!(dry_txt.code, 0, "{} {}", dry_txt.out, dry_txt.err);
    assert!(
        dry_txt.out.contains("aigit/wt-done") && dry_txt.out.contains("git worktree add"),
        "{}",
        dry_txt.out
    );

    // 5. 真正删除 wt-done（--expire now）。
    let res = lab.disk(&[
        "prune",
        "--expire",
        expire,
        wt_done.to_str().unwrap(),
        "--json",
    ]);
    assert_eq!(res.code, 0, "{} {}", res.out, res.err);
    assert_eq!(res.json["ok"], true);
    assert_eq!(res.json["dry_run"], false);
    let row = find_dir(&res.json, "wt-done");
    assert_eq!(row["verdict"], "prune");
    assert_eq!(row["pruned"], true);
    assert!(row["reason"].is_null());
    assert!(row["freed"].as_u64().unwrap() > 0);
    assert!(
        row["message"].as_str().unwrap().contains("aigit/wt-done")
            && row["message"]
                .as_str()
                .unwrap()
                .contains("git worktree add"),
        "{row}"
    );
    assert!(!wt_done.exists(), "wt-done directory should be removed");

    // 6. 分支仍保留，可以重新 git worktree add 找回。
    assert_eq!(
        lab.git_try(
            &lab.repo(),
            &["show-ref", "--verify", "refs/heads/aigit/wt-done"]
        )
        .code,
        0,
        "branch aigit/wt-done must be preserved"
    );

    // 7. 原来那个已关的改动不受影响。
    let shown = lab.aigit(&lab.repo(), &["show", &change_id]);
    assert_eq!(shown["ok"], true, "{shown}");
    assert_eq!(shown["change"]["state"], "closed", "{shown}");
    assert_eq!(shown["change"]["close_reason"], "landed", "{shown}");
    assert_eq!(shown["dir"]["gone"], true, "{shown}");

    // 8. 另一个工作目录 wt-other 照常工作（修改、发布、落地均正常）。
    lab.write(&wt_other, "after_prune.txt", "still works\n");
    lab.git(&wt_other, &["add", "after_prune.txt"]);
    lab.git(&wt_other, &["commit", "-qm", "after prune"]);
    let landed3 = lab.aigit(&wt_other, &["land"]);
    assert_eq!(landed3["ok"], true, "{landed3}");
    lab.settle();

    // 9. 确认被保留的分支确实能用 git worktree add 找回。
    let restored = lab.root.join("restored-wt-done");
    lab.git(
        &lab.repo(),
        &[
            "worktree",
            "add",
            "-q",
            restored.to_str().unwrap(),
            "aigit/wt-done",
        ],
    );
    assert!(restored.join("feature.txt").is_file());
}

#[test]
fn prune_handles_unmerged_head_content_in_trunk_and_protects_unlanded_overwrite() {
    if common::process_table_is_incomplete() {
        return;
    }
    let lab = Lab::new("prune-content-check");
    // 关掉自动跟主干，构造“提交内容已进主干但工作目录 HEAD 没并入主干”的真实场景。
    lab.config_set("aigit.follow", "false");

    let wt_same = lab.connect("wt-same");
    let wt_later = lab.connect("wt-later");
    let wt_unlanded = lab.connect("wt-unlanded");
    let wt_driver = lab.connect("wt-driver");

    // 1. wt-same 提交 x.txt=v1；主干通过 wt-driver 落入完全相同的 x.txt=v1（wt-same 没同步）。
    lab.write(&wt_same, "x.txt", "v1\n");
    lab.git(&wt_same, &["add", "x.txt"]);
    lab.git(&wt_same, &["commit", "-qm", "x v1"]);

    lab.write(&wt_driver, "x.txt", "v1\n");
    lab.git(&wt_driver, &["add", "x.txt"]);
    lab.git(&wt_driver, &["commit", "-qm", "land x v1"]);
    assert_eq!(lab.aigit(&wt_driver, &["land"])["ok"], true);
    lab.settle();

    // 2. wt-later 提交 z.txt=v1；主干先落入 z.txt=v1，后来又改成 z.txt=v2。
    lab.write(&wt_later, "z.txt", "v1\n");
    lab.git(&wt_later, &["add", "z.txt"]);
    lab.git(&wt_later, &["commit", "-qm", "z v1"]);

    lab.write(&wt_driver, "z.txt", "v1\n");
    lab.git(&wt_driver, &["add", "z.txt"]);
    lab.git(&wt_driver, &["commit", "-qm", "land z v1"]);
    assert_eq!(lab.aigit(&wt_driver, &["land"])["ok"], true);
    lab.settle();

    lab.write(&wt_driver, "z.txt", "v2\n");
    lab.git(&wt_driver, &["add", "z.txt"]);
    lab.git(&wt_driver, &["commit", "-qm", "land z v2"]);
    assert_eq!(lab.aigit(&wt_driver, &["land"])["ok"], true);
    lab.settle();

    // 3. wt-unlanded 提交了从未进过主干的 z.txt=never-landed（哪怕主干改过 z.txt，也绝不能删！）。
    lab.write(&wt_unlanded, "z.txt", "never-landed\n");
    lab.git(&wt_unlanded, &["add", "z.txt"]);
    lab.git(&wt_unlanded, &["commit", "-qm", "z unlanded"]);

    // 4. 同文件并发改不同行：wt-merged 改第 1 行，wt-driver 改末尾行；主干合并了两者但 wt-merged 没同步。
    lab.write(
        &wt_driver,
        "shared.txt",
        "l1\nl2\nl3\nl4\nl5\nl6\nl7\nl8\nl9\nl10\n",
    );
    lab.git(&wt_driver, &["add", "shared.txt"]);
    lab.git(&wt_driver, &["commit", "-qm", "seed shared"]);
    assert_eq!(lab.aigit(&wt_driver, &["land"])["ok"], true);
    lab.settle();

    let wt_merged = lab.connect("wt-merged");
    lab.write(
        &wt_merged,
        "shared.txt",
        "L1-edited\nl2\nl3\nl4\nl5\nl6\nl7\nl8\nl9\nl10\n",
    );
    lab.git(&wt_merged, &["add", "shared.txt"]);
    lab.git(&wt_merged, &["commit", "-qm", "edit line 1"]);

    lab.write(
        &wt_driver,
        "shared.txt",
        "l1\nl2\nl3\nl4\nl5\nl6\nl7\nl8\nl9\nL10-edited\n",
    );
    lab.git(&wt_driver, &["add", "shared.txt"]);
    lab.git(&wt_driver, &["commit", "-qm", "edit line 10"]);
    assert_eq!(lab.aigit(&wt_driver, &["land"])["ok"], true);
    lab.settle();

    // 模拟 wt-merged 的改动已合并进主干（主干同时含 L1-edited 和 L10-edited），但 wt-merged 本地未同步。
    lab.write(
        &wt_driver,
        "shared.txt",
        "L1-edited\nl2\nl3\nl4\nl5\nl6\nl7\nl8\nl9\nL10-edited\n",
    );
    lab.git(&wt_driver, &["add", "shared.txt"]);
    lab.git(&wt_driver, &["commit", "-qm", "merged both lines"]);
    assert_eq!(lab.aigit(&wt_driver, &["land"])["ok"], true);
    lab.settle();

    // du 和 prune 共用同一判断。
    let du = lab.disk(&["du", "--json"]).json;
    assert_eq!(find_dir(&du, "wt-same")["in_trunk"], true, "{du}");
    assert_eq!(find_dir(&du, "wt-later")["in_trunk"], true, "{du}");
    assert_eq!(find_dir(&du, "wt-merged")["in_trunk"], true, "{du}");
    assert_eq!(find_dir(&du, "wt-unlanded")["in_trunk"], false, "{du}");

    let expire = if platform::complete_process_table().is_ok() {
        "now"
    } else {
        for wt in [&wt_same, &wt_later, &wt_merged] {
            set_worktree_age(wt, 7_200);
        }
        "1h"
    };
    let res = lab.disk(&[
        "prune",
        "--expire",
        expire,
        wt_same.to_str().unwrap(),
        wt_later.to_str().unwrap(),
        wt_merged.to_str().unwrap(),
        wt_unlanded.to_str().unwrap(),
        "--json",
    ]);
    assert_eq!(res.code, 0, "{} {}", res.out, res.err);
    assert_eq!(find_dir(&res.json, "wt-same")["pruned"], true);
    assert_eq!(find_dir(&res.json, "wt-later")["pruned"], true);
    assert_eq!(find_dir(&res.json, "wt-merged")["pruned"], true);
    assert_eq!(find_dir(&res.json, "wt-unlanded")["pruned"], false);
    assert_eq!(find_dir(&res.json, "wt-unlanded")["reason"], "not_in_trunk");
    assert!(!wt_same.exists());
    assert!(!wt_later.exists());
    assert!(!wt_merged.exists());
    assert!(wt_unlanded.is_dir());
}

#[test]
fn prune_reports_git_refusal_without_force_validates_args_and_respects_lock() {
    if common::process_table_is_incomplete() {
        return;
    }
    let lab = Lab::new("prune-errors");

    // 1. 在主仓提交一个子模块并推进 refs/aigit/main，再从该提交建工作目录并初始化子模块，
    //    让工作区干净且内容全在主干，测试 git worktree remove 不加 --force 时的真实拒绝。
    let sub_src = lab.root.join("sub-origin");
    fs::create_dir_all(&sub_src).unwrap();
    lab.git(&sub_src, &["init", "-q"]);
    lab.write(&sub_src, "s.txt", "sub\n");
    lab.git(&sub_src, &["add", "s.txt"]);
    lab.git(&sub_src, &["commit", "-qm", "sub init"]);

    lab.git(
        &lab.repo(),
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            "-q",
            sub_src.to_str().unwrap(),
            "deps/sub",
        ],
    );
    lab.git(&lab.repo(), &["commit", "-qm", "add submodule"]);
    let main_head = lab.git(&lab.repo(), &["rev-parse", "HEAD"]);
    lab.git(&lab.repo(), &["update-ref", "refs/aigit/main", &main_head]);

    let wt_sub = lab.connect("wt-sub");
    lab.git(
        &wt_sub,
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "update",
            "--init",
            "-q",
        ],
    );

    let expire = if platform::complete_process_table().is_ok() {
        "now"
    } else {
        set_worktree_age(&wt_sub, 7_200);
        "1h"
    };
    let res = lab.disk(&[
        "prune",
        "--expire",
        expire,
        wt_sub.to_str().unwrap(),
        "--json",
    ]);
    assert_eq!(res.code, 0, "{} {}", res.out, res.err);
    let row = find_dir(&res.json, "wt-sub");
    assert_eq!(row["verdict"], "failed", "{row}");
    assert_eq!(row["pruned"], false, "{row}");
    assert_eq!(row["reason"], "remove_failed", "{row}");
    assert!(
        row["message"].as_str().unwrap().contains("submodule"),
        "must report git's verbatim refusal: {row}"
    );
    assert!(wt_sub.is_dir(), "refused worktree must remain on disk");

    // 2. 非法 --expire 与不存在的工作目录显式报错。
    let bad_exp = lab.disk(&["prune", "--expire", "forever", "--json"]);
    assert_ne!(bad_exp.code, 0);
    assert_eq!(bad_exp.json["error"], "usage");

    let bad_dir = lab.disk(&["prune", "/nonexistent/wt", "--json"]);
    assert_ne!(bad_dir.code, 0);
    assert_eq!(bad_dir.json["error"], "no_dir");

    // 3. 锁忙时直接退出 0 并报 busy: true。
    let lock_path = lab.data_dir().join("disk/lock");
    let _held_lock = fsutil::lock_exclusive(&lock_path).unwrap();
    let busy_expire = if platform::complete_process_table().is_ok() {
        "now"
    } else {
        "1h"
    };
    let busy = lab.disk(&["prune", "--expire", busy_expire, "--json"]);
    assert_eq!(busy.code, 0, "{} {}", busy.out, busy.err);
    assert_eq!(busy.json["busy"], true, "{}", busy.out);
    assert!(Path::new(&wt_sub).is_dir());
}

#[test]
fn partial_process_snapshot_keeps_expired_worktree() {
    if !common::process_table_is_incomplete() {
        return;
    }
    let lab = Lab::new("prune-partial-process-table");
    let wt = lab.connect("worker");
    set_worktree_age(&wt, 8 * 24 * 60 * 60);

    let result = lab.disk(&["prune", "--expire", "7d", "--json"]);
    assert_eq!(result.code, 0, "{} {}", result.out, result.err);
    let row = find_dir(&result.json, "worker");
    assert_eq!(row["verdict"], "keep", "{}", result.out);
    assert_eq!(row["reason"], "no_procs", "{}", result.out);
    assert!(wt.is_dir());
}
