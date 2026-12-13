//! End-to-end cross-layer replay of local parallel collaboration scenarios
//! (`docs/plan-local/README.md` A/B/C workflow and `docs/plan-local/plan.md`
//! final integration): real `aigit` CLI, real Git worktrees/index/HEAD, holds,
//! `pre-land`, per-subscriber `on-event`, mid-sync recovery, second-parent
//! shared-trunk landings, and reverts during holds.
mod abc_flow;
#[path = "../common/mod.rs"]
mod common;
mod parallel_land;
mod staged_and_recovery;
mod trunk_and_revert;

use common::{LINES, Lab, MAIN, landed};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};

pub(crate) const NR: (&str, &str) = ("AIGIT_NO_RUNNER", "1");

pub(crate) fn lab_with_ten_line_g(name: &str) -> Lab {
    let lab = Lab::new(name);
    let repo = lab.repo();
    lab.write(&repo, "g.txt", LINES);
    lab.git(&repo, &["add", "g.txt"]);
    lab.git(&repo, &["commit", "-qm", "expand g.txt to ten lines"]);
    lab.quiet(&repo, &["status", "--no-plugins"]);
    lab.settle();
    lab
}

pub(crate) fn head(lab: &Lab, dir: &Path) -> String {
    lab.git(dir, &["rev-parse", "HEAD"])
}

pub(crate) fn staged(lab: &Lab, dir: &Path, file: &str) -> String {
    lab.git(dir, &["show", &format!(":{file}")])
}

pub(crate) fn line_of(text: &str, n: usize) -> Option<&str> {
    text.lines().nth(n - 1)
}

pub(crate) fn staged_line(lab: &Lab, dir: &Path, file: &str, n: usize) -> Option<String> {
    staged(lab, dir, file)
        .lines()
        .nth(n - 1)
        .map(str::to_string)
}

pub(crate) fn show_line(lab: &Lab, dir: &Path, rev: &str, file: &str, n: usize) -> Option<String> {
    lab.git(dir, &["show", &format!("{rev}:{file}")])
        .lines()
        .nth(n - 1)
        .map(str::to_string)
}

pub(crate) fn diff_names(lab: &Lab, dir: &Path, from: &str, to: &str) -> Vec<String> {
    lab.git(dir, &["diff", "--name-only", from, to])
        .lines()
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect()
}

pub(crate) fn gitdir(lab: &Lab, dir: &Path) -> PathBuf {
    PathBuf::from(lab.git(dir, &["rev-parse", "--absolute-git-dir"]))
}

pub(crate) fn hold(lab: &Lab, dir: &Path, keys: &[&str]) {
    for key in keys {
        lab.quiet(dir, &["hold", key, "--for", "600"]);
    }
}

pub(crate) fn land_and_settle(lab: &Lab, dir: &Path) -> Value {
    let res = lab.ok(dir, &["land"]);
    assert!(landed(&res), "expected landing to succeed: {res}");
    lab.settle();
    res
}

/// Land `dir` and drain the queue runner without waiting for intentionally
/// paused `on-event` subscribers' per-subscriber locks.
pub(crate) fn land_and_drain_queue(lab: &Lab, dir: &Path) -> Value {
    let res = lab.ok(dir, &["land"]);
    assert!(landed(&res), "expected landing to succeed: {res}");
    lab.wait_until_ok("queue runner to finish", || {
        let r = lab.quiet(&lab.repo(), &["queue", "run"]);
        if r["running"] == false {
            Ok(())
        } else {
            Err(r)
        }
    });
    res
}

/// Publish `dir`'s current tree, enqueue that exact version, and run the queue.
/// Returns `(change_id, version_commit, main_commit)`.
pub(crate) fn enqueue_and_land(lab: &Lab, dir: &Path) -> (String, String, String) {
    let pub_res = lab.quiet(dir, &["publish"]);
    let change = pub_res["status"]["change"]["id"]
        .as_str()
        .expect("change id")
        .to_string();
    let version = pub_res["published"]
        .as_str()
        .expect("published version")
        .to_string();
    let enq = lab.request(json!({
        "op": "enqueue",
        "change": change,
        "version": version,
    }));
    assert_eq!(enq.code, 0, "{} {}", enq.out, enq.err);
    lab.quiet(&lab.repo(), &["queue", "run"]);
    lab.settle();
    (change, version, lab.main())
}

/// Stage `staged_text` on `staged_line` of `file`, then optionally restore the
/// worktree to `HEAD` (when `worktree_edit` is `None`) or also make a disjoint
/// unstaged edit on disk (creating an `MM` half-staged file).
pub(crate) fn stage_half(
    lab: &Lab,
    dir: &Path,
    file: &str,
    staged_line: usize,
    staged_text: &str,
    worktree_edit: Option<(usize, &str)>,
) {
    let base = lab.git(dir, &["show", &format!("HEAD:{file}")]) + "\n";
    lab.set_line(dir, file, staged_line, staged_text);
    lab.git(dir, &["add", file]);
    match worktree_edit {
        Some((wt_line, wt_text)) => lab.set_line(dir, file, wt_line, wt_text),
        None => lab.write(dir, file, &base),
    }
}

pub(crate) fn register_pre_land_logger(lab: &Lab, name: &str, log_file: &Path) {
    let script = format!(
        "[ \"$1\" = pre-land ] || exit 9\n\
         cat >> '{}'\n\
         printf '\\n' >> '{}'\n\
         exit 0",
        log_file.display(),
        log_file.display(),
    );
    lab.plugin(name, &script);
    lab.name_plugin("aigit.preLand", name);
}

pub(crate) fn register_keeper(lab: &Lab, name: &str) {
    let file = lab.root.join(format!("events-{name}"));
    let script = format!(
        "[ \"$1\" = on-event ] || exit 9\ncat >> '{}'",
        file.display()
    );
    lab.plugin(name, &script);
    lab.quiet(&lab.repo(), &["plugin", "add", name, "--on-event"]);
}

pub(crate) fn register_barrier_subscriber(
    lab: &Lab,
    name: &str,
    entered: &Path,
    go: &Path,
    done: &Path,
) {
    let out = lab.root.join(format!("events-{name}"));
    let script = format!(
        "[ \"$1\" = on-event ] || exit 9\n\
         if [ ! -e '{entered}' ]; then\n\
           : > '{entered}'\n\
           n=0\n\
           while [ ! -e '{go}' ] && [ $n -lt 1200 ]; do sleep 0.05; n=$((n+1)); done\n\
           : > '{done}'\n\
         fi\n\
         cat >> '{out}'",
        entered = entered.display(),
        go = go.display(),
        done = done.display(),
        out = out.display(),
    );
    lab.plugin(name, &script);
    lab.quiet(&lab.repo(), &["plugin", "add", name, "--on-event"]);
}

pub(crate) fn kept_events(lab: &Lab, name: &str) -> Vec<Value> {
    let path = lab.root.join(format!("events-{name}"));
    fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .collect()
}

pub(crate) fn has_event(events: &[Value], pred: impl Fn(&Value) -> bool) -> bool {
    events.iter().any(pred)
}

pub(crate) fn wait_events_settled(lab: &Lab) {
    let locks_dir = lab.data().join("event-locks");
    lab.wait_until("per-subscriber event locks free", || {
        let Ok(entries) = fs::read_dir(&locks_dir) else {
            return true;
        };
        entries.flatten().all(|entry| {
            fs::File::options()
                .write(true)
                .open(entry.path())
                .or_else(|_| fs::File::open(entry.path()))
                .map_or(true, |file| file.try_lock().is_ok())
        })
    });
    lab.wait_idle();
}

/// Build a detached commit on `parent` modifying/adding `path` without touching
/// any connected worktree.
pub(crate) fn commit_file_on(
    lab: &Lab,
    parent: &str,
    path: &str,
    content: &str,
    msg: &str,
) -> String {
    let repo = lab.repo();
    let scratch = lab.root.join("scratch-commit");
    let _ = fs::remove_dir_all(&scratch);
    lab.git(
        &repo,
        &[
            "worktree",
            "add",
            "--detach",
            "-q",
            scratch.to_str().unwrap(),
            parent,
        ],
    );
    lab.write(&scratch, path, content);
    lab.git(&scratch, &["add", path]);
    let tree = lab.git(&scratch, &["write-tree"]);
    lab.git(
        &repo,
        &["worktree", "remove", "--force", scratch.to_str().unwrap()],
    );
    lab.git(&repo, &["commit-tree", &tree, "-p", parent, "-m", msg])
}

/// Build a merge commit `(p1, p2)` with Git's `merge-tree --write-tree` and
/// return its SHA without advancing trunk yet.
pub(crate) fn make_merge_commit(lab: &Lab, p1: &str, p2: &str, msg: &str) -> String {
    let repo = lab.repo();
    let merged = lab.git(&repo, &["merge-tree", "--write-tree", p1, p2]);
    let tree = merged.lines().next().unwrap().trim().to_string();
    lab.git(
        &repo,
        &["commit-tree", &tree, "-p", p1, "-p", p2, "-m", msg],
    )
}

pub(crate) fn assert_trunk_and_main_branch_level(lab: &Lab, expected: &str) {
    assert_eq!(lab.main(), expected, "refs/aigit/main mismatch");
    assert_eq!(
        lab.branch_main(),
        expected,
        "refs/heads/main must align with {MAIN}"
    );
}
