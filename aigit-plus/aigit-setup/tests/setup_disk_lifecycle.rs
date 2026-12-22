//! 安装（`aigit-setup`）与回收（`aigit-disk`）真实端到端联测：
//! 使用本次构建的真实 `aigit`、`aigit-setup`、`aigit-agent`、`aigit-disk` 与独立单文件
//! `examples/demo-host/aigit-agent-demo`，在隔离临时仓库与隔离家目录中补齐已有联测缺口：
//! 1. 真实 `demo` hook + `publish`/`land` 产生的已完成工作树（含后台占位释放与主干合并提交），
//!    核对受保护用户改动（混写配置、包外用户文件、技能、`.env`、仅暂存索引改动、手改 `demo` 配置）
//!    不被 `prune`，正确卸载后干净完成态目录按 `--expire` 与规则回收；
//! 2. 多轮重复装卸（见 `cycles.rs`）与预置用户配置、收窄忽略规则时的文件保护；
//! 3. 移除清单中的 agent 后仍能卸下孤立的宿主接入；
//! 4. 仅安装 Claude，比较用户混写配置和纯生成配置在卸载前后的回收结果。

#[path = "setup_disk_lifecycle/claude.rs"]
mod claude;
#[path = "setup_disk_lifecycle/cycles.rs"]
mod cycles;
#[path = "setup_disk_lifecycle/lab.rs"]
mod lab;

use lab::{
    AGY_HOOKS, CLAUDE_CFG, DEMO_CFG, LifecycleLab, assert_kept, find_dir, make_tagged_cache,
    require_demo_tools, set_worktree_age,
};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};

pub(crate) const USER_EXCLUDE_HEADER: &str = "# user custom rules\n*.user-tmp\n";

pub(crate) fn assert_json_contains(path: &Path, key: &str, want: &Value) {
    let val: Value = serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
    assert_eq!(&val[key], want, "unexpected {key} in {}", path.display());
}

fn drive_demo_hook_hold_and_land(lab: &LifecycleLab, wt: &Path) {
    let cwd = wt.display().to_string();
    let inbox = lab.repo.root.join("inbox/demo.jsonl");
    fs::create_dir_all(inbox.parent().unwrap()).unwrap();
    lab.demo_hook(
        wt,
        "session_start",
        &json!({
            "hook": "session_start", "session": "s-done", "cwd": cwd,
            "source": "startup", "wake_inbox": inbox.display().to_string(),
        }),
    );

    // 后台任务建立目录占位：期间 prune 必须按 held 保留。
    lab.demo_hook(
        wt,
        "before_tool",
        &json!({
            "hook": "before_tool", "session": "s-done", "cwd": cwd,
            "call_id": "bg-1", "tool_name": "edit",
            "tool_input": {"path": "src/hook_feature.txt", "run_in_background": true},
        }),
    );
    assert_kept(&lab.prune_ready(&[wt], true).json, "wt-done-hook", "held");
    assert_kept(&lab.prune_ready(&[wt], false).json, "wt-done-hook", "held");

    // 写入改动并完成后台任务、触发 turn_end 自动发布并落地主干。
    lab.repo
        .write(wt, "src/hook_feature.txt", "delivered via demo hook\n");
    lab.demo_hook(
        wt,
        "after_tool",
        &json!({
            "hook": "after_tool", "session": "s-done", "cwd": cwd,
            "call_id": "bg-1", "tool_name": "edit",
            "tool_input": {"path": "src/hook_feature.txt"}, "ok": true,
        }),
    );
    lab.demo_hook(
        wt,
        "turn_end",
        &json!({
            "hook": "turn_end", "session": "s-done", "cwd": cwd,
            "outcome": "normal", "background": false, "can_continue": true,
        }),
    );
    lab.wait_queue_and_plugins();
    lab.trunk_has_file("src/hook_feature.txt", "delivered via demo hook\n");
    let sync = lab.repo.aigit_raw(wt, &["sync"], &[], None);
    assert_eq!(sync.code, 0, "{} {}", sync.out, sync.err);
    lab.wait_queue_and_plugins();
    assert_eq!(lab.repo.git(wt, &["status", "--porcelain"]), "");
}

fn seed_finished_protected_worktrees(lab: &LifecycleLab) -> (PathBuf, PathBuf, PathBuf) {
    let wt_mixed = lab.connect_and_wait_hosts("wt-done-user-mixed");
    lab.finish_worktree_with_commit(&wt_mixed, "src/feat_mixed.txt", "mixed ok\n", "feat mixed");
    let mixed_claude = "{\"enabledPlugins\":{\"aigit-agent@aigit\":true},\"permissions\":{\"allow\":[\"Bash(ls)\"]}}\n";
    lab.repo.write(&wt_mixed, CLAUDE_CFG, mixed_claude);
    lab.repo.write(
        &wt_mixed,
        ".agents/plugins/aigit-agent/user-pref.json",
        "{\"pref\":1}\n",
    );
    lab.repo.write(
        &wt_mixed,
        ".agents/skills/my-skill/SKILL.md",
        "# my skill\n",
    );
    lab.repo.write(&wt_mixed, ".env", "SECRET_TOKEN=keep-me\n");

    let wt_staged = lab.connect_and_wait_hosts("wt-done-staged-demo");
    lab.finish_worktree_with_commit(
        &wt_staged,
        "src/feat_staged.txt",
        "staged ok\n",
        "feat staged",
    );
    lab.repo.write(&wt_staged, "README.md", "# staged only\n");
    lab.repo.git(&wt_staged, &["add", "README.md"]);
    lab.repo.write(&wt_staged, "README.md", "# lifecycle\n");
    let edited_demo = "{\"managed_by\":\"aigit-agent-demo\",\"user_note\":\"keep-demo\"}\n";
    lab.repo.write(&wt_staged, DEMO_CFG, edited_demo);

    let wt_unlanded = lab.connect_and_wait_hosts("wt-unlanded");
    lab.repo
        .write(&wt_unlanded, "src/local.txt", "not landed\n");
    lab.repo.git(&wt_unlanded, &["add", "src/local.txt"]);
    lab.repo.git(&wt_unlanded, &["commit", "-qm", "local only"]);

    (wt_mixed, wt_staged, wt_unlanded)
}

fn assert_pre_uninstall_du_and_prune(lab: &LifecycleLab, all_wts: &[&Path]) {
    let du_full = find_dir(&lab.du(), "wt-done-full-rm").clone();
    assert!(
        du_full["generated"]["files"].as_u64().unwrap() >= 2,
        "{du_full}"
    );
    assert!(
        du_full["caches"]
            .as_array()
            .is_some_and(|c| c.iter().any(|x| x["bytes"].as_u64().unwrap_or(0) > 0)),
        "{du_full}"
    );
    assert_eq!(du_full["ignored"]["files"], 1, "{du_full}");
    for dry in [true, false] {
        let pr = lab.prune_ready(all_wts, dry);
        assert_kept(&pr.json, "wt-done-hook", "other_ignored");
        assert_kept(&pr.json, "wt-done-full-rm", "other_ignored");
        assert_kept(&pr.json, "wt-done-user-mixed", "dirty");
        assert_kept(&pr.json, "wt-done-staged-demo", "dirty");
        assert_kept(&pr.json, "wt-unlanded", "not_in_trunk");
    }
}

fn assert_protected_edits_and_settings_intact(
    lab: &LifecycleLab,
    wt_mixed: &Path,
    wt_staged: &Path,
) {
    assert_json_contains(
        &wt_mixed.join(CLAUDE_CFG),
        "permissions",
        &json!({"allow": ["Bash(ls)"]}),
    );
    assert!(
        !lab.repo
            .read(wt_mixed, CLAUDE_CFG)
            .contains("aigit-agent@aigit")
    );
    assert_eq!(
        lab.repo
            .read(wt_mixed, ".agents/plugins/aigit-agent/user-pref.json"),
        "{\"pref\":1}\n"
    );
    assert_eq!(
        lab.repo.read(wt_mixed, ".agents/skills/my-skill/SKILL.md"),
        "# my skill\n"
    );
    assert_eq!(lab.repo.read(wt_mixed, ".env"), "SECRET_TOKEN=keep-me\n");
    assert_eq!(
        lab.repo.git(wt_staged, &["show", ":README.md"]),
        "# staged only"
    );
    assert!(
        lab.repo
            .read(wt_staged, DEMO_CFG)
            .contains("\"user_note\":\"keep-demo\"")
    );
    assert_eq!(lab.disk(&["status", "--json"]).json["installed"], true);
    assert_eq!(lab.local_config_all("aigit.generated"), vec!["custom.gen"]);
    assert!(lab.exclude_text().starts_with(USER_EXCLUDE_HEADER));
    lab.assert_demo_registration();
    lab.assert_global_settings_intact();
    lab.trunk_has_file("src/hook_feature.txt", "delivered via demo hook\n");
    lab.trunk_has_file("src/feat_full.txt", "full ok\n");
}

#[cfg_attr(not(unix), ignore = "需要 Unix 环境运行 aigit-agent-demo 与假宿主脚本")]
#[test]
fn finished_worktrees_via_demo_hooks_protect_user_edits_and_prune_after_uninstall() {
    if !require_demo_tools(
        "finished_worktrees_via_demo_hooks_protect_user_edits_and_prune_after_uninstall",
    ) {
        return;
    }
    let lab = LifecycleLab::new("finished-e2e");
    fs::write(lab.exclude_path(), USER_EXCLUDE_HEADER).unwrap();
    lab.repo.git(
        &lab.repo.repo,
        &[
            "config",
            "--local",
            "--add",
            "aigit.generated",
            "custom.gen",
        ],
    );
    assert_eq!(lab.disk(&["install", "--json"]).code, 0);

    // 1. 装上 agent（含 claude、agy 与独立 demo），确认检查通过。
    let r_setup = lab.setup(&["--only", "agent"]);
    assert_eq!(r_setup.code, 0, "{} {}", r_setup.out, r_setup.err);
    assert_eq!(lab.setup(&["--check"]).code, 0);

    // 2. 真实 demo hook 走通占位 -> 释放 -> 发布 -> 落地；另建合并主干后含缓存与自定义生成物的完成目录。
    let wt_hook = lab.connect_and_wait_hosts("wt-done-hook");
    let hook_branch = lab
        .repo
        .git(&wt_hook, &["rev-parse", "--abbrev-ref", "HEAD"]);
    drive_demo_hook_hold_and_land(&lab, &wt_hook);

    let wt_full = lab.connect_and_wait_hosts("wt-done-full-rm");
    let full_branch = lab
        .repo
        .git(&wt_full, &["rev-parse", "--abbrev-ref", "HEAD"]);
    lab.finish_worktree_with_commit(&wt_full, "src/feat_full.txt", "full ok\n", "feat full");

    let (wt_mixed, wt_staged, wt_unlanded) = seed_finished_protected_worktrees(&lab);
    assert_eq!(lab.repo.aigit_raw(&wt_full, &["sync"], &[], None).code, 0);
    lab.wait_queue_and_plugins();
    make_tagged_cache(&wt_full, "target", 7200);
    lab.repo.write(&wt_full, "custom.gen", "rebuildable\n");
    fs::write(
        lab.exclude_path(),
        format!(
            "{}\ncustom.gen\n",
            lab.exclude_text().trim_end_matches('\n')
        ),
    )
    .unwrap();

    // 3. 卸载 demo 前：du 分块正确，已完成工作树按规则保守保留。
    let all_wts: [&Path; 5] = [&wt_hook, &wt_full, &wt_mixed, &wt_staged, &wt_unlanded];
    assert_pre_uninstall_du_and_prune(&lab, &all_wts);
    // 无进程表平台的预演会把候选工作目录拨旧。恢复 wt_full 的新时间，供后续 recent 检查使用。
    set_worktree_age(&wt_full, 0);

    // 4. 单家卸载 demo：wt-done-hook 凭清单回收；wt-done-full-rm 在 --expire 1h 下先按 recent 保留。
    assert_eq!(lab.setup(&["--host", "demo", "--remove"]).code, 0);
    assert!(!wt_hook.join(DEMO_CFG).exists() && !lab.demo_evidence_of(&wt_hook).exists());
    assert!(
        wt_staged.join(DEMO_CFG).is_file(),
        "edited demo config must stay"
    );
    assert_eq!(
        find_dir(&lab.prune_ready(&[&wt_hook], true).json, "wt-done-hook")["verdict"],
        "prune"
    );
    assert_kept(&lab.prune("1h", true).json, "wt-done-full-rm", "recent");
    let pr_one = lab.prune_one_ready(&wt_hook);
    assert_eq!(find_dir(&pr_one.json, "wt-done-hook")["pruned"], true);
    assert!(!wt_hook.exists() && lab.branch_exists(&hook_branch));

    // 5. 整套 --remove 后将 wt-done-full-rm 拨旧并按 --expire 1h 回收；核对全部用户改动与设置。
    assert_eq!(lab.setup(&["--remove"]).code, 0);
    assert!(!wt_full.join(CLAUDE_CFG).exists() && !wt_full.join(AGY_HOOKS).exists());
    set_worktree_age(&wt_full, 7200);
    let pr_final = lab.prune("1h", false);
    assert_eq!(find_dir(&pr_final.json, "wt-done-full-rm")["pruned"], true);
    assert!(!wt_full.exists() && lab.branch_exists(&full_branch));
    assert_kept(&pr_final.json, "wt-done-user-mixed", "dirty");
    assert_kept(&pr_final.json, "wt-done-staged-demo", "dirty");
    assert_kept(&pr_final.json, "wt-unlanded", "not_in_trunk");
    assert_protected_edits_and_settings_intact(&lab, &wt_mixed, &wt_staged);
}

/// Changing the managed plugins must detach project hooks before dropping the agent.
#[cfg_attr(not(unix), ignore = "需要 Unix 环境运行 aigit-agent-demo 与假宿主脚本")]
#[test]
fn dropping_agent_via_filter_then_remove_leaves_clean_worktree_prunable() {
    if !require_demo_tools("dropping_agent_via_filter_then_remove_leaves_clean_worktree_prunable") {
        return;
    }
    let lab = LifecycleLab::new("skip-agent-bug");
    lab.link_bigfile();
    let wt_done = lab.repo.connect("wt-done");
    lab.finish_worktree_with_commit(&wt_done, "src/s1.txt", "done\n", "s1");

    assert_eq!(lab.setup(&["--only", "agent"]).code, 0);
    let before = lab.local_config_all("aigit-setup.plugins");
    assert_eq!(lab.setup(&["--only", "bigfile", "--dry-run"]).code, 0);
    assert!(wt_done.join(CLAUDE_CFG).is_file() && wt_done.join(AGY_HOOKS).is_file());
    assert!(wt_done.join(DEMO_CFG).is_file());
    assert_eq!(lab.local_config_all("aigit-setup.plugins"), before);
    // Fail the adapter after project removal has started. A retry must still
    // know about the agent and complete the job before saving the new list.
    let saved = lab.adapter.with_extension("saved");
    fs::rename(&lab.adapter, &saved).unwrap();
    aigit_plugin_kit::testing::write_exec(&lab.adapter, "#!/bin/sh\nexit 1\n");
    let failed = lab.setup(&["--only", "bigfile"]);
    assert_ne!(failed.code, 0, "{failed:?}");
    assert_eq!(lab.local_config_all("aigit-setup.plugins"), before);
    assert!(wt_done.join(DEMO_CFG).is_file());
    fs::rename(&saved, &lab.adapter).unwrap();
    let switch = lab.setup(&["--only", "bigfile"]);
    assert_eq!(switch.code, 0, "{switch:?}");

    assert!(
        !wt_done.join(CLAUDE_CFG).exists()
            && !wt_done.join(AGY_HOOKS).exists()
            && !wt_done.join(DEMO_CFG).exists(),
        "dropping agent left orphan host files: claude={}, agy={}, demo={}",
        wt_done.join(CLAUDE_CFG).exists(),
        wt_done.join(AGY_HOOKS).exists(),
        wt_done.join(DEMO_CFG).exists(),
    );
    lab.assert_global_settings_intact();
    lab.assert_demo_registration();
    assert_eq!(lab.setup(&["--remove"]).code, 0);
    let pr = lab.prune_ready(&[&wt_done], true);
    assert_eq!(
        find_dir(&pr.json, "wt-done")["verdict"],
        "prune",
        "clean finished worktree blocked after setup --remove: {}",
        pr.out
    );
}
