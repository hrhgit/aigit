//! In-process text line-span screening (`conflict::disjoint_text_edits`) vs real
//! `git merge-tree` across all four git diff algorithms (`myers`, `minimal`,
//! `patience`, `histogram`), guarding #11 and #27 against any false positive.

mod common;

use aigit_core::conflict::disjoint_text_edits;
use common::Repo;
use proptest::prelude::*;
use std::process::{Command, Stdio};

fn write_blob(repo: &Repo, bytes: &[u8]) -> String {
    let mut child = Command::new("git")
        .args(["hash-object", "-w", "--stdin"])
        .current_dir(repo.dir())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    use std::io::Write;
    child.stdin.take().unwrap().write_all(bytes).unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "hash-object failed");
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

fn write_tree(repo: &Repo, blob: &str) -> String {
    let entry = format!("100644 blob {blob}\tf.txt\n");
    let mut child = Command::new("git")
        .args(["mktree"])
        .current_dir(repo.dir())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    use std::io::Write;
    child
        .stdin
        .take()
        .unwrap()
        .write_all(entry.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "mktree failed");
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

fn merge_tree_clean(
    repo: &Repo,
    alg: &str,
    base: &str,
    ours: &str,
    theirs: &str,
) -> (bool, String) {
    let out = Command::new("git")
        .args([
            "-c",
            &format!("diff.algorithm={alg}"),
            "merge-tree",
            "--write-tree",
            "--no-messages",
            &format!("--merge-base={base}"),
            ours,
            theirs,
        ])
        .current_dir(repo.dir())
        .output()
        .unwrap();
    let code = out.status.code().unwrap_or(2);
    assert!(code == 0 || code == 1, "git merge-tree failed: {out:?}");
    let tree = String::from_utf8_lossy(&out.stdout)
        .lines()
        .next()
        .unwrap_or("")
        .trim()
        .to_string();
    (code == 0, tree)
}

fn arb_lines() -> impl Strategy<Value = Vec<u8>> {
    // Small alphabet intentionally stresses repeated boundary lines and missing trailing newlines.
    (
        prop::collection::vec(prop::sample::select(vec!["a", "b", "c", "x"]), 0..=14),
        any::<bool>(),
    )
        .prop_map(|(lines, trailing_nl)| {
            let mut out = lines.join("\n").into_bytes();
            if trailing_nl && !out.is_empty() {
                out.push(b'\n');
            }
            out
        })
}

fn arb_edit(base_lines: Vec<String>) -> impl Strategy<Value = Vec<u8>> {
    let len = base_lines.len();
    (
        0..=len,
        0..=len,
        prop::collection::vec(prop::sample::select(vec!["a", "b", "M", "N", "x"]), 0..=3),
        any::<bool>(),
    )
        .prop_map(move |(i, j, repl, trailing_nl)| {
            let (lo, hi) = if i <= j { (i, j) } else { (j, i) };
            let mut lines = Vec::with_capacity(len + repl.len());
            lines.extend_from_slice(&base_lines[..lo]);
            lines.extend(repl.into_iter().map(str::to_string));
            lines.extend_from_slice(&base_lines[hi..]);
            let mut out = lines.join("\n").into_bytes();
            if trailing_nl && !out.is_empty() {
                out.push(b'\n');
            }
            out
        })
}

fn arb_triple() -> impl Strategy<Value = (Vec<u8>, Vec<u8>, Vec<u8>)> {
    arb_lines().prop_flat_map(|base| {
        let lines: Vec<String> = if base.is_empty() {
            vec![]
        } else {
            String::from_utf8_lossy(&base)
                .trim_end_matches('\n')
                .split('\n')
                .map(str::to_string)
                .collect()
        };
        (Just(base), arb_edit(lines.clone()), arb_edit(lines))
    })
}

#[test]
fn disjoint_text_edits_never_contradicts_git_merge_tree_across_algorithms() {
    let repo = Repo::new("prop-text-screen");
    let _ = repo.commit("init");
    let cfg = common::proptest_config(48, 256);
    let mut runner = proptest::test_runner::TestRunner::new(cfg);
    let positives = std::cell::Cell::new(0usize);
    runner
        .run(&arb_triple(), |(base, ours, theirs)| {
            if !disjoint_text_edits(&base, &ours, &theirs) {
                return Ok(());
            }
            positives.set(positives.get() + 1);
            let bt = write_tree(&repo, &write_blob(&repo, &base));
            let ot = write_tree(&repo, &write_blob(&repo, &ours));
            let tt = write_tree(&repo, &write_blob(&repo, &theirs));
            for alg in ["myers", "minimal", "patience", "histogram"] {
                let (clean, merged_tree) = merge_tree_clean(&repo, alg, &bt, &ot, &tt);
                prop_assert!(
                    clean,
                    "disjoint_text_edits returned true but git merge-tree ({}) conflicted!\nbase={:?}\nours={:?}\ntheirs={:?}",
                    alg,
                    String::from_utf8_lossy(&base),
                    String::from_utf8_lossy(&ours),
                    String::from_utf8_lossy(&theirs),
                );
                if ours != base {
                    prop_assert_ne!(
                        &merged_tree,
                        &tt,
                        "disjoint_text_edits returned true with ours!=base but merge ({}) was a no-op!\nbase={:?}\nours={:?}\ntheirs={:?}",
                        alg,
                        String::from_utf8_lossy(&base),
                        String::from_utf8_lossy(&ours),
                        String::from_utf8_lossy(&theirs),
                    );
                }
            }
            Ok(())
        })
        .unwrap();
    assert!(
        positives.get() > 0,
        "expected at least one disjoint positive case"
    );
}
