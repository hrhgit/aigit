use super::{Git, LOCATION_VARS, command, config_regexp_in, diff_names, output};
use std::path::{Path, PathBuf};
use std::process::Command;

fn temp_root(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "aigit-kit-git-{tag}-{}-{}",
        std::process::id(),
        crate::now()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn init_repo(dir: &Path) {
    std::fs::create_dir_all(dir).unwrap();
    let out = output(command(dir).args(["init", "-q"]), None).unwrap();
    assert_eq!(out.code, 0, "git init failed: {}", out.stderr);
}

#[test]
fn discover_always_uses_common_aigit_dir_regardless_of_aigit_dir_env() {
    const CHILD: &str = "AIGIT_KIT_DISCOVER_CHILD";
    if let Ok(mode) = std::env::var(CHILD) {
        let repo_a = PathBuf::from(std::env::var_os("AIGIT_KIT_REPO_A").unwrap());
        let repo_b = PathBuf::from(std::env::var_os("AIGIT_KIT_REPO_B").unwrap());
        let expected_a = std::fs::canonicalize(repo_a.join(".git"))
            .unwrap()
            .join("aigit");
        let expected_b = std::fs::canonicalize(repo_b.join(".git"))
            .unwrap()
            .join("aigit");
        match mode.as_str() {
            "same-and-other" => {
                for (target, keep, want) in [
                    (&repo_a, false, &expected_a),
                    (&repo_a.join("sub"), false, &expected_a),
                    (&repo_b, false, &expected_b),
                    (&repo_b, true, &expected_b),
                ] {
                    let g = Git::discover(target, keep).unwrap();
                    assert_eq!(
                        std::fs::canonicalize(&g.common_dir).unwrap().join("aigit"),
                        *want
                    );
                    assert_eq!(
                        g.data_dir,
                        g.common_dir.join("aigit"),
                        "target={} keep={keep} must always resolve to <common_dir>/aigit",
                        target.display()
                    );
                }
            }
            "inside-target-common" => {
                let g_b = Git::discover(&repo_b, false).unwrap();
                assert_eq!(g_b.data_dir, g_b.common_dir.join("aigit"));
                assert_eq!(
                    std::fs::canonicalize(&g_b.common_dir)
                        .unwrap()
                        .join("aigit"),
                    expected_b
                );
            }
            other => panic!("unknown child mode: {other}"),
        }
        return;
    }

    let root = temp_root("discover");
    let repo_a = root.join("repo-a");
    let repo_b = root.join("repo-b");
    let outside = root.join("outside");
    let custom = root.join("custom-aigit");
    init_repo(&repo_a);
    init_repo(&repo_b);
    std::fs::create_dir_all(repo_a.join("sub")).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::create_dir_all(&custom).unwrap();

    let run_child = |mode: &str, cwd: &Path, aigit_dir: &Path| {
        let mut c = Command::new(std::env::current_exe().unwrap());
        c.args([
            "git::tests::discover_always_uses_common_aigit_dir_regardless_of_aigit_dir_env",
            "--exact",
            "--nocapture",
        ])
        .current_dir(cwd)
        .env(CHILD, mode)
        .env("AIGIT_KIT_REPO_A", &repo_a)
        .env("AIGIT_KIT_REPO_B", &repo_b)
        .env("AIGIT_DIR", aigit_dir);
        for var in LOCATION_VARS {
            c.env_remove(var);
        }
        let out = c.output().unwrap();
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(out.status.success(), "mode {mode} failed: {text}");
        assert!(text.contains("1 passed"), "mode {mode} did not run: {text}");
    };

    run_child("same-and-other", &repo_a, &custom);
    run_child(
        "inside-target-common",
        &outside,
        &repo_b.join(".git").join("alt-aigit"),
    );

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn command_ignores_git_replace_objects_and_clears_location_vars() {
    let root = temp_root("replace");
    let repo = root.join("repo");
    init_repo(&repo);
    let real_blob = output(
        command(&repo).args(["hash-object", "-w", "--stdin"]),
        Some(b"real\n"),
    )
    .unwrap()
    .checked(|| "hash-object real".into())
    .unwrap()
    .text();
    let fake_blob = output(
        command(&repo).args(["hash-object", "-w", "--stdin"]),
        Some(b"fake\n"),
    )
    .unwrap()
    .checked(|| "hash-object fake".into())
    .unwrap()
    .text();
    // Set up a `git replace` mapping real_blob -> fake_blob.
    let mut raw_replace = Command::new(crate::platform::git_program());
    raw_replace
        .current_dir(&repo)
        .args(["replace", &real_blob, &fake_blob]);
    for var in LOCATION_VARS {
        raw_replace.env_remove(var);
    }
    assert!(raw_replace.status().unwrap().success());

    // `kit::git::command` must set GIT_NO_REPLACE_OBJECTS=1 and read the real blob.
    let got = output(command(&repo).args(["cat-file", "blob", &real_blob]), None)
        .unwrap()
        .checked(|| "cat-file".into())
        .unwrap()
        .text();
    assert_eq!(got, "real");

    let cmd = command(&repo);
    let envs: Vec<_> = cmd
        .get_envs()
        .map(|(k, v)| {
            (
                k.to_string_lossy().into_owned(),
                v.map(|v| v.to_string_lossy().into_owned()),
            )
        })
        .collect();
    assert!(envs.contains(&("GIT_NO_REPLACE_OBJECTS".into(), Some("1".into()))));
    assert!(envs.contains(&("GIT_TERMINAL_PROMPT".into(), Some("0".into()))));
    assert!(envs.contains(&("AIGIT_DIR".into(), None)));
    for var in LOCATION_VARS {
        assert!(envs.contains(&(var.into(), None)), "missing strip of {var}");
    }
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn env_cleanup_lists_match_documented_single_source() {
    let doc = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/plugins/environment.md");
    let text = std::fs::read_to_string(&doc)
        .unwrap_or_else(|e| panic!("cannot read {}: {e}", doc.display()));
    let extract = |prefix: &str| -> Vec<String> {
        let line = text
            .lines()
            .find(|l| l.starts_with(prefix))
            .unwrap_or_else(|| {
                panic!("missing line starting with {prefix:?} in {}", doc.display())
            });
        let after = line.split_once('：').expect("colon").1;
        let list_part = after.split('。').next().unwrap_or(after);
        list_part
            .split('`')
            .skip(1)
            .step_by(2)
            .map(str::to_string)
            .collect()
    };
    let doc_git = extract("- **指路的 git 变量");
    let code_git: Vec<String> = LOCATION_VARS.iter().map(|s| (*s).to_string()).collect();
    assert_eq!(
        code_git, doc_git,
        "LOCATION_VARS drifted from environment.md"
    );

    let doc_hook = extract("- **外部程序与隔离上下文变量");
    let code_hook: Vec<String> = crate::aigit::HOOK_ENV_VARS
        .iter()
        .map(|s| (*s).to_string())
        .collect();
    assert_eq!(
        code_hook, doc_hook,
        "HOOK_ENV_VARS drifted from environment.md"
    );
}

#[test]
fn config_regexp_in_and_local_config_preserve_multiline_values_and_errors() {
    let root = temp_root("config");
    let repo = root.join("repo");
    init_repo(&repo);

    // No match -> empty Ok.
    let empty = config_regexp_in(&repo, r"^aigit-test-kit\.").unwrap();
    assert!(empty.is_empty());

    // Multiline value + repeated key + valueless boolean key.
    let cfg = repo.join(".git").join("config");
    let mut content = std::fs::read_to_string(&cfg).unwrap();
    content.push_str(
        "\n[aigit-test-kit]\n\tcheck = cargo test\\n--workspace\n\tcheck = npm test\n\tflag\n",
    );
    std::fs::write(&cfg, &content).unwrap();

    let pairs = config_regexp_in(&repo, r"^aigit-test-kit\.").unwrap();
    assert_eq!(
        pairs,
        vec![
            (
                "aigit-test-kit.check".to_string(),
                "cargo test\n--workspace".to_string(),
            ),
            ("aigit-test-kit.check".to_string(), "npm test".to_string()),
            ("aigit-test-kit.flag".to_string(), String::new()),
        ]
    );

    // Git::config_regexp & local variants match.
    let git = Git::discover(&repo, false).unwrap();
    assert_eq!(git.config_regexp(r"^aigit-test-kit\.").unwrap(), pairs);
    assert_eq!(
        git.config_local_regexp(r"^aigit-test-kit\.").unwrap(),
        pairs
    );
    assert_eq!(
        git.config_local("aigit-test-kit.check").unwrap().as_deref(),
        Some("npm test")
    );
    assert_eq!(
        git.config_local_all("aigit-test-kit.check").unwrap(),
        vec![
            "cargo test\n--workspace".to_string(),
            "npm test".to_string()
        ]
    );
    assert_eq!(git.config_local("aigit-test-kit.absent").unwrap(), None);

    // An empty value clears the ones before it; a key without a value does not.
    content.push_str("\tcheck =\n\tcheck = go test\n\tflag\n\tgone = 1\n\tgone =\n");
    std::fs::write(&cfg, &content).unwrap();
    let pair = |key: &str, value: &str| (format!("aigit-test-kit.{key}"), value.to_string());
    let cleared = vec![pair("flag", ""), pair("check", "go test"), pair("flag", "")];
    assert_eq!(
        config_regexp_in(&repo, r"^aigit-test-kit\.").unwrap(),
        cleared
    );
    assert_eq!(git.config_regexp(r"^aigit-test-kit\.").unwrap(), cleared);
    assert_eq!(git.config_all("aigit-test-kit.check").unwrap(), ["go test"]);
    assert!(git.config_all("aigit-test-kit.gone").unwrap().is_empty());

    // Invalid regex (exit code >= 2) returns Err with code "config".
    let err = config_regexp_in(&repo, "[").unwrap_err();
    assert_eq!(err.code, "config");
    let err = git.config_local_regexp("[").unwrap_err();
    assert_eq!(err.code, "config");

    // config_bool: missing -> default, valid -> parsed, invalid bool / corrupt config -> Err("config").
    assert!(git.config_bool("aigit-test-kit.missing", true).unwrap());
    assert!(!git.config_bool("aigit-test-kit.missing", false).unwrap());
    assert!(git.config_bool("aigit-test-kit.flag", false).unwrap());
    let bad_bool = output(
        command(&repo).args(["config", "aigit-test-kit.badbool", "not-a-bool"]),
        None,
    )
    .unwrap();
    assert_eq!(bad_bool.code, 0);
    let err = git.config_bool("aigit-test-kit.badbool", true).unwrap_err();
    assert_eq!(err.code, "config");

    // Corrupt config file (exit code 128) also returns Err with code "config".
    std::fs::write(&cfg, "[broken\n").unwrap();
    let err = config_regexp_in(&repo, r"^aigit-test-kit\.").unwrap_err();
    assert_eq!(err.code, "config");
    let err = git.config_bool("aigit-test-kit.missing", true).unwrap_err();
    assert_eq!(err.code, "config");

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn config_local_ignores_global_config() {
    const CHILD: &str = "AIGIT_KIT_LOCAL_CFG_CHILD";
    if let Some(repo) = std::env::var_os(CHILD) {
        let git = Git::discover(Path::new(&repo), false).unwrap();
        assert_eq!(
            git.config("aigit-test-kit.onlyglobal").unwrap().as_deref(),
            Some("from-global")
        );
        assert_eq!(git.config_local("aigit-test-kit.onlyglobal").unwrap(), None);
        assert!(
            git.config_local_regexp(r"^aigit-test-kit\.onlyglobal$")
                .unwrap()
                .is_empty()
        );
        return;
    }

    let root = temp_root("local-cfg");
    let repo = root.join("repo");
    init_repo(&repo);
    let global_cfg = root.join("gitconfig");
    std::fs::write(
        &global_cfg,
        "[aigit-test-kit]\n\tonlyglobal = from-global\n",
    )
    .unwrap();

    let out = Command::new(std::env::current_exe().unwrap())
        .args([
            "git::tests::config_local_ignores_global_config",
            "--exact",
            "--nocapture",
        ])
        .env(CHILD, &repo)
        .env("GIT_CONFIG_GLOBAL", &global_cfg)
        .output()
        .unwrap();
    let _ = std::fs::remove_dir_all(&root);
    assert!(
        out.status.success(),
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn diff_names_lists_changed_files_without_renames_or_quoting() {
    let root = temp_root("diff-names");
    let repo = root.join("repo");
    init_repo(&repo);
    for args in [
        &["config", "user.email", "test@example.com"][..],
        &["config", "user.name", "Test"][..],
    ] {
        assert_eq!(output(command(&repo).args(args), None).unwrap().code, 0);
    }
    std::fs::write(repo.join("a.txt"), "one\n").unwrap();
    std::fs::write(repo.join("中文 空格.txt"), "c1\n").unwrap();
    assert_eq!(
        output(command(&repo).args(["add", "."]), None)
            .unwrap()
            .code,
        0
    );
    assert_eq!(
        output(command(&repo).args(["commit", "-qm", "c1"]), None)
            .unwrap()
            .code,
        0
    );
    let c1 = output(command(&repo).args(["rev-parse", "HEAD"]), None)
        .unwrap()
        .text();

    std::fs::remove_file(repo.join("a.txt")).unwrap();
    std::fs::write(repo.join("b.txt"), "one\n").unwrap();
    std::fs::write(repo.join("中文 空格.txt"), "c2\n").unwrap();
    assert_eq!(
        output(command(&repo).args(["add", "-A"]), None)
            .unwrap()
            .code,
        0
    );
    assert_eq!(
        output(command(&repo).args(["commit", "-qm", "c2"]), None)
            .unwrap()
            .code,
        0
    );
    let c2 = output(command(&repo).args(["rev-parse", "HEAD"]), None)
        .unwrap()
        .text();

    let mut names = diff_names(&repo, &c1, &c2).unwrap();
    names.sort();
    assert_eq!(names, vec!["a.txt", "b.txt", "中文 空格.txt"]);

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn diff_names_batch_separates_empty_versions_and_paths_named_after_another_commit() {
    let repo = tempfile::tempdir().unwrap();
    init_repo(repo.path());
    let git = Git::discover(repo.path(), false).unwrap();
    git.checked(&["config", "user.email", "test@example.com"])
        .unwrap();
    git.checked(&["config", "user.name", "Test"]).unwrap();
    let blob = git
        .run_input(&["hash-object", "-w", "--stdin"], Some(b"x"))
        .unwrap()
        .text();
    // 直接建树，文件名可包含本机工作目录不接受的换行。
    let commit = |paths: &[&str]| {
        let entries: String = paths
            .iter()
            .map(|p| format!("100644 blob {blob}\t{p}\0"))
            .collect();
        let tree = git
            .run_input(&["mktree", "-z"], Some(entries.as_bytes()))
            .unwrap()
            .text();
        git.checked(&["commit-tree", &tree, "-m", "version"])
            .unwrap()
            .text()
    };
    let base = commit(&[]);
    let first = commit(&["first"]);
    let second = commit(&["\nleading\nnewline", &first, "tail"]);
    let versions: &[(&str, &str)] = &[(&first, &base), (&base, &base), (&second, &base)];
    let files = git.diff_names_batch(versions, None).unwrap();
    assert_eq!(files[0], (vec!["first".to_owned()], 1));
    assert_eq!(files[1], (Vec::new(), 0));
    assert_eq!(
        files[2],
        (
            vec!["\nleading\nnewline".into(), first.clone(), "tail".into()],
            3
        )
    );
    let limited = git.diff_names_batch(versions, Some(1)).unwrap();
    assert_eq!(limited[2], (vec!["\nleading\nnewline".to_owned()], 3));
}

#[test]
fn parse_worktrees_porcelain_z_skips_bare_and_prunable_and_keeps_special_paths() {
    use super::{WorktreeInfo, parse_worktrees_porcelain_z};
    let raw = concat!(
        "worktree /srv/bare.git\0bare\0\0",
        "worktree /work/gone wt\0HEAD 1111\0branch refs/heads/main\0prunable gitdir file points to non-existent location\0\0",
        "worktree /work/dir \"quoted\" space\0HEAD 2222\0branch refs/heads/main\0locked\0\0",
        "worktree /work/detached\0HEAD 3333\0detached\0locked keep me\0\0",
    );
    let list = parse_worktrees_porcelain_z(raw.as_bytes());
    assert_eq!(
        list,
        vec![
            WorktreeInfo {
                path: PathBuf::from("/work/dir \"quoted\" space"),
                branch: Some("refs/heads/main".to_string()),
                is_main: false,
                locked: true,
                lock_reason: None,
            },
            WorktreeInfo {
                path: PathBuf::from("/work/detached"),
                branch: None,
                is_main: false,
                locked: true,
                lock_reason: Some("keep me".to_string()),
            },
        ]
    );

    let normal = concat!(
        "worktree /work/main\0HEAD 1111\0branch refs/heads/main\0\0",
        "worktree /work/wt1\0HEAD 2222\0branch refs/heads/aigit/wt1\0\0",
    );
    let normal_list = parse_worktrees_porcelain_z(normal.as_bytes());
    assert_eq!(
        normal_list,
        vec![
            WorktreeInfo {
                path: PathBuf::from("/work/main"),
                branch: Some("refs/heads/main".to_string()),
                is_main: true,
                locked: false,
                lock_reason: None,
            },
            WorktreeInfo {
                path: PathBuf::from("/work/wt1"),
                branch: Some("refs/heads/aigit/wt1".to_string()),
                is_main: false,
                locked: false,
                lock_reason: None,
            },
        ]
    );
}

#[test]
fn trailers_matches_kernel_rules() {
    use super::trailers;

    // 只看末段（正文引用不算，后面跟了文字的段落也不算）。
    let quoted = "title\n\nAs the old commit said:\nAigit-Version: old\n";
    let message = format!("{quoted}\nAigit-Change: c1\nAigit-Version: v1\nAigit-Label: a=b\n\n");
    assert_eq!(trailers(&message, "Aigit-Change"), vec!["c1"]);
    assert_eq!(trailers(&message, "Aigit-Version"), vec!["v1"]);
    assert_eq!(trailers(&message, "Aigit-Label"), vec!["a=b"]);

    let followed_by_text = "title\n\nAigit-Change: c1\n\nmore text\n";
    assert!(trailers(followed_by_text, "Aigit-Change").is_empty());

    // 缩进、小写、冒号后缺空格都不算。
    let non_matching = concat!(
        "title\n\n",
        "  Aigit-Change: indented\n",
        "\tAigit-Change: tabbed\n",
        "aigit-change: lower\n",
        "Aigit-Change:nospace\n",
    );
    assert!(trailers(non_matching, "Aigit-Change").is_empty());

    // 同一键多条及首尾空白裁剪。
    let multi = "title\n\nAigit-Revert: r1\nAigit-Revert:  r2  \n";
    assert_eq!(trailers(multi, "Aigit-Revert"), vec!["r1", "r2"]);
    assert!(trailers("", "Aigit-Change").is_empty());
}

#[test]
fn git_busy_markers_match_cli_worktree_list_and_detect_all_seven() {
    use super::{GIT_BUSY_MARKERS, git_busy};

    let cli_path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../crates/aigit/src/workdir/worktree.rs");
    let src = std::fs::read_to_string(&cli_path)
        .unwrap_or_else(|e| panic!("read {}: {e}", cli_path.display()));
    let start = src
        .find("const GIT_BUSY_MARKERS:")
        .expect("CLI GIT_BUSY_MARKERS definition");
    let rest = &src[start..];
    let body_start = rest.find('[').unwrap() + 1;
    let body_end = rest[body_start..].find("];").unwrap() + body_start;
    let mut cli_markers = Vec::new();
    for line in rest[body_start..body_end].lines() {
        let trimmed = line.trim();
        let Some(inner) = trimmed.strip_prefix('(').and_then(|s| s.strip_suffix("),")) else {
            continue;
        };
        let parts: Vec<&str> = inner
            .split(',')
            .map(|p| p.trim().trim_matches('"'))
            .collect();
        assert_eq!(parts.len(), 2, "unexpected marker row: {line}");
        cli_markers.push((parts[0].to_string(), parts[1].to_string()));
    }
    let kit_markers: Vec<(String, String)> = GIT_BUSY_MARKERS
        .iter()
        .map(|(f, w)| ((*f).to_string(), (*w).to_string()))
        .collect();
    assert_eq!(
        kit_markers, cli_markers,
        "aigit-plugin-kit GIT_BUSY_MARKERS drifted from CLI worktree.rs"
    );
    assert!(
        !GIT_BUSY_MARKERS.iter().any(|(f, _)| *f == "BISECT_LOG"),
        "BISECT_LOG must not be in GIT_BUSY_MARKERS"
    );

    let root = temp_root("git-busy");
    assert_eq!(git_busy(&root), None);
    std::fs::write(root.join("BISECT_LOG"), "").unwrap();
    assert_eq!(git_busy(&root), None);
    std::fs::remove_file(root.join("BISECT_LOG")).unwrap();
    for (file, what) in GIT_BUSY_MARKERS {
        let p = root.join(file);
        if file == "sequencer" || file.starts_with("rebase-") {
            std::fs::create_dir(&p).unwrap();
        } else {
            std::fs::write(&p, "x\n").unwrap();
        }
        assert_eq!(git_busy(&root), Some(what), "marker {file}");
        if p.is_dir() {
            std::fs::remove_dir(&p).unwrap();
        } else {
            std::fs::remove_file(&p).unwrap();
        }
    }
    let _ = std::fs::remove_dir_all(&root);
}
