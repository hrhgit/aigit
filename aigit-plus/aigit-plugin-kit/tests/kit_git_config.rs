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

        let git_res = git.config_bool("aigit.follow", false);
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
