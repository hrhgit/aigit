//! Replay Workdir.golden against a real interrupted checkout. The two peer
//! additions x and y start absent, and g.txt is an unrelated tracked path.
use crate::common::{Lab, parents};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};

fn interrupt(lab: &Lab, dir: &Path, command: &str, phase: &str) {
    let crash = lab.run(
        dir,
        &[command],
        &[("AIGIT_NO_RUNNER", "1"), ("AIGIT_FAILPOINT", phase)],
        None,
    );
    assert_eq!(crash.code, 86, "{phase}: {} {}", crash.out, crash.err);
}

struct Scene {
    lab: Lab,
    dir: PathBuf,
    base: String,
    target: String,
    journal: PathBuf,
}

impl Scene {
    fn new(name: &str, phase: &str) -> Self {
        let lab = Lab::new(name);
        lab.no_follow();
        let dir = lab.connect("mine");
        let peer = lab.connect("theirs");
        let base = lab.main();
        for path in ["x", "y"] {
            lab.write(&peer, path, &format!("peer-{path}\n"));
        }
        lab.quiet(&peer, &["land"]);
        let target = lab.main();
        let journal = PathBuf::from(lab.git(&dir, &["rev-parse", "--absolute-git-dir"]))
            .join("aigit-apply.json");
        let scene = Self {
            lab,
            dir,
            base,
            target,
            journal,
        };
        if phase == "independent" {
            for path in ["x", "y"] {
                scene
                    .lab
                    .write(&scene.dir, path, &scene.lab.read(&peer, path));
            }
            scene.lab.git(&scene.dir, &["add", "x", "y"]);
        } else {
            // Keep a control with logging disabled, alongside ordinary
            // interrupted ref updates with and without surviving evidence.
            if phase == "ref_unlogged" {
                scene
                    .lab
                    .git(&scene.dir, &["config", "core.logAllRefUpdates", "false"]);
                interrupt(&scene.lab, &scene.dir, "sync", "ref_recorded");
            } else {
                interrupt(&scene.lab, &scene.dir, "sync", phase);
            }
        }
        scene
    }

    fn head(&self) -> String {
        self.lab.git(&self.dir, &["rev-parse", "HEAD"])
    }

    fn disk(&self) -> Value {
        json!(["x", "y"].map(|path| {
            self.dir.join(path).try_exists().unwrap().then(|| {
                let bytes = std::fs::read_to_string(self.dir.join(path)).unwrap();
                bytes.strip_suffix('\n').unwrap().to_owned()
            })
        }))
    }

    // Check absence via the listing so a failed git show cannot mean absence.
    fn read_pair(&self, tree: &str) -> Value {
        let listed = if tree.is_empty() {
            self.lab.git(&self.dir, &["ls-files", "--", "x", "y"])
        } else {
            self.lab
                .git(&self.dir, &["ls-tree", "--name-only", tree, "--", "x", "y"])
        };
        json!(["x", "y"].map(|path| {
            listed.lines().any(|it| it == path).then(|| {
                self.lab
                    .git(&self.dir, &["show", &format!("{tree}:{path}")])
            })
        }))
    }

    fn observe(&self) -> Value {
        let status = self.lab.quiet(&self.dir, &["status", "--no-plugins"]);
        let pending = self.journal.try_exists().unwrap();
        assert_eq!(status["unfinished_write"], pending, "{status}");
        let record = &status["record"];
        if pending {
            assert_eq!(record["reason"], "unfinished_write", "{status}");
        }
        let (ancestor, output) = self.lab.git_code(
            &self.dir,
            &["merge-base", "--is-ancestor", &self.target, "HEAD"],
        );
        assert!(matches!(ancestor, 0 | 1), "{output}");
        let joins = self.lab.git(
            &self.dir,
            &["rev-list", "--count", "--merges", "--first-parent", "HEAD"],
        );
        json!({
            "verdict": status["unfinished_write_detail"]["verdict"],
            "sample": record["state"] != "unknown",
            "joined": joins.parse::<usize>().unwrap(),
            "peer": ancestor == 0,
            "head": self.read_pair("HEAD"),
            "staged": self.read_pair(""),
            "disk": self.disk(),
        })
    }

    fn publish(&self, after: &Value) {
        let before = self.head();
        let blocked = after["verdict"] == "unsettled";
        let control = blocked.then(|| {
            (
                self.lab.count("version", None),
                self.lab.read(&self.dir, "g.txt"),
            )
        });
        let report = self
            .lab
            .run(&self.dir, &["publish"], &[("AIGIT_NO_RUNNER", "1")], None);
        if let Some((versions, extra)) = control {
            assert_eq!(report.json["error"], "unfinished_write", "{}", report.out);
            assert_eq!(report.json["data"]["reason"], "unsettled");
            assert_eq!(self.head(), before);
            assert_eq!(self.lab.count("version", None), versions);
            assert_eq!(self.lab.read(&self.dir, "g.txt"), extra);
            return;
        }
        assert_eq!(report.code, 0, "{} {}", report.out, report.err);
        let head = self.head();
        if head == self.target && head != before {
            assert_eq!(before, self.base);
            assert_eq!(parents(&self.lab, &head), [before]);
        } else if head != before {
            assert_eq!(parents(&self.lab, &head), [before, self.target.clone()]);
        }
        let version = report.json["carried_version"]
            .as_str()
            .or_else(|| report.json["base"].as_str())
            .unwrap();
        assert_eq!(self.read_pair(version), after["disk"], "{}", report.out);
    }

    fn step(&self, op: &str, after: &Value) {
        let lab = &self.lab;
        let dir = &self.dir;
        match op {
            "commitAll" => {
                lab.git(dir, &["commit", "-qm", "take"]);
            }
            "commitX" | "commitY" => {
                let path = if op == "commitX" { "x" } else { "y" };
                lab.git(dir, &["commit", "-qm", "one", "--only", path]);
            }
            "unrelated" => {
                lab.write(dir, "g.txt", "unrelated\n");
                lab.git(dir, &["commit", "-qm", "other", "--only", "g.txt"]);
            }
            "localCommit" => {
                lab.write(dir, "x", "committed\n");
                lab.git(dir, &["commit", "-qam", "later"]);
            }
            "localEdits" => {
                lab.write(dir, "x", "staged\n");
                lab.git(dir, &["add", "x"]);
                lab.write(dir, "x", "edited\n");
            }
            "resetSoft" => {
                lab.git(dir, &["reset", "-q", "--soft", &self.base]);
            }
            "loseLog" => {
                let branch = lab.git(dir, &["symbolic-ref", "HEAD"]);
                fs::remove_file(lab.repo().join(".git/logs").join(branch)).unwrap();
            }
            "stageOnly" => {
                lab.write(dir, "x", "staged\n");
                lab.git(dir, &["add", "x"]);
                lab.git(
                    dir,
                    &[
                        "restore",
                        &format!("--source={}", self.target),
                        "--worktree",
                        "x",
                    ],
                );
            }
            "editOutside" => lab.write(dir, "g.txt", "mine\n"),
            "interruptResume" => {
                interrupt(lab, dir, "publish", "resume_ref");
                assert_eq!(self.head(), self.target);
            }
            "restoreBoth" => {
                lab.git(
                    dir,
                    &[
                        "restore",
                        "--source=HEAD",
                        "--staged",
                        "--worktree",
                        "--",
                        "x",
                        "y",
                    ],
                );
            }
            "checkGap" => {
                let repo = lab.repo();
                lab.git(&repo, &["config", "aigit.recordAfter", "0"]);
                let before = lab.count("version", None);
                lab.quiet(&repo, &["queue", "run"]);
                lab.quiet(&repo, &["queue", "run"]);
                assert_eq!(lab.count("version", None), before);
            }
            "interruptJoin" => interrupt(lab, dir, "publish", "ref_recorded"),
            "publish" => self.publish(after),
            _ => panic!("unknown workdir action {op}"),
        }
    }
}

// Force a real interruption before invoking Git and supply the bytes a
// partially completed Git write would have left. Check the actual versions,
// staging area and saved copies, including zero-byte files.
fn partial_trace(name: &str, trace: &Value) {
    let lab = Lab::new(name);
    lab.no_follow();
    let dir = lab.connect("mine");
    let peer = lab.connect("theirs");
    let base = lab.main();
    lab.write(&peer, "f.txt", trace["incoming"].as_str().unwrap());
    lab.quiet(&peer, &["land"]);
    let gitdir = PathBuf::from(lab.git(&dir, &["rev-parse", "--absolute-git-dir"]));
    if trace["index"] == true {
        interrupt(&lab, &dir, "sync", "merge_index");
    } else if trace["disk"] == trace["incoming"] {
        interrupt(&lab, &dir, "sync", "merge_files");
    } else {
        interrupt(&lab, &dir, "sync", "merge_before_files");
    }
    if trace["disk"] != trace["incoming"] {
        lab.write(&dir, "f.txt", trace["disk"].as_str().unwrap());
    }
    assert_eq!(lab.read(&dir, "f.txt"), trace["disk"], "{name}: initial");
    for row in trace["steps"].as_array().unwrap() {
        let cut = &row["cut"];
        if cut == "finish" {
            let report = lab.quiet(&dir, &["publish"]);
            let version = report["carried_version"]
                .as_str()
                .or_else(|| report["base"].as_str())
                .unwrap();
            let published = lab.git(&dir, &["show", &format!("{version}:f.txt")]);
            assert_eq!(
                published,
                row["disk"].as_str().unwrap().trim_end(),
                "{name}: {version}"
            );
            assert_eq!(
                lab.git(&dir, &["rev-parse", &format!("{version}:f.txt")]),
                lab.git(&dir, &["hash-object", "f.txt"]),
                "{name}"
            );
        } else {
            interrupt(&lab, &dir, "publish", "rollback_before_files");
            if cut != "before" {
                lab.write(&dir, "f.txt", cut["prefix"]["bytes"].as_str().unwrap());
            }
        }
        assert_eq!(lab.read(&dir, "f.txt"), row["disk"], "{name}: {cut}");
        assert_eq!(lab.git(&dir, &["rev-parse", "HEAD"]), base, "{name}: {cut}");
        assert_eq!(
            lab.git(&dir, &["show", ":f.txt"]),
            row["staged"].as_str().unwrap().trim_end(),
            "{name}: {cut}"
        );
        assert_eq!(
            gitdir.join("aigit-apply.json").try_exists().unwrap(),
            row["pending"],
            "{name}: {cut}"
        );
        let backups = gitdir.join("aigit-recover");
        let mut saved = Vec::new();
        if backups.try_exists().unwrap() {
            for entry in fs::read_dir(backups).unwrap() {
                let path = entry.unwrap().path().join("files/f.txt");
                saved.push(fs::read_to_string(path).unwrap());
            }
        }
        let mut expected: Vec<String> = serde_json::from_value(row["backups"].clone()).unwrap();
        saved.sort();
        expected.sort();
        assert_eq!(saved, expected, "{name}: {cut}");
    }
}

#[test]
fn retry_restores_a_deleted_path_but_preserves_an_edit_it_never_tried_to_write() {
    let lab = Lab::new("rollback-subset");
    lab.no_follow();
    let dir = lab.connect("mine");
    let peer = lab.connect("theirs");
    fs::remove_file(peer.join("f.txt")).unwrap();
    lab.write(&peer, "g.txt", "new\n");
    lab.quiet(&peer, &["land"]);
    interrupt(&lab, &dir, "sync", "merge_index");
    assert!(!dir.join("f.txt").try_exists().unwrap());
    // Both files now end up as strict prefixes of their pre-sync versions,
    // but the user already changed g.txt before the rollback started.
    lab.write(&dir, "g.txt", "g");
    interrupt(&lab, &dir, "publish", "rollback_before_files");
    lab.write(&dir, "f.txt", "1");
    let report = lab.quiet(&dir, &["publish"]);
    assert_eq!(lab.read(&dir, "f.txt"), crate::common::LINES);
    assert_eq!(lab.read(&dir, "g.txt"), "g");
    let version = report["carried_version"].as_str().unwrap();
    assert_eq!(
        lab.git(&dir, &["diff", "--name-only", "HEAD", version]),
        "g.txt"
    );
}

#[test]
fn recovery_matches_lean_at_each_step() {
    let traces: Vec<Value> =
        serde_json::from_str(include_str!("../../../formal/workdir-golden.json")).unwrap();
    assert!(!traces.is_empty());
    for trace in traces {
        let name = trace["name"].as_str().unwrap();
        if trace["phase"] == "partial" {
            partial_trace(name, &trace);
            continue;
        }
        let scene = Scene::new(name, trace["phase"].as_str().unwrap());
        assert_eq!(scene.observe(), trace["initial"], "{name}: initial");
        for row in trace["steps"].as_array().unwrap() {
            let op = row["op"].as_str().unwrap();
            scene.step(op, &row["after"]);
            assert_eq!(scene.observe(), row["after"], "{name}: {op}");
        }
        if !trace["after_revert"].is_null() {
            scene
                .lab
                .quiet(&scene.lab.repo(), &["revert", &scene.target]);
            scene.lab.quiet(&scene.dir, &["sync"]);
            assert_eq!(scene.disk(), trace["after_revert"], "{name}: revert");
        }
    }
}
