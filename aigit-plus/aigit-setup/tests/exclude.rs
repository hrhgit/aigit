//! 集成测试：`info/exclude` 只忽略实际安装的宿主生成物的精确路径，用户自己的技能照常被 git 和
//! `aigit publish` 看见；替换旧版整棵 `.claude/`、`.agents/` 规则前盘点所有工作树，保护会突然暴露的
//! 已有私密文件；盘点有歧义就保持原规则并说明；`--dry-run` 列出同样的判断且不改文件。

mod common;

use common::{Env, MERGING_CLAUDE, is_ignored, step};
use std::fs;

const OLD_BLOCK: &str =
    "# user\n*.tmp\n\n# aigit-setup start\n.claude/\n.agents/\n# aigit-setup end\n";

fn block(env: &Env) -> Vec<String> {
    let text = fs::read_to_string(env.repo.repo.join(".git/info/exclude")).unwrap_or_default();
    let mut inside = false;
    let mut out = Vec::new();
    for line in text.lines() {
        match line {
            "# aigit-setup start" => inside = true,
            "# aigit-setup end" => inside = false,
            l if inside => out.push(l.to_string()),
            _ => {}
        }
    }
    out
}

fn with_hosts(name: &str) -> Env {
    let env = Env::new(name);
    env.copy_host_package("claude");
    env.copy_host_package("agy");
    env.write_bin("claude", MERGING_CLAUDE);
    env.write_bin("agy", "#!/bin/sh\necho '[]'\n");
    env
}

#[test]
fn user_skills_stay_visible_without_hosts_and_with_exact_host_paths() {
    let env = Env::new("exclude-skills");
    let r0 = env.setup(&["--only", "agent"]);
    assert_eq!(r0.code, 0, "{} {}", r0.out, r0.err);
    assert!(
        block(&env).is_empty(),
        "no host -> no rules: {:?}",
        block(&env)
    );

    // 无宿主时新建的技能文件：git 看得见，publish 记进版本。
    let w1 = env.repo.root.join("w1");
    let c = env.repo.aigit_raw(
        &env.repo.repo,
        &["connect", w1.to_str().unwrap()],
        &[],
        None,
    );
    assert_eq!(c.code, 0, "{} {}", c.out, c.err);
    env.repo
        .write(&w1, ".agents/skills/demo/SKILL.md", "# demo\n");
    assert!(!is_ignored(&env, &w1, ".agents/skills/demo/SKILL.md"));
    let p = env.repo.aigit_raw(&w1, &["publish"], &[], None);
    assert_eq!(p.code, 0, "{} {}", p.out, p.err);
    let version = p.json["published"]
        .as_str()
        .expect("published version")
        .to_string();
    let files = env
        .repo
        .git(&w1, &["ls-tree", "-r", "--name-only", &version]);
    assert!(
        files.lines().any(|l| l == ".agents/skills/demo/SKILL.md"),
        "{files}"
    );

    // 装上宿主后只忽略精确路径，技能仍然看得见。
    env.copy_host_package("claude");
    env.copy_host_package("agy");
    env.write_bin("claude", MERGING_CLAUDE);
    env.write_bin("agy", "#!/bin/sh\necho '[]'\n");
    let r1 = env.setup(&["--only", "agent"]);
    assert_eq!(r1.code, 0, "{} {}", r1.out, r1.err);
    let mut lines = block(&env);
    lines.sort();
    assert_eq!(
        lines,
        vec!["/.agents/plugins/aigit-agent/", "/.claude/settings.json"]
    );
    assert!(is_ignored(&env, &w1, ".claude/settings.json"));
    assert!(is_ignored(
        &env,
        &w1,
        ".agents/plugins/aigit-agent/hooks.json"
    ));
    assert!(!is_ignored(&env, &w1, ".agents/skills/demo/SKILL.md"));
    env.repo.write(&w1, ".claude/agents/reviewer.md", "x\n");
    assert!(!is_ignored(&env, &w1, ".claude/agents/reviewer.md"));
}

#[test]
fn replacing_old_whole_tree_rules_protects_private_files_in_every_worktree() {
    let env = with_hosts("exclude-migrate");
    env.repo.init_aigit();
    let w2 = env.repo.root.join("w2");
    let c = env.repo.aigit_raw(
        &env.repo.repo,
        &["connect", w2.to_str().unwrap()],
        &[],
        None,
    );
    assert_eq!(c.code, 0, "{} {}", c.out, c.err);
    let exclude = env.repo.repo.join(".git/info/exclude");
    fs::write(&exclude, OLD_BLOCK).unwrap();
    env.repo.write(
        &env.repo.repo,
        ".claude/settings.local.json",
        "{\"token\":\"s\"}\n",
    );
    env.repo
        .write(&w2, ".agents/notes/secret[1].txt", "secret\n");

    // 检查：旧规则和路径计划不一致。
    let chk = env.setup(&["--check"]);
    assert_eq!(chk.json["exclude"]["ok"], false, "{}", chk.out);

    // 预演：列出要保护的路径，不改文件。
    let dry = env.setup(&["--only", "agent", "--dry-run"]);
    assert_eq!(dry.code, 0, "{} {}", dry.out, dry.err);
    let ex = step(&dry.json, "exclude");
    assert_eq!(ex["status"], "planned", "{ex}");
    let note = ex["note"].as_str().unwrap_or("");
    assert!(note.contains("/.claude/settings.local.json"), "{note}");
    assert!(note.contains("/.agents/notes/secret\\[1].txt"), "{note}");
    assert!(!note.contains("\"s\""), "must not print contents: {note}");
    assert_eq!(fs::read_to_string(&exclude).unwrap(), OLD_BLOCK);

    let r = env.setup(&["--only", "agent"]);
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    let lines = block(&env);
    assert!(
        !lines.iter().any(|l| l == ".claude/" || l == ".agents/"),
        "{lines:?}"
    );
    for want in [
        "/.claude/settings.json",
        "/.agents/plugins/aigit-agent/",
        "/.claude/settings.local.json",
        "/.agents/notes/secret\\[1].txt",
    ] {
        assert!(lines.iter().any(|l| l == want), "missing {want}: {lines:?}");
    }
    assert!(
        fs::read_to_string(&exclude)
            .unwrap()
            .starts_with("# user\n*.tmp\n")
    );
    assert!(is_ignored(
        &env,
        &env.repo.repo,
        ".claude/settings.local.json"
    ));
    assert!(is_ignored(&env, &w2, ".agents/notes/secret[1].txt"));
    env.repo
        .write(&w2, ".agents/skills/demo/SKILL.md", "# demo\n");
    assert!(!is_ignored(&env, &w2, ".agents/skills/demo/SKILL.md"));

    let chk = env.setup(&["--check"]);
    assert_eq!(chk.json["exclude"]["ok"], true, "{}", chk.out);

    // 重跑不改；私密文件删了以后它那一行跟着撤掉。
    let again = env.setup(&["--only", "agent"]);
    assert_eq!(
        step(&again.json, "exclude")["status"],
        "skip",
        "{}",
        again.out
    );
    fs::remove_file(env.repo.repo.join(".claude/settings.local.json")).unwrap();
    assert_eq!(env.setup(&["--only", "agent"]).code, 0);
    assert!(
        !block(&env)
            .iter()
            .any(|l| l == "/.claude/settings.local.json")
    );

    // 卸载：宿主文件撤掉，还在的私密文件继续被忽略。
    let rm = env.setup(&["--remove"]);
    assert_eq!(rm.code, 0, "{} {}", rm.out, rm.err);
    assert!(is_ignored(&env, &w2, ".agents/notes/secret[1].txt"));
    assert_eq!(block(&env), vec!["/.agents/notes/secret\\[1].txt"]);
}

#[test]
fn ambiguous_inventory_keeps_old_rules_and_says_why() {
    let env = with_hosts("exclude-held");
    let exclude = env.repo.repo.join(".git/info/exclude");
    fs::write(&exclude, OLD_BLOCK).unwrap();
    for i in 0..201 {
        env.repo
            .write(&env.repo.repo, &format!(".claude/cache/f{i}.json"), "{}\n");
    }
    let r = env.setup(&["--only", "agent"]);
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    let note = step(&r.json, "exclude")["note"]
        .as_str()
        .unwrap_or("")
        .to_string();
    assert!(note.contains("保持原有忽略规则"), "{note}");
    let lines = block(&env);
    assert!(lines.iter().any(|l| l == ".claude/"), "{lines:?}");
    assert!(lines.iter().any(|l| l == ".agents/"), "{lines:?}");
    assert!(is_ignored(&env, &env.repo.repo, ".claude/cache/f0.json"));
}
