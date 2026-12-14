use super::*;

#[test]
fn claude_preexisting_settings_are_never_claimed_hidden_or_deleted() {
    let env = Env::new("claude-mixed");
    env.repo.init_aigit();
    env.copy_host_package("claude");
    env.write_bin("claude", MERGING_CLAUDE);
    let w1 = env.repo.root.join("w1");
    let c = env.repo.aigit_raw(
        &env.repo.repo,
        &["connect", w1.to_str().unwrap()],
        &[],
        None,
    );
    assert_eq!(c.code, 0, "{} {}", c.out, c.err);
    // 主检出里用户早就有自己的项目配置（未跟踪、git 看得见）。
    let user = "{\"permissions\":{\"allow\":[\"Bash(ls)\"]}}\n";
    env.repo
        .write(&env.repo.repo, ".claude/settings.json", user);

    let r = env.setup(&["--only", "agent"]);
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    let main_settings = env.repo.read(&env.repo.repo, ".claude/settings.json");
    assert!(main_settings.contains("permissions"), "{main_settings}");
    assert!(
        main_settings.contains("aigit-agent@aigit"),
        "{main_settings}"
    );
    let note = step(&r.json, "owned")["note"]
        .as_str()
        .unwrap_or("")
        .to_string();
    assert!(
        note.contains(".claude/settings.json（安装前就有或没有安装记录）"),
        "{note}"
    );
    assert!(
        !note.contains("Bash(ls)"),
        "must not print contents: {note}"
    );
    // 原来看得见的用户配置不被强行忽略（info/exclude 各目录共用，所以这一行整个不加，并说明）。
    assert!(!is_ignored(&env, &env.repo.repo, ".claude/settings.json"));
    let ex_note = step(&r.json, "exclude")["note"]
        .as_str()
        .unwrap_or("")
        .to_string();
    assert!(
        ex_note.contains("不加 /.claude/settings.json")
            && ex_note.contains(".claude/settings.json"),
        "{ex_note}"
    );
    // 安装前就有的不进清单；w1 里本次从零创建的进清单。
    let main_manifest = fs::read_to_string(manifest_path(&env, &env.repo.repo)).unwrap_or_default();
    assert!(
        !main_manifest.contains(".claude/settings.json"),
        "{main_manifest}"
    );
    let w1_manifest = fs::read_to_string(manifest_path(&env, &w1)).unwrap();
    assert!(
        w1_manifest.contains(".claude/settings.json"),
        "{w1_manifest}"
    );
    let chk = env.setup(&["--check"]);
    let unclaimed = chk.json["unclaimed"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert_eq!(unclaimed.len(), 1, "{}", chk.out);
    assert_eq!(unclaimed[0]["path"], ".claude/settings.json");
    assert_eq!(unclaimed[0]["why"], "unrecorded");
    assert_eq!(chk.json["exclude"]["ok"], true, "{}", chk.out);

    // 卸载：宿主只去掉自己的键，用户内容和文件都留着、仍然看得见；本次从零创建的空壳删掉。
    let rm = env.setup(&["--remove"]);
    assert_eq!(rm.code, 0, "{} {}", rm.out, rm.err);
    let after = env.repo.read(&env.repo.repo, ".claude/settings.json");
    assert!(
        after.contains("\"permissions\":{\"allow\":[\"Bash(ls)\"]}"),
        "{after}"
    );
    assert!(!after.contains("aigit-agent@aigit"), "{after}");
    assert!(!is_ignored(&env, &env.repo.repo, ".claude/settings.json"));
    assert!(
        !w1.join(".claude").exists(),
        "pure generated stub must be removed"
    );
    assert!(!manifest_path(&env, &w1).exists());
}

#[test]
fn first_setup_in_a_new_directory_installs_project_host_after_init() {
    let env = Env::new("host-new-repo");
    env.copy_host_package("agy");
    env.write_bin("agy", "#!/bin/sh\necho '[]'\n");
    let dir = env.repo.root.join("start here");
    fs::create_dir(&dir).unwrap();
    let hooks = dir.join(".agents/plugins/aigit-agent/hooks.json");
    let preview = env.setup_in(&dir, &["--only", "agent", "--dry-run"]);
    assert_eq!(preview.code, 0, "{}", preview.out);
    assert_eq!(step(&preview.json, "extra-hosts")["status"], "planned");
    assert!(!dir.join(".git").exists() && !hooks.exists());

    let setup = env.setup_in(&dir, &["--only", "agent"]);
    assert_eq!(setup.code, 0, "{} {}", setup.out, setup.err);
    let host = &step(&setup.json, "extra-hosts")["extra_hosts"][0];
    assert_eq!(host["id"], "agy");
    assert_eq!(host["items"].as_array().unwrap().len(), 1);
    assert_eq!(
        host["items"][0]["dir"],
        serde_json::json!(fs::canonicalize(&dir).unwrap())
    );
    assert_eq!(host["items"][0]["installed"], true);
    assert!(hooks.is_file());
    let check = env.setup_in(&dir, &["--check"]);
    assert_eq!(check.code, 0, "{}", check.out);
    assert_eq!(
        check.json["host_summary"]["connected"],
        serde_json::json!(["agy"])
    );
}

#[test]
fn agy_keeps_unknown_files_and_backs_up_edited_ones() {
    let env = Env::new("agy-unknown");
    env.copy_host_package("agy");
    env.write_bin("agy", "#!/bin/sh\necho '[]'\n");
    let r1 = env.setup(&["--only", "agent"]);
    assert_eq!(r1.code, 0, "{} {}", r1.out, r1.err);
    let dst = env.repo.repo.join(".agents/plugins/aigit-agent");
    let pkg_hooks = fs::read_to_string(dst.join("hooks.json")).unwrap();

    // 用户在插件目录里放了自己的文件，又改了 hooks.json。
    fs::write(dst.join("mine.md"), "mine\n").unwrap();
    fs::write(dst.join("hooks.json"), "{\"edited\":true}").unwrap();
    let r2 = env.setup(&[]);
    assert_eq!(r2.code, 0, "{} {}", r2.out, r2.err);
    let note = step(&r2.json, "extra-hosts")["note"]
        .as_str()
        .unwrap_or("")
        .to_string();
    assert!(note.contains("备份"), "{note}");
    assert_eq!(
        fs::read_to_string(dst.join("hooks.json")).unwrap(),
        pkg_hooks
    );
    assert_eq!(fs::read_to_string(dst.join("mine.md")).unwrap(), "mine\n");
    let backup_root = env.repo.repo.join(".git/aigit/setup/backup");
    let mut found = Vec::new();
    let mut stack = vec![backup_root];
    while let Some(d) = stack.pop() {
        for e in fs::read_dir(&d).into_iter().flatten().flatten() {
            if e.file_type().unwrap().is_dir() {
                stack.push(e.path());
            } else {
                found.push(fs::read_to_string(e.path()).unwrap());
            }
        }
    }
    assert_eq!(found, vec!["{\"edited\":true}".to_string()]);

    // 卸载只删插件包里的文件，用户的 mine.md 和目录留着，并继续被忽略。
    let rm = env.setup(&["--remove"]);
    assert_eq!(rm.code, 0, "{} {}", rm.out, rm.err);
    let note = step(&rm.json, "extra-hosts")["note"].as_str().unwrap();
    assert!(note.contains("agy：") && note.contains("mine.md"), "{note}");
    assert!(!dst.join("hooks.json").exists());
    assert!(!dst.join("plugin.json").exists());
    assert_eq!(fs::read_to_string(dst.join("mine.md")).unwrap(), "mine\n");
    assert!(is_ignored(
        &env,
        &env.repo.repo,
        ".agents/plugins/aigit-agent/mine.md"
    ));
}
