//! `aigit setup` + `aigit disk` 联动集成测试：
//! 新版 `aigit setup` 不再向 `aigit.generated` 写入宿主路径，改由各工作目录 `aigit-generated.json`
//! 交给新版 `aigit disk` 独立识别；纯生成物目录照常被 `prune` 回收、`du` 照常单列“生成物”；
//! 装 hook 前就有的 `.env` 以及 `.claude/` 里非生成物文件必须挡下；
//! 混写、改过、旧版无清单、多出的文件、软链接替换、预演后又改、同一路径换目录、安装前就有同样内容、
//! 上层换成软链接与重跑后降级为未认领的文件一律留下。

mod common;

use aigit_plugin_kit::testing::wait_for_ok;
use common::setup_lab::{find_dir, prune, run_setup, setup_lab, setup_project};
use serde_json::{Value, json};
use std::fs;
use std::path::Path;

const PLUGIN_ONLY: &str = "{\"enabledPlugins\":{\"aigit-agent@aigit\":true}}\n";

fn manifest_of(repo: &aigit_plugin_kit::testing::TestRepo, wt: &Path) -> std::path::PathBuf {
    let git_dir = repo.git(wt, &["rev-parse", "--absolute-git-dir"]);
    Path::new(&git_dir).join("aigit-generated.json")
}

fn unproven_paths(entry: &Value) -> Vec<String> {
    entry["unproven"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|u| u["path"].as_str().unwrap_or("").to_string())
        .collect()
}

fn ignored_paths(entry: &Value) -> Vec<String> {
    entry["ignored"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|u| u.as_str().unwrap_or("").to_string())
        .collect()
}

#[test]
fn prune_deletes_setup_hooked_worktree_blocks_preexisting_env_and_du_splits_generated() {
    if common::process_table_is_incomplete() {
        return;
    }
    let repo = setup_lab("generated");
    // 1) wt-hook-only：只有 aigit setup 装的 hook；2) wt-with-env：装 hook 前已有 .env；
    // 3) wt-claude-extra：.claude/ 里另有用户自己的 local-secret.json。
    let wt_hook = repo.connect("wt-hook-only");
    let wt_env = repo.connect("wt-with-env");
    let wt_extra = repo.connect("wt-claude-extra");
    repo.write(&wt_env, ".env", "DB_PASS=keep-before-setup\n");
    repo.write(&wt_extra, ".claude/local-secret.json", "{\"token\":1}\n");

    run_setup(&repo);
    assert!(wt_hook.join(".claude/settings.json").is_file());
    assert!(
        wt_hook
            .join(".agents/plugins/aigit-agent/hooks.json")
            .is_file()
    );
    assert!(manifest_of(&repo, &wt_hook).is_file());
    // 新版 setup 不再把宿主配置路径写进公共配置 aigit.generated。
    let gen_cfg = repo.git_try(&repo.repo, &["config", "--get-all", "aigit.generated"]);
    assert_ne!(
        gen_cfg.code, 0,
        "unexpected aigit.generated: {}",
        gen_cfg.out
    );

    // `aigit disk du --json` 仍从清单识别生成物并单列成一块，不混进其它忽略。
    let du = repo.aigit_plain(&repo.repo, &["disk", "du", "--json"], &[], None);
    assert_eq!(du.code, 0, "{} {}", du.out, du.err);
    assert!(
        du.json["totals"]["generated"].as_u64().unwrap() > 0,
        "{}",
        du.out
    );
    let du_hook = find_dir(&du.json, "wt-hook-only");
    assert!(
        du_hook["generated"]["files"].as_u64().unwrap() >= 2,
        "{du_hook}"
    );
    assert_eq!(du_hook["ignored"]["files"], 0, "{du_hook}");
    let du_env = find_dir(&du.json, "wt-with-env");
    assert_eq!(du_env["ignored"]["files"], 1, "{du_env}");
    let du_txt = repo.aigit_plain(&repo.repo, &["disk", "du"], &[], None);
    assert!(du_txt.out.contains("生成物"), "{}", du_txt.out);

    let pr = prune(&repo, &[&wt_hook], false);
    let r_hook = find_dir(&pr.json, "wt-hook-only");
    assert_eq!(r_hook["verdict"], "prune", "{r_hook}");
    assert_eq!(r_hook["pruned"], true, "{r_hook}");
    assert!(!wt_hook.exists(), "hooked worktree must be pruned");

    let r_env = find_dir(&pr.json, "wt-with-env");
    assert_eq!(r_env["reason"], "other_ignored", "{r_env}");
    assert_eq!(r_env["ignored"], json!([".env"]), "{r_env}");
    assert_eq!(repo.read(&wt_env, ".env"), "DB_PASS=keep-before-setup\n");

    let r_extra = find_dir(&pr.json, "wt-claude-extra");
    assert_eq!(r_extra["verdict"], "keep", "{r_extra}");
    assert_eq!(r_extra["reason"], "dirty", "{r_extra}");
    assert!(wt_extra.join(".claude/local-secret.json").is_file());
}

#[test]
fn prune_keeps_unproven_generated_files_and_rechecks_after_dry_run() {
    if common::process_table_is_incomplete() {
        return;
    }
    let repo = setup_lab("unproven");
    let wt_pure = repo.connect("wt-pure");
    let wt_edited = repo.connect("wt-edited");
    let wt_no_manifest = repo.connect("wt-no-manifest");
    let wt_extra = repo.connect("wt-agy-extra");
    let wt_late = repo.connect("wt-late");
    run_setup(&repo);
    for wt in [&wt_pure, &wt_edited, &wt_no_manifest, &wt_extra, &wt_late] {
        assert_eq!(repo.read(wt, ".claude/settings.json"), PLUGIN_ONLY);
    }

    // 用户在装好的配置里加了自己的设置（混写）。
    let mixed = "{\"enabledPlugins\":{\"aigit-agent@aigit\":true},\"permissions\":{\"allow\":[\"Bash(ls)\"]}}\n";
    repo.write(&wt_edited, ".claude/settings.json", mixed);
    // 丢失清单（无 aigit.generated 且无清单）。
    fs::remove_file(manifest_of(&repo, &wt_no_manifest)).unwrap();
    // AGY 插件目录里多了用户自己的文件。
    repo.write(&wt_extra, ".agents/plugins/aigit-agent/notes.md", "mine\n");
    // 对照：用户自己声明的生成物（证据根以外）照旧按声明跟着删。
    repo.git(
        &repo.repo,
        &["config", "--add", "aigit.generated", "target/"],
    );
    repo.write(&wt_pure, "target/out.bin", "rebuildable\n");

    let dry = prune(&repo, &[&wt_pure, &wt_late], true);
    assert_eq!(
        find_dir(&dry.json, "wt-pure")["verdict"],
        "prune",
        "{}",
        dry.out
    );
    assert_eq!(
        find_dir(&dry.json, "wt-late")["verdict"],
        "prune",
        "{}",
        dry.out
    );
    for (name, path) in [
        ("wt-edited", ".claude/settings.json"),
        ("wt-agy-extra", ".agents/plugins/aigit-agent/notes.md"),
    ] {
        let d = find_dir(&dry.json, name);
        assert_eq!(d["verdict"], "keep", "{d}");
        assert_eq!(d["reason"], "generated_unproven", "{d}");
        assert!(unproven_paths(d).contains(&path.to_string()), "{d}");
    }
    let missing_m = find_dir(&dry.json, "wt-no-manifest");
    assert_eq!(missing_m["verdict"], "keep", "{missing_m}");
    assert_eq!(missing_m["reason"], "other_ignored", "{missing_m}");
    assert!(
        ignored_paths(missing_m).contains(&".claude/settings.json".to_string()),
        "{missing_m}"
    );

    // 预演说能删之后又改了：实跑必须重新核对并留下。
    repo.write(&wt_late, ".claude/settings.json", mixed);

    let pr = prune(&repo, &[&wt_pure], false);
    assert_eq!(find_dir(&pr.json, "wt-pure")["pruned"], true);
    assert!(!wt_pure.exists());
    for (name, reason) in [
        ("wt-edited", "generated_unproven"),
        ("wt-agy-extra", "generated_unproven"),
        ("wt-late", "generated_unproven"),
        ("wt-no-manifest", "other_ignored"),
    ] {
        let d = find_dir(&pr.json, name);
        assert_eq!(d["verdict"], "keep", "{d}");
        assert_eq!(d["reason"], reason, "{d}");
    }
    assert_eq!(repo.read(&wt_edited, ".claude/settings.json"), mixed);
    assert_eq!(repo.read(&wt_late, ".claude/settings.json"), mixed);
    assert_eq!(
        repo.read(&wt_no_manifest, ".claude/settings.json"),
        PLUGIN_ONLY
    );
    assert_eq!(
        repo.read(&wt_extra, ".agents/plugins/aigit-agent/notes.md"),
        "mine\n"
    );
    assert!(
        wt_extra
            .join(".agents/plugins/aigit-agent/hooks.json")
            .is_file()
    );
}

#[test]
fn prune_blocks_legacy_aigit_generated_without_manifest() {
    if common::process_table_is_incomplete() {
        return;
    }
    let repo = setup_lab("legacy-config");
    let wt_legacy = repo.connect("wt-legacy");
    run_setup(&repo);
    fs::remove_file(manifest_of(&repo, &wt_legacy)).unwrap();
    // 仓库留有旧版/归属不明的 aigit.generated 宿主条目且无清单：新版 disk 仍按 generated_unproven 挡下。
    for pat in [".claude/settings.json", ".agents/plugins/aigit-agent/"] {
        repo.git(&repo.repo, &["config", "--add", "aigit.generated", pat]);
    }
    let dry = prune(&repo, &[], true);
    let d = find_dir(&dry.json, "wt-legacy");
    assert_eq!(d["verdict"], "keep", "{d}");
    assert_eq!(d["reason"], "generated_unproven", "{d}");
    assert!(unproven_paths(d).contains(&".claude/settings.json".to_string()));
    assert!(unproven_paths(d).contains(&".agents/plugins/aigit-agent/hooks.json".to_string()));
}

#[test]
fn prune_does_not_trust_another_worktree_or_a_recreated_one_at_the_same_path() {
    if common::process_table_is_incomplete() {
        return;
    }
    let repo = setup_lab("same-path");
    let wt_a = repo.connect("wt-a");
    run_setup(&repo);
    assert!(manifest_of(&repo, &wt_a).is_file());

    // 同一路径换了个工作目录：旧目录强删后在原处重建，放上一模一样的内容。
    repo.git(
        &repo.repo,
        &["worktree", "remove", "--force", wt_a.to_str().unwrap()],
    );
    repo.git(
        &repo.repo,
        &[
            "worktree",
            "add",
            "-q",
            "--detach",
            wt_a.to_str().unwrap(),
            "main",
        ],
    );
    repo.write(&wt_a, ".claude/settings.json", PLUGIN_ONLY);
    // 另一个没装过的工作目录：拷来主检出清单也不认。
    let wt_b = repo.root.join("wt-b");
    repo.git(
        &repo.repo,
        &[
            "worktree",
            "add",
            "-q",
            "--detach",
            wt_b.to_str().unwrap(),
            "main",
        ],
    );
    repo.write(&wt_b, ".claude/settings.json", PLUGIN_ONLY);
    let main_manifest = manifest_of(&repo, &repo.repo);
    if main_manifest.is_file() {
        fs::copy(&main_manifest, manifest_of(&repo, &wt_b)).unwrap();
    }

    for dry_run in [true, false] {
        let pr = prune(&repo, &[], dry_run);
        for name in ["wt-a", "wt-b"] {
            let d = find_dir(&pr.json, name);
            assert_eq!(d["verdict"], "keep", "{d}");
            assert_eq!(d["reason"], "other_ignored", "{d}");
            assert_eq!(ignored_paths(d), vec![".claude/settings.json"], "{d}");
        }
    }
    // 即使仓库显式/旧版写有 aigit.generated，跨目录与重建目录仍被 generated_unproven 挡下。
    repo.git(
        &repo.repo,
        &[
            "config",
            "--add",
            "aigit.generated",
            ".claude/settings.json",
        ],
    );
    let pr_cfg = prune(&repo, &[], false);
    for name in ["wt-a", "wt-b"] {
        let d = find_dir(&pr_cfg.json, name);
        assert_eq!(d["verdict"], "keep", "{d}");
        assert_eq!(d["reason"], "generated_unproven", "{d}");
        assert_eq!(unproven_paths(d), vec![".claude/settings.json"], "{d}");
    }
    assert_eq!(repo.read(&wt_a, ".claude/settings.json"), PLUGIN_ONLY);
    assert_eq!(repo.read(&wt_b, ".claude/settings.json"), PLUGIN_ONLY);
}

#[test]
fn prune_keeps_lookalike_settings_that_existed_before_setup() {
    if common::process_table_is_incomplete() {
        return;
    }
    let repo = setup_lab("lookalike");
    // 先在主检出建立真实市场入口，随后创建的目录还没有安装记录。
    let host = setup_project(&repo, &repo.repo, &["--host", "claude"]);
    assert_eq!(host.code, 0, "{} {}", host.out, host.err);
    let wt_empty = repo.connect("wt-empty");
    let wt_same = repo.connect("wt-same");
    let wt_fresh = repo.connect("wt-fresh");
    for wt in [&wt_empty, &wt_same, &wt_fresh] {
        assert!(!wt.join(".claude/settings.json").exists());
    }
    // 用户自己忽略了这个配置，并且装之前就有：一份 `{}`，一份和插件写的一模一样。
    let exclude = repo.repo.join(".git/info/exclude");
    fs::write(&exclude, "/.claude/settings.json\n").unwrap();
    repo.write(&wt_empty, ".claude/settings.json", "{}");
    repo.write(&wt_same, ".claude/settings.json", PLUGIN_ONLY);

    run_setup(&repo);
    assert_eq!(repo.read(&wt_empty, ".claude/settings.json"), PLUGIN_ONLY);
    for dry_run in [true, false] {
        let pr = prune(&repo, &[&wt_fresh], dry_run);
        for name in ["wt-empty", "wt-same"] {
            let d = find_dir(&pr.json, name);
            assert_eq!(d["verdict"], "keep", "{d}");
            assert_eq!(d["reason"], "other_ignored", "{d}");
            assert_eq!(ignored_paths(d), vec![".claude/settings.json"], "{d}");
        }
        assert_eq!(find_dir(&pr.json, "wt-fresh")["verdict"], "prune");
    }
    assert!(!wt_fresh.exists());
    assert_eq!(repo.read(&wt_same, ".claude/settings.json"), PLUGIN_ONLY);
    assert_eq!(repo.read(&wt_empty, ".claude/settings.json"), PLUGIN_ONLY);
}

#[test]
fn prune_recognizes_dir_connected_manifest_and_keeps_mixed_after_setup_rerun() {
    if common::process_table_is_incomplete() {
        return;
    }
    let repo = setup_lab("dir-conn-rerun");
    let wt_mixed = repo.connect("wt-mixed");
    run_setup(&repo);

    // 1. 新接工作目录由 dir_connected 自动装好并写清单（不写 aigit.generated），新版 disk 可回收。
    let wt_conn = repo.connect("wt-conn");
    wait_for_ok("setup on-event settled", || {
        let r = repo.aigit_raw(&repo.repo, &["plugin", "run"], &[], None);
        if r.code == 0 && r.json["running"] == true {
            return Err(format!("plugin run running: {}", r.json));
        }
        if manifest_of(&repo, &wt_conn).is_file() {
            Ok(())
        } else {
            Err("manifest not written yet".into())
        }
    });
    assert_ne!(
        repo.git_try(&repo.repo, &["config", "--get-all", "aigit.generated"])
            .code,
        0
    );

    // 2. wt-mixed 改完后重跑 setup（清掉失效清单条目），prune 仍必须保留。
    let mixed = "{\"enabledPlugins\":{\"aigit-agent@aigit\":true},\"model\":\"mine\"}\n";
    repo.write(&wt_mixed, ".claude/settings.json", mixed);
    run_setup(&repo);

    let pr = prune(&repo, &[&wt_conn], false);
    assert_eq!(find_dir(&pr.json, "wt-conn")["pruned"], true);
    assert!(!wt_conn.exists());
    let kept = find_dir(&pr.json, "wt-mixed");
    assert_eq!(kept["verdict"], "keep", "{kept}");
    assert_eq!(kept["reason"], "other_ignored", "{kept}");
    assert_eq!(repo.read(&wt_mixed, ".claude/settings.json"), mixed);
}

#[cfg(unix)]
#[test]
fn prune_does_not_walk_a_plugin_dir_reached_through_a_symlink() {
    let repo = setup_lab("dirlink");
    let wt = repo.connect("wt-dirlink");
    run_setup(&repo);
    // `.agents/plugins` 换成指向别处的软链接，那头是一模一样的插件文件。
    let outside = repo.root.join("plugins-elsewhere");
    common::setup_lab::copy_tree(&wt.join(".agents/plugins"), &outside);
    fs::remove_dir_all(wt.join(".agents/plugins")).unwrap();
    std::os::unix::fs::symlink(&outside, wt.join(".agents/plugins")).unwrap();

    // 软链接本身 git 看得见（目录不干净）；不论按哪条理由，都不能顺着它删那头的文件。
    let pr = prune(&repo, &[], false);
    let d = find_dir(&pr.json, "wt-dirlink");
    assert_eq!(d["verdict"], "keep", "{d}");
    assert!(wt.join(".agents/plugins").is_symlink());
    assert!(outside.join("aigit-agent/hooks.json").is_file());
}

#[cfg(unix)]
#[test]
fn prune_keeps_generated_file_replaced_by_symlink() {
    if common::process_table_is_incomplete() {
        return;
    }
    let repo = setup_lab("symlink");
    let wt = repo.connect("wt-link");
    run_setup(&repo);
    let hooks = wt.join(".agents/plugins/aigit-agent/hooks.json");
    let outside = repo.root.join("hooks-copy.json");
    fs::copy(&hooks, &outside).unwrap();
    fs::remove_file(&hooks).unwrap();
    std::os::unix::fs::symlink(&outside, &hooks).unwrap();

    let pr = prune(&repo, &[], false);
    let d = find_dir(&pr.json, "wt-link");
    assert_eq!(d["reason"], "generated_unproven", "{d}");
    let why: Vec<&str> = d["unproven"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|u| u["path"] == ".agents/plugins/aigit-agent/hooks.json")
        .filter_map(|u| u["why"].as_str())
        .collect();
    assert_eq!(why, vec!["not_file"], "{d}");
    assert!(hooks.symlink_metadata().unwrap().file_type().is_symlink());
    assert!(outside.is_file());
}
