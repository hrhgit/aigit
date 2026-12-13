//! What `follow_command.rs` and `follow_command_half.rs` share: two
//! directories, `w2` has its files written by a fake `aigit.followCommand`
//! (a sh script that does what its mode file says).
#![allow(dead_code)]

use crate::common::{Lab, landed, write_exec};
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};

/// Writes the paths it is told from `tree`, as the contract says, so the same
/// input can come twice, unless the mode says otherwise: `no` (says no,
/// writes nothing), `half` (writes the first path and says no), `halfok`
/// (writes the first path and says yes), `allno` (writes every path and
/// says no), `slow` (sleeps past the time it has), `corrupt` (damages
/// `f.txt`, says yes).
const FAKE: &str = r#"#!/bin/sh
here=$(dirname "$0")
input=$(cat)
printf '%s\n' "$input" >> "$here/calls"
mode=$(cat "$here/mode")
tree=$(printf '%s' "$input" | sed -n 's/.*"tree":"\([0-9a-f]*\)".*/\1/p')
paths=$(printf '%s' "$input" | sed -n 's/.*"paths":\[\([^]]*\)\].*/\1/p' | tr ',' ' ' | tr -d '"')
put() {
    if git cat-file -e "$tree:$1" 2>/dev/null; then
        mkdir -p "$(dirname "$1")" && git show "$tree:$1" > "$1"
    else
        rm -f "$1"
    fi
}
case "$mode" in
corrupt) echo damaged > f.txt; exit 0 ;;
no) echo "not now" >&2; exit 1 ;;
slow) sleep 30; exit 0 ;;
half) set -- $paths; put "$1"; exit 1 ;;
halfok) set -- $paths; put "$1"; exit 0 ;;
allno) for p in $paths; do put "$p"; done; exit 1 ;;
esac
for p in $paths; do put "$p" || exit 1; done
echo '{"ok":true}'
"#;

pub struct Setup {
    pub lab: Lab,
    pub w1: PathBuf,
    pub w2: PathBuf,
}

/// Two directories; `w2` has its files written by the fake program.
pub fn setup(name: &str, line: Option<&str>) -> Setup {
    let lab = Lab::new(name);
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    write_exec(&fake(&lab), FAKE);
    set_mode(&lab, "ok");
    lab.git(
        &lab.repo(),
        &["config", "extensions.worktreeConfig", "true"],
    );
    let line = line.map_or_else(|| format!("'{}'", fake(&lab).display()), str::to_string);
    lab.git(&w2, &["config", "--worktree", "aigit.followCommand", &line]);
    Setup { lab, w1, w2 }
}

pub fn fake(lab: &Lab) -> PathBuf {
    lab.root.join("fake").join("follow")
}

pub fn set_mode(lab: &Lab, mode: &str) {
    fs::write(lab.root.join("fake").join("mode"), mode).unwrap();
}

pub fn calls(lab: &Lab) -> Vec<Value> {
    let text = fs::read_to_string(lab.root.join("fake").join("calls")).unwrap_or_default();
    text.lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

pub fn head(lab: &Lab, dir: &Path) -> String {
    lab.git(dir, &["rev-parse", "HEAD"])
}

pub fn land(lab: &Lab, dir: &Path) {
    assert!(landed(&lab.ok(dir, &["land"])));
    lab.settle();
}

/// The directory's `aigit-work.json`.
pub fn state(dir: &Path, lab: &Lab) -> Value {
    let gitdir = lab.git(dir, &["rev-parse", "--absolute-git-dir"]);
    let text = fs::read_to_string(Path::new(&gitdir).join("aigit-work.json")).unwrap();
    serde_json::from_str(&text).unwrap()
}

/// Paths a published version changes against its base.
pub fn version_paths(lab: &Lab, dir: &Path, version: &str) -> Vec<String> {
    let names = lab.git(
        dir,
        &["diff", "--name-only", &format!("{version}^"), version],
    );
    names.lines().map(str::to_string).collect()
}
