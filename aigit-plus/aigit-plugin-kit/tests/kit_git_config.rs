//! git 布尔配置解析（对照真实 `git config --type=bool`）与配置文件戳监视测试。

use aigit_plugin_kit::git::{ConfigWatch, Git, command, output, parse_bool, split_log_records};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

fn temp_root(tag: &str) -> PathBuf {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "aigit-kit-git-cfg-{tag}-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn init_repo(dir: &Path) {
    fs::create_dir_all(dir).unwrap();
    let out = output(command(dir).args(["init", "-q"]), None).unwrap();
    assert_eq!(out.code, 0, "git init failed: {}", out.stderr);
}

#[test]
fn parse_bool_matches_git_config_type_bool() {
    let root = temp_root("bool-cmp");
    let repo = root.join("repo");
    init_repo(&repo);
    let git = Git::discover(&repo, false).unwrap();
    let cfg_path = git.common_dir.join("config");
    let base_cfg = fs::read_to_string(&cfg_path).unwrap();

    let cases: &[(&str, &str)] = &[
        ("true", "follow = true"),
        ("TRUE", "follow = TRUE"),
        ("True", "follow = True"),
        ("yes", "follow = yes"),
        ("YES", "follow = YES"),
        ("on", "follow = on"),
        ("ON", "follow = ON"),
        ("one", "follow = 1"),
        ("positive", "follow = 2"),
        ("negative", "follow = -1"),
        ("plus_one", "follow = +1"),
        ("hex_nonzero", "follow = 0x10"),
        ("hex_zero", "follow = 0x0"),
        ("unit_1k", "follow = 1k"),
        ("unit_0k", "follow = 0k"),
        ("unit_neg2g", "follow = -2g"),
        ("i32_max", "follow = 2147483647"),
        ("i32_min", "follow = -2147483648"),
        ("false", "follow = false"),
        ("FALSE", "follow = FALSE"),
        ("no", "follow = no"),
        ("NO", "follow = NO"),
        ("off", "follow = off"),
        ("OFF", "follow = OFF"),
        ("zero", "follow = 0"),
        ("neg_zero", "follow = -0"),
        ("empty", "follow ="),
        ("empty_quoted", "follow = \"\""),
        ("key_only", "follow"),
        ("bad_word", "follow = maybe"),
        ("bad_float", "follow = 1.5"),
        ("bad_spaces_true", "follow = \" true \""),
        ("bad_spaces", "follow = \"  \""),
        ("bad_trailing_space", "follow = \"1 \""),
        ("bad_octal", "follow = 08"),
        ("bad_overflow", "follow = 2147483648"),
        ("bad_underflow", "follow = -2147483649"),
        ("bad_unit_2g", "follow = 2g"),
        ("bad_unit_1t", "follow = 1t"),
    ];

    for (label, line) in cases {
        fs::write(&cfg_path, format!("{base_cfg}\n[aigit]\n\t{line}\n")).unwrap();

        let from_git = git
            .run(&["config", "--type=bool", "--get", "aigit.follow"])
            .unwrap();
        let git_res = if from_git.code == 0 {
            Ok(from_git.text() == "true")
        } else {
            Err(aigit_plugin_kit::Error::new(
                "config",
                format!("读配置 aigit.follow 失败：{}", from_git.stderr.trim()),
            ))
        };
        let accelerated = git.config_bool("aigit.follow", false);
        assert_eq!(accelerated, git_res, "[{label}]");
        let pairs = git.config_regexp_opt(r"^aigit\.follow$").unwrap();
        assert_eq!(pairs.len(), 1, "[{label}] regexp pairs={pairs:?}");
        let parsed = parse_bool("aigit.follow", pairs[0].1.as_deref());

        match (&git_res, &parsed) {
            (Ok(g), Ok(p)) => assert_eq!(p, g, "[{label}] ({line})"),
            (Err(ge), Err(pe)) => {
                assert_eq!(
                    pe.code, ge.code,
                    "[{label}] code mismatch: pe={pe:?} ge={ge:?}"
                );
                assert_eq!(
                    pe.message, ge.message,
                    "[{label}] message mismatch:\n  ours: {}\n  git:  {}",
                    pe.message, ge.message
                );
            }
            _ => panic!("[{label}] ({line}) diverged: git={git_res:?} ours={parsed:?}"),
        }
    }

    let _ = fs::remove_dir_all(&root);
}

fn run_config_watch_child(root: PathBuf) {
    let repo = root.join("repo");
    let home_cfg = root.join("home").join(".gitconfig");
    let xdg_cfg = root.join("xdg").join("git").join("config");
    let git = Git::discover(&repo, false).unwrap();

    let mut watch = ConfigWatch::new(&git.common_dir);
    let watched = watch.paths().to_vec();
    assert!(
        watched.contains(&git.common_dir.join("config")),
        "{watched:?}"
    );
    assert!(watched.contains(&home_cfg), "{watched:?}");
    assert!(watched.contains(&xdg_cfg), "{watched:?}");
    assert!(
        !watched.iter().any(|p| {
            p.to_string_lossy().contains("attributes") || p.to_string_lossy().contains("hooks")
        }),
        "配置监视不应包含 attributes 或 hooks：{watched:?}"
    );

    let mut loads = 0usize;
    let load = |loads: &mut usize| -> Result<usize, ()> {
        *loads += 1;
        Ok(*loads)
    };

    assert_eq!(
        watch.get_or_load_changed(|| load(&mut loads)),
        Ok((&1, true))
    );
    assert_eq!(
        watch.get_or_load_changed(|| load(&mut loads)),
        Ok((&1, false))
    );
    assert_eq!(watch.get_or_load(|| load(&mut loads)), Ok(&1));
    assert_eq!(loads, 1);

    let out = git
        .run(&["config", "--local", "aigit.testKey", "v1"])
        .unwrap();
    assert_eq!(out.code, 0);
    assert_eq!(
        watch.get_or_load_changed(|| load(&mut loads)),
        Ok((&2, true))
    );
    assert_eq!(
        watch.get_or_load_changed(|| load(&mut loads)),
        Ok((&2, false))
    );

    fs::write(&home_cfg, "[aigit]\n\tglobalKey = 1\n").unwrap();
    assert_eq!(
        watch.get_or_load_changed(|| load(&mut loads)),
        Ok((&3, true))
    );
    assert_eq!(
        watch.get_or_load_changed(|| load(&mut loads)),
        Ok((&3, false))
    );

    fs::create_dir_all(xdg_cfg.parent().unwrap()).unwrap();
    fs::write(&xdg_cfg, "[aigit]\n\txdgKey = 1\n").unwrap();
    assert_eq!(
        watch.get_or_load_changed(|| load(&mut loads)),
        Ok((&4, true))
    );
    assert_eq!(
        watch.get_or_load_changed(|| load(&mut loads)),
        Ok((&4, false))
    );

    fs::write(&xdg_cfg, "[aigit]\n\txdgKey = 22\n").unwrap();
    assert!(
        watch
            .get_or_load(|| -> Result<usize, &str> { Err("boom") })
            .is_err()
    );
    assert_eq!(
        watch.get_or_load_changed(|| load(&mut loads)),
        Ok((&5, true))
    );
}

#[test]
fn config_watch_reloads_only_when_repo_global_or_xdg_config_changes() {
    const CHILD: &str = "AIGIT_KIT_CFG_WATCH_CHILD";
    if let Ok(root_str) = std::env::var(CHILD) {
        run_config_watch_child(PathBuf::from(root_str));
        return;
    }

    let root = temp_root("watch");
    let repo = root.join("repo");
    let home = root.join("home");
    let xdg = root.join("xdg");
    init_repo(&repo);
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&xdg).unwrap();

    let out = Command::new(std::env::current_exe().unwrap())
        .args([
            "kit_git_config::config_watch_reloads_only_when_repo_global_or_xdg_config_changes",
            "--exact",
            "--nocapture",
        ])
        .env(CHILD, &root)
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", &xdg)
        .env_remove("GIT_CONFIG_GLOBAL")
        .output()
        .unwrap();
    let _ = fs::remove_dir_all(&root);
    assert!(
        out.status.success(),
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

fn commit_file(repo: &Path, git: &Git, file: &str, body: &str, msg: &str) -> String {
    fs::write(repo.join(file), body).unwrap();
    assert_eq!(
        output(command(repo).args(["add", "."]), None).unwrap().code,
        0
    );
    assert_eq!(
        output(command(repo).args(["commit", "-qm", msg]), None)
            .unwrap()
            .code,
        0
    );
    git.ok(&["rev-parse", "HEAD"]).unwrap()
}

#[test]
fn git_ops_local_config_and_refs() {
    let root = temp_root("git-ops-refs");
    let repo = root.join("repo");
    init_repo(&repo);
    let git = Git::discover(&repo, false).unwrap();

    git.set_local_config("user.name", "Kit Test").unwrap();
    git.set_local_config("user.email", "kit@example.com")
        .unwrap();
    git.set_local_config("aigit-kit.k", "v1").unwrap();
    git.set_local_config("aigit-kit.k", "v2").unwrap();
    assert_eq!(git.config_local_all("aigit-kit.k").unwrap(), vec!["v2"]);
    assert!(git.unset_local_config("aigit-kit.k").unwrap());
    assert!(!git.unset_local_config("aigit-kit.k").unwrap());

    let c1 = commit_file(&repo, &git, "a.txt", "1\n", "c1");
    let c2 = commit_file(&repo, &git, "a.txt", "2\n", "c2");

    git.update_ref("refs/test-a/one", &c1).unwrap();
    git.update_ref("refs/test-b/two", &c2).unwrap();
    assert_eq!(
        git.read_ref("refs/test-a/one").unwrap().as_deref(),
        Some(c1.as_str())
    );
    assert_eq!(git.read_ref("refs/test-a/missing").unwrap(), None);
    let refs = git
        .list_refs_many(&["refs/test-a/", "refs/test-b/"])
        .unwrap();
    assert_eq!(refs.len(), 2);
    assert_eq!(
        refs.get("refs/test-a/one").map(String::as_str),
        Some(c1.as_str())
    );
    assert_eq!(
        refs.get("refs/test-b/two").map(String::as_str),
        Some(c2.as_str())
    );
    git.delete_ref("refs/test-a/one").unwrap();
    assert_eq!(git.read_ref("refs/test-a/one").unwrap(), None);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn git_ops_ancestry_commits_and_log_records() {
    let root = temp_root("git-ops-hist");
    let repo = root.join("repo");
    init_repo(&repo);
    let git = Git::discover(&repo, false).unwrap();
    git.set_local_config("user.name", "Kit Test").unwrap();
    git.set_local_config("user.email", "kit@example.com")
        .unwrap();

    let c1 = commit_file(&repo, &git, "a.txt", "1\n", "c1");
    let c2 = commit_file(&repo, &git, "a.txt", "2\n", "c2");
    let tree1 = git.tree_of(&c1).unwrap();
    let orphan = git
        .run_input(&["commit-tree", &tree1], Some(b"orphan\n"))
        .unwrap()
        .checked(|| "commit-tree".into())
        .unwrap()
        .text();

    let fake_oid = "0".repeat(40);
    assert!(git.has_commit(&c1).unwrap());
    assert!(!git.has_commit(&fake_oid).unwrap());
    assert_eq!(
        git.missing_commits(&[c1.clone(), fake_oid.clone(), c2.clone()])
            .unwrap(),
        vec![fake_oid.clone()]
    );
    assert!(git.is_ancestor(&c1, &c2).unwrap());
    assert!(!git.is_ancestor(&c2, &c1).unwrap());
    assert!(git.is_reachable_ancestor(&c1, &c2).unwrap());
    assert!(!git.is_reachable_ancestor(&fake_oid, &c2).unwrap());
    assert_eq!(
        git.merge_base(&c1, &c2).unwrap().as_deref(),
        Some(c1.as_str())
    );
    assert!(git.merge_base_exists(&c1, &c2).unwrap());
    assert!(!git.merge_base_exists(&c2, &orphan).unwrap());
    assert_eq!(git.commit_parents(&c1).unwrap(), Vec::<String>::new());
    assert_eq!(git.commit_parents(&c2).unwrap(), vec![c1.clone()]);
    assert!(git.commit_time(&c2).unwrap() > 0);

    let recs = git
        .log_records(&["log", "--format=%H:%s%x1e", &c2], "读提交日志")
        .unwrap();
    assert_eq!(recs, vec![format!("{c2}:c2"), format!("{c1}:c1")]);
    let split: Vec<&str> = split_log_records("\n\rfirst\x1e\nsecond\x1e\n").collect();
    assert_eq!(split, vec!["first", "second"]);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn config_queries_match_git_for_values_origins_and_changes() {
    const CHILD: &str = "AIGIT_KIT_COMPARE_CONFIG";
    if let Some(path) = std::env::var_os(CHILD) {
        #[cfg(feature = "git-lib")]
        aigit_plugin_kit::git::enable_git_lib();
        let path = PathBuf::from(path);
        let git = Git::discover(&path, true).unwrap();
        let dirs = aigit_plugin_kit::git::discover_dirs(&path, true).unwrap();
        let entries = aigit_plugin_kit::git::config_list_with_origin_at(&dirs).unwrap();
        let pairs = git.config_regexp_opt(r"^demo\.").unwrap();
        let local = git.config_local_regexp(r"^demo\.").unwrap();
        let all = git.config_all("Demo.Value").unwrap();
        let enabled = git.config_bool("demo.flag", false).unwrap();
        let disabled = git.config_bool("demo.empty", true).unwrap();
        let mixed = git.config("DEMO.MixedCase.Key").unwrap();
        assert_eq!(all, ["new", "next"]);
        assert!(enabled && !disabled);
        assert_eq!(mixed.as_deref(), Some("yes"));
        assert!(pairs.contains(&("demo.flag".into(), None)));
        assert!(pairs.contains(&("demo.empty".into(), Some(String::new()))));
        assert!(
            entries
                .iter()
                .any(|e| e.scope == "global" && e.key == "demo.value")
        );
        assert!(
            entries
                .iter()
                .any(|e| e.scope == "local" && e.key == "demo.flag")
        );
        assert!(!local.iter().any(|(k, _)| k == "demo.global"));
        if std::env::var_os("GIT_CONFIG_COUNT").is_some() {
            let helper = "credential.https://One.test.helper";
            assert_eq!(
                git.config_all(helper).unwrap(),
                ["!dummy \"hello\"\\end\nsecond"]
            );
            assert!(git.config_local_all(helper).unwrap().is_empty());
            assert_eq!(entries.iter().filter(|e| e.scope == "command").count(), 3);
        }
        #[cfg(feature = "git-lib")]
        if std::env::var_os("AIGIT_NO_LIB").is_none() {
            let trace = PathBuf::from(std::env::var_os("GIT_TRACE2_EVENT").unwrap());
            let rows = fs::read_to_string(trace).unwrap_or_default();
            for row in rows
                .lines()
                .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
            {
                if row["event"] == "start"
                    && let Some(argv) = row["argv"].as_array()
                {
                    assert!(!argv.iter().any(|arg| arg == "rev-parse"), "{argv:?}");
                    assert!(
                        !argv.iter().any(|arg| arg == "--null")
                            || !argv.iter().any(|arg| arg == "--list"),
                        "plain config must use the library: {argv:?}"
                    );
                }
            }
        }
        git.set_local_config("demo.changed", "first").unwrap();
        assert_eq!(
            git.config("demo.changed").unwrap().as_deref(),
            Some("first")
        );
        git.set_local_config("demo.changed", "second").unwrap();
        assert_eq!(
            git.config("demo.changed").unwrap().as_deref(),
            Some("second")
        );
        git.unset_local_config("demo.changed").unwrap();
        assert_eq!(git.config("demo.changed").unwrap(), None);
        println!(
            "result={:?}",
            (pairs, local, all, enabled, disabled, mixed, entries)
        );
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let repo = root.path().join("repo");
    init_repo(&repo);
    let global = root.path().join("global");
    fs::write(&global, "[demo]\n global = yes\n value = old\n").unwrap();
    let cfg = repo.join(".git/config");
    let base = fs::read_to_string(&cfg).unwrap();
    fs::write(&cfg, format!("{base}\n[demo]\n value =\n value = new\n value = next\n flag\n flag =\n flag\n empty =\n text = a\\nb\n[demo \"MixedCase\"]\n key = yes\n")).unwrap();
    let run = |no_lib: bool, transport: bool| {
        let mut cmd = Command::new(std::env::current_exe().unwrap());
        let trace = root.path().join("config-compare.trace");
        fs::write(&trace, "").unwrap();
        cmd.args([
            "kit_git_config::config_queries_match_git_for_values_origins_and_changes",
            "--exact",
            "--nocapture",
        ])
        .env(CHILD, &repo)
        .env("GIT_TRACE2_EVENT", &trace)
        .env("GIT_CONFIG_GLOBAL", &global)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env_remove("GIT_CONFIG_COUNT")
        .env_remove("GIT_CONFIG_PARAMETERS")
        .env_remove("AIGIT_NO_LIB");
        if transport {
            cmd.env("GIT_CONFIG_COUNT", "3")
                .env("GIT_CONFIG_KEY_0", "Credential.https://One.test.Helper")
                .env("GIT_CONFIG_VALUE_0", "")
                .env("GIT_CONFIG_KEY_1", "http.https://Two.test.followRedirects")
                .env("GIT_CONFIG_VALUE_1", "false")
                .env("GIT_CONFIG_KEY_2", "credential.https://One.test.helper")
                .env("GIT_CONFIG_VALUE_2", "!dummy \"hello\"\\end\nsecond");
        }
        if no_lib {
            cmd.env("AIGIT_NO_LIB", "1");
        }
        let out = cmd.output().unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout)
            .unwrap()
            .lines()
            .find(|line| line.starts_with("result="))
            .unwrap()
            .to_owned()
    };
    for transport in [false, true] {
        assert_eq!(run(false, transport), run(true, transport));
    }
}

#[test]
fn object_queries_match_git_across_reference_updates() {
    const CHILD: &str = "AIGIT_KIT_COMPARE_OBJECTS";
    if let Some(path) = std::env::var_os(CHILD) {
        #[cfg(feature = "git-lib")]
        aigit_plugin_kit::git::enable_git_lib();
        let git = Git::discover(Path::new(&path), false).unwrap();
        let workdir = Path::new(&path);
        let first = git.commit("refs/heads/first").unwrap().unwrap();
        let second = git.commit("refs/heads/main").unwrap().unwrap();
        let tag = git.read_ref("refs/tags/first").unwrap().unwrap();
        assert_ne!(tag, first);
        assert_eq!(
            git.commit("refs/tags/first").unwrap().as_ref(),
            Some(&first)
        );
        assert_eq!(
            git.read_ref("refs/aigit/symbolic").unwrap().as_ref(),
            Some(&first)
        );
        println!("result={tag}");

        let range = format!("{first}..{second}");
        for (args, expected) in [
            (
                vec![
                    "log",
                    "--first-parent",
                    "--format=%H%x1f%P%x1f%ct%x1f%B%x1e",
                    &range,
                ],
                1,
            ),
            (
                vec![
                    "log",
                    "--first-parent",
                    "--reverse",
                    "--format=%H%x1f%P%x1f%s%x1f%B%x1e",
                    &second,
                ],
                2,
            ),
        ] {
            let records = git.log_records(&args, "git log").unwrap();
            assert_eq!(records.len(), expected);
            println!("result={records:?}");
        }
        let refname = "refs/aigit/main";
        for commit in [&first, &second] {
            git.update_ref(refname, commit).unwrap();
            let rev = git.main_commit().unwrap();
            git.update_ref("refs/aigit/observed", rev.as_deref().unwrap())
                .unwrap();
            assert_eq!(
                git.read_ref("refs/aigit/observed").unwrap().as_ref(),
                Some(commit)
            );
            assert_eq!(rev.as_ref(), Some(commit));
            let tree = git.tree_of(commit).unwrap();
            let refs = git
                .list_refs_many(&["refs/aigit", "refs/heads/first"])
                .unwrap();
            assert_eq!(refs.get(refname), Some(commit));
            let parents = git.commit_parents_batch(&[&first, &second]).unwrap();
            assert_eq!(parents, [Some(vec![]), Some(vec![first.clone()])]);
            let spec = format!("{commit}:file");
            let objects = aigit_plugin_kit::git::cat_file_batch(workdir, &[&spec, commit]).unwrap();
            let missing = git
                .missing_commits(&[tree.clone(), commit.clone()])
                .unwrap();
            assert_eq!(missing, std::slice::from_ref(&tree));
            println!("result={:?}", (rev, tree, refs, parents, objects, missing));
        }
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let repo = root.path().join("repo");
    init_repo(&repo);
    let git = Git::discover(&repo, false).unwrap();
    git.set_local_config("user.name", "Tester").unwrap();
    git.set_local_config("user.email", "tester@example.invalid")
        .unwrap();
    let first = commit_file(&repo, &git, "file", "first\n", "first");
    let second = commit_file(&repo, &git, "file", "second\n", "second");
    git.update_ref("refs/heads/first", &first).unwrap();
    git.update_ref("refs/heads/main", &second).unwrap();
    git.checked(&["tag", "--no-sign", "-am", "first", "first", &first])
        .unwrap();
    git.checked(&["symbolic-ref", "refs/aigit/symbolic", "refs/heads/first"])
        .unwrap();
    git.checked(&["pack-refs", "--all"]).unwrap();

    let trace = root.path().join("object-compare.trace");
    let run = |no_lib: bool| {
        fs::write(&trace, "").unwrap();
        let mut cmd = Command::new(std::env::current_exe().unwrap());
        cmd.args([
            "kit_git_config::object_queries_match_git_across_reference_updates",
            "--exact",
            "--nocapture",
        ])
        .env(CHILD, &repo)
        .env("GIT_TRACE2_EVENT", &trace)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", root.path().join("no-global"))
        .env_remove("GIT_CONFIG_COUNT")
        .env_remove("GIT_CONFIG_PARAMETERS")
        .env_remove("AIGIT_NO_LIB");
        if no_lib {
            cmd.env("AIGIT_NO_LIB", "1");
        }
        let out = cmd.output().unwrap();
        assert!(out.status.success(), "{out:?}");
        let starts: Vec<_> = fs::read_to_string(&trace)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
            .filter(|row| row["event"] == "start")
            .filter_map(|row| row["argv"].as_array().cloned())
            .collect();
        assert!(
            starts
                .iter()
                .filter(|args| args.iter().any(|arg| arg == "cat-file"))
                .count()
                <= 1,
            "{starts:?}"
        );
        for command in ["rev-parse", "for-each-ref", "cat-file", "log"] {
            assert_eq!(
                starts
                    .iter()
                    .any(|args| args.iter().any(|arg| arg == command)),
                no_lib || !cfg!(feature = "git-lib"),
                "{command}: {starts:?}"
            );
        }
        String::from_utf8(out.stdout)
            .unwrap()
            .lines()
            .filter(|line| line.starts_with("result="))
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    assert_eq!(run(false), run(true));
}
