//! Write steps whose outcome the record cannot prove (docs/core/workdir.md
//! "并入主干"): a ref back at `from` only drops the record with independent
//! evidence, otherwise the scene stays, `status` says why, and the only way
//! out is the existing entry (put the exact commit back) or the explicit
//! `aigit sync --recover` preview / confirm.

use crate::common::{self, LINES, Lab};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};

const NR: (&str, &str) = ("AIGIT_NO_RUNNER", "1");

fn journal(lab: &Lab, dir: &Path) -> PathBuf {
    PathBuf::from(lab.git(dir, &["rev-parse", "--absolute-git-dir"])).join("aigit-apply.json")
}

fn head(lab: &Lab, dir: &Path) -> String {
    lab.git(dir, &["rev-parse", "HEAD"])
}

/// B lands `f=peer` on line 1; A's `sync` dies at `point`. Returns A's old HEAD.
fn crashed(name: &str, point: &str) -> (Lab, PathBuf, PathBuf, String) {
    let lab = Lab::new(name);
    lab.no_follow();
    let (a, b) = (lab.connect("a"), lab.connect("b"));
    lab.set_line(&b, "f.txt", 1, "peer");
    lab.quiet(&b, &["land"]);
    let from = head(&lab, &a);
    let crash = lab.run(&a, &["sync"], &[NR, ("AIGIT_FAILPOINT", point)], None);
    assert_eq!(crash.code, 86, "{} {}", crash.out, crash.err);
    assert!(journal(&lab, &a).is_file());
    (lab, a, b, from)
}

/// HEAD, the staged f.txt and the file on disk, as one comparable value.
fn scene(lab: &Lab, dir: &Path) -> (String, String, String) {
    let staged = lab.git(dir, &["show", ":f.txt"]);
    (head(lab, dir), staged, lab.read(dir, "f.txt"))
}

/// Writing commands refuse twice without touching anything; status explains.
fn assert_kept(lab: &Lab, dir: &Path, next: &str) -> Value {
    let before = scene(lab, dir);
    for args in [&["publish"][..], &["sync"][..]] {
        let r = lab.run(dir, args, &[NR], None);
        assert_eq!(r.json["error"], "unfinished_write", "{} {}", r.out, r.err);
        let said = r.json["message"].as_str().unwrap_or_default();
        assert!(
            said.contains("f.txt") && !said.contains("删掉记录"),
            "{said}"
        );
        assert_eq!(scene(lab, dir), before);
        assert!(journal(lab, dir).is_file());
    }
    let st = lab.quiet(dir, &["status", "--no-plugins"]);
    let detail = st["unfinished_write_detail"].clone();
    assert_eq!(detail["verdict"], "unsettled", "{st}");
    assert_eq!(detail["next"], next, "{st}");
    assert_eq!(detail["paths"], json!(["f.txt"]), "{st}");
    let said = lab.text(dir, &["status", "--no-plugins"]);
    assert!(said.contains("判断不了做完没有"), "{said}");
    detail
}

/// Preview, a stale code, the real code, and the same code again.
fn recover(lab: &Lab, dir: &Path) {
    let before = scene(lab, dir);
    let seen = lab.quiet(dir, &["sync", "--recover"]);
    assert_eq!(seen["executed"], false, "{seen}");
    assert_eq!(seen["recover"]["paths"], json!(["f.txt"]), "{seen}");
    let code = seen["recover"]["code"].as_str().unwrap().to_string();
    assert!(journal(lab, dir).is_file());
    let wrong = lab.run(dir, &["sync", "--recover", "0000"], &[NR], None);
    assert_eq!(wrong.json["error"], "changed", "{}", wrong.out);
    let done = lab.quiet(dir, &["sync", "--recover", &code]);
    assert_eq!(done["executed"], true, "{done}");
    let backup = PathBuf::from(done["recover"]["backup"].as_str().unwrap());
    let kept = fs::read_to_string(backup.join("step.json")).unwrap();
    assert!(kept.contains("\"to\""), "{kept}");
    assert_eq!(
        fs::read(backup.join("files/f.txt")).unwrap(),
        before.2.as_bytes()
    );
    assert!(!journal(lab, dir).exists());
    assert_eq!(scene(lab, dir), before);
    let again = lab.quiet(dir, &["sync", "--recover", &code]);
    assert_eq!(again["already"], true, "{again}");
    assert_eq!(scene(lab, dir), before);
}

/// After recovery the directory syncs and lands normally (or has nothing
/// left to land), and main keeps the peer's line.
fn lands_peer(lab: &Lab, dir: &Path) {
    lab.quiet(dir, &["sync"]);
    let r = lab.run(dir, &["land"], &[NR], None);
    assert!(
        common::landed(&r.json) || r.json["error"] == "nothing",
        "{} {}",
        r.out,
        r.err
    );
    assert_eq!(lab.main_line("f.txt", 1), "peer");
}

// `reset --hard` back to `from`: HEAD, index and files all hold the pre-step
// state, so the record goes and the next sync follows as usual.
#[test]
fn reset_hard_back_to_from_drops_record_and_follows() {
    let (lab, a, _b, from) = crashed("unsettled-reset-hard", "merge_head");
    lab.git(&a, &["reset", "-q", "--hard", &from]);
    lab.quiet(&a, &["sync"]);
    assert!(!journal(&lab, &a).exists());
    assert_eq!(head(&lab, &a), lab.main());
    assert_eq!(lab.line(&a, "f.txt", 1), "peer");
}

// `reset --soft` / `--mixed` back to `from` (then an edit and a staging on
// other lines): files or index still carry the step, so nothing is undone.
#[test]
fn reset_soft_or_mixed_keeps_scene_until_recovered() {
    for mode in ["--soft", "--mixed"] {
        let (lab, a, _b, from) = crashed(&format!("unsettled-reset{mode}"), "merge_head");
        lab.git(&a, &["reset", "-q", mode, &from]);
        lab.set_line(&a, "f.txt", 5, "mine-5");
        lab.write(&a, "g.txt", "staged-g\n");
        lab.git(&a, &["add", "g.txt"]);
        assert_kept(&lab, &a, "recover");
        recover(&lab, &a);
        lands_peer(&lab, &a);
        assert_eq!(lab.main_line("f.txt", 5), "mine-5");
    }
}

// Same disk, index and HEAD as a soft reset, but the branch never moved.
#[test]
fn died_between_recording_and_moving_the_ref() {
    let (lab, a, b, from) = crashed("unsettled-ref-recorded", "ref_recorded");
    assert_eq!(head(&lab, &a), from);
    assert_eq!(
        lab.git(&a, &["write-tree"]),
        lab.git(&a, &["rev-parse", "refs/aigit/main^{tree}"])
    );
    assert_eq!(lab.read(&a, "f.txt"), lab.read(&b, "f.txt"));
    lab.quiet(&a, &["sync"]);
    assert_eq!(head(&lab, &a), lab.main());
    assert_eq!(lab.status(&a), "");
    assert!(!journal(&lab, &a).exists());
}

#[test]
fn reset_soft_with_exact_target_contents_keeps_scene() {
    let (lab, a, _b, from) = crashed("exact-soft-reset", "merge_head");
    lab.git(&a, &["reset", "--soft", &from]);
    assert_kept(&lab, &a, "recover");
    let said = lab.text(&a, &["status", "--no-plugins"]);
    assert!(!said.contains("运行 aigit sync 把它做完"), "{said}");
}

#[test]
fn ref_recorded_with_later_staging_keeps_scene() {
    let (lab, a, _, _) = crashed("ref-recorded-stage", "ref_recorded");
    lab.set_line(&a, "f.txt", 3, "mine");
    lab.git(&a, &["add", "f.txt"]);
    lab.git(
        &a,
        &["restore", "--source=refs/aigit/main", "--worktree", "f.txt"],
    );
    assert_kept(&lab, &a, "recover");
}

fn own_landing_interrupted_before_ref(name: &str) -> (Lab, PathBuf) {
    let lab = Lab::new(name);
    lab.no_follow();
    let a = lab.connect("a");
    lab.set_line(&a, "f.txt", 1, "mine");
    let crash = lab.run(
        &a,
        &["land"],
        &[NR, ("AIGIT_FAILPOINT", "ref_recorded")],
        None,
    );
    assert_eq!(crash.code, 86, "{} {}", crash.out, crash.err);
    assert!(journal(&lab, &a).is_file());
    assert_ne!(head(&lab, &a), lab.main());
    (lab, a)
}

#[test]
fn own_landing_needs_only_the_missing_ref_move() {
    let (lab, a) = own_landing_interrupted_before_ref("own-landing-ref");
    lab.quiet(&a, &["sync"]);
    assert_eq!(head(&lab, &a), lab.main());
    assert_eq!(lab.status(&a), "");
    assert!(!journal(&lab, &a).exists());
}

#[test]
fn own_landing_without_reflog_can_rejoin_after_manual_recovery() {
    let (lab, a) = own_landing_interrupted_before_ref("own-landing-no-log");
    let branch = lab.git(&a, &["symbolic-ref", "HEAD"]);
    fs::remove_file(lab.repo().join(".git/logs").join(branch)).unwrap();
    assert_kept(&lab, &a, "recover");
    recover(&lab, &a);
    lab.quiet(&a, &["sync"]);
    assert_eq!(head(&lab, &a), lab.main());
    assert_eq!(lab.status(&a), "");
}

#[test]
fn missing_reflog_cannot_prove_ref_was_never_moved() {
    let (lab, a, _b, _) = crashed("no-reflog", "ref_recorded");
    let branch = lab.git(&a, &["symbolic-ref", "HEAD"]);
    fs::remove_file(lab.repo().join(".git/logs").join(branch)).unwrap();
    assert_kept(&lab, &a, "recover");
}

#[test]
fn ref_recorded_with_later_edits_keeps_scene_and_invalidates_preview() {
    let (lab, a, _b, _) = crashed("ref-recorded-edited", "ref_recorded");
    lab.set_line(&a, "f.txt", 6, "edited");
    assert_kept(&lab, &a, "recover");
    let code = lab.quiet(&a, &["sync", "--recover"])["recover"]["code"].clone();
    lab.set_line(&a, "f.txt", 7, "later");
    let stale = lab.run(
        &a,
        &["sync", "--recover", code.as_str().unwrap()],
        &[NR],
        None,
    );
    assert_eq!(stale.json["error"], "changed", "{}", stale.out);
    recover(&lab, &a);
    lands_peer(&lab, &a);
}

// Base already has peer but f.txt was put back to what the step replaced:
// publishing would reverse the landing, so the exit refuses until restored.
#[test]
fn recover_refuses_to_send_a_peer_change_back() {
    let (lab, a, _b, from) = crashed("unsettled-reverse", "merge_head");
    lab.git(&a, &["reset", "-q", "--hard", &from]);
    lab.git(
        &a,
        &["merge", "-q", "--no-ff", "-m", "by hand", common::MAIN],
    );
    lab.write(&a, "f.txt", LINES);
    let seen = lab.quiet(&a, &["sync", "--recover"]);
    assert_eq!(seen["recover"]["reverts"], json!(["f.txt"]), "{seen}");
    let code = seen["recover"]["code"].as_str().unwrap().to_string();
    let no = lab.run(&a, &["sync", "--recover", &code], &[NR], None);
    assert_eq!(no.json["error"], "blocked", "{}", no.out);
    assert!(journal(&lab, &a).is_file());
    let base = seen["recover"]["base"].as_str().unwrap().to_string();
    lab.git(
        &a,
        &[
            "restore",
            &format!("--source={base}"),
            "--worktree",
            "--",
            "f.txt",
        ],
    );
    recover(&lab, &a);
    lands_peer(&lab, &a);
}

// The step moved a detached HEAD; a new branch made from it afterwards is not
// that HEAD. The existing entry (back to the exact commit, detached) finishes.
#[test]
fn detached_step_is_not_mistaken_for_a_new_branch() {
    let lab = Lab::new("unsettled-detached");
    lab.no_follow();
    let (a, b) = (lab.connect("a"), lab.connect("b"));
    lab.git(&a, &["checkout", "-q", "--detach"]);
    lab.set_line(&b, "f.txt", 1, "peer");
    lab.quiet(&b, &["land"]);
    let crash = lab.run(
        &a,
        &["sync"],
        &[NR, ("AIGIT_FAILPOINT", "merge_head")],
        None,
    );
    assert_eq!(crash.code, 86);
    let written = head(&lab, &a);
    lab.git(&a, &["switch", "-q", "-c", "later"]);
    let detail = assert_kept(&lab, &a, "restore_branch");
    assert!(
        detail["hint"].as_str().unwrap().contains(&written),
        "{detail}"
    );
    lab.git(&a, &["switch", "-q", "--detach", &written]);
    lab.quiet(&a, &["sync"]);
    assert!(!journal(&lab, &a).exists());
    assert_eq!(lab.line(&a, "f.txt", 1), "peer");
}

/// Rewrite the record as an older (no `format`) or newer aigit left it.
fn rewrite_record(lab: &Lab, dir: &Path, format: Option<u64>) {
    let path = journal(lab, dir);
    let mut step: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let map = step.as_object_mut().unwrap();
    map.remove("ref_to");
    match format {
        Some(n) => map.insert("format".into(), json!(n)),
        None => map.remove("format"),
    };
    fs::write(&path, serde_json::to_vec(&step).unwrap()).unwrap();
}

// A foreign layout is never input to recovery, even if HEAD and all affected
// files match the pre-step state exactly.
#[test]
fn unsupported_journals_are_never_settled_or_archived() {
    let (lab, a, _b, from) = crashed("unsettled-unsupported", "merge_index");
    let path = journal(&lab, &a);
    for format in [None, Some(0), Some(1), Some(99)] {
        rewrite_record(&lab, &a, format);
        let before = scene(&lab, &a);
        let record = fs::read(&path).unwrap();
        for args in [
            &["new", "another"][..],
            &["publish"],
            &["sync"],
            &["sync", "--recover"],
        ] {
            let r = lab.run(&a, args, &[NR], None);
            assert_eq!(r.json["error"], "unfinished_write", "{} {}", r.out, r.err);
            assert_eq!(fs::read(&path).unwrap(), record);
            assert_eq!(scene(&lab, &a), before);
        }
        let st = lab.quiet(&a, &["status", "--no-plugins"]);
        assert_eq!(
            st["unfinished_write_detail"]["verdict"], "unreadable",
            "{st}"
        );
        lab.git(&a, &["reset", "-q", "--hard", &from]);
    }
}

#[test]
fn an_unknown_main_journal_cannot_be_erased_or_replayed() {
    let lab = Lab::new("unsettled-main-unsupported");
    let repo = lab.repo();
    let peer = lab.connect("peer");
    lab.no_follow();
    lab.set_line(&peer, "f.txt", 1, "peer");
    lab.quiet(&peer, &["land"]);
    let path = lab.data().join("mainhook.json");
    let before = scene(&lab, &repo);
    let old = json!({"branch":"refs/heads/main", "from":before.0, "to":lab.main(), "follow":true})
        .to_string();
    lab.git(&repo, &["config", "aigit.follow", "true"]);
    for record in [old.as_str(), "{broken"] {
        fs::write(&path, record).unwrap();
        let run = lab.run(&repo, &["queue", "run"], &[NR], None);
        assert!(run.err.contains("mainhook.json"), "{} {}", run.out, run.err);
        assert_eq!(fs::read_to_string(&path).unwrap(), record);
        assert_eq!(scene(&lab, &repo), before);
    }
}

#[test]
fn unknown_worktree_states_are_not_used_or_rewritten() {
    let lab = Lab::new("unsettled-state-unsupported");
    let dir = lab.connect("a");
    let gd = journal(&lab, &dir).parent().unwrap().to_owned();
    let path = gd.join("aigit-work.json");
    let before = scene(&lab, &dir);
    for record in [
        json!({"applying": {"from":"a", "to":"b"}}),
        json!({"caught_up_steps":[["a","b","c","d"]]}),
    ] {
        let bytes = serde_json::to_vec(&record).unwrap();
        fs::write(&path, &bytes).unwrap();
        for args in [&["publish"][..], &["sync"], &["status", "--no-plugins"]] {
            let r = lab.run(&dir, args, &[NR], None);
            assert_eq!(r.json["error"], "unfinished_write", "{} {}", r.out, r.err);
            if args[0] == "status" {
                assert_eq!(r.json["record"]["state"], "unknown", "{}", r.out);
                assert_eq!(r.json["record"]["reason"], "unfinished_write", "{}", r.out);
            }
            assert_eq!(fs::read(&path).unwrap(), bytes);
            assert!(!gd.join("aigit-work.json.bad").exists());
            assert!(!journal(&lab, &dir).exists());
            assert_eq!(scene(&lab, &dir), before);
        }
    }
}

/// Even when an ordinary command could undo this step, preview must not do so.
#[test]
fn recover_preview_does_not_settle_an_automatic_step() {
    let (lab, a, _b, _) = crashed("recover-preview-not-undo", "merge_index");
    let before = scene(&lab, &a);
    let path = journal(&lab, &a);
    let record = fs::read(&path).unwrap();
    let preview = lab.run(&a, &["sync", "--recover"], &[NR], None);
    assert_eq!(scene(&lab, &a), before, "{}", preview.out);
    assert_eq!(fs::read(&path).unwrap(), record);
    assert_eq!(preview.json["error"], "nothing", "{}", preview.out);
    lab.quiet(&a, &["sync"]);
    assert!(!path.exists());
    assert_eq!(lab.line(&a, "f.txt", 1), "peer");
}

/// A newer writer may require additional steps. Don't offer to erase its journal.
#[test]
fn recover_refuses_unknown_formats() {
    let (lab, a, _b, _) = crashed("recover-future", "merge_files");
    rewrite_record(&lab, &a, Some(99));
    let path = journal(&lab, &a);
    let record = fs::read(&path).unwrap();
    let preview = lab.run(&a, &["sync", "--recover"], &[NR], None);
    assert_eq!(preview.json["error"], "unfinished_write", "{}", preview.out);
    assert_eq!(fs::read(&path).unwrap(), record);
}
