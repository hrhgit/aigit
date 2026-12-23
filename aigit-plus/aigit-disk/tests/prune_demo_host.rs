//! 第五家外部宿主（`demo-host`）与文件保护交叉场景联测：
//! 以真实 `aigit`、`aigit-agent`、`aigit-setup`、`aigit-disk` 与 `examples/demo-host/aigit-agent-demo`
//! 在隔离临时家目录内重放单家安装、手改/混写配置、整目录回收 dry-run/执行、卸载后再回收、
//! 同路径重建、预置未知文件、适配器缺失与软链接防护，并与内置 `agy` 插件包逐项对照。
//!
//! 行为边界：
//! - 未卸载的外部宿主目录因缺少 `aigit-generated.json` 证据而被 `disk prune` 保守保留（`other_ignored`）；
//! - 内置 `agy` 凭绑定到工作目录的 `aigit-generated.json` 安全回收干净目录，并拦截手改、额外文件与同路径重建；
//! - 任何来源不明、手改或混写配置均不被覆盖或误删，且全程不触碰隔离临时家目录。

mod common;
#[path = "prune_demo_host/lab.rs"]
mod lab;

use aigit_plugin_kit::testing::wait_for_ok;
use common::setup_lab::{copy_tree, find_dir, prune, run_setup};
use lab::{AGY_DIR, AGY_HOOKS, DEMO_CFG, DemoLab, assert_kept, host_asset, unproven_entries};
use serde_json::json;
use std::fs;

fn verify_builtin_agy_prune_control() {
    if common::process_table_is_incomplete() {
        return;
    }
    let agy = DemoLab::new("agy-control", false, false);
    let wt_agy = agy.repo.connect("wt-agy");
    let branch = agy
        .repo
        .git(&wt_agy, &["rev-parse", "--abbrev-ref", "HEAD"]);
    run_setup(&agy.repo);
    assert!(agy.manifest_of(&wt_agy).is_file());

    let du = find_dir(&agy.du_json(), "wt-agy").clone();
    assert!(du["generated"]["files"].as_u64().unwrap() >= 2, "{du}");
    assert_eq!(du["ignored"]["files"], 0, "{du}");
    assert_eq!(
        find_dir(&prune(&agy.repo, &[&wt_agy], true).json, "wt-agy")["verdict"],
        "prune"
    );
    assert!(wt_agy.is_dir(), "dry-run must not delete wt-agy");
    assert_eq!(
        find_dir(&prune(&agy.repo, &[&wt_agy], false).json, "wt-agy")["pruned"],
        true
    );
    assert!(!wt_agy.exists() && agy.branch_exists(&branch));
    agy.assert_home_untouched();
}

#[test]
fn demo_single_host_install_is_conservatively_kept_by_prune_unlike_builtin_agy() {
    if common::process_table_is_incomplete() {
        return;
    }
    let demo = DemoLab::new("demo-single", true, false);
    let wt_demo = demo.repo.connect("wt-demo");
    let branch = demo
        .repo
        .git(&wt_demo, &["rev-parse", "--abbrev-ref", "HEAD"]);

    // 1. 单家预演只读，零写入，不碰内置 agy 与隔离家目录。
    let dry = demo.setup(&["--host", "demo", "--dry-run"]);
    assert_eq!(dry.code, 0, "{} {}", dry.out, dry.err);
    assert_eq!(dry.json["steps"][0]["id"], "extra-hosts");
    assert_eq!(dry.json["steps"][0]["status"], "planned");
    assert!(!demo.repo.repo.join(DEMO_CFG).exists() && !wt_demo.join(DEMO_CFG).exists());
    assert!(!demo.exclude_text().contains("# aigit-agent-demo start"));
    demo.assert_home_untouched();

    // 2. 单家安装、二次幂等与检查：不写 aigit.generated、不写清单、不装 agy。
    let ins1 = demo.setup(&["--host", "demo"]);
    assert_eq!(ins1.code, 0, "{} {}", ins1.out, ins1.err);
    assert_eq!(ins1.json["changed"], true);
    assert!(demo.repo.repo.join(DEMO_CFG).is_file() && wt_demo.join(DEMO_CFG).is_file());
    assert!(!wt_demo.join(".agents").exists() && !demo.manifest_of(&wt_demo).exists());
    assert_ne!(
        demo.repo
            .git_try(&demo.repo.repo, &["config", "--get-all", "aigit.generated"])
            .code,
        0
    );
    assert!(demo.exclude_text().contains("/.demo-host/aigit-agent.json"));

    assert_eq!(demo.setup(&["--host", "demo"]).json["changed"], false);
    let chk = demo.setup(&["--host", "demo", "--check"]);
    assert_eq!(chk.code, 0, "{} {}", chk.out, chk.err);
    assert_eq!(chk.json["hosts"][0]["external"], true);
    assert_eq!(chk.json["hosts"][0]["installed"], true);

    // 3. 未卸载的外部宿主目录：du 归入 ignored，prune dry-run 与实跑均保守保留；对照内置 agy 可直接回收。
    let du = find_dir(&demo.du_json(), "wt-demo").clone();
    assert_eq!(du["generated"]["files"], 0, "{du}");
    assert_eq!(du["ignored"]["files"], 1, "{du}");
    for dry_run in [true, false] {
        let pr = prune(&demo.repo, &[], dry_run);
        let row = assert_kept(&pr.json, "wt-demo", "other_ignored");
        assert_eq!(row["ignored"], json!([DEMO_CFG]), "{row}");
    }
    verify_builtin_agy_prune_control();

    // 4. demo 单家卸载预演/执行后再回收：干净工作目录被回收，分支、登记与隔离家目录保留。
    assert_eq!(
        demo.setup(&["--host", "demo", "--remove", "--dry-run"])
            .code,
        0
    );
    assert!(wt_demo.join(DEMO_CFG).is_file());
    let rm = demo.setup(&["--host", "demo", "--remove"]);
    assert_eq!(rm.code, 0, "{} {}", rm.out, rm.err);
    assert!(!wt_demo.join(DEMO_CFG).exists());
    assert!(!demo.exclude_text().contains("# aigit-agent-demo start"));
    demo.assert_demo_registration();

    assert_eq!(
        find_dir(&prune(&demo.repo, &[&wt_demo], true).json, "wt-demo")["verdict"],
        "prune"
    );
    assert_eq!(
        find_dir(&prune(&demo.repo, &[&wt_demo], false).json, "wt-demo")["pruned"],
        true
    );
    assert!(!wt_demo.exists() && demo.branch_exists(&branch));
    demo.assert_home_untouched();
}

#[test]
fn coexisting_demo_and_agy_blocks_prune_until_demo_single_host_uninstall() {
    if common::process_table_is_incomplete() {
        return;
    }
    let lab = DemoLab::new("coexist", true, false);
    let wt_both = lab.repo.connect("wt-both");
    run_setup(&lab.repo);

    // 双宿主同时接入：exclude 两块独立，清单只记 agy。
    assert!(wt_both.join(AGY_HOOKS).is_file() && wt_both.join(DEMO_CFG).is_file());
    let exclude = lab.exclude_text();
    assert!(
        exclude.contains("# aigit-setup start") && exclude.contains("# aigit-agent-demo start")
    );
    let manifest_text = fs::read_to_string(lab.manifest_of(&wt_both)).unwrap();
    assert!(manifest_text.contains(AGY_HOOKS) && !manifest_text.contains(DEMO_CFG));

    // 新接工作目录经 dir_connected 自动装齐 agy 与 demo。
    let wt_conn = lab.repo.connect("wt-conn");
    wait_for_ok("dir_connected installs both agy and demo", || {
        let r = lab
            .repo
            .aigit_raw(&lab.repo.repo, &["plugin", "run"], &[], None);
        if r.code == 0 && r.json["running"] == true {
            return Err(format!("plugin run running: {}", r.json));
        }
        if lab.manifest_of(&wt_conn).is_file() && wt_conn.join(DEMO_CFG).is_file() {
            Ok(())
        } else {
            Err("waiting for agy manifest and demo config".into())
        }
    });

    // 卸载 demo 前两目录均被保守保留，且不破坏内置 agy 文件。
    for dry_run in [true, false] {
        let pr = prune(&lab.repo, &[], dry_run);
        for name in ["wt-both", "wt-conn"] {
            let row = assert_kept(&pr.json, name, "other_ignored");
            assert_eq!(row["ignored"], json!([DEMO_CFG]), "{row}");
        }
    }

    // 单家卸载 demo：不动内置 agy、清单、exclude 块、agent 登记与 host.demo.path。
    let rm = lab.setup(&["--host", "demo", "--remove"]);
    assert_eq!(rm.code, 0, "{} {}", rm.out, rm.err);
    assert!(!wt_both.join(DEMO_CFG).exists() && !wt_conn.join(DEMO_CFG).exists());
    assert!(wt_both.join(AGY_HOOKS).is_file() && lab.manifest_of(&wt_both).is_file());
    assert!(lab.exclude_text().contains("# aigit-setup start"));
    assert!(!lab.exclude_text().contains("# aigit-agent-demo start"));
    assert_eq!(
        lab.repo.aigit(&lab.repo.repo, &["agent", "status"])["installed"],
        true
    );
    lab.assert_demo_registration();

    // 卸载 demo 后只剩清单作证的 agy 生成物，两目录均可安全回收。
    let dry_after = prune(&lab.repo, &[&wt_both, &wt_conn], true);
    let pr_after = prune(&lab.repo, &[&wt_both, &wt_conn], false);
    for name in ["wt-both", "wt-conn"] {
        assert_eq!(find_dir(&dry_after.json, name)["verdict"], "prune");
        assert_eq!(find_dir(&pr_after.json, name)["pruned"], true);
    }
    assert!(!wt_both.exists() && !wt_conn.exists() && lab.repo.repo.join(AGY_HOOKS).is_file());
    lab.assert_home_untouched();
}

#[test]
fn hand_edited_and_mixed_demo_config_survives_setup_uninstall_and_prune_vs_agy() {
    if common::process_table_is_incomplete() {
        return;
    }
    let lab = DemoLab::new("mixed", true, false);
    let wt_clean = lab.repo.connect("wt-demo-clean");
    let wt_demo_edit = lab.repo.connect("wt-demo-edit");
    let wt_sibling = lab.repo.connect("wt-demo-sibling");
    let wt_agy_edit = lab.repo.connect("wt-agy-edit");
    let wt_agy_late = lab.repo.connect("wt-agy-late");
    run_setup(&lab.repo);

    let mixed_demo = "{\"managed_by\":\"aigit-agent-demo\",\"user_secret\":\"keep-demo\"}\n";
    let mixed_agy = "{\"hooks\":{\"user_custom\":true}}\n";
    lab.repo.write(&wt_demo_edit, DEMO_CFG, mixed_demo);
    lab.repo
        .write(&wt_sibling, ".demo-host/user-note.txt", "keep-sibling\n");
    lab.repo.write(&wt_agy_edit, AGY_HOOKS, mixed_agy);

    // 手改 demo 配置后，预演与实装都必须拒绝覆盖，检查报未就绪。
    for args in [&["--host", "demo", "--dry-run"][..], &["--host", "demo"]] {
        let r = lab.setup(args);
        assert_ne!(r.code, 0, "expected conflict refusal: {}", r.out);
        assert_eq!(r.json["ok"], false, "{}", r.out);
    }
    assert_eq!(lab.repo.read(&wt_demo_edit, DEMO_CFG), mixed_demo);
    assert_eq!(lab.setup(&["--host", "demo", "--check"]).json["ok"], false);

    // 卸载前 dry-run 与实跑均保留：demo 手改按 other_ignored，同目录用户文件按 dirty，agy 带 changed。
    for dry_run in [true, false] {
        let pre = prune(&lab.repo, &[], dry_run);
        assert_kept(&pre.json, "wt-demo-edit", "other_ignored");
        assert_kept(&pre.json, "wt-demo-sibling", "dirty");
        let pre_agy = assert_kept(&pre.json, "wt-agy-edit", "other_ignored");
        assert!(unproven_entries(pre_agy).contains(&(AGY_HOOKS.into(), "changed".into())));
    }

    // 单家卸载 demo：清干净目录，保留手改配置与同目录用户文件，且保留 exclude 块不暴露手改文件。
    assert_eq!(lab.setup(&["--host", "demo", "--remove"]).code, 0);
    assert!(!wt_clean.join(DEMO_CFG).exists() && !wt_agy_edit.join(DEMO_CFG).exists());
    assert_eq!(lab.repo.read(&wt_demo_edit, DEMO_CFG), mixed_demo);
    assert!(lab.exclude_text().contains("/.demo-host/aigit-agent.json"));
    assert_eq!(lab.repo.git(&wt_demo_edit, &["status", "--porcelain"]), "");

    // 卸载 demo 后预演再后手改 wt-agy-late：实跑必须重扫复核并挡住删除。
    let mid_dry = prune(&lab.repo, &[&wt_clean, &wt_agy_late], true);
    assert_eq!(find_dir(&mid_dry.json, "wt-demo-clean")["verdict"], "prune");
    assert_eq!(find_dir(&mid_dry.json, "wt-agy-late")["verdict"], "prune");
    assert_kept(&mid_dry.json, "wt-agy-edit", "generated_unproven");

    lab.repo.write(&wt_agy_late, AGY_HOOKS, mixed_agy);
    let mid = prune(&lab.repo, &[&wt_clean], false);
    assert_eq!(find_dir(&mid.json, "wt-demo-clean")["pruned"], true);
    assert!(!wt_clean.exists());
    for (name, reason) in [
        ("wt-demo-edit", "other_ignored"),
        ("wt-demo-sibling", "dirty"),
        ("wt-agy-edit", "generated_unproven"),
        ("wt-agy-late", "generated_unproven"),
    ] {
        assert_kept(&mid.json, name, reason);
    }

    // 整套卸载后再回收：agy 写精确保护行保留手改 hooks.json，demo 混写与用户文件全完好。
    assert_eq!(lab.setup(&["--only", "agent", "--remove"]).code, 0);
    assert!(
        lab.exclude_text()
            .contains("/.agents/plugins/aigit-agent/hooks.json")
    );
    assert!(lab.exclude_text().contains("/.demo-host/aigit-agent.json"));
    let final_pr = prune(&lab.repo, &[], false);
    for (name, reason) in [
        ("wt-demo-edit", "other_ignored"),
        ("wt-demo-sibling", "dirty"),
        ("wt-agy-edit", "other_ignored"),
        ("wt-agy-late", "other_ignored"),
    ] {
        assert_kept(&final_pr.json, name, reason);
    }
    assert_eq!(lab.repo.read(&wt_demo_edit, DEMO_CFG), mixed_demo);
    assert_eq!(
        lab.repo.read(&wt_sibling, ".demo-host/user-note.txt"),
        "keep-sibling\n"
    );
    assert_eq!(lab.repo.read(&wt_agy_edit, AGY_HOOKS), mixed_agy);
    assert_eq!(lab.repo.read(&wt_agy_late, AGY_HOOKS), mixed_agy);
    lab.assert_home_untouched();
}

#[test]
fn same_path_recreated_worktree_protects_unknown_and_mixed_configs_for_demo_and_agy() {
    if common::process_table_is_incomplete() {
        return;
    }
    let lab = DemoLab::new("recreate", true, false);
    let wt_pruned = lab.repo.connect("wt-pruned-rebuild");
    let wt_agy = lab.repo.connect("wt-agy-same");
    let wt_demo_mixed = lab.repo.connect("wt-demo-mixed");
    let wt_demo_same = lab.repo.connect("wt-demo-lookalike");
    run_setup(&lab.repo);

    let orig_demo_bytes = fs::read(wt_demo_same.join(DEMO_CFG)).unwrap();
    let mixed_demo = "{\"managed_by\":\"aigit-agent-demo\",\"user_secret\":\"recreated\"}\n";
    let agy_pkg = host_asset(&["hosts", "agy"]);

    // A. 真实卸载 + 真实定向 disk prune 后在原路径重建；B. 强删后同路径重建 + 拷来主检出清单对照。
    assert_eq!(lab.setup(&["--host", "demo", "--remove"]).code, 0);
    let pr_one = lab.prune_one(&wt_pruned);
    assert_eq!(find_dir(&pr_one.json, "wt-pruned-rebuild")["pruned"], true);
    assert!(!wt_pruned.exists());
    lab.add_detached(&wt_pruned);
    assert!(!lab.manifest_of(&wt_pruned).exists());

    assert_eq!(lab.setup(&["--host", "demo"]).code, 0);
    for wt in [&wt_agy, &wt_demo_mixed, &wt_demo_same] {
        lab.force_recreate(wt);
    }
    let wt_copied = lab.repo.root.join("wt-copied-manifest");
    lab.add_detached(&wt_copied);
    fs::copy(lab.manifest_of(&lab.repo.repo), lab.manifest_of(&wt_copied)).unwrap();

    for wt in [&wt_pruned, &wt_agy, &wt_copied] {
        copy_tree(&agy_pkg, &wt.join(AGY_DIR));
    }
    lab.repo.write(&wt_pruned, DEMO_CFG, mixed_demo);
    lab.repo.write(&wt_demo_mixed, DEMO_CFG, mixed_demo);
    lab.repo
        .write_bytes(&wt_demo_same, DEMO_CFG, &orig_demo_bytes);

    let names = [
        "wt-pruned-rebuild",
        "wt-agy-same",
        "wt-copied-manifest",
        "wt-demo-mixed",
        "wt-demo-lookalike",
    ];
    for dry_run in [true, false] {
        let pr = prune(&lab.repo, &[], dry_run);
        for name in names {
            assert_kept(&pr.json, name, "other_ignored");
        }
    }

    // 即使仓库留有旧版 aigit.generated 的 agy 路径，重建与跨目录仍按 generated_unproven 挡住。
    lab.git(&[
        "config",
        "--add",
        "aigit.generated",
        ".agents/plugins/aigit-agent/",
    ]);
    let pr_legacy = prune(&lab.repo, &[], true);
    assert_kept(&pr_legacy.json, "wt-agy-same", "generated_unproven");
    assert_kept(&pr_legacy.json, "wt-copied-manifest", "generated_unproven");
    lab.git(&["config", "--unset-all", "aigit.generated"]);

    // 在重建目录执行卸载后再回收：demo 保留混写配置；内置 agy 凭无清单保留同内容文件。
    assert_eq!(
        lab.setup_in(&wt_demo_mixed, &["--host", "demo", "--remove"])
            .code,
        0
    );
    assert_eq!(
        lab.setup_in(&wt_agy, &["--only", "agent", "--remove"]).code,
        0
    );
    let pr_after = prune(&lab.repo, &[], false);
    for name in names {
        assert_eq!(find_dir(&pr_after.json, name)["verdict"], "keep");
    }
    assert_eq!(lab.repo.read(&wt_demo_mixed, DEMO_CFG), mixed_demo);
    assert_eq!(lab.repo.read(&wt_pruned, DEMO_CFG), mixed_demo);
    assert_eq!(
        fs::read(wt_demo_same.join(DEMO_CFG)).unwrap(),
        orig_demo_bytes
    );
    assert!(wt_agy.join(AGY_HOOKS).is_file() && wt_pruned.join(AGY_HOOKS).is_file());
    lab.assert_home_untouched();
}

#[test]
fn preexisting_unowned_files_missing_adapter_and_partial_setup_are_preserved() {
    if common::process_table_is_incomplete() {
        return;
    }
    // 1. 安装前已有来源不明的 demo 配置与同内容 agy 包：setup 遇 demo 冲突停下，已有文件全部保留。
    let lab = DemoLab::new("preexisting", true, false);
    let wt_pre_demo = lab.repo.connect("wt-pre-demo");
    let wt_pre_agy = lab.repo.connect("wt-pre-agy");
    let pre_demo_text = "{\"owner\":\"unknown-user\",\"token\":\"keep\"}\n";
    lab.repo.write(&wt_pre_demo, DEMO_CFG, pre_demo_text);
    copy_tree(&host_asset(&["hosts", "agy"]), &wt_pre_agy.join(AGY_DIR));

    let orig_agy_hooks = fs::read(wt_pre_agy.join(AGY_HOOKS)).unwrap();

    let partial = lab.setup(&["--only", "agent"]);
    assert_ne!(
        partial.code, 0,
        "expected extra-hosts conflict: {}",
        partial.out
    );
    assert_eq!(
        partial.json["error"], "extra_host_failed",
        "{}",
        partial.out
    );
    assert_eq!(lab.repo.read(&wt_pre_demo, DEMO_CFG), pre_demo_text);

    // Agy 安全备份了原 hooks.json 到 <data>/setup/backup/ 并仅认领新写的 hooks.json，其余既有文件保持未认领。
    let backup_root = lab.repo.data_dir().join("setup/backup");
    assert!(
        backup_root.is_dir(),
        "expected agy backup under {backup_root:?}"
    );
    let mut found_backup = false;
    for entry in fs::read_dir(&backup_root).unwrap().flatten() {
        let candidate = entry.path().join("wt-pre-agy").join(AGY_HOOKS);
        if candidate.is_file() && fs::read(&candidate).unwrap() == orig_agy_hooks {
            found_backup = true;
            break;
        }
    }
    assert!(
        found_backup,
        "original pre-existing hooks.json must be preserved in {backup_root:?}"
    );
    if lab.manifest_of(&wt_pre_agy).is_file() {
        let manifest: serde_json::Value =
            serde_json::from_slice(&fs::read(lab.manifest_of(&wt_pre_agy)).unwrap()).unwrap();
        let paths: Vec<&str> = manifest["files"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|f| f["path"].as_str())
            .collect();
        assert_eq!(paths, vec![AGY_HOOKS], "{manifest}");
    }

    for dry_run in [true, false] {
        let pr = prune(&lab.repo, &[], dry_run);
        assert_kept(&pr.json, "wt-pre-demo", "dirty");
        assert_kept(&pr.json, "wt-pre-agy", "dirty");
    }
    assert!(wt_pre_agy.join(AGY_HOOKS).is_file());
    lab.assert_home_untouched();

    // 2. 适配器程序消失后：卸载明确失败，demo 配置仍留在盘上，disk prune 保守保留整目录。
    let gone = DemoLab::new("missing-bin", true, true);
    let wt_gone = gone.repo.connect("wt-gone-bin");
    assert_eq!(gone.setup(&["--host", "demo"]).code, 0);
    fs::remove_file(&gone.adapter).unwrap();

    let rm = gone.setup(&["--host", "demo", "--remove"]);
    assert_ne!(rm.code, 0, "{}", rm.out);
    assert_eq!(rm.json["error"], "extra_host_failed", "{}", rm.out);
    for dry_run in [true, false] {
        let pr = prune(&gone.repo, &[], dry_run);
        let row = assert_kept(&pr.json, "wt-gone-bin", "other_ignored");
        assert_eq!(row["ignored"], json!([DEMO_CFG]), "{row}");
    }
    assert!(wt_gone.join(DEMO_CFG).is_file());
    gone.assert_home_untouched();
}

#[cfg(unix)]
#[test]
fn symlinked_demo_config_is_rejected_by_setup_and_preserved_by_prune() {
    if common::process_table_is_incomplete() {
        return;
    }
    let lab = DemoLab::new("symlink-demo", true, false);
    let wt_demo_link = lab.repo.connect("wt-demo-link");
    let wt_agy_link = lab.repo.connect("wt-agy-link");
    run_setup(&lab.repo);

    let outside_demo = lab.repo.root.join("outside-demo.json");
    let outside_agy = lab.repo.root.join("outside-agy.json");
    fs::copy(wt_demo_link.join(DEMO_CFG), &outside_demo).unwrap();
    fs::copy(wt_agy_link.join(AGY_HOOKS), &outside_agy).unwrap();
    fs::remove_file(wt_demo_link.join(DEMO_CFG)).unwrap();
    fs::remove_file(wt_agy_link.join(AGY_HOOKS)).unwrap();
    std::os::unix::fs::symlink(&outside_demo, wt_demo_link.join(DEMO_CFG)).unwrap();
    std::os::unix::fs::symlink(&outside_agy, wt_agy_link.join(AGY_HOOKS)).unwrap();

    // demo 拒绝覆盖软链接，卸载保留软链接；disk prune 在卸载前后均不删软链接及外部目标。
    assert_eq!(
        lab.setup(&["--host", "demo", "--dry-run"]).json["ok"],
        false
    );
    assert_eq!(lab.setup(&["--host", "demo"]).json["ok"], false);
    assert_eq!(lab.setup(&["--host", "demo", "--remove"]).code, 0);
    assert!(
        wt_demo_link
            .join(DEMO_CFG)
            .symlink_metadata()
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert!(!wt_agy_link.join(DEMO_CFG).exists());

    for dry_run in [true, false] {
        let pr = prune(&lab.repo, &[], dry_run);
        assert_kept(&pr.json, "wt-demo-link", "other_ignored");
        let d_agy = assert_kept(&pr.json, "wt-agy-link", "generated_unproven");
        assert!(unproven_entries(d_agy).contains(&(AGY_HOOKS.into(), "not_file".into())));
    }
    assert!(outside_demo.is_file() && outside_agy.is_file());
    lab.assert_home_untouched();
}
