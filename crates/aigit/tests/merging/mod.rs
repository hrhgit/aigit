//! Building versions straight from trees, and asking git itself what a
//! merge gives: for tests that compare the kernel's conflicts with git's.
#![allow(dead_code)]
use super::common::Lab;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::path::Path;
use std::process::{Command, Stdio};

/// The git that answers for the tests: `AIGIT_TEST_ORACLE_GIT` when set, so
/// aigit can run an older git from `PATH` while a new one checks it.
pub fn oracle_git() -> Command {
    Command::new(std::env::var_os("AIGIT_TEST_ORACLE_GIT").unwrap_or_else(|| "git".into()))
}

/// Whether the git aigit runs takes many merges at once (`merge-tree
/// --stdin` with a base, git 2.40); before that it is one git per merge.
pub fn git_batches_merges() -> bool {
    let text = std::env::var("AIGIT_TEST_GIT_VERSION").unwrap_or_else(|_| {
        let out = Command::new("git").arg("version").output().unwrap();
        String::from_utf8_lossy(&out.stdout).into_owned()
    });
    let mut n = text
        .split(|c: char| !c.is_ascii_digit())
        .filter(|s| !s.is_empty())
        .map(|s| s.parse::<u32>().unwrap_or(0));
    (n.next().unwrap_or(0), n.next().unwrap_or(0)) >= (2, 40)
}

/// Run git in `repo` the way the lab does, with `stdin` and extra `env`.
pub fn git_bytes(
    lab: &Lab,
    repo: &Path,
    args: &[&str],
    env: &[(&str, &str)],
    stdin: &[u8],
) -> (i32, String) {
    let mut c = oracle_git();
    c.current_dir(repo)
        .args(args)
        .env("HOME", &lab.root)
        .env("GIT_CONFIG_GLOBAL", lab.root.join("gitconfig"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in env {
        c.env(k, v);
    }
    let mut child = c.spawn().unwrap();
    {
        use std::io::Write;
        child.stdin.take().unwrap().write_all(stdin).unwrap();
    }
    let out = child.wait_with_output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (out.status.code().unwrap_or(-1), text)
}

/// A commit on `base` whose index is changed by `git update-index
/// --index-info` lines (`<mode> <blob>\t<path>` as bytes: any path).
pub fn commit_index_info(lab: &Lab, repo: &Path, base: &str, info: &[u8], message: &str) -> String {
    let idx = lab.root.join("raw-idx");
    let _ = std::fs::remove_file(&idx);
    let idx = idx.to_str().unwrap().to_string();
    let env = [("GIT_INDEX_FILE", idx.as_str())];
    assert_eq!(git_bytes(lab, repo, &["read-tree", base], &env, b"").0, 0);
    assert_eq!(
        git_bytes(lab, repo, &["update-index", "--index-info"], &env, info).0,
        0
    );
    let (code, tree) = git_bytes(lab, repo, &["write-tree"], &env, b"");
    assert_eq!(code, 0);
    let (code, commit) = git_bytes(
        lab,
        repo,
        &["commit-tree", &tree, "-p", base],
        &[],
        message.as_bytes(),
    );
    assert_eq!(code, 0);
    commit
}

/// A blob of `content`.
pub fn blob(lab: &Lab, repo: &Path, content: &[u8]) -> String {
    git_bytes(lab, repo, &["hash-object", "-w", "--stdin"], &[], content).1
}

/// What git itself says of merging `ours` and `theirs` (commits or trees)
/// on `base`: the conflicted paths, or `None` when clean.
pub fn git_merge(
    lab: &Lab,
    repo: &Path,
    base: &str,
    ours: &str,
    theirs: &str,
) -> Option<Vec<String>> {
    let tree = |c: &str| {
        git_bytes(
            lab,
            repo,
            &["rev-parse", &format!("{c}^{{tree}}")],
            &[],
            b"",
        )
        .1
    };
    let mb = format!("--merge-base={}", tree(base));
    let args = [
        "merge-tree",
        "--write-tree",
        "--name-only",
        &mb,
        &tree(ours),
        &tree(theirs),
    ];
    let (code, out) = git_bytes(lab, repo, &args, &[], b"");
    assert!(code == 0 || code == 1, "git merge-tree failed: {out}");
    (code == 1).then(|| {
        out.lines()
            .skip(1)
            .take_while(|l| !l.is_empty())
            .map(str::to_string)
            .collect()
    })
}

pub fn make_commit(
    lab: &Lab,
    repo: &Path,
    base: &str,
    change: &str,
    updates: &[(&str, Option<&str>)],
) -> String {
    let idx = lab.root.join("oracle-idx");
    let _ = std::fs::remove_file(&idx);
    let idx_str = idx.to_str().unwrap();
    let run_git = |args: &[&str], stdin: Option<&str>| -> String {
        let mut c = oracle_git();
        c.current_dir(repo)
            .args(args)
            .env("HOME", &lab.root)
            .env("GIT_CONFIG_GLOBAL", lab.root.join("gitconfig"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_INDEX_FILE", idx_str)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if stdin.is_some() {
            c.stdin(Stdio::piped());
        } else {
            c.stdin(Stdio::null());
        }
        let mut child = c.spawn().unwrap();
        if let Some(text) = stdin {
            use std::io::Write;
            child
                .stdin
                .take()
                .unwrap()
                .write_all(text.as_bytes())
                .unwrap();
        }
        let out = child.wait_with_output().unwrap();
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    run_git(&["read-tree", base], None);
    for &(path, content) in updates {
        match content {
            Some(text) => {
                let blob = run_git(&["hash-object", "-w", "--stdin"], Some(text));
                run_git(
                    &[
                        "update-index",
                        "--add",
                        "--cacheinfo",
                        &format!("100644,{blob},{path}"),
                    ],
                    None,
                );
            }
            None => {
                run_git(&["update-index", "--force-remove", path], None);
            }
        }
    }
    let tree = run_git(&["write-tree"], None);
    let _ = std::fs::remove_file(&idx);
    let msg = format!("change {}\n\nAigit-Change: {change}\n", &change[..8]);
    run_git(&["commit-tree", &tree, "-p", base], Some(&msg))
}

pub fn publish_raw(lab: &Lab, change: &str, commit: &str) -> Value {
    let r = lab.request(json!({"op": "publish", "change": change, "commit": commit}));
    assert_eq!(r.code, 0, "{}", r.out);
    r.json
}

pub fn conflict_partners(lab: &Lab, change: &str) -> BTreeSet<String> {
    let st = lab.ok(&lab.repo(), &["show", change]);
    st["conflicts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| {
            c["with"]
                .as_str()
                .map(str::to_string)
                .unwrap_or_else(|| "MAIN".to_string())
        })
        .collect()
}

/// How many `git merge-tree` one aigit command started (`GIT_TRACE2_EVENT`).
pub fn merge_trees_started(lab: &Lab, dir: &Path, name: &str, args: &[&str]) -> usize {
    let trace = lab.root.join(name);
    std::fs::create_dir_all(&trace).unwrap();
    let env = [("GIT_TRACE2_EVENT", trace.to_str().unwrap())];
    let r = lab.run(dir, args, &env, None);
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    std::fs::read_dir(&trace)
        .unwrap()
        .map(|e| std::fs::read_to_string(e.unwrap().path()).unwrap())
        .flat_map(|s| s.lines().map(str::to_string).collect::<Vec<_>>())
        .filter(|line| {
            serde_json::from_str::<Value>(line).ok().is_some_and(|ev| {
                ev["event"] == "start"
                    && ev["argv"]
                        .as_array()
                        .is_some_and(|a| a.iter().any(|x| x.as_str() == Some("merge-tree")))
            })
        })
        .count()
}
