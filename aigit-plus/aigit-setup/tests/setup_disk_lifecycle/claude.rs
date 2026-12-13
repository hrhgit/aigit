//! A clean completed directory and one with a user-edited Claude configuration.
use super::lab::{CLAUDE_CFG, LifecycleLab, assert_kept, find_dir};
use super::{USER_EXCLUDE_HEADER, assert_json_contains};
use serde_json::{Value, json};
use std::{fs, path::Path};

fn step_status<'a>(json: &'a Value, id: &str) -> Option<&'a str> {
    json["steps"]
        .as_array()?
        .iter()
        .find(|s| s["id"].as_str() == Some(id))
        .and_then(|s| s["status"].as_str())
}

#[test]
fn failed_install_restoring_original_bytes_does_not_revive_a_claim() {
    let lab = LifecycleLab::claude_only("reinstall-after-write");
    let wt = lab.repo.connect("wt-reinstall");
    lab.finish_worktree_with_commit(&wt, "src/done.txt", "done\n", "done");
    let install = ["--only", "agent"];
    assert_eq!(lab.setup(&install).code, 0);
    let config = wt.join(CLAUDE_CFG);
    let original = fs::read(&config).unwrap();
    let manifest = lab.manifest_of(&wt);
    assert!(manifest.is_file());
    assert_eq!(
        find_dir(&lab.prune_ready(&[&wt], true).json, "wt-reinstall")["verdict"],
        "prune"
    );

    // 用户移除开关。重装时宿主恰好恢复了原字节，但在 setup 记新清单之前报错。
    lab.repo.write(&wt, CLAUDE_CFG, "{\"enabledPlugins\":{}}\n");
    let fail = lab.repo.bin_dir.join("claude.fail");
    fs::write(&fail, "after-install").unwrap();
    let failed = lab.setup(&install);
    assert_eq!(failed.code, 1, "{}", failed.out);
    assert_eq!(failed.json["failed_step"], "host:claude:wt-reinstall");
    assert_eq!(step_status(&failed.json, "owned"), Some("not_run"));
    assert_eq!(fs::read(&config).unwrap(), original);
    assert!(!manifest.exists());

    for retry in [false, true] {
        if retry {
            fs::remove_file(&fail).unwrap();
            assert_eq!(lab.setup(&install).code, 0);
            assert!(!manifest.exists());
        }
        let prune = lab.prune_ready(&[&wt], false);
        assert_kept(&prune.json, "wt-reinstall", "other_ignored");
        assert_eq!(fs::read(&config).unwrap(), original);
    }
}

#[test]
fn changed_market_invalidates_an_existing_claim_before_prune() {
    for remove in [false, true] {
        let lab = LifecycleLab::claude_only(if remove {
            "foreign-remove"
        } else {
            "foreign-retry"
        });
        let wt = lab.repo.connect("wt-market");
        lab.finish_worktree_with_commit(&wt, "src/done.txt", "done\n", "done");
        let install = ["--only", "agent"];
        assert_eq!(lab.setup(&install).code, 0);
        let config = wt.join(CLAUDE_CFG);
        let original = fs::read(&config).unwrap();
        let manifest = lab.manifest_of(&wt);
        let before = fs::read(&manifest).unwrap();
        assert_eq!(
            find_dir(&lab.prune_ready(&[&wt], true).json, "wt-market")["verdict"],
            "prune"
        );

        let markets = lab.home.join(".claude/plugins/known_marketplaces.json");
        fs::create_dir_all(markets.parent().unwrap()).unwrap();
        fs::write(
            &markets,
            r#"{"aigit":{"source":{"source":"github","repo":"other/aigit"}}}"#,
        )
        .unwrap();
        assert_eq!(lab.setup(&["--check"]).code, 1);
        let args = if remove { &["--remove"][..] } else { &install };
        let mut dry = args.to_vec();
        dry.push("--dry-run");
        assert_eq!(lab.setup(&dry).code, 0);
        assert_eq!(fs::read(&manifest).unwrap(), before);
        let out = lab.setup(args);
        assert_eq!(out.code, 0, "{}", out.out);
        assert!(!manifest.exists(), "{}", out.out);
        for dry_run in [true, false] {
            let prune = lab.prune_ready(&[&wt], dry_run);
            assert_ne!(
                find_dir(&prune.json, "wt-market")["verdict"],
                "prune",
                "{}",
                prune.out
            );
            assert_eq!(fs::read(&config).unwrap(), original);
        }
    }
}

fn assert_claude_dry_run_readonly(lab: &LifecycleLab, dirs: &[&Path]) {
    let dry = lab.setup(&["--only", "agent", "--dry-run"]);
    assert_eq!(dry.code, 0, "{} {}", dry.out, dry.err);
    assert_eq!(dry.json["ok"], true, "{}", dry.out);
    assert_eq!(dry.json["mode"], "dry_run", "{}", dry.out);
    assert_eq!(dry.json["changed"], false, "{}", dry.out);
    for id in [
        "plugin:agent",
        "exclude",
        "host:claude",
        "host:claude:wt-clean",
        "host:claude:wt-user",
        "owned",
    ] {
        assert_eq!(step_status(&dry.json, id), Some("planned"), "{}", dry.out);
    }
    for dir in dirs {
        assert!(!dir.join(CLAUDE_CFG).exists(), "dry-run wrote {dir:?}");
        assert!(!lab.manifest_of(dir).exists(), "dry-run wrote manifest");
    }
    assert_eq!(lab.exclude_text(), USER_EXCLUDE_HEADER);
    assert!(lab.claude_log().is_empty(), "{:?}", lab.claude_log());
    assert!(lab.local_config_all("aigit-setup.role").is_empty());
    assert_eq!(
        lab.repo.aigit(&lab.repo.repo, &["agent", "status"])["installed"],
        false
    );
    lab.assert_global_settings_intact();
}

fn assert_claude_installed_and_idempotent(lab: &LifecycleLab, dirs: &[&Path], wt_clean: &Path) {
    let ins = lab.setup(&["--only", "agent"]);
    assert_eq!(ins.code, 0, "{} {}", ins.out, ins.err);
    assert_eq!(ins.json["changed"], true, "{}", ins.out);
    for id in [
        "plugin:agent",
        "host:claude",
        "host:claude:wt-clean",
        "host:claude:wt-user",
    ] {
        assert_eq!(step_status(&ins.json, id), Some("done"), "{}", ins.out);
    }
    assert_eq!(
        lab.repo.aigit(&lab.repo.repo, &["agent", "status"])["installed"],
        true
    );
    for dir in dirs {
        assert_json_contains(
            &dir.join(CLAUDE_CFG),
            "enabledPlugins",
            &json!({"aigit-agent@aigit": true}),
        );
        let manifest = fs::read_to_string(lab.manifest_of(dir)).unwrap();
        assert!(manifest.contains(CLAUDE_CFG), "{manifest}");
    }
    assert_eq!(lab.claude_log().len(), 3, "{:?}", lab.claude_log());
    assert!(
        lab.claude_log()
            .iter()
            .all(|call| call[1] == "install" && call[6] == "project"),
        "{:?}",
        lab.claude_log()
    );
    assert!(lab.exclude_text().starts_with(USER_EXCLUDE_HEADER));
    assert!(lab.is_ignored(wt_clean, CLAUDE_CFG));
    assert!(!lab.is_ignored(wt_clean, ".claude/agents/reviewer.md"));
    assert!(lab.local_config_all("aigit.generated").is_empty());

    let chk = lab.setup(&["--check"]);
    assert_eq!(chk.code, 0, "{} {}", chk.out, chk.err);
    let claude = chk.json["hosts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|h| h["name"] == "claude")
        .unwrap();
    assert_eq!(claude["installed"], true);
    assert_eq!(claude["scope"], "project");
    assert_eq!(claude["ok"], true);
    assert!(chk.json["unclaimed"].is_null());

    let du_clean = find_dir(&lab.du(), "wt-clean").clone();
    assert_eq!(du_clean["generated"]["files"], 1, "{du_clean}");
    assert_eq!(du_clean["ignored"]["files"], 0, "{du_clean}");

    // 幂等重跑：不改动文件，也不再调用假 Claude CLI。
    let rerun = lab.setup(&["--only", "agent"]);
    assert_eq!(rerun.code, 0, "{} {}", rerun.out, rerun.err);
    assert_eq!(rerun.json["changed"], false, "{}", rerun.out);
    for id in [
        "host:claude",
        "host:claude:wt-clean",
        "host:claude:wt-user",
        "exclude",
        "owned",
    ] {
        assert_eq!(step_status(&rerun.json, id), Some("skip"), "{}", rerun.out);
    }
    assert_eq!(lab.claude_log().len(), 3, "{:?}", lab.claude_log());
}

fn assert_claude_user_settings_intact(wt_user: &Path, expect_plugin_enabled: bool) {
    let cfg: Value = serde_json::from_str(&fs::read_to_string(wt_user.join(CLAUDE_CFG)).unwrap())
        .expect("valid json in user settings");
    assert_eq!(
        cfg["enabledPlugins"].get("aigit-agent@aigit") == Some(&json!(true)),
        expect_plugin_enabled,
        "{cfg}"
    );
    assert_eq!(cfg["enabledPlugins"]["other@mkt"], json!(true), "{cfg}");
    assert_eq!(cfg["permissions"], json!({"allow": ["Bash(ls)"]}), "{cfg}");
    assert_eq!(cfg["model"], json!("user-claude"), "{cfg}");
}

fn assert_claude_uninstall_preserves_user_content(lab: &LifecycleLab, wt_user: &Path) {
    let rm_dry = lab.setup(&["--remove", "--dry-run"]);
    assert_eq!(rm_dry.code, 0, "{} {}", rm_dry.out, rm_dry.err);
    assert_eq!(rm_dry.json["mode"], "remove_dry_run", "{}", rm_dry.out);
    assert_eq!(rm_dry.json["changed"], false, "{}", rm_dry.out);
    assert_eq!(step_status(&rm_dry.json, "host:claude"), Some("planned"));
    assert_eq!(
        step_status(&rm_dry.json, "host:claude:wt-user"),
        Some("planned")
    );
    assert!(lab.repo.repo.join(CLAUDE_CFG).is_file());
    assert_claude_user_settings_intact(wt_user, true);
    assert_eq!(lab.claude_log().len(), 3, "{:?}", lab.claude_log());

    let rm = lab.setup(&["--remove"]);
    assert_eq!(rm.code, 0, "{} {}", rm.out, rm.err);
    assert_eq!(rm.json["changed"], true, "{}", rm.out);
    assert_eq!(step_status(&rm.json, "host:claude"), Some("done"));
    assert_eq!(step_status(&rm.json, "host:claude:wt-user"), Some("done"));
    assert_eq!(step_status(&rm.json, "uninstall:agent"), Some("done"));
    assert_eq!(
        lab.repo.aigit(&lab.repo.repo, &["agent", "status"])["installed"],
        false
    );
    assert_eq!(lab.claude_log().len(), 5, "{:?}", lab.claude_log());
    assert!(
        lab.claude_log()[3..]
            .iter()
            .all(|call| call[1] == "uninstall" && call[4] == "project"),
        "{:?}",
        lab.claude_log()
    );
    assert!(!lab.repo.repo.join(".claude").exists());
    assert!(!lab.manifest_of(&lab.repo.repo).exists());
    assert_claude_user_settings_intact(wt_user, false);
    assert!(lab.exclude_text().starts_with(USER_EXCLUDE_HEADER));
    assert!(lab.is_ignored(wt_user, CLAUDE_CFG));

    // 卸载幂等重跑 + 卸载后实跑 prune --expire now 仍保留含用户内容的 wt-user。
    let rm_again = lab.setup(&["--remove"]);
    assert_eq!(rm_again.code, 0, "{} {}", rm_again.out, rm_again.err);
    assert_eq!(rm_again.json["changed"], false, "{}", rm_again.out);
    assert_eq!(lab.claude_log().len(), 5, "{:?}", lab.claude_log());

    let pr_after_rm = lab.prune("now", false);
    let kept_rm = assert_kept(&pr_after_rm.json, "wt-user", "other_ignored");
    assert_eq!(kept_rm["ignored"], json!([CLAUDE_CFG]), "{kept_rm}");
    assert_claude_user_settings_intact(wt_user, false);
    lab.assert_global_settings_intact();
}

#[cfg_attr(not(unix), ignore = "需要 Unix 环境运行假 claude 脚本")]
#[test]
fn claude_project_install_dry_run_rerun_user_settings_prune_and_uninstall() {
    let lab = LifecycleLab::claude_only("claude-project-e2e");
    fs::write(lab.exclude_path(), USER_EXCLUDE_HEADER).unwrap();

    let wt_clean = lab.repo.connect("wt-clean");
    let wt_user = lab.repo.connect("wt-user");
    let clean_branch = lab
        .repo
        .git(&wt_clean, &["rev-parse", "--abbrev-ref", "HEAD"]);
    lab.finish_worktree_with_commit(&wt_clean, "src/clean.txt", "clean done\n", "clean");
    lab.finish_worktree_with_commit(&wt_user, "src/user.txt", "user done\n", "user");
    let dirs: [&Path; 3] = [&lab.repo.repo, &wt_clean, &wt_user];

    // 1. 预演只读零写入；首次安装 + 检查 + du + 幂等重跑。
    assert_claude_dry_run_readonly(&lab, &dirs);
    assert_claude_installed_and_idempotent(&lab, &dirs, &wt_clean);

    // 2. 在 wt-user 手加用户设置：预演与实跑 prune --expire now 回收 wt-clean、保留 wt-user。
    let mixed = concat!(
        "{\"enabledPlugins\":{\"aigit-agent@aigit\":true,\"other@mkt\":true},",
        "\"permissions\":{\"allow\":[\"Bash(ls)\"]},\"model\":\"user-claude\"}\n"
    );
    lab.repo.write(&wt_user, CLAUDE_CFG, mixed);
    let chk_edited = lab.setup(&["--check"]);
    assert_eq!(chk_edited.code, 0, "{} {}", chk_edited.out, chk_edited.err);
    assert_eq!(chk_edited.json["unclaimed"][0]["path"], CLAUDE_CFG);
    assert_eq!(chk_edited.json["unclaimed"][0]["why"], "changed");

    let pr_dry = lab.prune("now", true);
    assert_eq!(find_dir(&pr_dry.json, "wt-clean")["verdict"], "prune");
    let dry_user = assert_kept(&pr_dry.json, "wt-user", "generated_unproven");
    assert_eq!(dry_user["unproven"][0]["path"], CLAUDE_CFG, "{dry_user}");
    assert_eq!(dry_user["unproven"][0]["why"], "changed", "{dry_user}");
    assert!(wt_clean.is_dir(), "dry-run prune must not delete wt-clean");

    let pr_real = lab.prune("now", false);
    assert_eq!(find_dir(&pr_real.json, "wt-clean")["pruned"], true);
    assert!(!wt_clean.exists() && lab.branch_exists(&clean_branch));
    assert_kept(&pr_real.json, "wt-user", "generated_unproven");
    assert_claude_user_settings_intact(&wt_user, true);

    // 3. 手改后重跑 setup：不覆盖用户设置、不再调 install、撤销失效清单项，实跑 prune 仍保留。
    let rerun_after_edit = lab.setup(&["--only", "agent"]);
    assert_eq!(
        rerun_after_edit.code, 0,
        "{} {}",
        rerun_after_edit.out, rerun_after_edit.err
    );
    assert_eq!(
        step_status(&rerun_after_edit.json, "host:claude"),
        Some("skip")
    );
    assert_eq!(
        step_status(&rerun_after_edit.json, "host:claude:wt-user"),
        Some("skip")
    );
    assert_eq!(step_status(&rerun_after_edit.json, "owned"), Some("done"));
    assert_eq!(lab.claude_log().len(), 3, "{:?}", lab.claude_log());
    assert!(!lab.manifest_of(&wt_user).exists());
    assert!(lab.manifest_of(&lab.repo.repo).is_file());
    assert_claude_user_settings_intact(&wt_user, true);

    let pr_after_rerun = lab.prune("now", false);
    let kept_rerun = assert_kept(&pr_after_rerun.json, "wt-user", "other_ignored");
    assert_eq!(kept_rerun["ignored"], json!([CLAUDE_CFG]), "{kept_rerun}");
    assert_claude_user_settings_intact(&wt_user, true);

    // 4. 卸载预演零写入；实跑卸载后主目录纯生成物清除，wt-user 用户内容、忽略保护与隔离 HOME 保留。
    assert_claude_uninstall_preserves_user_content(&lab, &wt_user);
}
