//! 重复装卸联测，覆盖回收规则切换、预置用户配置与收窄忽略规则时的私密文件保护。

use crate::lab::{CLAUDE_CFG, DEMO_CFG, LifecycleLab, assert_kept, find_dir, require_demo_tools};
use crate::{USER_EXCLUDE_HEADER, assert_json_contains};
use serde_json::{Value, json};
use std::fs;
use std::path::Path;

fn assert_cycle_mixed_intact(lab: &LifecycleLab, wt_mixed: &Path, expect_plugin_enabled: bool) {
    assert_json_contains(&wt_mixed.join(CLAUDE_CFG), "model", &json!("custom-1"));
    let text = lab.repo.read(wt_mixed, CLAUDE_CFG);
    assert_eq!(
        text.contains("aigit-agent@aigit"),
        expect_plugin_enabled,
        "unexpected plugin state in {text}"
    );
    assert_eq!(
        lab.repo
            .read(wt_mixed, ".agents/plugins/aigit-agent/my-ext.txt"),
        "keep-ext\n"
    );
}

fn verify_second_cycle_install_and_remove(
    lab: &LifecycleLab,
    wt_clean: &Path,
    wt_mixed: &Path,
    clean_branch: &str,
) {
    let wts: [&Path; 2] = [wt_clean, wt_mixed];
    // 第 2 轮重装：确认幂等、--check 通过、exclude 块不重复、wt-cycle-clean 再次受 demo 保护。
    let re = lab.setup(&["--only", "agent"]);
    assert_eq!(re.code, 0, "{} {}", re.out, re.err);
    assert_eq!(re.json["changed"], true);
    assert_eq!(lab.setup(&["--only", "agent"]).json["changed"], false);
    assert_eq!(lab.setup(&["--check"]).code, 0);
    assert!(wt_clean.join(DEMO_CFG).is_file() && lab.demo_evidence_of(wt_clean).is_file());
    assert!(lab.manifest_of(wt_clean).is_file());
    assert_cycle_mixed_intact(lab, wt_mixed, true);
    assert_eq!(
        lab.exclude_text()
            .matches("# aigit-agent-demo start")
            .count(),
        1
    );
    assert_eq!(lab.exclude_text().matches("# aigit-setup start").count(), 1);
    assert_kept(
        &lab.prune_ready(&wts, false).json,
        "wt-cycle-clean",
        "other_ignored",
    );
    assert_kept(
        &lab.prune_ready(&wts, false).json,
        "wt-cycle-mixed",
        "other_ignored",
    );

    // 第 2 轮整套卸载（含幂等重跑）：实跑 prune 回收 wt-cycle-clean、保留 wt-cycle-mixed 与全部设置。
    assert_eq!(lab.setup(&["--remove"]).code, 0);
    assert_eq!(lab.setup(&["--remove"]).json["changed"], false);
    let pr = lab.prune_ready(&wts, false);
    assert_eq!(find_dir(&pr.json, "wt-cycle-clean")["pruned"], true);
    assert!(!wt_clean.exists() && lab.branch_exists(clean_branch));
    assert_kept(&pr.json, "wt-cycle-mixed", "other_ignored");
    assert_cycle_mixed_intact(lab, wt_mixed, false);
    let excl = lab.exclude_text();
    assert!(excl.starts_with(USER_EXCLUDE_HEADER) && !excl.contains("# aigit-agent-demo start"));
    assert_eq!(
        lab.local_config_all("aigit.generated"),
        vec!["user-build.gen"]
    );
    lab.assert_demo_registration();
    lab.assert_global_settings_intact();
}

#[cfg_attr(not(unix), ignore = "需要 Unix 环境运行 aigit-agent-demo 与假宿主脚本")]
#[test]
fn repeated_install_uninstall_cycles_preserve_user_settings_and_prune_rules() {
    if !require_demo_tools(
        "repeated_install_uninstall_cycles_preserve_user_settings_and_prune_rules",
    ) {
        return;
    }
    let lab = LifecycleLab::new("repeat-cycles");
    fs::write(lab.exclude_path(), USER_EXCLUDE_HEADER).unwrap();
    lab.repo.git(
        &lab.repo.repo,
        &[
            "config",
            "--local",
            "--add",
            "aigit.generated",
            "user-build.gen",
        ],
    );

    let wt_clean = lab.repo.connect("wt-cycle-clean");
    let wt_mixed = lab.repo.connect("wt-cycle-mixed");
    lab.finish_worktree_with_commit(&wt_clean, "src/c1.txt", "clean done\n", "c1");
    lab.finish_worktree_with_commit(&wt_mixed, "src/c2.txt", "mixed done\n", "c2");
    let clean_branch = lab
        .repo
        .git(&wt_clean, &["rev-parse", "--abbrev-ref", "HEAD"]);
    let wts: [&Path; 2] = [&wt_clean, &wt_mixed];

    // 第 1 轮安装与混写用户配置。
    assert_eq!(lab.setup(&["--only", "agent"]).code, 0);
    assert_eq!(lab.setup(&["--only", "agent"]).json["changed"], false);
    assert_eq!(lab.setup(&["--check"]).code, 0);
    lab.repo.write(
        &wt_mixed,
        CLAUDE_CFG,
        "{\"enabledPlugins\":{\"aigit-agent@aigit\":true},\"model\":\"custom-1\"}\n",
    );
    lab.repo.write(
        &wt_mixed,
        ".agents/plugins/aigit-agent/my-ext.txt",
        "keep-ext\n",
    );
    assert_kept(
        &lab.prune_ready(&wts, true).json,
        "wt-cycle-clean",
        "other_ignored",
    );
    assert_kept(
        &lab.prune_ready(&wts, true).json,
        "wt-cycle-mixed",
        "other_ignored",
    );

    // 第 1 轮卸载（单家 demo -> 整套 --remove）：wt-cycle-clean 转为可删（先不删），用户设置保留。
    assert_eq!(lab.setup(&["--host", "demo", "--remove"]).code, 0);
    assert!(!wt_clean.join(DEMO_CFG).exists() && !lab.demo_evidence_of(&wt_clean).exists());
    assert_eq!(lab.setup(&["--remove"]).code, 0);
    assert!(!wt_clean.join(".claude").exists() && !wt_clean.join(".agents").exists());
    assert_cycle_mixed_intact(&lab, &wt_mixed, false);
    assert_eq!(
        find_dir(&lab.prune_ready(&wts, true).json, "wt-cycle-clean")["verdict"],
        "prune"
    );
    assert_kept(
        &lab.prune_ready(&wts, true).json,
        "wt-cycle-mixed",
        "other_ignored",
    );

    verify_second_cycle_install_and_remove(&lab, &wt_clean, &wt_mixed, &clean_branch);
}

#[cfg_attr(not(unix), ignore = "需要 Unix 环境运行 aigit-agent-demo 与假宿主脚本")]
#[test]
fn preexisting_visible_claude_settings_stay_visible_and_intact_across_cycles_and_prune() {
    if !require_demo_tools(
        "preexisting_visible_claude_settings_stay_visible_and_intact_across_cycles_and_prune",
    ) {
        return;
    }
    let lab = LifecycleLab::new("preexist-cycles");
    let wt_pre = lab.repo.connect("wt-pre-claude");
    let wt_clean = lab.repo.connect("wt-pre-clean");
    lab.finish_worktree_with_commit(&wt_pre, "src/p1.txt", "p1\n", "p1");
    lab.finish_worktree_with_commit(&wt_clean, "src/p2.txt", "p2\n", "p2");
    lab.repo.write(
        &wt_pre,
        CLAUDE_CFG,
        "{\"permissions\":{\"allow\":[\"Read\"]}}\n",
    );
    let wts: [&Path; 2] = [&wt_pre, &wt_clean];
    let want_perm = json!({"allow": ["Read"]});

    for round in 1..=2 {
        let ins = lab.setup(&["--only", "agent"]);
        assert_eq!(ins.code, 0, "round {round}: {} {}", ins.out, ins.err);
        assert_eq!(lab.setup(&["--check"]).code, 0, "round {round}");
        assert!(!lab.is_ignored(&wt_pre, CLAUDE_CFG));
        assert_json_contains(&wt_pre.join(CLAUDE_CFG), "permissions", &want_perm);
        assert!(
            lab.repo
                .read(&wt_pre, CLAUDE_CFG)
                .contains("aigit-agent@aigit")
        );
        assert_kept(&lab.prune_ready(&wts, false).json, "wt-pre-claude", "dirty");
        assert_kept(&lab.prune_ready(&wts, false).json, "wt-pre-clean", "dirty");

        assert_eq!(lab.setup(&["--remove"]).code, 0, "round {round}");
        assert_json_contains(&wt_pre.join(CLAUDE_CFG), "permissions", &want_perm);
        assert!(
            !lab.repo
                .read(&wt_pre, CLAUDE_CFG)
                .contains("aigit-agent@aigit")
        );
        assert!(!wt_clean.join(".claude").exists() && !wt_clean.join(".demo-host").exists());
        assert_eq!(
            find_dir(&lab.prune_ready(&wts, true).json, "wt-pre-clean")["verdict"],
            "prune"
        );
        assert_kept(&lab.prune_ready(&wts, true).json, "wt-pre-claude", "dirty");
    }

    let final_pr = lab.prune_ready(&wts, false);
    assert_eq!(find_dir(&final_pr.json, "wt-pre-clean")["pruned"], true);
    assert!(!wt_clean.exists());
    assert_kept(&final_pr.json, "wt-pre-claude", "dirty");
    assert_json_contains(&wt_pre.join(CLAUDE_CFG), "permissions", &want_perm);
    lab.assert_demo_registration();
    lab.assert_global_settings_intact();
}

fn assert_private_files_protected(lab: &LifecycleLab, wt_priv: &Path, pr_json: &Value) {
    for rel in [".claude/settings.local.json", ".agents/notes/secret[1].txt"] {
        assert!(lab.is_ignored(wt_priv, rel), "{rel} must remain ignored");
    }
    let row = assert_kept(pr_json, "wt-private", "other_ignored");
    let ignored: Vec<&str> = row["ignored"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(ignored.contains(&".claude/settings.local.json"), "{row}");
    assert!(ignored.contains(&".agents/notes/secret[1].txt"), "{row}");
    assert_eq!(
        lab.repo.read(wt_priv, ".claude/settings.local.json"),
        "{\"secret\":\"s1\"}\n"
    );
    assert_eq!(
        lab.repo.read(wt_priv, ".agents/notes/secret[1].txt"),
        "s2\n"
    );
}

#[cfg_attr(not(unix), ignore = "需要 Unix 环境运行 aigit-agent-demo 与假宿主脚本")]
#[test]
fn narrowing_managed_directory_rules_protects_private_files_across_cycles_and_prune() {
    if !require_demo_tools(
        "narrowing_managed_directory_rules_protects_private_files_across_cycles_and_prune",
    ) {
        return;
    }
    let lab = LifecycleLab::new("managed-exclude-demo");
    let broad_exclude = format!(
        "{USER_EXCLUDE_HEADER}\n# aigit-setup start\n/.claude/\n/.agents/\n# aigit-setup end\n"
    );
    fs::write(lab.exclude_path(), broad_exclude).unwrap();

    let wt_priv = lab.repo.connect("wt-private");
    let wt_clean = lab.repo.connect("wt-clean");
    lab.finish_worktree_with_commit(&wt_priv, "src/priv.txt", "priv\n", "priv");
    lab.finish_worktree_with_commit(&wt_clean, "src/clean.txt", "clean\n", "clean");
    lab.repo.write(
        &wt_priv,
        ".claude/settings.local.json",
        "{\"secret\":\"s1\"}\n",
    );
    lab.repo
        .write(&wt_priv, ".agents/notes/secret[1].txt", "s2\n");
    let wts: [&Path; 2] = [&wt_priv, &wt_clean];

    // 1. 安装时收窄目录规则、精确保护私密文件、并存 demo 块，且新技能对 git 与 publish 可见。
    let r1 = lab.setup(&["--only", "agent"]);
    assert_eq!(r1.code, 0, "{} {}", r1.out, r1.err);
    assert_eq!(lab.setup(&["--check"]).code, 0);
    let excl = lab.exclude_text();
    assert!(
        excl.contains("# aigit-agent-demo start")
            && excl.contains("/.claude/settings.local.json")
            && excl.contains("/.agents/notes/secret\\[1].txt")
            && !excl
                .lines()
                .any(|line| matches!(line, "/.claude/" | "/.agents/"))
    );
    lab.repo.write(
        &wt_clean,
        ".agents/skills/new-skill/SKILL.md",
        "# new skill\n",
    );
    assert!(!lab.is_ignored(&wt_clean, ".agents/skills/new-skill/SKILL.md"));
    lab.finish_worktree_with_commit(
        &wt_clean,
        ".agents/skills/new-skill/SKILL.md",
        "# new skill\n",
        "add skill",
    );

    // 2. 卸载 -> 回收：wt-clean 可回收，wt-private 私密文件仍被忽略且整目录保留。
    assert_eq!(lab.setup(&["--remove"]).code, 0);
    let pr1 = lab.prune_ready(&wts, false);
    assert_eq!(find_dir(&pr1.json, "wt-clean")["pruned"], true);
    assert!(!wt_clean.exists());
    assert_private_files_protected(&lab, &wt_priv, &pr1.json);

    // 3. 再次重装再卸载：私密文件继续受保护不被暴露或删掉，用户原有 exclude 规则仍在。
    assert_eq!(lab.setup(&["--only", "agent"]).code, 0);
    assert_eq!(lab.setup(&["--remove"]).code, 0);
    let pr2 = lab.prune_ready(&[&wt_priv], false);
    assert_private_files_protected(&lab, &wt_priv, &pr2.json);
    assert!(lab.exclude_text().starts_with(USER_EXCLUDE_HEADER));
    lab.assert_demo_registration();
    lab.assert_global_settings_intact();
}
