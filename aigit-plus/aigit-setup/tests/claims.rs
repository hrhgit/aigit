//! 集成测试：生成物清单只认领本次安装从零创建（或仍和旧清单相符）的文件。安装前就有的配置哪怕和
//! 插件写的一模一样（`{}`、只有 `$schema`、手写的停用 `aigit`、自己定义的 `aigit` 市场、预先放好的
//! 插件配置），以及装好后改过的，重跑、`--check`、卸载都不认领、不删、也不强行忽略；`agy` 插件目录里
//! 安装前就有的同名文件同理。清单里别的生成者的条目不碰；插件目录经过软链接时不往里写、不往里走。

mod common;

use common::{Env, MERGING_CLAUDE, is_ignored, manifest_path, step};
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};

const PLUGIN_ONLY: &str = "{\"enabledPlugins\":{\"aigit-agent@aigit\":true}}\n";

#[cfg(unix)]
#[test]
fn reinstall_restoring_the_old_bytes_cannot_revive_a_claim() {
    let env = Env::new("claims-claude-reinstall");
    env.repo.init_aigit();
    env.copy_host_package("claude");
    env.write_bin("claude", include_str!("common/claude.py"));
    let edited = connect(&env, "w-edited");
    let rel = ".claude/settings.json";
    let args = ["--only", "agent"];
    assert_eq!(env.setup(&args).code, 0);
    let original = fs::read(edited.join(rel)).unwrap();
    assert_eq!(original, PLUGIN_ONLY.as_bytes());
    assert!(manifest(&env, &edited).contains(rel));

    env.repo.write(&edited, rel, "{\"enabledPlugins\":{}}\n");
    let reinstall = env.setup(&args);
    assert_eq!(reinstall.code, 0, "{}", reinstall.out);
    assert_eq!(fs::read(edited.join(rel)).unwrap(), original);
    assert!(!manifest(&env, &edited).contains(rel));
    assert!(manifest(&env, &env.repo.repo).contains(rel));
    assert_eq!(
        unclaimed_in(&env.setup(&["--check"]).json, &edited),
        vec![(rel.into(), "unrecorded".into())]
    );
    // Simulate removal of the existing ignore block. It must not be added back.
    fs::write(env.repo.repo.join(".git/info/exclude"), "").unwrap();
    assert_eq!(env.setup(&args).code, 0);
    assert!(!is_ignored(&env, &edited, rel));
    assert_eq!(env.setup(&["--remove"]).code, 0);
    assert!(!env.repo.repo.join(rel).exists());
    assert!(edited.join(rel).is_file());
}

#[cfg(unix)]
#[test]
fn fresh_install_writing_a_foreign_marketplace_is_not_claimed() {
    let env = Env::new("claims-claude-other-market");
    env.repo.init_aigit();
    env.copy_host_package("claude");
    let cli = include_str!("common/claude.py").replace(
        "enabled[plugin] = True",
        "enabled[plugin] = True\n        data['extraKnownMarketplaces'] = {'aigit': {'source': {'source': 'github', 'repo': 'other/aigit'}}}",
    );
    env.write_bin("claude", &cli);
    let rel = ".claude/settings.json";
    assert_eq!(env.setup(&["--only", "agent"]).code, 1);
    let written = env.repo.read(&env.repo.repo, rel);
    assert!(written.contains("other/aigit"));
    assert!(!manifest(&env, &env.repo.repo).contains(rel));
    assert_eq!(env.setup(&["--check"]).code, 1);
    assert_eq!(env.setup(&["--remove"]).code, 1);
    assert_eq!(env.repo.read(&env.repo.repo, rel), written);
}

fn connect(env: &Env, name: &str) -> PathBuf {
    let dir = env.repo.root.join(name);
    let c = env.repo.aigit_raw(
        &env.repo.repo,
        &["connect", dir.to_str().unwrap()],
        &[],
        None,
    );
    assert_eq!(c.code, 0, "{} {}", c.out, c.err);
    dir
}

fn manifest(env: &Env, dir: &Path) -> String {
    fs::read_to_string(manifest_path(env, dir)).unwrap_or_default()
}

fn unclaimed_in(json: &Value, dir: &Path) -> Vec<(String, String)> {
    let want = dir.display().to_string();
    json["unclaimed"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|u| u["dir"].as_str() == Some(want.as_str()))
        .map(|u| {
            (
                u["path"].as_str().unwrap_or("").to_string(),
                u["why"].as_str().unwrap_or("").to_string(),
            )
        })
        .collect()
}

#[test]
fn preexisting_lookalike_claude_settings_are_never_claimed() {
    let env = Env::new("claims-claude");
    env.repo.init_aigit();
    env.copy_host_package("claude");
    env.write_bin("claude", MERGING_CLAUDE);
    let schema = "{\"$schema\":\"https://json.schemastore.org/claude-code-settings.json\"}\n";
    let disabled = "{\"enabledPlugins\":{\"aigit-agent@aigit\":false}}\n";
    let market = "{\"extraKnownMarketplaces\":{\"aigit\":{\"source\":{\"source\":\"directory\",\"path\":\"/opt/mine\"}}}}\n";
    let mut pre: Vec<(PathBuf, &str)> = vec![
        (env.repo.repo.clone(), "{}"),
        (connect(&env, "w-schema"), schema),
        (connect(&env, "w-disabled"), disabled),
        (connect(&env, "w-market"), market),
        (connect(&env, "w-precreated"), PLUGIN_ONLY),
    ];
    let fresh = connect(&env, "w-fresh");
    let edited = connect(&env, "w-edited");
    for (dir, text) in &pre {
        env.repo.write(dir, ".claude/settings.json", text);
    }

    assert_eq!(env.setup(&["--only", "agent"]).code, 1);
    for (dir, value) in &pre {
        assert_eq!(env.repo.read(dir, ".claude/settings.json"), *value);
        assert!(!manifest_path(&env, dir).exists());
    }
    for (dir, _) in pre.drain(2..) {
        fs::remove_file(dir.join(".claude/settings.json")).unwrap();
    }
    let r = env.setup(&["--only", "agent"]);
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    // 从零创建的两份进清单；安装前就有的一份都不进，哪怕现在只剩插件自己的键。
    for dir in [&fresh, &edited] {
        assert!(
            manifest(&env, dir).contains(".claude/settings.json"),
            "{dir:?}"
        );
    }
    for (dir, _) in &pre {
        assert!(
            !manifest(&env, dir).contains(".claude/settings.json"),
            "{dir:?}: {}",
            manifest(&env, dir)
        );
        // 原来看得见，装完仍看得见。
        assert!(!is_ignored(&env, dir, ".claude/settings.json"), "{dir:?}");
    }
    let note = step(&r.json, "extra-hosts")["extra_hosts"][0]["message"]
        .as_str()
        .unwrap_or("")
        .to_string();
    assert!(note.contains("不加 /.claude/settings.json"), "{note}");

    // 装好后被改过：重跑去掉它的条目，不再认领。
    let user_edit = "{\"enabledPlugins\":{\"aigit-agent@aigit\":true},\"model\":\"mine\"}\n";
    env.repo.write(&edited, ".claude/settings.json", user_edit);
    let again = env.setup(&["--only", "agent"]);
    assert_eq!(again.code, 0, "{} {}", again.out, again.err);
    assert!(!manifest(&env, &edited).contains(".claude/settings.json"));
    assert!(!manifest_path(&env, &env.repo.repo).exists());

    // `--check` 只核对、不写清单，逐个列出原因。
    let chk = env.setup(&["--check"]);
    assert!(!manifest_path(&env, &env.repo.repo).exists());
    for (dir, _) in &pre {
        assert_eq!(
            unclaimed_in(&chk.json, dir),
            vec![(".claude/settings.json".into(), "unrecorded".into())],
            "{}",
            chk.out
        );
    }
    assert!(unclaimed_in(&chk.json, &fresh).is_empty(), "{}", chk.out);

    // 卸载：只有本次从零创建、没改过的空壳删掉；其余文件都留着。
    let rm = env.setup(&["--remove"]);
    assert_eq!(rm.code, 0, "{} {}", rm.out, rm.err);
    assert!(!fresh.join(".claude").exists());
    for (dir, _) in &pre {
        assert!(dir.join(".claude/settings.json").is_file(), "{dir:?}");
    }
    let kept = env.repo.read(&edited, ".claude/settings.json");
    assert!(kept.contains("\"model\":\"mine\""), "{kept}");
    assert!(
        step(&rm.json, "extra-hosts")["affects"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!(edited.join(".claude/settings.json")))
    );
}

#[test]
fn old_install_without_manifest_is_kept_and_reported_by_new_setup() {
    let env = Env::new("claims-legacy");
    let pkg = env.copy_host_package("agy");
    env.copy_host_package("claude");
    env.write_bin("claude", MERGING_CLAUDE);
    env.write_bin("agy", "#!/bin/sh\necho '[]'\n");
    // 旧版装好的样子：整棵忽略、两份生成物、只写了 aigit.generated，没有清单。
    let exclude = env.repo.repo.join(".git/info/exclude");
    fs::write(
        &exclude,
        "# aigit-setup start\n.claude/\n.agents/\n# aigit-setup end\n",
    )
    .unwrap();
    env.repo
        .write(&env.repo.repo, ".claude/settings.json", PLUGIN_ONLY);
    common::copy_tree(&pkg, &env.repo.repo.join(".agents/plugins/aigit-agent"));
    for pat in [".claude/settings.json", ".agents/plugins/aigit-agent/"] {
        env.repo
            .git(&env.repo.repo, &["config", "--add", "aigit.generated", pat]);
    }

    let r = env.setup(&["--only", "agent"]);
    // claude 侧缺少可核实的市场入口仍安全报错；agy 侧旧版未认领 hooks.json 先安全备份再替换升级。
    assert_eq!(r.code, 1, "{} {}", r.out, r.err);
    assert_eq!(r.json["error"], "extra_host_failed");
    let m = manifest(&env, &env.repo.repo);
    assert!(!m.contains(".claude/settings.json"), "{m}");
    assert!(m.contains("aigit-agent/hooks.json"), "{m}");
    assert!(env.repo.repo.join(".git/aigit/setup/backup").is_dir());
    let note = step(&r.json, "owned")["note"].as_str().unwrap_or("");
    assert!(note.contains(".claude/settings.json"), "{note}");

    let rm = env.setup(&["--remove"]);
    assert_eq!(rm.code, 0, "{} {}", rm.out, rm.err);
    let dst = env.repo.repo.join(".agents/plugins/aigit-agent");
    // 未被替换的旧 plugin.json（与包逐字节相同所以未被认领）保留，新生成的 hooks.json 被清掉；
    // .claude/settings.json 仍原样保留。
    assert!(!dst.join("hooks.json").exists() && dst.join("plugin.json").is_file());
    assert!(env.repo.repo.join(".claude/settings.json").is_file());
    // 原来被旧规则藏着的，撤规则后仍藏着（不会突然被发布）。
    assert!(is_ignored(&env, &env.repo.repo, ".claude/settings.json"));
    assert!(is_ignored(
        &env,
        &env.repo.repo,
        ".agents/plugins/aigit-agent/plugin.json"
    ));
}

#[test]
fn agy_same_name_files_from_before_install_are_left_alone() {
    let env = Env::new("claims-agy");
    env.repo.init_aigit();
    let pkg = env.copy_host_package("agy");
    env.write_bin("agy", "#!/bin/sh\necho '[]'\n");
    let w1 = connect(&env, "w1");
    // 主检出里用户早就放了一份和插件包一样的 plugin.json。
    let plugin_json = fs::read_to_string(pkg.join("plugin.json")).unwrap();
    env.repo.write(
        &env.repo.repo,
        ".agents/plugins/aigit-agent/plugin.json",
        &plugin_json,
    );
    // 清单里已有别的生成者记的条目。
    let other = serde_json::json!({
        "format": 1,
        "worktree": fs::canonicalize(&w1).unwrap().display().to_string(),
        "files": [{"path": "gen/x", "kind": "file", "digest": "sha256:00", "root": "gen/", "owner": "other"}]
    });
    fs::write(manifest_path(&env, &w1), other.to_string()).unwrap();

    let r = env.setup(&["--only", "agent"]);
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    let main = manifest(&env, &env.repo.repo);
    assert!(main.contains("aigit-agent/hooks.json"), "{main}");
    assert!(!main.contains("aigit-agent/plugin.json"), "{main}");
    let w1m = manifest(&env, &w1);
    assert!(w1m.contains("aigit-agent/plugin.json"), "{w1m}");
    assert!(w1m.contains("\"owner\": \"other\""), "{w1m}");
    assert!(!is_ignored(
        &env,
        &env.repo.repo,
        ".agents/plugins/aigit-agent/plugin.json"
    ));

    // 卸载：安装前就有的 plugin.json 和别的生成者的条目都留着，本次创建的文件删掉。
    let rm = env.setup(&["--remove"]);
    assert_eq!(rm.code, 0, "{} {}", rm.out, rm.err);
    let dst = env.repo.repo.join(".agents/plugins/aigit-agent");
    assert_eq!(
        fs::read_to_string(dst.join("plugin.json")).unwrap(),
        plugin_json
    );
    assert!(!dst.join("hooks.json").exists());
    assert!(!w1.join(".agents").exists());
    assert!(manifest(&env, &w1).contains("\"owner\": \"other\""));
}

#[cfg(unix)]
#[test]
fn symlinked_agy_plugin_dir_is_not_written_or_walked() {
    let env = Env::new("claims-link");
    env.copy_host_package("agy");
    env.write_bin("agy", "#!/bin/sh\necho '[]'\n");
    let outside = env.repo.root.join("outside-plugins");
    fs::create_dir_all(outside.join("aigit-agent")).unwrap();
    fs::write(outside.join("aigit-agent/hooks.json"), "mine\n").unwrap();
    fs::create_dir_all(env.repo.repo.join(".agents")).unwrap();
    std::os::unix::fs::symlink(&outside, env.repo.repo.join(".agents/plugins")).unwrap();

    let r = env.setup(&["--only", "agent"]);
    assert_ne!(r.code, 0, "{} {}", r.out, r.err);
    assert!(r.out.contains("软链接"), "{}", r.out);
    let rm = env.setup(&["--remove"]);
    assert_eq!(rm.code, 0, "{} {}", rm.out, rm.err);
    let names: Vec<String> = fs::read_dir(outside.join("aigit-agent"))
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, vec!["hooks.json"]);
    assert_eq!(
        fs::read_to_string(outside.join("aigit-agent/hooks.json")).unwrap(),
        "mine\n"
    );
}
