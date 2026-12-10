//! Parity between `gix` in-process reachable trunk history traversal and
//! spawning `git` (`first_parent_lca`, `range_commits`, `step_batches`, `main_diff`).
mod common;

use common::{How, Repo, library_is_off};
use std::fs;

/// Build a varied DAG containing linear chains, merges, side-branch merges,
/// crossing merges (two best common ancestors), and an orphan root.
fn build_dag(repo: &Repo) -> Vec<String> {
    let put = |path: &str, text: &str| {
        let file = repo.dir().join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, text).unwrap();
    };
    let commit = |msg: &str| {
        repo.git(&["add", "-A"]);
        repo.git(&["commit", "-q", "--allow-empty", "-m", msg]);
        repo.git(&["rev-parse", "HEAD"])
    };

    put("base.txt", "0\n");
    let c0 = commit("c0");

    // Branch A (first-parent line)
    put("a.txt", "a1\n");
    let a1 = commit("a1\n\nAigit-Change: aaaa\nAigit-Version: 1111");
    put("a.txt", "a2\n");
    let a2 = commit("a2");

    // Branch B off c0
    repo.git(&["checkout", "-q", "-b", "branch-b", &c0]);
    put("b.txt", "b1\n");
    let b1 = commit("b1\n\nAigit-Change: bbbb\nAigit-Version: 2222");
    put("b.txt", "b2\n");
    let b2 = commit("b2");

    // Merge B into A (first parent A, second parent B)
    repo.git(&["checkout", "-q", "main"]);
    repo.git(&["merge", "-q", "--no-ff", "-m", "merge b into a", &b2]);
    let m1 = repo.git(&["rev-parse", "HEAD"]);

    // Side-branch merge where old A is second parent (first parent B, second parent A)
    repo.git(&["checkout", "-q", "branch-b"]);
    repo.git(&["merge", "-q", "--no-ff", "-m", "merge a into b", &a2]);
    let m2 = repo.git(&["rev-parse", "HEAD"]);

    // Further work on both sides then criss-cross merge
    put("b.txt", "b3\n");
    let b3 = commit("b3");
    repo.git(&["checkout", "-q", "main"]);
    put("a.txt", "a3\n");
    let a3 = commit("a3");
    repo.git(&["merge", "-q", "--no-ff", "-m", "merge b3 into main", &b3]);
    let m3 = repo.git(&["rev-parse", "HEAD"]);

    // Orphan root
    repo.git(&["checkout", "-q", "--orphan", "orphan"]);
    repo.git(&["rm", "-rf", "-q", "."]);
    put("orphan.txt", "alone\n");
    let orphan = commit("orphan root");
    repo.git(&["checkout", "-q", "main"]);

    vec![c0, a1, a2, b1, b2, m1, m2, b3, a3, m3, orphan]
}

#[test]
fn history_queries_match_between_library_and_program() {
    if library_is_off() {
        return;
    }
    let repo = Repo::new("shared-history-parity");
    let commits = build_dag(&repo);
    let (lib, prog) = (repo.open(How::Library), repo.open(How::Program));

    for a in &commits {
        assert_eq!(
            lib.range_commits(None, a).unwrap(),
            prog.range_commits(None, a).unwrap(),
            "range_commits(None, {a})"
        );
        assert_eq!(
            lib.step_batches(None, a).unwrap(),
            prog.step_batches(None, a).unwrap(),
            "step_batches(None, {a})"
        );
        for b in &commits {
            assert_eq!(
                lib.first_parent_lca(a, b).unwrap(),
                prog.first_parent_lca(a, b).unwrap(),
                "first_parent_lca({a}, {b})"
            );
            assert_eq!(
                lib.range_commits(Some(a), b).unwrap(),
                prog.range_commits(Some(a), b).unwrap(),
                "range_commits({a}, {b})"
            );
            assert_eq!(
                lib.main_diff(a, b).unwrap(),
                prog.main_diff(a, b).unwrap(),
                "main_diff({a}, {b})"
            );
        }
    }

    assert_eq!(
        lib.started(),
        0,
        "in-process gix must answer all valid history queries without spawning git"
    );

    // Nonexistent `from` triggers rewrite full replay identically on both paths.
    let missing = "0".repeat(40);
    let tip = &commits[commits.len() - 2];
    assert_eq!(
        lib.main_diff(&missing, tip).unwrap(),
        prog.main_diff(&missing, tip).unwrap(),
        "main_diff(missing, tip)"
    );
}
