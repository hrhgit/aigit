//! Replay Lean landing histories against Git, the kernel's index and its public view.
use super::*;
use crate::common::{clear_trunk_landings, trunk_snapshot};
use aigit_core::git::{TreeEdit, TreeEditor};
use serde::Deserialize;
use std::collections::{BTreeSet, HashMap};
use std::fmt::Write;

const CHANGE: &str = "11111111111111111111111111111111";

#[derive(Deserialize)]
struct Scenario {
    name: String,
    steps: Vec<Step>,
}

#[derive(Deserialize)]
struct Step {
    action: Action,
    seen: Vec<u64>,
    live: Vec<u64>,
    visible: Vec<u64>,
    state: String,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "op", rename_all = "lowercase")]
enum Action {
    Publish { version: u64 },
    Land { version: u64, commit: u64 },
    Side { version: u64, commit: u64 },
    Revert { targets: Vec<u64> },
    Close { reason: String },
    Rebuild,
}

struct Landing {
    sha: String,
    version: u64,
    reverted_by: Option<String>,
}

struct Replay {
    store: Store,
    repo: Repo,
    base: String,
    main: String,
    versions: HashMap<u64, String>,
    landings: HashMap<u64, Landing>,
}

impl Replay {
    // A landing can arrive before publish. Both actions must name the same Git object.
    fn version(&mut self, id: u64) -> String {
        self.versions
            .entry(id)
            .or_insert_with(|| {
                make_version(
                    &self.store,
                    &self.repo,
                    &self.base,
                    CHANGE,
                    &format!("v{id}.txt"),
                    "content\n",
                )
            })
            .clone()
    }

    fn advance(&mut self, commit: String) {
        req(
            &self.store,
            json!({"op":"advance", "commit":commit, "shared":true}),
        );
        self.main = commit;
    }

    fn land(&mut self, id: u64, version: u64, side: bool) {
        let ver = self.version(version);
        let parent = if side { &self.base } else { &self.main };
        let sha = commit_file(
            &self.repo,
            parent,
            &format!("v{version}.txt"),
            "content\n",
            &format!("land {id}\n\nAigit-Change: {CHANGE}\nAigit-Version: {ver}\n"),
        );
        let mut landing = Landing {
            sha: sha.clone(),
            version,
            reverted_by: None,
        };
        if side {
            // The second parent brings in both the landing and its own revert at once.
            let base_tree = self.store.git.tree_of(&self.base).unwrap();
            let undo = commit_tree_parents(
                &self.repo,
                &base_tree,
                &[&sha],
                &format!("undo side\n\nAigit-Revert: {sha}\n"),
            );
            let tree = self.store.git.tree_of(&self.main).unwrap();
            let merge = commit_tree_parents(&self.repo, &tree, &[&self.main, &undo], "merge side");
            landing.reverted_by = Some(undo);
            self.advance(merge);
        } else {
            self.advance(sha);
        }
        assert!(self.landings.insert(id, landing).is_none());
    }

    fn revert(&mut self, targets: &[u64]) {
        let mut message = String::from("revert\n\n");
        let mut remove = BTreeSet::new();
        for id in targets {
            let landing = &self.landings[id];
            writeln!(message, "Aigit-Revert: {}", landing.sha).unwrap();
            remove.insert(landing.version);
        }
        // Two distinct commits can have landed the same file.
        for (id, landing) in &self.landings {
            if landing.reverted_by.is_none() && !targets.contains(id) {
                remove.remove(&landing.version);
            }
        }
        let edits: Vec<_> = remove
            .into_iter()
            .map(|v| (format!("v{v}.txt").into_bytes(), TreeEdit::Remove))
            .collect();
        let tree = self.store.git.tree_of(&self.main).unwrap();
        let tree = TreeEditor::new(&self.store.git)
            .apply(&tree, &edits)
            .unwrap();
        let undo = commit_tree_parents(&self.repo, &tree, &[&self.main], &message);
        for id in targets {
            let landing = self.landings.get_mut(id).unwrap();
            landing.reverted_by.get_or_insert_with(|| undo.clone());
        }
        self.advance(undo);
    }

    fn apply(&mut self, action: &Action) {
        match action {
            Action::Publish { version } => {
                let commit = self.version(*version);
                req(
                    &self.store,
                    json!({"op":"publish", "change":CHANGE, "commit":commit}),
                );
            }
            Action::Land { version, commit } => self.land(*commit, *version, false),
            Action::Side { version, commit } => self.land(*commit, *version, true),
            Action::Revert { targets } => self.revert(targets),
            Action::Close { reason } => {
                let reason = match reason.as_str() {
                    "manual" => "closed",
                    "landed" => "landed",
                    other => panic!("unexpected close reason {other}"),
                };
                req(
                    &self.store,
                    json!({"op":"close", "change":CHANGE, "reason":reason}),
                );
            }
            Action::Rebuild => {
                clear_trunk_landings(&self.store);
                for key in ["last_main", "trunk_main", "trunk_step"] {
                    set_meta(&self.store, key, None);
                }
                self.store.done();
                req(&self.store, json!({"op":"main"}));
            }
        }
        self.store.done();
    }

    fn check(&self, step: &Step, ctx: &str) {
        assert_eq!(self.repo.git(&["rev-parse", MAIN]), self.main, "{ctx}");
        let ids: HashMap<_, _> = self
            .landings
            .iter()
            .map(|(&id, l)| (l.sha.as_str(), id))
            .collect();
        assert_eq!(ids.len(), self.landings.len(), "{ctx}");
        let mut seen = Vec::new();
        let mut live = Vec::new();
        for (sha, change, ver, reverted) in trunk_snapshot(&self.store) {
            let id = ids[sha.as_str()];
            let landing = &self.landings[&id];
            assert_eq!(change, CHANGE, "{ctx}");
            assert_eq!(ver, self.versions[&landing.version], "{ctx}");
            assert_eq!(reverted, landing.reverted_by, "{ctx}");
            seen.push(id);
            if reverted.is_none() {
                live.push(id);
            }
        }
        check_ids(seen, &step.seen, "seen", ctx);
        check_ids(live, &step.live, "live", ctx);

        let view = req(
            &self.store,
            json!({"op":"changes", "all":true, "with":["landings"]}),
        );
        let changes = view["changes"].as_array().unwrap();
        let mut visible = Vec::new();
        match changes.as_slice() {
            [] => assert_eq!(step.state, "absent", "{ctx}"),
            [item] => {
                assert_eq!(item["id"], CHANGE, "{ctx}");
                assert_eq!(item["state"], step.state, "{ctx}");
                for row in item["landings"].as_array().unwrap() {
                    let id = ids[row["main_commit"].as_str().unwrap()];
                    let landing = &self.landings[&id];
                    assert_eq!(row["version"], self.versions[&landing.version], "{ctx}");
                    assert_eq!(row["reverted"], json!(landing.reverted_by), "{ctx}");
                    assert_eq!(row["live"], landing.reverted_by.is_none(), "{ctx}");
                    if row["live"] == true {
                        visible.push(id);
                    }
                }
                assert_eq!(item["landing_count"], visible.len(), "{ctx}");
            }
            _ => panic!("{ctx}: expected at most one change, got {view}"),
        }
        check_ids(visible, &step.visible, "visible", ctx);
        self.store.done();
    }
}

fn check_ids(mut actual: Vec<u64>, expected: &[u64], field: &str, ctx: &str) {
    let mut expected = expected.to_vec();
    actual.sort_unstable();
    expected.sort_unstable();
    assert_eq!(actual, expected, "{ctx}: {field}");
}

#[test]
fn replay_lean_landing_histories() {
    let scenarios: Vec<Scenario> =
        serde_json::from_str(include_str!("../../../../formal/landing-golden.json")).unwrap();
    assert!(!scenarios.is_empty());
    for scenario in scenarios {
        let (repo, store, base) = init_store("lean-landings");
        let mut replay = Replay {
            store,
            repo,
            main: base.clone(),
            base,
            versions: HashMap::new(),
            landings: HashMap::new(),
        };
        assert!(!scenario.steps.is_empty(), "{}", scenario.name);
        for (index, step) in scenario.steps.iter().enumerate() {
            let ctx = format!("{} step {} {:?}", scenario.name, index + 1, step.action);
            replay.apply(&step.action);
            replay.check(step, &ctx);
        }
    }
}
