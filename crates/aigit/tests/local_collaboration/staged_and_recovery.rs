//! Same-path staged-only protection while held (still publishes, then sync
//! carries disjoint lines and refuses same-line overlap) and mid-sync power-cut
//! recovery with plain Git commits + unsettled isolation across three workdirs.
use super::{
    NR, assert_trunk_and_main_branch_level, diff_names, gitdir, head, hold, land_and_settle,
    line_of, show_line, stage_half, staged, staged_line,
};
use crate::common::{LINES, Lab, parents};
use serde_json::json;
use std::path::Path;

fn assert_same_path_staged_blocked(
    lab: &Lab,
    a: &Path,
    expected_head: &str,
    staged_line_no: usize,
    staged_text: &str,
    wt_line_text: &str,
    res: &serde_json::Value,
) {
    assert_eq!(head(lab, a), expected_head, "{res}");
    assert_eq!(lab.branch(a), "refs/heads/aigit/a");
    assert_eq!(res["behind"], true, "{res}");
    assert_eq!(res["catch_up_blocked"], json!(["f.txt"]), "{res}");
    assert_eq!(res["catch_up_blocked_uncommitted"], true, "{res}");
    assert_eq!(res["catch_up_blocked_conflict"], false, "{res}");
    assert_eq!(
        staged_line(lab, a, "f.txt", staged_line_no).as_deref(),
        Some(staged_text)
    );
    assert_eq!(lab.line(a, "f.txt", staged_line_no), wt_line_text);
}

#[test]
fn a_same_path_staged_block_preserves_index_and_still_publishes_then_sync_distinguishes_overlap() {
    let lab = Lab::new("staged-block-and-sync");
    let (a, b, c) = (lab.connect("a"), lab.connect("b"), lab.connect("c"));
    let m0 = lab.main();

    // Part 1: A stages line 5 on f.txt (worktree restored to HEAD) and edits g.txt while held.
    hold(&lab, &a, &["test-bg"]);
    stage_half(&lab, &a, "f.txt", 5, "a-staged-l5", None);
    lab.write(&a, "g.txt", "a-worktree-g\n");
    assert_eq!(lab.read(&a, "f.txt"), LINES);

    // B lands f.txt line 2 (same path, disjoint line); unheld C follows automatically.
    lab.set_line(&b, "f.txt", 2, "b-fix-l2");
    land_and_settle(&lab, &b);
    let m1 = lab.main();
    assert_eq!(head(&lab, &c), m1);
    assert_eq!(lab.line(&c, "f.txt", 2), "b-fix-l2");

    // A releases its last hold: auto catch-up stops for staged-only f.txt,
    // yet A still publishes its worktree version without leaking `:f.txt`.
    let pub_a = lab.quiet(&a, &["publish", "--release-hold", "test-bg", "--catch-up"]);
    let va = pub_a["published"]
        .as_str()
        .expect("staged block must not swallow publish")
        .to_string();
    let ch_a = pub_a["status"]["change"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_same_path_staged_blocked(&lab, &a, &m0, 5, "a-staged-l5", "5", &pub_a);
    assert_eq!(lab.read(&a, "g.txt"), "a-worktree-g\n");
    assert_eq!(
        lab.git(&a, &["show", &format!("{va}:g.txt")]),
        "a-worktree-g"
    );
    assert_eq!(show_line(&lab, &a, &va, "f.txt", 5).as_deref(), Some("5"));

    // A's published version is visible and lands cleanly on M1 -> M2.
    let shown = lab.quiet(&lab.repo(), &["show", &ch_a]);
    assert_eq!(shown["version"]["commit"], va, "{shown}");
    let enq = lab.request(json!({"op": "enqueue", "change": ch_a, "version": va}));
    assert_eq!(enq.code, 0, "{}", enq.out);
    lab.settle();
    let m2 = lab.main();
    assert_trunk_and_main_branch_level(&lab, &m2);
    assert_eq!(lab.main_line("f.txt", 2), "b-fix-l2");
    assert_eq!(lab.on_main("g.txt"), "a-worktree-g");
    assert_eq!(head(&lab, &c), m2);

    // A now has a missed own landing M2 while `:f.txt` still blocks auto-follow:
    // `publish --catch-up` must refuse (`blocked`) instead of republishing backwards.
    let st_missed = lab.quiet(&a, &["status", "--no-plugins"]);
    assert_eq!(st_missed["missed_landing"], m2, "{st_missed}");
    let refused = lab.run(&a, &["publish", "--catch-up"], &[NR], None);
    assert_eq!(
        (refused.code, refused.json["error"].as_str()),
        (1, Some("blocked")),
        "{}",
        refused.out
    );
    assert_eq!(head(&lab, &a), m0);
    assert_eq!(
        staged_line(&lab, &a, "f.txt", 5).as_deref(),
        Some("a-staged-l5")
    );

    // Explicit `aigit sync` carries disjoint staged line 5 onto M2 and closes A's change.
    let synced = lab.quiet(&a, &["sync"]);
    assert_eq!(head(&lab, &a), m2, "{synced}");
    assert_eq!(synced["behind"], false, "{synced}");
    assert!(synced["missed_landing"].is_null(), "{synced}");
    assert_eq!(synced["closed"], "landed", "{synced}");
    assert_eq!(lab.line(&a, "f.txt", 2), "b-fix-l2");
    assert_eq!(lab.line(&a, "f.txt", 5), "5");
    let carried = staged(&lab, &a, "f.txt");
    assert_eq!(line_of(&carried, 2), Some("b-fix-l2"));
    assert_eq!(line_of(&carried, 5), Some("a-staged-l5"));
    assert_eq!(lab.read(&a, "g.txt"), "a-worktree-g\n");

    // Part 2 (counterexample): same-line staged-only overlap on line 8.
    verify_same_line_staged_overlap_refuses_sync(&lab, &a, &b, &m2);
}

fn verify_same_line_staged_overlap_refuses_sync(lab: &Lab, a: &Path, b: &Path, m2: &str) {
    lab.git(a, &["reset", "-q", "--", "f.txt"]);
    hold(lab, a, &["turn"]);
    stage_half(lab, a, "f.txt", 8, "a-staged-l8", None);
    lab.write(a, "h.txt", "a-h\n");
    lab.set_line(b, "f.txt", 8, "b-overlap-l8");
    land_and_settle(lab, b);

    let pub_overlap = lab.quiet(a, &["publish", "--release-hold", "turn", "--catch-up"]);
    let va2 = pub_overlap["published"]
        .as_str()
        .expect("same-line staged block must still publish h.txt")
        .to_string();
    assert_same_path_staged_blocked(lab, a, m2, 8, "a-staged-l8", "8", &pub_overlap);
    assert_eq!(lab.git(a, &["show", &format!("{va2}:h.txt")]), "a-h");
    assert_eq!(show_line(lab, a, &va2, "f.txt", 8).as_deref(), Some("8"));

    // Explicit `sync` refuses same-line staged overlap without touching HEAD, index, or files.
    let sync_blk = lab.run(a, &["sync"], &[NR], None);
    assert_eq!(
        (sync_blk.code, sync_blk.json["error"].as_str()),
        (1, Some("blocked")),
        "{}",
        sync_blk.out
    );
    assert_eq!(head(lab, a), m2);
    assert_eq!(
        staged_line(lab, a, "f.txt", 8).as_deref(),
        Some("a-staged-l8")
    );
    assert_eq!(lab.line(a, "f.txt", 8), "8");
    assert_eq!(lab.read(a, "h.txt"), "a-h\n");
}

fn verify_merge_head_recovery_with_plain_commit(lab: &Lab, a: &Path, b: &Path, c: &Path) -> String {
    hold(lab, a, &["h1"]);
    lab.set_line(b, "f.txt", 2, "fix-b");
    land_and_settle(lab, b);
    let m1 = lab.main();
    lab.quiet(a, &["hold", "--release", "h1"]);

    // Power cut right after A's sync moved HEAD to M1.
    let crash = lab.run(a, &["sync"], &[NR, ("AIGIT_FAILPOINT", "merge_head")], None);
    assert_eq!(crash.code, 86, "{} {}", crash.out, crash.err);
    let journal = gitdir(lab, a).join("aigit-apply.json");
    assert!(journal.is_file());
    assert_eq!(head(lab, a), m1);

    // Before recovery, A makes a plain Git commit on another file and takes a hold
    // so C's landing does not auto-recover A via background spread first.
    lab.write(a, "a_only.txt", "from-a\n");
    lab.git(a, &["add", "a_only.txt"]);
    lab.git(a, &["commit", "-qm", "a plain commit"]);
    let ha = head(lab, a);
    hold(lab, a, &["turn"]);

    // Read-only status diagnoses `done` without touching the journal or disk.
    let st = lab.quiet(a, &["status", "--no-plugins"]);
    assert_eq!(st["unfinished_write"], true, "{st}");
    assert_eq!(st["unfinished_write_detail"]["verdict"], "done", "{st}");
    assert!(journal.is_file());
    assert_eq!(head(lab, a), ha);

    // While A holds an unfinished journal, C keeps landing unaffected.
    lab.write(c, "c.txt", "from-c\n");
    land_and_settle(lab, c);
    let m2 = lab.main();
    assert!(journal.is_file());

    // `publish --release-hold turn --catch-up` recovers idempotently, publishes ONLY
    // A's commit, and catches up to M2.
    let recovered = lab.quiet(a, &["publish", "--release-hold", "turn", "--catch-up"]);
    let va = recovered["published"]
        .as_str()
        .expect("A's plain commit published")
        .to_string();
    assert!(!journal.exists(), "done journal must be cleared");
    assert_eq!(diff_names(lab, a, &m1, &va), vec!["a_only.txt"]);
    assert_eq!(recovered["base"], m2, "{recovered}");
    assert_eq!(recovered["behind"], false, "{recovered}");
    assert_eq!(parents(lab, &head(lab, a)), vec![ha, m2.clone()]);
    assert_eq!(lab.line(a, "f.txt", 2), "fix-b");
    assert_eq!(staged_line(lab, a, "f.txt", 2).as_deref(), Some("fix-b"));
    assert_eq!(lab.read(a, "c.txt"), "from-c\n");
    assert_eq!(lab.read(a, "a_only.txt"), "from-a\n");

    land_and_settle(lab, a);
    let m3 = lab.main();
    assert_trunk_and_main_branch_level(lab, &m3);
    assert_eq!(lab.main_line("f.txt", 2), "fix-b");
    assert_eq!(lab.on_main("c.txt"), "from-c");
    assert_eq!(lab.on_main("a_only.txt"), "from-a");
    m3
}

#[test]
fn mid_sync_power_cut_with_plain_git_commit_and_unsettled_isolation_in_three_dirs() {
    let lab = Lab::new("power-cut-3dir");
    let (a, b, c) = (lab.connect("a"), lab.connect("b"), lab.connect("c"));

    // Part 1: `merge_head` crash + plain Git commit recovers cleanly and publishes only A's change.
    let m3 = verify_merge_head_recovery_with_plain_commit(&lab, &a, &b, &c);

    // Part 2: a soft reset after the move halts A (`unsettled`) while B and C keep moving.
    let head_at_m3 = head(&lab, &a);
    assert_eq!(lab.git(&a, &["merge-base", &head_at_m3, &m3]), m3);
    hold(&lab, &a, &["h2"]);
    lab.set_line(&b, "f.txt", 6, "fix-b2");
    land_and_settle(&lab, &b);
    lab.quiet(&a, &["hold", "--release", "h2"]);

    let crash2 = lab.run(
        &a,
        &["sync"],
        &[NR, ("AIGIT_FAILPOINT", "merge_head")],
        None,
    );
    assert_eq!(crash2.code, 86, "{} {}", crash2.out, crash2.err);
    let journal = gitdir(&lab, &a).join("aigit-apply.json");
    assert!(journal.is_file());
    lab.git(&a, &["reset", "--soft", &head_at_m3]);
    assert_eq!(head(&lab, &a), head_at_m3);

    for args in [&["publish"][..], &["sync"][..]] {
        let blk = lab.run(&a, args, &[NR], None);
        assert_eq!(blk.json["error"], "unfinished_write", "{}", blk.out);
        assert_eq!(head(&lab, &a), head_at_m3);
    }

    // B and C continue collaborating unaffected while A is halted.
    lab.write(&c, "c2.txt", "c-unaffected\n");
    land_and_settle(&lab, &c);
    let m5 = lab.main();
    assert_eq!(head(&lab, &b), m5);
    assert_eq!(lab.read(&b, "c2.txt"), "c-unaffected\n");

    // A previews and confirms explicit `sync --recover`, then rejoins M5 cleanly.
    let preview = lab.quiet(&a, &["sync", "--recover"]);
    assert_eq!(preview["executed"], false, "{preview}");
    let code = preview["recover"]["code"].as_str().unwrap().to_string();
    let done = lab.quiet(&a, &["sync", "--recover", &code]);
    assert_eq!(done["executed"], true, "{done}");
    assert!(!journal.exists());

    let rejoined = lab.quiet(&a, &["sync"]);
    assert_eq!(rejoined["behind"], false, "{rejoined}");
    assert_eq!(rejoined["base"], m5, "{rejoined}");
    assert_eq!(lab.git(&a, &["merge-base", &head(&lab, &a), &m5]), m5);
    assert_eq!(lab.line(&a, "f.txt", 6), "fix-b2");
    assert_eq!(lab.read(&a, "c2.txt"), "c-unaffected\n");
    assert_eq!(lab.status(&a), "");
}
