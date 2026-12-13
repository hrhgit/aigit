//! `aigit setup` + `aigit disk` 联动集成测试：
//! `aigit setup` 装过项目级宿主 hook 的工作目录能被 `prune` 删掉；
//! 装 hook 前就有的 `.env` 以及 `.claude/` 里非生成物文件必须挡下；
//! 生成物只有清单、类型、内容都对得上才跟着删（手改过、旧安装没清单、多出的文件、软链接替换、
//! 预演后又改的、同一路径换了工作目录的、安装前就有的同样内容、上层换成软链接的都留下）；
//! `aigit disk du` 把匹配 `aigit.generated` 的生成物单列成一块报出来。

mod common;

use common::setup_lab::{find_dir, prune, run_setup, setup_lab};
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

#[test]
fn prune_deletes_setup_hooked_worktree_blocks_preexisting_env_and_du_splits_generated() {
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
    let gen_cfg = repo.git(&repo.repo, &["config", "--get-all", "aigit.generated"]);
    assert!(gen_cfg.contains(".claude/settings.json"), "{gen_cfg}");
    assert!(
        gen_cfg.contains(".agents/plugins/aigit-agent/"),
        "{gen_cfg}"
    );

    // `aigit disk du --json` 把生成物单列成一块，不混进其它忽略。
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

    // `.claude/local-secret.json` 是用户自己建的未跟踪文件，git 看得见，目录不干净。
    let pr = prune(&repo, false);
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
    let repo = setup_lab("unproven");
    let wt_pure = repo.connect("wt-pure");
    let wt_edited = repo.connect("wt-edited");
    let wt_legacy = repo.connect("wt-legacy");
    let wt_extra = repo.connect("wt-agy-extra");
    let wt_late = repo.connect("wt-late");
    run_setup(&repo);
    for wt in [&wt_pure, &wt_edited, &wt_legacy, &wt_extra, &wt_late] {
        assert_eq!(repo.read(wt, ".claude/settings.json"), PLUGIN_ONLY);
    }

    // 用户在装好的配置里加了自己的设置（混写）。
    let mixed = "{\"enabledPlugins\":{\"aigit-agent@aigit\":true},\"permissions\":{\"allow\":[\"Bash(ls)\"]}}\n";
    repo.write(&wt_edited, ".claude/settings.json", mixed);
    // 旧版安装：只写了 aigit.generated，没有生成物清单。
    fs::remove_file(manifest_of(&repo, &wt_legacy)).unwrap();
    // AGY 插件目录里多了用户自己的文件。
    repo.write(&wt_extra, ".agents/plugins/aigit-agent/notes.md", "mine\n");
    // 对照：用户自己声明的生成物（证据根以外）照旧按声明跟着删。
    repo.git(
        &repo.repo,
        &["config", "--add", "aigit.generated", "target/"],
    );
    repo.write(&wt_pure, "target/out.bin", "rebuildable\n");

    let dry = prune(&repo, true);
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
        ("wt-legacy", ".claude/settings.json"),
        ("wt-agy-extra", ".agents/plugins/aigit-agent/notes.md"),
    ] {
        let d = find_dir(&dry.json, name);
        assert_eq!(d["verdict"], "keep", "{d}");
        assert_eq!(d["reason"], "generated_unproven", "{d}");
        assert!(unproven_paths(d).contains(&path.to_string()), "{d}");
    }
    let legacy = find_dir(&dry.json, "wt-legacy");
    assert!(
        unproven_paths(legacy).contains(&".agents/plugins/aigit-agent/hooks.json".to_string()),
        "{legacy}"
    );

    // 预演说能删之后又改了：实跑必须重新核对并留下。
    repo.write(&wt_late, ".claude/settings.json", mixed);

    let pr = prune(&repo, false);
    let pure = find_dir(&pr.json, "wt-pure");
    assert_eq!(pure["pruned"], true, "{pure}");
    assert!(!wt_pure.exists());
    for name in ["wt-edited", "wt-legacy", "wt-agy-extra", "wt-late"] {
        let d = find_dir(&pr.json, name);
        assert_eq!(d["verdict"], "keep", "{d}");
        assert_eq!(d["reason"], "generated_unproven", "{d}");
    }
    assert_eq!(repo.read(&wt_edited, ".claude/settings.json"), mixed);
    assert_eq!(repo.read(&wt_late, ".claude/settings.json"), mixed);
    assert_eq!(repo.read(&wt_legacy, ".claude/settings.json"), PLUGIN_ONLY);
    assert_eq!(
        repo.read(&wt_extra, ".agents/plugins/aigit-agent/notes.md"),
        "mine\n"
    );
    // 留下的目录里生成物原样在（没有被挪走一半）。
    assert!(
        wt_extra
            .join(".agents/plugins/aigit-agent/hooks.json")
            .is_file()
    );
}

#[test]
fn prune_does_not_trust_another_worktree_or_a_recreated_one_at_the_same_path() {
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
    // 另一个没装过的工作目录：用户手抄了同样的文件。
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
    // 清单被挪到别的工作目录名下也不认。
    let main_manifest = manifest_of(&repo, &repo.repo);
    if main_manifest.is_file() {
        fs::copy(&main_manifest, manifest_of(&repo, &wt_b)).unwrap();
    }

    for dry_run in [true, false] {
        let pr = prune(&repo, dry_run);
        for name in ["wt-a", "wt-b"] {
            let d = find_dir(&pr.json, name);
            assert_eq!(d["verdict"], "keep", "{d}");
            assert_eq!(d["reason"], "generated_unproven", "{d}");
            assert_eq!(unproven_paths(d), vec![".claude/settings.json"], "{d}");
        }
    }
    assert_eq!(repo.read(&wt_a, ".claude/settings.json"), PLUGIN_ONLY);
    assert_eq!(repo.read(&wt_b, ".claude/settings.json"), PLUGIN_ONLY);
}

#[test]
fn prune_keeps_lookalike_settings_that_existed_before_setup() {
    let repo = setup_lab("lookalike");
    let wt_empty = repo.connect("wt-empty");
    let wt_same = repo.connect("wt-same");
    let wt_fresh = repo.connect("wt-fresh");
    // 用户自己忽略了这个配置，并且装之前就有：一份 `{}`，一份和插件写的一模一样。
    let exclude = repo.repo.join(".git/info/exclude");
    fs::write(&exclude, "/.claude/settings.json\n").unwrap();
    repo.write(&wt_empty, ".claude/settings.json", "{}");
    repo.write(&wt_same, ".claude/settings.json", PLUGIN_ONLY);

    run_setup(&repo);
    // 经过真实安装后两份都只剩插件自己的键，但没有本次从零创建的依据。
    assert_eq!(repo.read(&wt_empty, ".claude/settings.json"), PLUGIN_ONLY);
    for dry_run in [true, false] {
        let pr = prune(&repo, dry_run);
        for name in ["wt-empty", "wt-same"] {
            let d = find_dir(&pr.json, name);
            assert_eq!(d["reason"], "generated_unproven", "{d}");
            let why: Vec<&str> = d["unproven"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|u| u["path"] == ".claude/settings.json")
                .filter_map(|u| u["why"].as_str())
                .collect();
            assert_eq!(why, vec!["unrecorded"], "{d}");
        }
        assert_eq!(find_dir(&pr.json, "wt-fresh")["verdict"], "prune");
    }
    assert!(!wt_fresh.exists());
    assert_eq!(repo.read(&wt_same, ".claude/settings.json"), PLUGIN_ONLY);
    assert_eq!(repo.read(&wt_empty, ".claude/settings.json"), PLUGIN_ONLY);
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
    let pr = prune(&repo, false);
    let d = find_dir(&pr.json, "wt-dirlink");
    assert_eq!(d["verdict"], "keep", "{d}");
    assert!(wt.join(".agents/plugins").is_symlink());
    assert!(outside.join("aigit-agent/hooks.json").is_file());
}

#[cfg(unix)]
#[test]
fn prune_keeps_generated_file_replaced_by_symlink() {
    let repo = setup_lab("symlink");
    let wt = repo.connect("wt-link");
    run_setup(&repo);
    let hooks = wt.join(".agents/plugins/aigit-agent/hooks.json");
    let outside = repo.root.join("hooks-copy.json");
    fs::copy(&hooks, &outside).unwrap();
    fs::remove_file(&hooks).unwrap();
    std::os::unix::fs::symlink(&outside, &hooks).unwrap();

    let pr = prune(&repo, false);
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
