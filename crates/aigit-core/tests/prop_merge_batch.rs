//! Random differential test of batched merges (kfixcf2): `Git::merge_many`
//! (one `git merge-tree --stdin` per `.gitattributes` group, or the pre-2.45
//! commit fallback when run with `AIGIT_TEST_GIT_VERSION`) against one plain
//! `git merge-tree` per merge. Same merged tree, same conflicted paths.
//! Up to 40 merges a case, so a group is split over several gits. Few
//! cases by default, many with `AIGIT_TEST_LONG=1`. The oracle git is
//! `AIGIT_TEST_ORACLE_GIT` when set, so the kernel can run an old git
//! from `PATH` while a new one answers (docs/core/merge-check.md).
mod common;

use common::Repo;
use proptest::prelude::*;
use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;

type Files = BTreeMap<String, String>;

const SHORT: [&str; 5] = ["a\n", "d\n", "x\n", "X\n", "Y\n"];
/// `.gitattributes` variants: none, a union merge, no merge, binary.
const ATTRS: [Option<&str>; 4] = [
    None,
    Some("f1.txt merge=union\n"),
    Some("f0.txt -merge\n"),
    Some("f2.txt merge=binary\n*.txt -text\n"),
];

#[derive(Clone, Debug)]
enum Op {
    Line {
        file: u8,
        line: usize,
        text: u8,
        insert: bool,
    },
    Delete {
        file: u8,
    },
    Rename {
        file: u8,
    },
    Add {
        file: u8,
        text: u8,
    },
    Attrs {
        which: u8,
    },
    /// Drop the trailing newline, or use CRLF line ends.
    Ends {
        file: u8,
        crlf: bool,
    },
}

fn arb_op() -> impl Strategy<Value = Op> {
    prop_oneof![
        8 => (0u8..3, 0usize..8, 0u8..5, any::<bool>())
            .prop_map(|(file, line, text, insert)| Op::Line { file, line, text, insert }),
        1 => (0u8..3).prop_map(|file| Op::Delete { file }),
        1 => (0u8..3).prop_map(|file| Op::Rename { file }),
        1 => (0u8..3, 0u8..5).prop_map(|(file, text)| Op::Add { file, text }),
        2 => (0u8..5).prop_map(|which| Op::Attrs { which }),
        1 => (0u8..3, any::<bool>()).prop_map(|(file, crlf)| Op::Ends { file, crlf }),
    ]
}

fn name(file: u8) -> String {
    format!("f{file}.txt")
}

/// `which` past `ATTRS`: rules in a directory the files are moved to.
fn set_attrs(files: &mut Files, which: u8) {
    if which as usize >= ATTRS.len() {
        let rules = "*.txt -merge\n/f1.txt merge=union\n";
        files.insert("o/.gitattributes".into(), rules.into());
        files.insert("t/.gitattributes".into(), rules.into());
        return;
    }
    match ATTRS[which as usize] {
        Some(text) => files.insert(".gitattributes".into(), text.into()),
        None => files.remove(".gitattributes"),
    };
}

fn apply(files: &mut Files, ops: &[Op], side: &str) {
    for op in ops {
        match op {
            Op::Line {
                file,
                line,
                text,
                insert,
            } => {
                let Some(body) = files.get(&name(*file)) else {
                    continue;
                };
                let mut lines: Vec<&str> = body.split_inclusive('\n').collect();
                let at = line % (lines.len() + 1);
                let t = SHORT[*text as usize];
                if *insert || at == lines.len() {
                    lines.insert(at, t);
                } else {
                    lines[at] = t;
                }
                files.insert(name(*file), lines.concat());
            }
            Op::Delete { file } => {
                files.remove(&name(*file));
            }
            Op::Rename { file } => {
                if let Some(body) = files.remove(&name(*file)) {
                    files.insert(format!("{side}/f{file}.txt"), body);
                }
            }
            Op::Add { file, text } => {
                files.insert(format!("new{file}.txt"), SHORT[*text as usize].repeat(3));
            }
            Op::Attrs { which } => set_attrs(files, *which),
            Op::Ends { file, crlf } => {
                let Some(body) = files.get(&name(*file)) else {
                    continue;
                };
                let body = if *crlf {
                    body.replace('\n', "\r\n")
                } else {
                    body.trim_end_matches('\n').to_string()
                };
                files.insert(name(*file), body);
            }
        }
    }
}

/// Write `files` as a tree of `repo`, through an index of its own.
fn tree(repo: &Repo, files: &Files) -> String {
    let scratch = repo.root.join("scratch");
    let _ = std::fs::remove_dir_all(&scratch);
    std::fs::create_dir_all(&scratch).unwrap();
    for (p, body) in files {
        let path = scratch.join(p);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }
    let index = repo.root.join("scratch-index");
    let _ = std::fs::remove_file(&index);
    let run = |args: &[&str]| {
        let out = Command::new("git")
            .env("GIT_DIR", repo.dir().join(".git"))
            .env("GIT_WORK_TREE", &scratch)
            .env("GIT_INDEX_FILE", &index)
            .env("HOME", &repo.root)
            .env("GIT_CONFIG_GLOBAL", repo.root.join("gitconfig"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .current_dir(&scratch)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    // Keep the bytes as written: no line-end conversion on the way in.
    run(&["-c", "core.autocrlf=false", "add", "-A", "."]);
    run(&["write-tree"])
}

/// One plain `git merge-tree`: the merged tree and the conflicted paths.
fn oracle(dir: &Path, root: &Path, ask: &aigit_core::MergeAsk) -> (String, Vec<String>) {
    let program = std::env::var("AIGIT_TEST_ORACLE_GIT").unwrap_or_else(|_| "git".into());
    let out = Command::new(program)
        .current_dir(dir)
        .env("HOME", root)
        .env("GIT_CONFIG_GLOBAL", root.join("gitconfig"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args([
            "--attr-source",
            &ask.attrs,
            "merge-tree",
            "--write-tree",
            "--name-only",
        ])
        .arg(format!("--merge-base={}", ask.base))
        .args([&ask.ours, &ask.theirs])
        .output()
        .unwrap();
    let code = out.status.code();
    assert!(
        matches!(code, Some(0 | 1)),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8_lossy(&out.stdout);
    let mut lines = text.lines();
    let tree = lines.next().unwrap_or_default().to_string();
    let mut paths: Vec<String> = lines
        .take_while(|l| !l.is_empty())
        .map(str::to_string)
        .collect();
    paths.sort();
    paths.dedup();
    if code == Some(1) && paths.is_empty() {
        paths.push("?".into());
    }
    (tree, paths)
}

#[derive(Clone, Debug)]
struct Case {
    base_attrs: u8,
    ours: Vec<Op>,
    theirs: Vec<Op>,
    /// Which tree's `.gitattributes` count: theirs, ours or the base.
    attrs: u8,
}

fn arb_case() -> impl Strategy<Value = Case> {
    let ops = || proptest::collection::vec(arb_op(), 0..5);
    (0u8..4, ops(), ops(), 0u8..3).prop_map(|(base_attrs, ours, theirs, attrs)| Case {
        base_attrs,
        ours,
        theirs,
        attrs,
    })
}

fn check(cases: &[Case]) {
    let repo = Repo::new("prop-merge-batch");
    let mut asks = vec![];
    for case in cases {
        let mut base: Files = (0..3u8)
            .map(|f| {
                (
                    name(f),
                    "a\nd\nx\nd\nc\nd\nx\nb\n".replace('c', &f.to_string()),
                )
            })
            .collect();
        set_attrs(&mut base, case.base_attrs);
        let (mut ours, mut theirs) = (base.clone(), base.clone());
        apply(&mut ours, &case.ours, "o");
        apply(&mut theirs, &case.theirs, "t");
        let (b, o, t) = (tree(&repo, &base), tree(&repo, &ours), tree(&repo, &theirs));
        let mut ask = aigit_core::MergeAsk::new(&b, &o, &t);
        ask.attrs = [&t, &o, &b][case.attrs as usize].clone();
        asks.push(ask);
    }
    let git = aigit_core::Git::new(repo.dir().join(".git"));
    let got = git.merge_many(&asks);
    assert_eq!(got.len(), asks.len());
    for (i, (ask, got)) in asks.iter().zip(got).enumerate() {
        let got = got.unwrap_or_else(|e| panic!("merge {i} failed: {}", e.message));
        let mut paths = got.conflicts.clone();
        paths.sort();
        paths.dedup();
        let (tree, want) = oracle(&repo.dir(), &repo.root, ask);
        // A conflict git names no path for is reported on some path.
        if want == ["?"] {
            assert!(!paths.is_empty(), "merge {i}: {ask:?}");
        } else {
            assert_eq!(paths, want, "merge {i}: {ask:?}");
        }
        // With conflicts the tree's markers name the sides; before 2.45 they
        // are throwaway commits, so only clean trees are compared.
        if want.is_empty() {
            assert_eq!(got.tree, tree, "merge {i}: {ask:?}");
        }
    }
}

proptest! {
    #![proptest_config(common::proptest_config(8, 200))]

    // 随机三方合并成批交给 Git::merge_many（按 .gitattributes 分组的批量，或 2.45 以前的临时提交退路），
    // 与逐个 git merge-tree 比：合并出的树和冲突路径都一样。
    #[test]
    fn batched_merges_match_one_git_merge_tree_each(
        cases in proptest::collection::vec(arb_case(), 1..40),
    ) {
        check(&cases);
    }
}
