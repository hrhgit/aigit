//! git 布尔配置解析（对照真实 `git config --type=bool`）与配置文件戳监视测试。

use aigit_plugin_kit::git::{ConfigWatch, Git, command, output, parse_bool};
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
        ("true", "landHere = true"),
        ("TRUE", "landHere = TRUE"),
        ("True", "landHere = True"),
        ("yes", "landHere = yes"),
        ("YES", "landHere = YES"),
        ("on", "landHere = on"),
        ("ON", "landHere = ON"),
        ("one", "landHere = 1"),
        ("positive", "landHere = 2"),
        ("negative", "landHere = -1"),
        ("plus_one", "landHere = +1"),
        ("hex_nonzero", "landHere = 0x10"),
        ("hex_zero", "landHere = 0x0"),
        ("unit_1k", "landHere = 1k"),
        ("unit_0k", "landHere = 0k"),
        ("unit_neg2g", "landHere = -2g"),
        ("i32_max", "landHere = 2147483647"),
        ("i32_min", "landHere = -2147483648"),
        ("false", "landHere = false"),
        ("FALSE", "landHere = FALSE"),
        ("no", "landHere = no"),
        ("NO", "landHere = NO"),
        ("off", "landHere = off"),
        ("OFF", "landHere = OFF"),
        ("zero", "landHere = 0"),
        ("neg_zero", "landHere = -0"),
        ("empty", "landHere ="),
        ("empty_quoted", "landHere = \"\""),
        ("key_only", "landHere"),
        ("bad_word", "landHere = maybe"),
        ("bad_float", "landHere = 1.5"),
        ("bad_spaces_true", "landHere = \" true \""),
        ("bad_spaces", "landHere = \"  \""),
        ("bad_trailing_space", "landHere = \"1 \""),
        ("bad_octal", "landHere = 08"),
        ("bad_overflow", "landHere = 2147483648"),
        ("bad_underflow", "landHere = -2147483649"),
        ("bad_unit_2g", "landHere = 2g"),
        ("bad_unit_1t", "landHere = 1t"),
    ];

    for (label, line) in cases {
        fs::write(&cfg_path, format!("{base_cfg}\n[aigit]\n\t{line}\n")).unwrap();

        let git_res = git.config_bool("aigit.landHere", false);
        let pairs = git.config_regexp_opt(r"^aigit\.landhere$").unwrap();
        assert_eq!(pairs.len(), 1, "[{label}] regexp pairs={pairs:?}");
        let parsed = parse_bool("aigit.landHere", pairs[0].1.as_deref());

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

#[test]
fn config_watch_reloads_only_when_repo_global_or_xdg_config_changes() {
    const CHILD: &str = "AIGIT_KIT_CFG_WATCH_CHILD";
    if let Ok(root_str) = std::env::var(CHILD) {
        let root = PathBuf::from(root_str);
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

        // 首次加载触发 1 次；无变化重复调用不重读。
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

        // 1. 仓库 config 变化（git config 原子替换）触发重读。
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

        // 2. 全局 ~/.gitconfig 出现与变化触发重读。
        fs::write(&home_cfg, "[aigit]\n\tglobalKey = 1\n").unwrap();
        assert_eq!(
            watch.get_or_load_changed(|| load(&mut loads)),
            Ok((&3, true))
        );
        assert_eq!(
            watch.get_or_load_changed(|| load(&mut loads)),
            Ok((&3, false))
        );

        // 3. XDG git/config 出现与变化触发重读。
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

        // 4. 加载出错不缓存，下次仍会重试。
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
            "config_watch_reloads_only_when_repo_global_or_xdg_config_changes",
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
