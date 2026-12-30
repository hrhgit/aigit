//! Replay Workdir.golden against a real interrupted checkout. The two peer
//! additions x and y start absent, and g.txt is an unrelated tracked path.
use crate::common::{Lab, parents};
use serde_json::{Value, json};
use std::path::PathBuf;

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
            // The model's pending state has no proof that the ref stayed put.
            if phase == "ref_recorded" {
                scene
                    .lab
                    .git(&scene.dir, &["config", "core.logAllRefUpdates", "false"]);
            }
            scene.interrupt("sync", phase);
        }
        scene
    }

    fn interrupt(&self, command: &str, phase: &str) {
        let crash = self.lab.run(
            &self.dir,
            &[command],
            &[("AIGIT_NO_RUNNER", "1"), ("AIGIT_FAILPOINT", phase)],
            None,
        );
        assert_eq!(crash.code, 86, "{phase}: {} {}", crash.out, crash.err);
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
        let versions = blocked.then(|| self.lab.count("version", None));
        let report = self
            .lab
            .run(&self.dir, &["publish"], &[("AIGIT_NO_RUNNER", "1")], None);
        if let Some(versions) = versions {
            assert_eq!(report.json["error"], "unfinished_write", "{}", report.out);
            assert_eq!(report.json["data"]["reason"], "unsettled");
            assert_eq!(self.head(), before);
            assert_eq!(self.lab.count("version", None), versions);
            return;
        }
        assert_eq!(report.code, 0, "{} {}", report.out, report.err);
        let head = self.head();
        if head != before {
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
            "interruptJoin" => self.interrupt("publish", "ref_recorded"),
            "publish" => self.publish(after),
            _ => panic!("unknown workdir action {op}"),
        }
    }
}

#[test]
fn recovery_matches_lean_at_each_step() {
    let traces: Vec<Value> =
        serde_json::from_str(include_str!("../../../formal/workdir-golden.json")).unwrap();
    assert!(!traces.is_empty());
    for trace in traces {
        let name = trace["name"].as_str().unwrap();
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
