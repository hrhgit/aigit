//! Random differential test of conflict checks (kfixcf2): random changes on
//! two bases, the kernel's conflicts compared with a full pairwise oracle
//! that asks `git merge-tree` for every merge, in both orders. Covers the
//! structural shortcuts (paths that do not meet, projection onto the base)
//! and the batched merges. Few cases by default, many with
//! `AIGIT_TEST_LONG=1` (docs/core/merge-check.md).
mod common;
mod merging;

use common::{Lab, proptest_config};
use merging::{git_bytes, make_commit, publish_raw};
use proptest::prelude::*;
use std::collections::{BTreeMap, BTreeSet};

/// Files of the first main: a few directories, contents with repeated
/// lines (where git's diff slides) and enough distinct ones for renames.
fn seed_files() -> Vec<(String, String)> {
    let mut files = vec![];
    for (dir, n) in [("", 2), ("d1/", 3), ("d2/", 2), ("d1/sub/", 2)] {
        for i in 0..n {
            let name = format!("{dir}f{i}.txt");
            let body: String = (0..12)
                .map(|l| {
                    if l % 4 == 3 {
                        "x\n".to_string()
                    } else {
                        format!("{name} {l}\n")
                    }
                })
                .collect();
            files.push((name, body));
        }
    }
    // A hot file over a small alphabet: where diffs slide and the review's
    // counterexamples (S1, S2) live.
    files.push(("hot.txt".into(), "a\nd\nx\nd\nc\nd\nx\nb\n".into()));
    files
}

#[derive(Clone, Debug)]
enum Op {
    /// Replace line `line` of file `file` with one of a few texts.
    Edit {
        file: usize,
        line: usize,
        text: u8,
    },
    /// Insert a line after `line` (pure additions slide over repeats).
    Insert {
        file: usize,
        line: usize,
        text: u8,
    },
    Delete {
        file: usize,
    },
    /// Move a file to another directory, or rename it.
    Move {
        file: usize,
        to: u8,
    },
    /// Add a file in a directory, maybe a copy of another file.
    Add {
        dir: u8,
        copy: Option<usize>,
    },
    /// Move a whole directory's files elsewhere.
    MoveDir {
        dir: u8,
        to: u8,
    },
    /// Replace (or insert before) a line of `hot.txt` with a short line.
    Hot {
        line: usize,
        text: u8,
        insert: bool,
    },
}

fn arb_op() -> impl Strategy<Value = Op> {
    prop_oneof![
        4 => (0usize..9, 0usize..12, 0u8..3).prop_map(|(file, line, text)| Op::Edit { file, line, text }),
        2 => (0usize..9, 0usize..12, 0u8..3).prop_map(|(file, line, text)| Op::Insert { file, line, text }),
        1 => (0usize..9).prop_map(|file| Op::Delete { file }),
        1 => (0usize..9, 0u8..4).prop_map(|(file, to)| Op::Move { file, to }),
        1 => (0u8..4, proptest::option::of(0usize..9)).prop_map(|(dir, copy)| Op::Add { dir, copy }),
        1 => (0u8..4, 0u8..4).prop_map(|(dir, to)| Op::MoveDir { dir, to }),
        6 => (0usize..10, 0u8..5, any::<bool>()).prop_map(|(line, text, insert)| Op::Hot { line, text, insert }),
    ]
}

const DIRS: [&str; 4] = ["", "d1/", "d2/", "d3/"];
const TEXTS: [&str; 3] = ["x\n", "y\n", "edited\n"];
const SHORT: [&str; 5] = ["a\n", "d\n", "x\n", "X\n", "Y\n"];

/// Apply `ops` to `files` (path -> content). `tag` keeps added names apart.
fn apply(files: &mut BTreeMap<String, String>, ops: &[Op], tag: &str) {
    for (k, op) in ops.iter().enumerate() {
        let names: Vec<String> = files.keys().cloned().collect();
        if names.is_empty() {
            return;
        }
        let pick = |i: usize| names[i % names.len()].clone();
        match op {
            Op::Edit { file, line, text } | Op::Insert { file, line, text } => {
                let name = pick(*file);
                let mut lines: Vec<String> =
                    files[&name].lines().map(|l| format!("{l}\n")).collect();
                let at = line % (lines.len().max(1));
                let t = TEXTS[*text as usize].to_string();
                if matches!(op, Op::Edit { .. }) && !lines.is_empty() {
                    lines[at] = t;
                } else {
                    lines.insert(at.min(lines.len()), t);
                }
                files.insert(name, lines.concat());
            }
            Op::Hot { line, text, insert } => {
                let Some(body) = files.get("hot.txt") else {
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
                files.insert("hot.txt".into(), lines.concat());
            }
            Op::Delete { file } => {
                files.remove(&pick(*file));
            }
            Op::Move { file, to } => {
                let name = pick(*file);
                let body = files.remove(&name).unwrap();
                let base = name.rsplit('/').next().unwrap();
                files.insert(format!("{}{tag}{k}-{base}", DIRS[*to as usize]), body);
            }
            Op::Add { dir, copy } => {
                let body =
                    copy.map_or_else(|| format!("new {tag}{k}\n"), |c| files[&pick(c)].clone());
                files.insert(format!("{}{tag}{k}.txt", DIRS[*dir as usize]), body);
            }
            Op::MoveDir { dir, to } => {
                let (from, to) = (DIRS[*dir as usize], DIRS[*to as usize]);
                if from.is_empty() || from == to {
                    continue;
                }
                for name in names.iter().filter(|n| n.starts_with(from)) {
                    let body = files.remove(name).unwrap();
                    files.insert(format!("{to}{}", &name[from.len()..]), body);
                }
            }
        }
    }
}

/// A commit on `base` (whose files are `before`) with the files `after`.
fn commit_files(
    lab: &Lab,
    base: &str,
    change: &str,
    before: &BTreeMap<String, String>,
    after: &BTreeMap<String, String>,
) -> String {
    let mut updates: Vec<(&str, Option<&str>)> = vec![];
    for (p, b) in after {
        if before.get(p) != Some(b) {
            updates.push((p, Some(b)));
        }
    }
    for p in before.keys() {
        if !after.contains_key(p) {
            updates.push((p, None));
        }
    }
    make_commit(lab, &lab.repo(), base, change, &updates)
}

/// `git merge-tree` on trees: the merged tree, and whether it conflicts.
fn merge(lab: &Lab, base: &str, ours: &str, theirs: &str) -> (String, bool) {
    let mb = format!("--merge-base={base}");
    let args = [
        "merge-tree",
        "--write-tree",
        "--name-only",
        &mb,
        ours,
        theirs,
    ];
    let (code, out) = git_bytes(lab, &lab.repo(), &args, &[], b"");
    assert!(code == 0 || code == 1, "git merge-tree failed: {out}");
    (
        out.lines().next().unwrap_or_default().to_string(),
        code == 1,
    )
}

fn tree(lab: &Lab, commit: &str) -> String {
    lab.git(&lab.repo(), &["rev-parse", &format!("{commit}^{{tree}}")])
}

fn check(main_ops: &[Op], changes: &[(bool, Vec<Op>)]) {
    let mut lab = Lab::new("prop-conflict-oracle");
    lab.env.push(("AIGIT_NO_RUNNER".into(), "1".into()));
    lab.no_follow();
    let repo = lab.repo();
    let first: BTreeMap<String, String> = seed_files().into_iter().collect();
    for (p, b) in &first {
        lab.write(&repo, p, b);
    }
    lab.git(&repo, &["add", "-A"]);
    lab.git(&repo, &["commit", "-q", "-m", "m0"]);
    let m0 = lab.git(&repo, &["rev-parse", "HEAD"]);
    lab.git(&repo, &["update-ref", "refs/aigit/main", &m0]);
    lab.quiet(&repo, &["ls"]);
    let mut second = first.clone();
    apply(&mut second, main_ops, "m");
    let m1 = commit_files(
        &lab,
        &m0,
        "0000000000000000000000000000000f",
        &first,
        &second,
    );
    lab.git(&repo, &["update-ref", "refs/aigit/main", &m1]);
    lab.quiet(&repo, &["ls"]);

    let main_tree = tree(&lab, &m1);
    let mut onto: BTreeMap<String, (String, String, Option<String>)> = BTreeMap::new();
    for (i, (on_main, ops)) in changes.iter().enumerate() {
        let (base, files) = if *on_main {
            (&m1, &second)
        } else {
            (&m0, &first)
        };
        let mut mine = files.clone();
        apply(&mut mine, ops, &format!("c{i}"));
        let id = format!("{:032x}", i + 1);
        let v = commit_files(&lab, base, &id, files, &mine);
        publish_raw(&lab, &id, &v);
        let (bt, vt) = (tree(&lab, base), tree(&lab, &v));
        let (merged, dirty) = merge(&lab, &bt, &vt, &main_tree);
        onto.insert(id, (bt, vt, (!dirty).then_some(merged)));
    }

    // The oracle: every merge asked of git.
    let mut want: BTreeSet<(String, String)> = BTreeSet::new();
    for (id, (_, _, o)) in &onto {
        if o.is_none() {
            want.insert((id.clone(), String::new()));
        }
    }
    let ids: Vec<&String> = onto.keys().collect();
    for (i, a) in ids.iter().enumerate() {
        for b in &ids[i + 1..] {
            let (ab, at, ao) = &onto[*a];
            let (bb, bt, bo) = &onto[*b];
            let (Some(ao), Some(bo)) = (ao, bo) else {
                continue;
            };
            if merge(&lab, bb, bt, ao).1 || merge(&lab, ab, at, bo).1 {
                want.insert(((*a).clone(), (*b).clone()));
            }
        }
    }

    let read = || -> BTreeSet<(String, String)> {
        let db = rusqlite::Connection::open(lab.data().join("state.db")).unwrap();
        let mut stmt = db.prepare("SELECT a, b FROM conflicts").unwrap();
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    };
    assert_eq!(read(), want, "after each publish (scoped refreshes)");
    // And worked out all at once.
    let db = rusqlite::Connection::open(lab.data().join("state.db")).unwrap();
    db.execute("DELETE FROM merges", []).unwrap();
    db.execute("INSERT INTO stale(change_id) VALUES('')", [])
        .unwrap();
    drop(db);
    lab.quiet(&repo, &["ls"]);
    assert_eq!(read(), want, "after a full refresh");
}

/// Ops for a change: half of them edit only `hot.txt`, the shape the
/// removed text screen used to judge in process.
fn arb_ops() -> impl Strategy<Value = Vec<Op>> {
    let hot = (0usize..10, 0u8..5, any::<bool>()).prop_map(|(line, text, insert)| Op::Hot {
        line,
        text,
        insert,
    });
    prop_oneof![
        proptest::collection::vec(arb_op(), 1..5),
        proptest::collection::vec(hot, 1..4),
    ]
}

proptest! {
    #![proptest_config(proptest_config(6, 120))]

    // 随机两基线改动：内核冲突（与主干、两两双向）与逐个 git merge-tree 的全量对照一致。
    #[test]
    fn conflicts_match_pairwise_git_merge_tree(
        main_ops in arb_ops(),
        changes in proptest::collection::vec((any::<bool>(), arb_ops()), 2..6),
    ) {
        check(&main_ops, &changes);
    }
}
