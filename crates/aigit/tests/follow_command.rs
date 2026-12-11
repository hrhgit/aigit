//! A program from outside writes main into a directory's files
//! (`aigit.followCommand`, docs/core/workdir.md "工作目录跟上主干";
//! docs/plugins/follow.md). The fake program here is a sh script that does
//! what its mode file says.
mod common;

use common::{Lab, landed, write_exec};
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

/// Applies main's change to the paths it is told, unless the mode says
/// otherwise: `no` (says no, writes nothing), `half` (writes the first path
/// and says no), `slow` (sleeps past the time it has).
const FAKE: &str = r#"#!/bin/sh
here=$(dirname "$0")
input=$(cat)
printf '%s\n' "$input" >> "$here/calls"
mode=$(cat "$here/mode")
old=$(printf '%s' "$input" | sed -n 's/.*"old_main":"\([0-9a-f]*\)".*/\1/p')
new=$(printf '%s' "$input" | sed -n 's/.*"new_main":"\([0-9a-f]*\)".*/\1/p')
paths=$(printf '%s' "$input" | sed -n 's/.*"paths":\[\([^]]*\)\].*/\1/p' | tr ',' ' ' | tr -d '"')
case "$mode" in
corrupt) echo damaged > f.txt; exit 0 ;;
no) echo "not now" >&2; exit 1 ;;
slow) sleep 30; exit 0 ;;
half) set -- $paths; git diff --binary "$old" "$new" -- "$1" | git apply; exit 1 ;;
esac
[ -n "$paths" ] || exit 0
git diff --binary "$old" "$new" -- $paths | git apply || exit 1
echo '{"ok":true}'
"#;

struct Setup {
    lab: Lab,
    w1: PathBuf,
    w2: PathBuf,
}

/// Two directories; `w2` has its files written by the fake program.
fn setup(name: &str, line: Option<&str>) -> Setup {
    let lab = Lab::new(name);
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    let fake = lab.root.join("fake").join("follow");
    write_exec(&fake, FAKE);
    set_mode(&lab, "ok");
    lab.git(
        &lab.repo(),
        &["config", "extensions.worktreeConfig", "true"],
    );
    let line = line.map_or_else(|| format!("'{}'", fake.display()), str::to_string);
    lab.git(&w2, &["config", "--worktree", "aigit.followCommand", &line]);
    Setup { lab, w1, w2 }
}

fn set_mode(lab: &Lab, mode: &str) {
    fs::write(lab.root.join("fake").join("mode"), mode).unwrap();
}

fn calls(lab: &Lab) -> Vec<Value> {
    let text = fs::read_to_string(lab.root.join("fake").join("calls")).unwrap_or_default();
    text.lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

fn head(lab: &Lab, dir: &Path) -> String {
    lab.git(dir, &["rev-parse", "HEAD"])
}

fn land(lab: &Lab, dir: &Path) {
    assert!(landed(&lab.ok(dir, &["land"])));
    lab.settle();
}

fn state(dir: &Path, lab: &Lab) -> Value {
    let gitdir = lab.git(dir, &["rev-parse", "--absolute-git-dir"]);
    let text = fs::read_to_string(Path::new(&gitdir).join("aigit-work.json")).unwrap();
    serde_json::from_str(&text).unwrap()
}

/// The program writes main in; HEAD, git's index and `caught_up_from` are
/// aigit's. Its own edit on another file stays, and is not told to it.
#[test]
fn the_program_writes_and_aigit_moves_head() {
    let Setup { lab, w1, w2 } = setup("fc-ok", None);
    let start = lab.main();
    lab.write(&w2, "mine.txt", "mine\n");
    lab.set_line(&w2, "g.txt", 1, "own");
    lab.ok(&w2, &["publish"]);
    lab.set_line(&w1, "f.txt", 2, "two");
    lab.write(&w1, "new.txt", "new\n");
    land(&lab, &w1);
    let main = lab.main();
    assert_eq!(head(&lab, &w2), main);
    assert_eq!(lab.line(&w2, "f.txt", 2), "two");
    assert_eq!(lab.read(&w2, "new.txt"), "new\n");
    assert_eq!(lab.line(&w2, "g.txt", 1), "own", "its own edit stays");
    let mut status = lab.status(&w2);
    status = status.lines().map(str::trim).collect::<Vec<_>>().join(";");
    assert_eq!(status, "M g.txt;?? mine.txt", "git's index is at main");
    let told = calls(&lab);
    assert_eq!(told.len(), 1, "{told:?}");
    assert_eq!(told[0]["old_main"], start.as_str());
    assert_eq!(told[0]["new_main"], main.as_str());
    assert_eq!(told[0]["paths"], serde_json::json!(["f.txt", "new.txt"]));
    assert_eq!(told[0]["dir"], w2.canonicalize().unwrap().to_str().unwrap());
    let st = lab.ok(&w2, &["status"]);
    assert_eq!(st["caught_up_from"], start.as_str(), "{st}");
    assert!(state(&w2, &lab).get("following").is_none());

    // Held (`aigit hold`): nobody is asked.
    lab.ok(&w2, &["hold", "bg", "--for", "600"]);
    lab.set_line(&w1, "f.txt", 9, "nine");
    land(&lab, &w1);
    assert_eq!(calls(&lab).len(), 1, "held: not asked");
    lab.ok(&w2, &["hold", "--release", "bg"]);
    lab.set_line(&w1, "f.txt", 8, "eight");
    land(&lab, &w1);
    assert_eq!(calls(&lab).len(), 2, "let go: asked");
    let main = lab.main();
    assert_eq!(head(&lab, &w2), main);

    // Main changes a file changed here: nobody is asked, nothing moves.
    lab.set_line(&w2, "f.txt", 5, "mine");
    lab.ok(&w2, &["publish"]);
    lab.set_line(&w1, "f.txt", 5, "theirs");
    land(&lab, &w1);
    assert_eq!(calls(&lab).len(), 2, "not asked");
    assert_eq!(head(&lab, &w2), main);
}

/// Said no, failed to start, ran out of time: nothing moves and nothing is
/// left half done; the next time main moves it is asked again.
#[test]
fn a_program_that_does_not_leaves_the_directory_as_it_was() {
    for (mode, line) in [
        ("no", None),
        ("ok", Some("/no/such/program")),
        ("slow", None),
    ] {
        let Setup { lab, w1, w2 } = setup(&format!("fc-{mode}"), line);
        lab.git(&lab.repo(), &["config", "aigit.followTimeout", "1"]);
        set_mode(&lab, mode);
        let start = lab.main();
        lab.set_line(&w1, "f.txt", 2, "two");
        let began = Instant::now();
        land(&lab, &w1);
        assert!(began.elapsed().as_secs() < 25, "{mode}: waited it out");
        assert_eq!(head(&lab, &w2), start, "{mode}");
        assert_eq!(lab.line(&w2, "f.txt", 2), "2", "{mode}");
        assert_eq!(lab.status(&w2), "", "{mode}");
        assert!(state(&w2, &lab).get("following").is_none(), "{mode}");

        set_mode(&lab, "ok");
        if line.is_some() {
            let fake = lab.root.join("fake").join("follow");
            let line = format!("'{}'", fake.display());
            lab.git(&w2, &["config", "--worktree", "aigit.followCommand", &line]);
        }
        lab.set_line(&w1, "f.txt", 3, "three");
        land(&lab, &w1);
        assert_eq!(head(&lab, &w2), lab.main(), "{mode}: asked again");
        assert_eq!(lab.line(&w2, "f.txt", 2), "two", "{mode}");
        assert_eq!(lab.line(&w2, "f.txt", 3), "three", "{mode}");
        let st = lab.ok(&w2, &["status"]);
        assert_eq!(st["caught_up_from"], start.as_str(), "{mode}: {st}");
    }
}

/// The command that ran the program is killed after it ran: the record of
/// the run is still there, and the next command looks at the files and
/// finishes (or drops it).
#[test]
fn killed_half_way_the_next_command_looks() {
    let Setup { lab, w1, w2 } = setup("fc-kill", None);
    let start = lab.main();
    lab.set_line(&w1, "f.txt", 2, "two");
    assert!(lab.quiet(&w1, &["land", "--no-wait"])["entry"].is_object());
    let run = lab.run(
        &lab.repo(),
        &["queue", "run"],
        &[("AIGIT_FAILPOINT", "follow_ran")],
        None,
    );
    assert_eq!(run.code, 86, "{} {}", run.out, run.err);
    let main = lab.main();
    assert_ne!(main, start);
    assert_eq!(lab.line(&w2, "f.txt", 2), "two", "the program wrote");
    assert_eq!(head(&lab, &w2), start, "aigit did not get to move HEAD");
    assert_eq!(state(&w2, &lab)["following"]["main"], main.as_str());
    let st = lab.quiet(&w2, &["status"]);
    assert_eq!(st["following"], main.as_str(), "{st}");
    let out = lab
        .command(common::AIGIT, &w2)
        .args(["status"])
        .env("AIGIT_NO_RUNNER", "1")
        .output()
        .unwrap();
    let st_text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(st_text.contains("followCommand"), "{st_text}");

    let published = lab.ok(&w2, &["publish"]);
    assert_eq!(head(&lab, &w2), main, "finished: {published}");
    assert_eq!(published["caught_up_from"], start.as_str(), "{published}");
    assert_eq!(published["published"], Value::Null, "nothing of its own");
    assert_eq!(lab.status(&w2), "");
    assert!(state(&w2, &lab).get("following").is_none());
}

/// Half written and then said no: the record goes, the written half counts
/// as the same edit on both sides, and the next catch-up asks for the rest.
#[test]
fn half_written_the_next_run_asks_for_the_rest() {
    let Setup { lab, w1, w2 } = setup("fc-half", None);
    let start = lab.main();
    set_mode(&lab, "half");
    lab.set_line(&w1, "f.txt", 2, "two");
    lab.write(&w1, "g.txt", "g2\n");
    land(&lab, &w1);
    assert_eq!(head(&lab, &w2), start);
    assert_eq!(lab.line(&w2, "f.txt", 2), "two", "the first half");
    assert_eq!(lab.read(&w2, "g.txt"), "g\n");
    assert!(state(&w2, &lab).get("following").is_none());

    set_mode(&lab, "ok");
    lab.write(&w1, "h.txt", "h\n");
    land(&lab, &w1);
    assert_eq!(head(&lab, &w2), lab.main());
    assert_eq!(lab.read(&w2, "g.txt"), "g2\n");
    assert_eq!(lab.read(&w2, "h.txt"), "h\n");
    assert_eq!(lab.status(&w2), "");
    let told = calls(&lab);
    assert_eq!(told.len(), 2, "{told:?}");
    assert_eq!(told[1]["paths"], serde_json::json!(["g.txt", "h.txt"]));
}

#[test]
fn external_follow_must_preserve_local_edits() {
    let Setup { lab, w1, w2 } = setup(
        "follow-r50",
        Some("git show refs/aigit/main:g.txt > g.txt && git show refs/aigit/main:f.txt > f.txt"),
    );
    lab.no_follow();
    lab.set_line(&w2, "f.txt", 2, "kept in w2");
    let before = head(&lab, &w2);
    lab.quiet(&w1, &["sync"]);
    lab.write(&w1, "g.txt", "other directory\n");
    assert!(landed(&lab.quiet(&w1, &["land"])));
    lab.git(&lab.repo(), &["config", "aigit.follow", "true"]);
    lab.quiet(&lab.repo(), &["queue", "run"]);
    assert_eq!(lab.read(&w2, "g.txt"), "other directory\n");
    assert_eq!(
        lab.line(&w2, "f.txt", 2),
        "2",
        "fixture must overwrite the protected line"
    );
    assert_eq!(head(&lab, &w2), before);
    assert!(
        lab.quiet(&w2, &["status"])["catch_up_error"]
            .as_str()
            .unwrap()
            .contains("这次不算并上")
    );
}

#[test]
fn author_with_external_follow_receives_own_revert_as_a_normal_path_update() {
    let Setup { lab, w1, w2 } = setup("follow-own-revert", None);
    lab.set_line(&w2, "f.txt", 2, "own");
    let entry = lab.quiet(&w2, &["land", "--no-wait"]);
    lab.quiet(&lab.repo(), &["queue", "run"]);
    let original = entry["entry"]["candidate"].as_str().unwrap();
    assert_eq!(head(&lab, &w2), original);
    assert_eq!(calls(&lab).last().unwrap()["paths"], serde_json::json!([]));
    lab.write(&w2, "independent", "local\n");
    lab.quiet(&w1, &["revert", original]);
    lab.quiet(&lab.repo(), &["queue", "run"]);
    let main = lab.main();
    let calls = calls(&lab);
    let undo = calls.last().unwrap();
    assert_eq!(undo["old_main"], original);
    assert_eq!(undo["new_main"], main);
    assert_eq!(undo["paths"], serde_json::json!(["f.txt"]));
    assert_eq!(head(&lab, &w2), main);
    assert_eq!(lab.line(&w2, "f.txt", 2), "2");
    assert_eq!(lab.read(&w2, "independent"), "local\n");
}

#[test]
fn successful_empty_path_follow_still_verifies_the_landed_file() {
    let Setup { lab, w2, .. } = setup("fc-empty-paths-check", None);
    let before = head(&lab, &w2);
    set_mode(&lab, "corrupt");
    lab.set_line(&w2, "f.txt", 2, "own");
    lab.quiet(&w2, &["land", "--no-wait"]);
    lab.quiet(&lab.repo(), &["queue", "run"]);
    assert_eq!(calls(&lab).last().unwrap()["paths"], serde_json::json!([]));
    assert_eq!(lab.read(&w2, "f.txt"), "damaged\n");
    assert_eq!(head(&lab, &w2), before);
    assert!(
        lab.quiet(&w2, &["status"])["catch_up_error"]
            .as_str()
            .unwrap()
            .contains("这次不算并上")
    );
}
